use super::{
	utils::scroll_horizontal::HorizontalScroll,
	utils::scroll_vertical::VerticalScroll, CommandBlocking,
	Direction, DrawableComponent, HorizontalScrollType, ScrollType,
};
use crate::string_utils::tabs_to_spaces;
use crate::{
	app::Environment,
	components::{
		async_delta::{AsyncDelta, DeltaParams, ProcessedDelta},
		syntax_text::highlight_line_matches,
		CommandInfo, Component, EventState,
	},
	keys::{key_match, GituiKeyEvent, SharedKeyConfig},
	options::SharedOptions,
	queue::{Action, InternalEvent, NeedsUpdate, Queue, ResetItem},
	repo_operation::RepoOperation,
	strings, try_or_popup,
	ui::{self, style::SharedTheme},
};
use anyhow::Result;
use asyncgit::{
	hash,
	sync::{self, diff::DiffLinePosition, RepoPathRef},
	DiffLine, DiffLineType, DiffType, FileDiff,
};
use bytesize::ByteSize;
use crossterm::event::{Event, KeyCode, KeyModifiers};
use ratatui::{
	layout::Rect,
	style::{Color, Modifier, Style},
	symbols,
	text::{Line, Span},
	widgets::{Block, BorderType, Borders},
	Frame,
};
use serde::{Deserialize, Serialize};
use std::{
	borrow::Cow,
	cell::{Cell, RefCell},
	cmp,
	sync::Arc,
};

/// Minimum total pane width (in terminal columns) to render side-by-side
/// delta diffs; narrower panes temporarily downgrade to unified layout.
const AUTO_UNIFIED_WIDTH_THRESHOLD: u16 = 100;

/// Diff display mode
#[derive(
	Default, Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize,
)]
pub enum DiffMode {
	Unified,
	#[default]
	DeltaSideBySide,
}

struct Current {
	path: String,
	is_stage: bool,
	hash: u64,
	diff_type: DiffType,
}

impl Default for Current {
	fn default() -> Self {
		Self {
			path: String::new(),
			is_stage: false,
			hash: 0,
			diff_type: DiffType::WorkDir,
		}
	}
}

///
#[derive(Clone, Copy)]
enum Selection {
	Single(usize),
	Multiple(usize, usize),
}

impl Selection {
	const fn get_start(&self) -> usize {
		match self {
			Self::Single(start) | Self::Multiple(start, _) => *start,
		}
	}

	const fn get_end(&self) -> usize {
		match self {
			Self::Single(end) | Self::Multiple(_, end) => *end,
		}
	}

	fn get_top(&self) -> usize {
		match self {
			Self::Single(start) => *start,
			Self::Multiple(start, end) => cmp::min(*start, *end),
		}
	}

	fn get_bottom(&self) -> usize {
		match self {
			Self::Single(start) => *start,
			Self::Multiple(start, end) => cmp::max(*start, *end),
		}
	}

	fn modify(&mut self, direction: Direction, max: usize) {
		let start = self.get_start();
		let old_end = self.get_end();

		*self = match direction {
			Direction::Up => {
				Self::Multiple(start, old_end.saturating_sub(1))
			}

			Direction::Down => {
				Self::Multiple(start, cmp::min(old_end + 1, max))
			}
		};
	}

	fn contains(&self, index: usize) -> bool {
		match self {
			Self::Single(start) => index == *start,
			Self::Multiple(start, end) => {
				if start <= end {
					*start <= index && index <= *end
				} else {
					*end <= index && index <= *start
				}
			}
		}
	}
}

///
pub struct DiffComponent {
	repo: RepoPathRef,
	diff: Option<Arc<FileDiff>>,
	longest_line: Cell<usize>,
	pending: bool,
	selection: Selection,
	selected_hunk: Option<usize>,
	current_size: Cell<(u16, u16)>,
	focused: bool,
	current: Current,
	vertical_scroll: VerticalScroll,
	horizontal_scroll: HorizontalScroll,
	queue: Queue,
	theme: SharedTheme,
	key_config: SharedKeyConfig,
	is_immutable: bool,
	options: SharedOptions,
	diff_mode: DiffMode,
	delta_line_level_bgs: RefCell<Arc<[Option<Color>]>>,
	delta_line_hunks: RefCell<Arc<[usize]>>,
	delta_line_positions: RefCell<Arc<[Option<DiffLinePosition>]>>,
	last_delta_width: Cell<u16>,
	delta_display_lines: RefCell<Arc<[Line<'static>]>>,
	delta_longest_line: Cell<usize>,
	async_delta: AsyncDelta,
	/// Cached aggregate additions/deletions for the current diff.
	line_stats: (usize, usize),
	line_num_width: usize,
	hunk_offsets: Vec<usize>,
	/// Diff identity of the displayed rows; old rows may remain while loading.
	delta_rendered_hash: Cell<Option<u64>>,
	/// Optional `(index, total)` position of the current file in the parent list.
	file_position: Option<(usize, usize)>,
	/// In-diff content search state.
	search_query: String,
	search_matches: Vec<usize>,
	search_cursor: usize,
}

impl DiffComponent {
	///
	pub fn new(env: &Environment, is_immutable: bool) -> Self {
		Self {
			focused: false,
			queue: env.queue.clone(),
			current: Current::default(),
			pending: false,
			selected_hunk: None,
			diff: None,
			longest_line: Cell::new(0),
			current_size: Cell::new((0, 0)),
			selection: Selection::Single(0),
			vertical_scroll: VerticalScroll::new(),
			horizontal_scroll: HorizontalScroll::new(),
			theme: env.theme.clone(),
			key_config: env.key_config.clone(),
			is_immutable,
			repo: env.repo.clone(),
			options: env.options.clone(),
			diff_mode: env.options.borrow().diff_mode(),
			delta_line_level_bgs: RefCell::new(Arc::default()),
			delta_line_hunks: RefCell::new(Arc::default()),
			delta_line_positions: RefCell::new(Arc::default()),
			last_delta_width: Cell::new(0),
			delta_display_lines: RefCell::new(Arc::default()),
			delta_longest_line: Cell::new(0),
			async_delta: AsyncDelta::new(&env.sender_git),
			line_stats: (0, 0),
			line_num_width: 1,
			hunk_offsets: Vec::new(),
			delta_rendered_hash: Cell::new(None),
			file_position: None,
			search_query: String::new(),
			search_matches: Vec::new(),
			search_cursor: 0,
		}
	}

	pub const fn set_file_position(
		&mut self,
		pos: Option<(usize, usize)>,
	) {
		self.file_position = pos;
	}

	pub fn scroll_mouse(&mut self, down: bool) {
		for _ in 0..3 {
			self.move_selection(if down {
				ScrollType::Down
			} else {
				ScrollType::Up
			});
		}
	}

	fn reset_search(&mut self) {
		self.search_query.clear();
		self.search_matches.clear();
		self.search_cursor = 0;
	}

	/// Plain searchable lines matching the currently displayed diff rows.
	fn searchable_lines(&self) -> Vec<String> {
		if self.is_delta_preview() {
			return self
				.delta_display_lines
				.borrow()
				.iter()
				.map(|line| {
					line.spans
						.iter()
						.map(|s| s.content.as_ref())
						.collect::<String>()
				})
				.collect();
		}
		self.diff.as_ref().map_or_else(Vec::new, |diff| {
			diff.hunks
				.iter()
				.flat_map(|h| h.lines.iter())
				.map(|l| l.content.as_ref().trim_end_matches(['\n', '\r']).to_owned())
				.collect()
		})
	}

	pub fn start_search(&self) {
		let lines = self.searchable_lines();
		if !lines.is_empty() {
			self.queue.push(InternalEvent::OpenContentSearch(lines));
		}
	}

	pub fn content_search_selected(
		&mut self,
		query: &str,
		line: usize,
		matching_lines: &[usize],
	) {
		self.search_query.clear();
		self.search_query.push_str(query);
		self.search_matches = matching_lines.to_vec();
		self.search_cursor = self
			.search_matches
			.iter()
			.position(|&m| m >= line)
			.unwrap_or(0);
		self.jump_to_row(line);
	}

	fn move_search_match(&mut self, forward: bool) {
		if self.search_matches.is_empty() {
			return;
		}
		let len = self.search_matches.len();
		self.search_cursor = if forward {
			(self.search_cursor + 1) % len
		} else {
			(self.search_cursor + len - 1) % len
		};
		let target = self.search_matches[self.search_cursor];
		self.jump_to_row(target);
	}

	fn jump_to_row(&mut self, row: usize) {
		let max = if self.is_delta_preview() {
			self.delta_display_lines.borrow().len().saturating_sub(1)
		} else {
			self.lines_count().saturating_sub(1)
		};
		let target = row.min(max);
		if self.is_delta_preview() {
			self.selection = Selection::Single(target);
			self.selected_hunk = self
				.delta_line_hunks
				.borrow()
				.get(target)
				.copied();
		} else {
			self.update_selection(target);
		}
	}
	///
	fn can_scroll(&self) -> bool {
		if self.is_delta_preview() {
			return self.delta_display_lines.borrow().len() > 1;
		}
		self.diff.as_ref().is_some_and(|diff| diff.lines > 1)
	}
	///
	pub fn current(&self) -> (String, bool) {
		(self.current.path.clone(), self.current.is_stage)
	}
	///
	pub fn clear(&mut self, pending: bool) {
		self.current = Current::default();
		self.diff = None;
		*self.delta_line_level_bgs.borrow_mut() = Arc::default();
		*self.delta_line_hunks.borrow_mut() = Arc::default();
		*self.delta_line_positions.borrow_mut() = Arc::default();
		*self.delta_display_lines.borrow_mut() = Arc::default();
		self.longest_line.set(0);
		self.delta_longest_line.set(0);
		self.line_stats = (0, 0);
		self.line_num_width = 1;
		self.hunk_offsets.clear();
		self.delta_rendered_hash.set(None);
		self.vertical_scroll.reset();
		self.horizontal_scroll.reset();
		self.selection = Selection::Single(0);
		self.selected_hunk = None;
		self.reset_search();
		self.pending = pending;
	}
	///
	pub fn update(
		&mut self,
		path: String,
		is_stage: bool,
		diff: FileDiff,
		diff_type: DiffType,
	) {
		self.pending = false;

		let hash = hash(&diff);

		if self.current.hash != hash
			|| self.current.path != path
			|| self.current.is_stage != is_stage
			|| self.current.diff_type != diff_type
		{
			let (added, deleted, longest) =
				self.update_diff_layout(&diff);
			self.line_stats = (added, deleted);
			let reset_selection = self.current.path != path;
			if reset_selection {
				self.reset_search();
			}

			self.current = Current {
				path,
				is_stage,
				hash,
				diff_type,
			};

			self.diff = Some(Arc::new(diff));
			// Each hunk uses a 1-character wide vertical bar to its left to indicate
			// selection.
			self.longest_line
				.set(if longest > 0 { longest + 1 } else { 0 });

			if self.is_delta_preview() {
				// Keep the current view until the matching worker result arrives.
				if reset_selection {
					self.vertical_scroll.reset();
					self.selection = Selection::Single(0);
					*self.delta_display_lines.borrow_mut() =
						Arc::default();
					*self.delta_line_hunks.borrow_mut() =
						Arc::default();
					*self.delta_line_positions.borrow_mut() =
						Arc::default();
				}
				self.delta_rendered_hash.set(None);
				self.selected_hunk = None;
				self.request_delta();
				if self.delta_selection_ready() {
					self.reconcile_delta_selection();
				}
			} else if reset_selection {
				self.vertical_scroll.reset();
				self.selection = Selection::Single(0);
				self.update_selection(0);
			} else {
				let old_selection = match self.selection {
					Selection::Single(line) => line,
					Selection::Multiple(start, _) => start,
				};
				self.update_selection(old_selection);
			}
		}
	}

	fn update_diff_layout(
		&mut self,
		diff: &FileDiff,
	) -> (usize, usize, usize) {
		let mut offset = 0;
		let mut max_line = 0_u32;
		let mut added = 0_usize;
		let mut deleted = 0_usize;
		let mut max_len = 0_usize;

		self.hunk_offsets.clear();
		self.hunk_offsets.reserve(diff.hunks.len());

		for hunk in &diff.hunks {
			self.hunk_offsets.push(offset);
			offset += hunk.lines.len();
			for line in &hunk.lines {
				match line.line_type {
					DiffLineType::Add => added += 1,
					DiffLineType::Delete => deleted += 1,
					_ => {}
				}
				if let Some(n) = line.position.old_lineno {
					max_line = max_line.max(n);
				}
				if let Some(n) = line.position.new_lineno {
					max_line = max_line.max(n);
				}
				// Each `\t` expands to 2 spaces in `tabs_to_spaces`, adding +1 byte.
				let expanded_len = line.content.len()
					+ line
						.content
						.bytes()
						.filter(|&b| b == b'\t')
						.count();
				max_len = max_len.max(expanded_len);
			}
		}

		self.line_num_width = if max_line == 0 {
			1
		} else {
			(max_line.ilog10() + 1) as usize
		};
		(added, deleted, max_len)
	}

	fn move_selection(&mut self, move_type: ScrollType) {
		// In delta mode, scroll based on display lines
		if self.is_delta_preview() {
			let max = self
				.delta_display_lines
				.borrow()
				.len()
				.saturating_sub(1);
			let new_start = match move_type {
				ScrollType::Down => {
					let next =
						self.selection.get_bottom().saturating_add(1);
					cmp::min(next, max)
				}
				ScrollType::Up => {
					self.selection.get_top().saturating_sub(1)
				}
				ScrollType::Home => 0,
				ScrollType::End => max,
				ScrollType::PageDown => {
					let next =
						self.selection.get_bottom().saturating_add(
							self.current_size
								.get()
								.1
								.saturating_sub(1) as usize,
						);
					cmp::min(next, max)
				}
				ScrollType::PageUp => {
					self.selection.get_top().saturating_sub(
						self.current_size.get().1.saturating_sub(1)
							as usize,
					)
				}
			};
			self.selection = Selection::Single(new_start);
			// Update selected_hunk from delta hunk mapping
			let hunk_map = self.delta_line_hunks.borrow();
			let max_hunk = self
				.diff
				.as_ref()
				.map_or(0, |d| d.hunks.len().saturating_sub(1));
			self.selected_hunk = hunk_map
				.get(new_start)
				.copied()
				.filter(|_| self.delta_selection_ready())
				.map(|h| h.min(max_hunk));
			return;
		}

		if let Some(diff) = &self.diff {
			let max = diff.lines.saturating_sub(1);

			let new_start = match move_type {
				ScrollType::Down => {
					let next =
						self.selection.get_bottom().saturating_add(1);
					cmp::min(next, max)
				}
				ScrollType::Up => {
					self.selection.get_top().saturating_sub(1)
				}
				ScrollType::Home => 0,
				ScrollType::End => max,
				ScrollType::PageDown => {
					let next =
						self.selection.get_bottom().saturating_add(
							self.current_size
								.get()
								.1
								.saturating_sub(1) as usize,
						);
					cmp::min(next, max)
				}
				ScrollType::PageUp => {
					self.selection.get_top().saturating_sub(
						self.current_size.get().1.saturating_sub(1)
							as usize,
					)
				}
			};

			self.update_selection(new_start);
		}
	}

	fn update_selection(&mut self, new_start: usize) {
		if let Some(diff) = &self.diff {
			let max = diff.lines.saturating_sub(1);
			let new_start = cmp::min(max, new_start);
			self.selection = Selection::Single(new_start);
			self.selected_hunk = Self::find_selected_hunk(
				diff,
				&self.hunk_offsets,
				new_start,
			);
		}
	}

	fn lines_count(&self) -> usize {
		if self.is_delta_preview() {
			return self.delta_display_lines.borrow().len();
		}
		self.diff.as_ref().map_or(0, |diff| diff.lines)
	}

	fn max_scroll_right(&self) -> usize {
		if self.is_delta_preview() {
			let available_width = usize::from(self.current_size.get().0);
			return self
				.delta_longest_line
				.get()
				.saturating_sub(available_width);
		}
		let line_num_width: u16 =
			self.get_line_num_width().try_into().unwrap_or(u16::MAX);
		// In unified mode, we have two line number columns
		// overhead = 1 (marker) + line_num_width * 2 + 1 (space between line numbers) + 1 (space after line numbers)
		let line_num_overhead = line_num_width * 2 + 3;
		let available_width: usize = self
			.current_size
			.get()
			.0
			.saturating_sub(line_num_overhead)
			.into();
		self.longest_line.get().saturating_sub(available_width)
	}

	fn modify_selection(&mut self, direction: Direction) {
		if self.diff.is_some() || self.is_delta_preview() {
			self.selection.modify(direction, self.lines_count());
		}
	}

	fn copy_selection(&self) {
		let lines_to_copy: Vec<String> = if self.is_delta_preview() {
			let display = self.delta_display_lines.borrow();
			let positions = self.delta_line_positions.borrow();
			let top = self.selection.get_top();
			let bottom = self.selection.get_bottom();

			let mut from_diff = Vec::new();
			if let Some(diff) = &self.diff {
				let ready = self.delta_selection_ready();
				if ready && !positions.is_empty() && top <= bottom {
					let end =
						bottom.min(positions.len().saturating_sub(1));
					if top <= end {
						let mut seen_positions = Vec::new();
						for pos in positions[top..=end].iter().flatten()
						{
							if seen_positions.last() != Some(pos) {
								seen_positions.push(*pos);
							}
						}
						if !seen_positions.is_empty() {
							for hunk in &diff.hunks {
								for line in &hunk.lines {
									if seen_positions
										.contains(&line.position)
									{
										from_diff.push(
											line.content
												.trim_matches(|c| {
													c == '\n'
														|| c == '\r'
												})
												.to_owned(),
										);
									}
								}
							}
						}
					}
				}
			}

			if !from_diff.is_empty() {
				from_diff
			} else if !display.is_empty() && top <= bottom {
				let end = bottom.min(display.len().saturating_sub(1));
				if top <= end {
					display[top..=end]
						.iter()
						.map(|line| {
							line.spans
								.iter()
								.map(|s| s.content.as_ref())
								.collect::<String>()
								.trim_end()
								.to_owned()
						})
						.collect()
				} else {
					Vec::new()
				}
			} else {
				Vec::new()
			}
		} else if let Some(diff) = &self.diff {
			diff.hunks
				.iter()
				.flat_map(|hunk| hunk.lines.iter())
				.enumerate()
				.filter_map(|(i, line)| {
					if self.selection.contains(i) {
						Some(
							line.content
								.trim_matches(|c| {
									c == '\n' || c == '\r'
								})
								.to_owned(),
						)
					} else {
						None
					}
				})
				.collect()
		} else {
			Vec::new()
		};

		if lines_to_copy.is_empty() && self.diff.is_none() {
			return;
		}

		let copied_count = lines_to_copy.len();
		match crate::clipboard::copy_string(&lines_to_copy.join("\n")) {
			Ok(()) => {
				self.queue.push(InternalEvent::ShowToast(format!(
					"Copied {copied_count} line{}",
					if copied_count == 1 { "" } else { "s" }
				)));
			}
			Err(e) => {
				log::error!("copy to clipboard error: {e}");
				self.queue.push(InternalEvent::ShowErrorMsg(
					format!("copy to clipboard error:\n{e}"),
				));
			}
		}
	}

	fn find_selected_hunk(
		diff: &FileDiff,
		hunk_offsets: &[usize],
		line_selected: usize,
	) -> Option<usize> {
		if hunk_offsets.len() == diff.hunks.len()
			&& !hunk_offsets.is_empty()
		{
			let idx = hunk_offsets
				.partition_point(|&o| o <= line_selected)
				.checked_sub(1)?;
			let start = hunk_offsets[idx];
			let end = start + diff.hunks[idx].lines.len();
			return (line_selected < end).then_some(idx);
		}
		let mut line_cursor = 0_usize;
		for (i, hunk) in diff.hunks.iter().enumerate() {
			let hunk_len = hunk.lines.len();
			let hunk_min = line_cursor;
			let hunk_max = line_cursor + hunk_len;

			if hunk_min <= line_selected && hunk_max > line_selected {
				return Some(i);
			}

			line_cursor += hunk_len;
		}

		None
	}

	fn active_search_params(&self) -> (Option<String>, Option<usize>) {
		let search_needle = (!self.search_query.is_empty())
			.then(|| self.search_query.to_lowercase());
		let active_match_row = (!self.search_matches.is_empty())
			.then(|| self.search_matches.get(self.search_cursor).copied())
			.flatten();
		(search_needle, active_match_row)
	}

	fn get_text(&self, width: u16, height: u16) -> Vec<Line<'_>> {
		if let Some(diff) = &self.diff {
			return if diff.hunks.is_empty() {
				self.get_text_binary(diff)
			} else {
				let mut res: Vec<Line> =
					Vec::with_capacity(height.into());

				let min = self.vertical_scroll.get_top();
				let max = min + height as usize;

				let line_num_width = self.get_line_num_width();
				let (search_needle, active_match_row) =
					self.active_search_params();
				let first = self
					.hunk_offsets
					.partition_point(|offset| *offset <= min)
					.saturating_sub(1);
				for (i, hunk) in
					diff.hunks.iter().enumerate().skip(first)
				{
					let hunk_selected = self.focused()
						&& self.selected_hunk.is_some_and(|s| s == i);
					let hunk_min = self.hunk_offsets[i];
					if hunk_min >= max {
						break;
					}
					let hunk_len = hunk.lines.len();
					let start =
						min.saturating_sub(hunk_min).min(hunk_len);
					let end =
						max.saturating_sub(hunk_min).min(hunk_len);
					let word_diffs =
						Self::compute_hunk_word_diffs(&hunk.lines, start, end);
					for (local, line) in
						hunk.lines[start..end].iter().enumerate()
					{
						let line_index = start + local;
						let abs_line_idx = hunk_min + line_index;
						let is_active_search =
							active_match_row == Some(abs_line_idx);
						res.push(Self::get_line_to_add(
							width,
							line,
							self.focused()
								&& self.selection.contains(abs_line_idx),
							hunk_selected,
							line_index == hunk_len - 1,
							&self.theme,
							self.horizontal_scroll.get_right(),
							line_num_width,
							word_diffs
								.get(local)
								.map_or(&[][..], Vec::as_slice),
							search_needle
								.as_deref()
								.map(|n| (n, is_active_search)),
						));
					}
				}

				res
			};
		}

		vec![]
	}

	fn get_text_binary(&self, diff: &FileDiff) -> Vec<Line<'_>> {
		let is_positive = diff.size_delta >= 0;
		let delta_byte_size =
			ByteSize::b(diff.size_delta.unsigned_abs());
		let sign = if is_positive { "+" } else { "-" };
		vec![Line::from(vec![
			Span::raw(Cow::from("size: ")),
			Span::styled(
				Cow::from(format!("{}", ByteSize::b(diff.sizes.0))),
				self.theme.text(false, false),
			),
			Span::raw(Cow::from(" -> ")),
			Span::styled(
				Cow::from(format!("{}", ByteSize::b(diff.sizes.1))),
				self.theme.text(false, false),
			),
			Span::raw(Cow::from(" (")),
			Span::styled(
				Cow::from(format!("{sign}{delta_byte_size:}")),
				self.theme.diff_line(
					if is_positive {
						DiffLineType::Add
					} else {
						DiffLineType::Delete
					},
					false,
				),
			),
			Span::raw(Cow::from(")")),
		])]
	}

	#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
	fn get_line_to_add<'a>(
		width: u16,
		line: &'a DiffLine,
		selected: bool,
		selected_hunk: bool,
		end_of_hunk: bool,
		theme: &SharedTheme,
		scrolled_right: usize,
		line_num_width: usize,
		word_diff: &[std::ops::Range<usize>],
		search: Option<(&str, bool)>,
	) -> Line<'a> {
		let style = theme.diff_hunk_marker(selected_hunk);

		let is_content_line =
			matches!(line.line_type, DiffLineType::None);

		let left_side_of_line = if end_of_hunk {
			Span::styled(Cow::from(symbols::line::BOTTOM_LEFT), style)
		} else {
			match line.line_type {
				DiffLineType::Header => Span::styled(
					Cow::from(symbols::line::TOP_LEFT),
					style,
				),
				_ => Span::styled(
					Cow::from(symbols::line::VERTICAL),
					style,
				),
			}
		};

		// Format line numbers in two columns (like GitHub)
		let old_line_num = line.position.old_lineno;
		let new_line_num = line.position.new_lineno;

		let old_line_str = old_line_num.map_or_else(
			|| " ".repeat(line_num_width),
			|n| format!("{n:line_num_width$}"),
		);
		let new_line_str = new_line_num.map_or_else(
			|| " ".repeat(line_num_width),
			|n| format!("{n:line_num_width$}"),
		);

		let line_numbers = format!("{old_line_str} {new_line_str} ");

		let content =
			if !is_content_line && line.content.as_ref().is_empty() {
				format!("{}\n", theme.line_break())
			} else {
				tabs_to_spaces(line.content.as_ref().to_string())
			};

		let base_style = theme.diff_line(line.line_type, selected);
		let word_style =
			base_style.add_modifier(Modifier::BOLD | Modifier::UNDERLINED);

		let mut content_spans: Vec<Span<'static>> = Vec::new();
		if word_diff.is_empty() {
			content_spans.push(Span::styled(content, base_style));
		} else {
			let mut cursor = 0_usize;
			for range in word_diff {
				let start = range.start.min(content.len());
				let end = range.end.min(content.len());
				if start > cursor && content.is_char_boundary(cursor)
					&& content.is_char_boundary(start)
				{
					content_spans.push(Span::styled(
						content[cursor..start].to_owned(),
						base_style,
					));
				}
				if end > start
					&& content.is_char_boundary(start)
					&& content.is_char_boundary(end)
				{
					content_spans.push(Span::styled(
						content[start..end].to_owned(),
						word_style,
					));
					cursor = end;
				}
			}
			if cursor < content.len() && content.is_char_boundary(cursor) {
				content_spans.push(Span::styled(
					content[cursor..].to_owned(),
					base_style,
				));
			}
		}

		if let Some((needle, is_active_search)) = search {
			let mut tmp = Line::from(content_spans);
			highlight_line_matches(&mut tmp, needle, is_active_search);
			content_spans = tmp.spans;
		}

		let mut content_spans =
			Self::trim_spans_horizontal(content_spans, scrolled_right);

		// Adjust width to account for line numbers
		let line_num_overhead: u16 = (line_num_width * 2 + 2) // Two line numbers + space separator
			.try_into()
			.unwrap_or(u16::MAX);
		let content_width: usize =
			width.saturating_sub(line_num_overhead).into();

		if selected {
			let used_w: usize = content_spans
				.iter()
				.map(|s| {
					unicode_width::UnicodeWidthStr::width(
						s.content.as_ref(),
					)
				})
				.sum();
			if used_w < content_width {
				content_spans.push(Span::styled(
					" ".repeat(content_width - used_w),
					base_style,
				));
			}
		}

		let mut spans = Vec::with_capacity(2 + content_spans.len());
		spans.push(left_side_of_line);
		spans.push(Span::styled(
			Cow::from(line_numbers),
			theme.text(false, false),
		));
		spans.extend(content_spans);
		Line::from(spans)
	}

	fn compute_hunk_word_diffs(
		lines: &[DiffLine],
		vis_start: usize,
		vis_end: usize,
	) -> Vec<Vec<std::ops::Range<usize>>> {
		let vis_len = vis_end.saturating_sub(vis_start);
		let mut out = vec![Vec::new(); vis_len];
		let mut i = 0;
		while i < lines.len() {
			if lines[i].line_type != DiffLineType::Delete {
				i += 1;
				continue;
			}
			let del_start = i;
			while i < lines.len()
				&& lines[i].line_type == DiffLineType::Delete
			{
				i += 1;
			}
			let del_end = i;
			let add_start = i;
			while i < lines.len() && lines[i].line_type == DiffLineType::Add
			{
				i += 1;
			}
			let add_end = i;
			let del_count = del_end - del_start;
			let add_count = add_end - add_start;
			if del_count > 0 && del_count == add_count {
				for offset in 0..del_count {
					let d_idx = del_start + offset;
					let a_idx = add_start + offset;
					let d_vis =
						d_idx >= vis_start && d_idx < vis_end;
					let a_vis =
						a_idx >= vis_start && a_idx < vis_end;
					if !d_vis && !a_vis {
						continue;
					}
					let old_s = tabs_to_spaces(
						lines[d_idx].content.as_ref().to_owned(),
					);
					let new_s = tabs_to_spaces(
						lines[a_idx].content.as_ref().to_owned(),
					);
					let (old_ranges, new_ranges) =
						Self::word_diff_ranges(&old_s, &new_s);
					if d_vis {
						out[d_idx - vis_start] = old_ranges;
					}
					if a_vis {
						out[a_idx - vis_start] = new_ranges;
					}
				}
			}
		}
		out
	}

	fn tokenize_for_word_diff(s: &str) -> Vec<std::ops::Range<usize>> {
		let mut tokens = Vec::new();
		let mut start = None;
		for (idx, ch) in s.char_indices() {
			let is_word = ch.is_alphanumeric() || ch == '_';
			if is_word {
				if start.is_none() {
					start = Some(idx);
				}
			} else {
				if let Some(st) = start.take() {
					tokens.push(st..idx);
				}
				tokens.push(idx..idx + ch.len_utf8());
			}
		}
		if let Some(st) = start {
			tokens.push(st..s.len());
		}
		tokens
	}

	fn word_diff_ranges(
		old_s: &str,
		new_s: &str,
	) -> (
		Vec<std::ops::Range<usize>>,
		Vec<std::ops::Range<usize>>,
	) {
		let old_tokens = Self::tokenize_for_word_diff(old_s);
		let new_tokens = Self::tokenize_for_word_diff(new_s);
		let n = old_tokens.len();
		let m = new_tokens.len();
		if n == 0 || m == 0 || n.saturating_mul(m) > 4096 {
			// Fallback to common prefix/suffix at char boundaries.
			let prefix = old_s
				.char_indices()
				.zip(new_s.char_indices())
				.take_while(|((_, a), (_, b))| a == b)
				.map(|((idx, ch), _)| idx + ch.len_utf8())
				.last()
				.unwrap_or(0);
			let suffix = old_s[prefix..]
				.chars()
				.rev()
				.zip(new_s[prefix..].chars().rev())
				.take_while(|(a, b)| a == b)
				.map(|(ch, _)| ch.len_utf8())
				.sum::<usize>();
			let old_end = old_s.len().saturating_sub(suffix);
			let new_end = new_s.len().saturating_sub(suffix);
			let mut r_old = Vec::new();
			if old_end > prefix {
				r_old.push(prefix..old_end);
			}
			let mut r_new = Vec::new();
			if new_end > prefix {
				r_new.push(prefix..new_end);
			}
			return (r_old, r_new);
		}

		let mut dp = vec![0_u16; (n + 1) * (m + 1)];
		let stride = m + 1;
		for i in (0..n).rev() {
			for j in (0..m).rev() {
				dp[i * stride + j] =
					if old_s[old_tokens[i].clone()]
						== new_s[new_tokens[j].clone()]
					{
						dp[(i + 1) * stride + (j + 1)] + 1
					} else {
						dp[(i + 1) * stride + j]
							.max(dp[i * stride + (j + 1)])
					};
			}
		}

		let mut old_changed: Vec<std::ops::Range<usize>> = Vec::new();
		let mut new_changed: Vec<std::ops::Range<usize>> = Vec::new();
		let (mut i, mut j) = (0_usize, 0_usize);
		let push_merged =
			|list: &mut Vec<std::ops::Range<usize>>,
			 range: std::ops::Range<usize>| {
				if let Some(last) = list.last_mut() {
					if last.end == range.start {
						last.end = range.end;
						return;
					}
				}
				list.push(range);
			};
		while i < n && j < m {
			if old_s[old_tokens[i].clone()]
				== new_s[new_tokens[j].clone()]
			{
				i += 1;
				j += 1;
			} else if dp[(i + 1) * stride + j]
				>= dp[i * stride + (j + 1)]
			{
				push_merged(&mut old_changed, old_tokens[i].clone());
				i += 1;
			} else {
				push_merged(&mut new_changed, new_tokens[j].clone());
				j += 1;
			}
		}
		while i < n {
			push_merged(&mut old_changed, old_tokens[i].clone());
			i += 1;
		}
		while j < m {
			push_merged(&mut new_changed, new_tokens[j].clone());
			j += 1;
		}
		(old_changed, new_changed)
	}

	fn trim_spans_horizontal(
		spans: Vec<Span<'static>>,
		mut offset: usize,
	) -> Vec<Span<'static>> {
		if offset == 0 {
			return spans;
		}
		let mut out = Vec::with_capacity(spans.len());
		for span in spans {
			if offset == 0 {
				out.push(span);
				continue;
			}
			let text = span.content.as_ref();
			let mut byte_skip = 0_usize;
			for g in unicode_segmentation::UnicodeSegmentation::graphemes(
				text, true,
			) {
				let w = unicode_width::UnicodeWidthStr::width(g);
				if w <= offset {
					offset -= w;
					byte_skip += g.len();
				} else {
					offset = 0;
					break;
				}
			}
			if byte_skip < text.len() {
				out.push(Span::styled(
					text[byte_skip..].to_owned(),
					span.style,
				));
			}
		}
		out
	}

	fn unstage_hunk(&self) -> Result<()> {
		if let Some(diff) = &self.diff {
			if let Some(hunk) = self.selected_hunk {
				if let Some(hunk_data) = diff.hunks.get(hunk) {
					sync::unstage_hunk(
						&self.repo.borrow(),
						&self.current.path,
						hunk_data.header_hash,
						Some(self.options.borrow().diff_options()),
					)?;
					self.queue_update();
				}
			}
		}

		Ok(())
	}

	fn stage_hunk(&self) -> Result<()> {
		if let Some(diff) = &self.diff {
			if let Some(hunk) = self.selected_hunk {
				if diff.untracked {
					self.queue.push(InternalEvent::RepoOperation(
						RepoOperation::Stage {
							path: self.current.path.clone().into(),
							removed: false,
							last: false,
						},
					));
					return Ok(());
				} else if let Some(hunk_data) = diff.hunks.get(hunk) {
					sync::stage_hunk(
						&self.repo.borrow(),
						&self.current.path,
						hunk_data.header_hash,
						Some(self.options.borrow().diff_options()),
					)?;
				}

				self.queue_update();
			}
		}

		Ok(())
	}

	fn queue_update(&self) {
		self.queue.push(InternalEvent::Update(NeedsUpdate::ALL));
	}

	fn reset_hunk(&self) {
		if !self.delta_selection_ready() {
			return;
		}
		if let Some(diff) = &self.diff {
			if let Some(hunk) = self.selected_hunk {
				let hash = diff.hunks[hunk].header_hash;

				self.queue.push(InternalEvent::ConfirmAction(
					Action::ResetHunk(
						self.current.path.clone(),
						hash,
					),
				));
			}
		}
	}

	fn reset_lines(&self) {
		self.queue.push(InternalEvent::ConfirmAction(
			Action::ResetLines(
				self.current.path.clone(),
				self.selected_lines(),
			),
		));
	}

	fn stage_lines(&self) {
		if !self.delta_selection_ready() {
			return;
		}
		if let Some(diff) = &self.diff {
			let selected_lines = self.selected_lines();

			if diff.untracked {
				try_or_popup!(
					self,
					"(un)stage lines:",
					sync::stage_lines_untracked(
						&self.repo.borrow(),
						&self.current.path,
						&selected_lines,
					)
				);
			} else {
				try_or_popup!(
					self,
					"(un)stage lines:",
					sync::stage_lines(
						&self.repo.borrow(),
						&self.current.path,
						self.is_stage(),
						&selected_lines,
					)
				);
			}

			self.queue_update();
		}
	}

	fn selected_lines(&self) -> Vec<DiffLinePosition> {
		if !self.delta_selection_ready() {
			return Vec::new();
		}
		if self.is_delta_preview() {
			let positions = self.delta_line_positions.borrow();
			let sel = self.selection.get_end();
			let top = self.selection.get_top();
			let bottom = self
				.selection
				.get_bottom()
				.min(positions.len().saturating_sub(1));
			let result: Vec<DiffLinePosition> = if positions.is_empty()
				|| top > bottom
			{
				Vec::new()
			} else {
				positions[top..=bottom]
					.iter()
					.copied()
					.flatten()
					.collect()
			};
			log::debug!(
				"delta selected_lines: sel={}, positions_len={}, has_pos={}, result_len={}",
				sel,
				positions.len(),
				positions.get(sel).is_some_and(Option::is_some),
				result.len()
			);
			return result;
		}
		self.diff
			.as_ref()
			.map(|diff| {
				let top = self.selection.get_top();
				let bottom = self.selection.get_bottom();
				let mut res = Vec::new();
				let start_hunk = self
					.hunk_offsets
					.partition_point(|&o| o <= top)
					.saturating_sub(1);
				for (h_idx, hunk) in
					diff.hunks.iter().enumerate().skip(start_hunk)
				{
					let h_start = self
						.hunk_offsets
						.get(h_idx)
						.copied()
						.unwrap_or(0);
					if h_start > bottom {
						break;
					}
					let local_start = top.saturating_sub(h_start);
					let local_end = (bottom - h_start + 1)
						.min(hunk.lines.len());
					if local_start < local_end {
						for line in &hunk.lines[local_start..local_end]
						{
							if matches!(
								line.line_type,
								DiffLineType::Add
									| DiffLineType::Delete
							) {
								res.push(line.position);
							}
						}
					}
				}
				res
			})
			.unwrap_or_default()
	}

	/// Resolve the new-file line number under the cursor, used to jump
	/// to that line when launching the external editor. Returns `None`
	/// when the cursor sits on a line without a new-file line number
	/// (hunk header, pure delete line, binary diff, or no diff).
	fn current_line_number(&self) -> Option<u32> {
		if !self.delta_selection_ready() {
			return None;
		}
		let sel = self.selection.get_end();

		if self.is_delta_preview() {
			return self
				.delta_line_positions
				.borrow()
				.get(sel)
				.copied()
				.flatten()
				.and_then(|p| p.new_lineno);
		}

		let diff = self.diff.as_ref()?;
		let hunk_idx =
			Self::find_selected_hunk(diff, &self.hunk_offsets, sel)?;
		let local_idx = sel - self.hunk_offsets[hunk_idx];
		diff.hunks[hunk_idx]
			.lines
			.get(local_idx)
			.and_then(|line| line.position.new_lineno)
	}

	fn reset_untracked(&self) {
		if !self.delta_selection_ready() {
			return;
		}
		self.queue.push(InternalEvent::ConfirmAction(Action::Reset(
			ResetItem {
				path: self.current.path.clone(),
			},
		)));
	}

	fn stage_unstage_hunk(&self) -> Result<()> {
		if !self.delta_selection_ready() {
			return Ok(());
		}
		if self.current.is_stage {
			self.unstage_hunk()?;
		} else {
			self.stage_hunk()?;
		}

		Ok(())
	}

	fn calc_hunk_move_target(
		&self,
		direction: isize,
	) -> Option<usize> {
		if !self.delta_selection_ready() {
			return None;
		}
		let diff = self.diff.as_ref()?;
		if diff.hunks.is_empty() {
			return None;
		}
		let max = diff.hunks.len() - 1;
		let target_index = self.selected_hunk.map_or(0, |i| {
			let target = if direction >= 0 {
				i.saturating_add(direction.unsigned_abs())
			} else {
				i.saturating_sub(direction.unsigned_abs())
			};
			std::cmp::min(max, target)
		});
		Some(target_index)
	}

	fn diff_hunk_move_up_down(&mut self, direction: isize) {
		let Some(diff) = &self.diff else { return };
		let hunk_index = self.calc_hunk_move_target(direction);
		// return if selected_hunk not change
		if self.selected_hunk == hunk_index {
			return;
		}
		if let Some(hunk_index) = hunk_index {
			if self.is_delta_preview() {
				// In delta mode, find the delta output line range for this hunk via binary search
				let hunk_map = self.delta_line_hunks.borrow();
				let start_pos =
					hunk_map.partition_point(|&h| h < hunk_index);
				let delta_start = if hunk_map.get(start_pos)
					== Some(&hunk_index)
				{
					start_pos
				} else {
					0
				};
				let delta_end = hunk_map[delta_start..]
					.partition_point(|&h| h <= hunk_index)
					+ delta_start;
				self.selection = Selection::Single(delta_start);
				self.selected_hunk = Some(hunk_index);
				self.vertical_scroll.move_area_to_visible(
					self.current_size.get().1 as usize,
					delta_start,
					delta_end,
				);
			} else {
				let line_index = self
					.hunk_offsets
					.get(hunk_index)
					.copied()
					.unwrap_or(0);
				let hunk = &diff.hunks[hunk_index];
				self.selection = Selection::Single(line_index);
				self.selected_hunk = Some(hunk_index);
				self.vertical_scroll.move_area_to_visible(
					self.current_size.get().1 as usize,
					line_index,
					line_index.saturating_add(hunk.lines.len()),
				);
			}
		}
	}

	/// Returns `true` if current mode is any delta preview
	const fn is_delta_preview(&self) -> bool {
		matches!(self.diff_mode, DiffMode::DeltaSideBySide)
	}

	/// Returns `true` when `DeltaSideBySide` is temporarily downgraded to
	/// unified layout because the diff pane is too narrow for two columns.
	pub(crate) fn is_auto_unified(&self) -> bool {
		let inner_w = self.current_size.get().0;
		self.diff_mode == DiffMode::DeltaSideBySide
			&& inner_w > 0
			&& inner_w.saturating_add(2) < AUTO_UNIFIED_WIDTH_THRESHOLD
	}

	fn effective_side_by_side(&self) -> bool {
		self.diff_mode == DiffMode::DeltaSideBySide
			&& !self.is_auto_unified()
	}

	/// Check if the `delta` binary is available on PATH (cached per process)
	pub(crate) fn is_delta_available() -> bool {
		static DELTA_AVAILABLE: std::sync::OnceLock<bool> =
			std::sync::OnceLock::new();
		*DELTA_AVAILABLE.get_or_init(|| {
			std::process::Command::new("delta")
				.arg("--version")
				.stdout(std::process::Stdio::null())
				.stderr(std::process::Stdio::null())
				.status()
				.is_ok_and(|s| s.success())
		})
	}

	/// Request a delta render. On cache hit, applies the result
	/// synchronously. On miss, spawns a background job; when it
	/// finishes, the tab calls `apply_delta()` to apply the result.
	fn request_delta(&self) {
		if self.current_size.get().0 == 0 {
			return;
		}
		self.last_delta_width.set(self.current_size.get().0);
		let params = DeltaParams {
			path: self.current.path.clone(),
			diff_type: self.current.diff_type.clone(),
			width: self.current_size.get().0,
			side_by_side: self.effective_side_by_side(),
			diff_hash: self.current.hash,
		};
		let repo = self.repo.borrow().clone();
		let diff = self.diff.clone();
		if let Some(result) =
			self.async_delta.request(params, repo, diff)
		{
			self.apply_delta_result(result);
			self.last_delta_width.set(self.current_size.get().0);
		}
		// On cache miss, keep showing the previous delta output while
		// the background job runs. Clearing `delta_display_lines`
		// here would flash "Loading..." and reset scroll on every
		// stage/unstage, since `apply_delta` only clamps selection
		// after the new result arrives.
	}

	/// Apply a processed delta result (from cache or background job).
	/// Pure assignment — all heavy lifting was done on the worker thread.
	fn apply_delta_result(&self, result: ProcessedDelta) {
		self.delta_rendered_hash.set(Some(self.current.hash));
		let ProcessedDelta {
			display_lines,
			display_hunks,
			display_positions,
			line_level_bgs,
		} = result;
		let max_w = display_lines
			.iter()
			.map(|line| {
				line.spans
					.iter()
					.map(|s| {
						unicode_width::UnicodeWidthStr::width(
							s.content.as_ref(),
						)
					})
					.sum::<usize>()
			})
			.max()
			.unwrap_or(0);
		self.delta_longest_line.set(max_w);
		*self.delta_line_level_bgs.borrow_mut() = line_level_bgs;
		*self.delta_line_hunks.borrow_mut() = display_hunks;
		*self.delta_line_positions.borrow_mut() = display_positions;
		*self.delta_display_lines.borrow_mut() = display_lines;
	}

	/// Called by the tab when `AsyncGitNotification::Delta` arrives.
	/// Applies the pending result if it matches the current params.
	pub fn apply_delta(&mut self) {
		if !self.is_delta_preview() || self.current.path.is_empty() {
			return;
		}
		let params = DeltaParams {
			path: self.current.path.clone(),
			diff_type: self.current.diff_type.clone(),
			width: self.current_size.get().0,
			side_by_side: self.effective_side_by_side(),
			diff_hash: self.current.hash,
		};
		if let Some(result) =
			self.async_delta.take_if_matches(&params)
		{
			self.apply_delta_result(result);
			self.last_delta_width.set(self.current_size.get().0);
			self.reconcile_delta_selection();
		}
	}

	fn delta_selection_ready(&self) -> bool {
		!self.is_delta_preview()
			|| self.delta_rendered_hash.get()
				== Some(self.current.hash)
	}

	fn reconcile_delta_selection(&mut self) {
		let max =
			self.delta_display_lines.borrow().len().saturating_sub(1);
		self.selection = match self.selection {
			Selection::Single(line) => {
				Selection::Single(line.min(max))
			}
			Selection::Multiple(start, end) => {
				Selection::Multiple(start.min(max), end.min(max))
			}
		};
		self.selected_hunk = self
			.delta_line_hunks
			.borrow()
			.get(self.selection.get_end())
			.copied()
			.filter(|hunk| {
				self.diff
					.as_ref()
					.is_some_and(|diff| *hunk < diff.hunks.len())
			});
	}

	/// Returns true if a delta render is in-flight for the current
	/// params.
	pub fn is_delta_pending(&self) -> bool {
		self.async_delta.is_pending()
	}

	fn refresh_delta_if_width_changed(&self) {
		if !self.is_delta_preview() {
			return;
		}
		let current_width = self.current_size.get().0;
		if current_width == self.last_delta_width.get()
			|| current_width == 0
			|| self.current.path.is_empty()
		{
			return;
		}
		self.request_delta();
	}

	/// Cycle: `Unified` → `DeltaSideBySide` → `Unified`
	pub fn toggle_diff_mode(&mut self) {
		let next = match self.diff_mode {
			DiffMode::Unified => DiffMode::DeltaSideBySide,
			DiffMode::DeltaSideBySide => DiffMode::Unified,
		};

		if next == DiffMode::DeltaSideBySide
			&& !Self::is_delta_available()
		{
			self.queue.push(InternalEvent::ShowErrorMsg(
				"delta not found. Install delta for enhanced diff preview."
					.to_string(),
			));
			return;
		}

		self.options.borrow_mut().set_diff_mode(next);
		self.sync_diff_mode();
		self.queue.push(InternalEvent::DiffModeChanged);
	}

	/// Apply the persisted diff mode to this component and refresh its
	/// rendered representation when the mode changed elsewhere.
	pub fn sync_diff_mode(&mut self) {
		let mode = self.options.borrow().diff_mode();
		if self.diff_mode == mode {
			return;
		}
		self.diff_mode = mode;

		if self.is_delta_preview() && self.diff.is_some() {
			self.request_delta();
		} else if !self.is_delta_preview() {
			self.delta_rendered_hash.set(None);
			*self.delta_line_level_bgs.borrow_mut() = Arc::default();
			*self.delta_line_hunks.borrow_mut() = Arc::default();
			*self.delta_line_positions.borrow_mut() = Arc::default();
			*self.delta_display_lines.borrow_mut() = Arc::default();
		}
	}

	/// Calculate the line number width needed for side-by-side mode
	const fn get_line_num_width(&self) -> usize {
		self.line_num_width
	}

	#[allow(clippy::too_many_lines)]
	fn draw_delta(
		&self,
		f: &mut Frame,
		r: Rect,
		title: &str,
		height: u16,
	) {
		let display = self.delta_display_lines.borrow();
		let scroll = self.vertical_scroll.get_top();
		let scrolled_right = self.horizontal_scroll.get_right();
		let sel_bg = self.theme.selection_bg();
		let (search_needle, active_match_row) =
			self.active_search_params();

		let block = Block::default()
			.title(Span::styled(
				title,
				self.theme.title(self.focused()),
			))
			.borders(Borders::ALL)
			.border_type(BorderType::Rounded)
			.border_style(self.theme.block(self.focused()));
		let inner = block.inner(r);
		f.render_widget(block, r);

		let panel_width = usize::from(inner.width);
		let buf = f.buffer_mut();
		if display.is_empty() {
			let empty_line = Line::from(vec![Span::styled(
				Cow::from("No delta output available."),
				self.theme.text(false, false),
			)]);
			ui::render_lines(buf, inner, std::iter::once(&empty_line));
		} else if !inner.is_empty() {
			for (i, line) in display
				.iter()
				.skip(scroll)
				.take(usize::from(height))
				.enumerate()
			{
				let Ok(row) = u16::try_from(i) else {
					break;
				};
				let y = inner.top().saturating_add(row);
				if y >= inner.bottom() {
					break;
				}
				let abs_idx = scroll.saturating_add(i);
				let selected =
					self.focused() && self.selection.contains(abs_idx);
				let has_search = search_needle.is_some();
				if selected || scrolled_right > 0 || has_search {
					let mut work_line = line.clone();
					if let Some(needle) = &search_needle {
						let is_active =
							active_match_row == Some(abs_idx);
						highlight_line_matches(
							&mut work_line,
							needle,
							is_active,
						);
					}
					if scrolled_right > 0 {
						work_line.spans = Self::trim_spans_horizontal(
							work_line.spans,
							scrolled_right,
						);
					}
					if selected {
						for span in &mut work_line.spans {
							span.style = span.style.bg(sel_bg);
						}
						let content_width: usize = work_line
							.spans
							.iter()
							.map(|s| {
								unicode_width::UnicodeWidthStr::width(
									s.content.as_ref(),
								)
							})
							.sum();
						if content_width < panel_width {
							work_line.spans.push(Span::styled(
								Cow::Owned(
									" ".repeat(
										panel_width - content_width,
									),
								),
								Style::default().bg(sel_bg),
							));
						}
					}
					buf.set_line(
						inner.left(),
						y,
						&work_line,
						inner.width,
					);
				} else {
					buf.set_line(inner.left(), y, line, inner.width);
				}
			}
		}

		if self.focused() {
			self.vertical_scroll.draw(f, r, &self.theme);
			if self.max_scroll_right() > 0 {
				self.horizontal_scroll.draw(f, r, &self.theme);
			}
		}
	}

	const fn is_stage(&self) -> bool {
		self.current.is_stage
	}
}

impl DrawableComponent for DiffComponent {
	#[allow(clippy::too_many_lines)]
	fn draw(&self, f: &mut Frame, r: Rect) -> Result<()> {
		self.current_size.set((
			r.width.saturating_sub(2),
			r.height.saturating_sub(2),
		));

		self.refresh_delta_if_width_changed();

		let current_width = self.current_size.get().0;
		let current_height = self.current_size.get().1;

		// Use delta display line count in delta preview mode
		let lines_count = if self.is_delta_preview() {
			self.delta_display_lines.borrow().len()
		} else {
			self.lines_count()
		};

		self.vertical_scroll.update(
			self.selection.get_end(),
			lines_count,
			usize::from(current_height),
		);

		// Calculate content width for horizontal scroll
		if self.is_delta_preview() {
			self.horizontal_scroll.update_no_selection(
				self.delta_longest_line.get(),
				usize::from(current_width),
			);
		} else {
			let line_num_width: u16 = self
				.get_line_num_width()
				.try_into()
				.unwrap_or(u16::MAX);
			// In unified mode with line numbers
			let line_num_overhead = line_num_width * 2 + 3;
			let panel_content_width: usize = current_width
				.saturating_sub(line_num_overhead)
				.into();
			self.horizontal_scroll.update_no_selection(
				self.longest_line.get(),
				panel_content_width,
			);
		}

		let hunk_info =
			self.diff.as_ref().map_or_else(String::new, |diff| {
				if diff.hunks.is_empty() {
					return String::new();
				}
				self.selected_hunk.map_or_else(
					String::new,
					|selected| {
						format!(
							" [{}/{}]",
							selected + 1,
							diff.hunks.len()
						)
					},
				)
			});

		let (added, deleted) = self.line_stats;
		let line_stats = if added == 0 && deleted == 0 {
			String::new()
		} else {
			format!(" (+{added} -{deleted})")
		};

		let file_pos_info = self
			.file_position
			.filter(|&(_, total)| total > 1 && self.focused())
			.map_or_else(String::new, |(pos, total)| {
				format!(" ({pos}/{total})")
			});

		let search_info = if self.search_matches.is_empty() {
			String::new()
		} else {
			format!(
				" [/{} {}/{}]",
				self.search_query,
				self.search_cursor + 1,
				self.search_matches.len()
			)
		};

		let auto_unified_info = if self.is_auto_unified()
			&& !self.current.path.is_empty()
		{
			" (auto-unified)"
		} else {
			""
		};

		let base_title = strings::title_diff(&self.key_config);
		let focus_dot = if self.focused() { "● " } else { "" };
		let title = if self.current.path.is_empty() {
			format!("{focus_dot}{base_title}")
		} else {
			let max_path_w =
				usize::from(r.width.saturating_sub(24)).clamp(12, 56);
			let path_disp =
				ui::truncate_middle_display(&self.current.path, max_path_w);
			format!(
				"{focus_dot}{base_title}: {path_disp}{file_pos_info}{line_stats}{hunk_info}{auto_unified_info}{search_info}"
			)
		};

		// Show loading skeleton only when we have no delta output at all
		// (first render for this file). While a background re-render is
		// in flight, keep showing the previous output to avoid flicker
		// and cursor loss.
		let delta_pending = self.is_delta_preview()
			&& self.is_delta_pending()
			&& self.delta_display_lines.borrow().is_empty();

		if self.is_delta_preview()
			&& !self.pending
			&& !delta_pending
			&& !self.current.path.is_empty()
		{
			self.draw_delta(f, r, &title, current_height);
		} else {
			let txt = if self.pending || delta_pending {
				let bar = "─".repeat(
					usize::from(r.width.saturating_sub(6)).clamp(6, 28),
				);
				vec![
					Line::from(vec![Span::styled(
						Cow::Owned(format!(
							"⠋ {}",
							strings::loading_text(&self.key_config)
						)),
						self.theme.toast_info(),
					)]),
					Line::from(vec![Span::styled(
						Cow::Owned(bar),
						self.theme.text(false, false),
					)]),
				]
			} else if self.diff.is_none()
				&& self.current.path.is_empty()
			{
				let hint = crate::i18n::tr(
					"Select a file to view diff.",
					"选中变更文件以查看差异。",
				);
				vec![Line::from(vec![Span::styled(
					Cow::Borrowed(hint),
					self.theme.text(false, false),
				)])]
			} else {
				self.get_text(r.width, current_height)
			};

			let block = Block::default()
				.title(Span::styled(
					title.as_str(),
					self.theme.title(self.focused()),
				))
				.borders(Borders::ALL)
				.border_type(BorderType::Rounded)
				.border_style(self.theme.block(self.focused()));
			let inner = block.inner(r);
			f.render_widget(block, r);
			ui::render_lines(f.buffer_mut(), inner, &txt);

			if self.focused() {
				self.vertical_scroll.draw(f, r, &self.theme);

				if self.max_scroll_right() > 0 {
					self.horizontal_scroll.draw(f, r, &self.theme);
				}
			}
		}

		Ok(())
	}
}

impl Component for DiffComponent {
	fn commands(
		&self,
		out: &mut Vec<CommandInfo>,
		_force_all: bool,
	) -> CommandBlocking {
		out.push(CommandInfo::new(
			strings::commands::scroll(&self.key_config),
			self.can_scroll(),
			self.focused(),
		));
		out.push(CommandInfo::new(
			strings::commands::diff_hunk_next(&self.key_config),
			self.calc_hunk_move_target(1) != self.selected_hunk,
			self.focused(),
		));
		out.push(CommandInfo::new(
			strings::commands::diff_hunk_prev(&self.key_config),
			self.calc_hunk_move_target(-1) != self.selected_hunk,
			self.focused(),
		));
		out.push(
			CommandInfo::new(
				strings::commands::diff_home_end(&self.key_config),
				self.can_scroll(),
				self.focused(),
			)
			.hidden(),
		);

		if !self.is_immutable {
			// Hunk-level stage/unstage — works in all modes including delta
			out.push(CommandInfo::new(
				strings::commands::diff_hunk_remove(&self.key_config),
				self.selected_hunk.is_some()
					&& self.delta_selection_ready(),
				self.focused() && self.is_stage(),
			));
			out.push(CommandInfo::new(
				strings::commands::diff_hunk_add(&self.key_config),
				self.selected_hunk.is_some()
					&& self.delta_selection_ready(),
				self.focused() && !self.is_stage(),
			));
			out.push(CommandInfo::new(
				strings::commands::diff_hunk_revert(&self.key_config),
				self.selected_hunk.is_some()
					&& self.delta_selection_ready(),
				self.focused() && !self.is_stage(),
			));
			// Line-level stage/unstage
			if !self.is_delta_preview() {
				out.push(CommandInfo::new(
					strings::commands::diff_lines_revert(
						&self.key_config,
					),
					true,
					self.focused() && !self.is_stage(),
				));
			}
			out.push(CommandInfo::new(
				strings::commands::diff_lines_stage(&self.key_config),
				self.delta_selection_ready(),
				self.focused() && !self.is_stage(),
			));
			out.push(CommandInfo::new(
				strings::commands::diff_lines_unstage(
					&self.key_config,
				),
				self.delta_selection_ready(),
				self.focused() && self.is_stage(),
			));
		}

		out.push(CommandInfo::new(
			strings::commands::external_diff(&self.key_config),
			!self.current.path.is_empty(),
			self.focused(),
		));
		out.push(CommandInfo::new(
			strings::commands::edit_item(&self.key_config),
			!self.current.path.is_empty(),
			self.focused(),
		));
		out.push(CommandInfo::new(
			strings::commands::copy(&self.key_config),
			true,
			self.focused(),
		));
		out.push(CommandInfo::new(
			strings::commands::find_file(&self.key_config),
			self.can_scroll(),
			self.focused(),
		));
		out.push(
			CommandInfo::new(
				strings::commands::diff_toggle_mode(&self.key_config),
				true,
				self.focused(),
			)
			.hidden(),
		);

		CommandBlocking::PassingOn
	}

	#[allow(clippy::cognitive_complexity, clippy::too_many_lines)]
	fn event(&mut self, ev: &Event) -> Result<EventState> {
		if self.focused() {
			if let Event::Key(e) = ev {
				return if !self.current.path.is_empty()
					&& key_match(
						e,
						self.key_config.keys.external_diff,
					) {
					self.queue.push(InternalEvent::OpenExternalDiff(
						self.current.path.clone(),
						self.current.diff_type.clone(),
					));
					Ok(EventState::Consumed)
				} else if key_match(e, self.key_config.keys.move_down)
					|| key_match(e, self.key_config.keys.popup_down)
				{
					self.move_selection(ScrollType::Down);
					Ok(EventState::Consumed)
				} else if key_match(
					e,
					self.key_config.keys.shift_down,
				) {
					self.modify_selection(Direction::Down);
					Ok(EventState::Consumed)
				} else if key_match(e, self.key_config.keys.shift_up)
				{
					self.modify_selection(Direction::Up);
					Ok(EventState::Consumed)
				} else if key_match(e, self.key_config.keys.end) {
					self.move_selection(ScrollType::End);
					Ok(EventState::Consumed)
				} else if key_match(e, self.key_config.keys.home) {
					self.move_selection(ScrollType::Home);
					Ok(EventState::Consumed)
				} else if key_match(e, self.key_config.keys.move_up)
					|| key_match(e, self.key_config.keys.popup_up)
				{
					self.move_selection(ScrollType::Up);
					Ok(EventState::Consumed)
				} else if key_match(e, self.key_config.keys.page_up) {
					self.move_selection(ScrollType::PageUp);
					Ok(EventState::Consumed)
				} else if key_match(e, self.key_config.keys.page_down)
				{
					self.move_selection(ScrollType::PageDown);
					Ok(EventState::Consumed)
				} else if key_match(e, self.key_config.keys.move_right) {
					self.horizontal_scroll
						.move_right(HorizontalScrollType::Right);
					Ok(EventState::Consumed)
				} else if key_match(e, self.key_config.keys.move_left) {
					self.horizontal_scroll
						.move_right(HorizontalScrollType::Left);
					Ok(EventState::Consumed)
				} else if key_match(
					e,
					self.key_config.keys.diff_line_start,
				) || key_match(
					e,
					GituiKeyEvent::new(
						KeyCode::Char('_'),
						KeyModifiers::empty(),
					),
				) {
					self.horizontal_scroll
						.move_right(HorizontalScrollType::Home);
					Ok(EventState::Consumed)
				} else if key_match(
					e,
					self.key_config.keys.diff_line_end,
				) {
					self.horizontal_scroll
						.move_right(HorizontalScrollType::End);
					Ok(EventState::Consumed)
				} else if key_match(
					e,
					self.key_config.keys.diff_hunk_next,
				) {
					self.diff_hunk_move_up_down(1);
					Ok(EventState::Consumed)
				} else if key_match(
					e,
					self.key_config.keys.diff_hunk_prev,
				) {
					self.diff_hunk_move_up_down(-1);
					Ok(EventState::Consumed)
				} else if key_match(
					e,
					self.key_config.keys.stage_unstage_item,
				) && !self.is_immutable
				{
					try_or_popup!(
						self,
						"hunk error:",
						self.stage_unstage_hunk()
					);

					Ok(EventState::Consumed)
				} else if key_match(
					e,
					self.key_config.keys.status_reset_item,
				) && !self.is_immutable
					&& !self.is_stage()
				{
					if let Some(diff) = &self.diff {
						if diff.untracked {
							self.reset_untracked();
						} else {
							self.reset_hunk();
						}
					}
					Ok(EventState::Consumed)
				} else if key_match(
					e,
					self.key_config.keys.diff_stage_lines,
				) && !self.is_immutable
				{
					self.stage_lines();
					Ok(EventState::Consumed)
				} else if key_match(
					e,
					self.key_config.keys.diff_reset_lines,
				) && !self.is_immutable
					&& !self.is_stage()
					&& !self.is_delta_preview()
				{
					if let Some(diff) = &self.diff {
						//TODO: reset untracked lines
						if !diff.untracked {
							self.reset_lines();
						}
					}
					Ok(EventState::Consumed)
				} else if key_match(e, self.key_config.keys.copy) {
					self.copy_selection();
					Ok(EventState::Consumed)
				} else if !self.current.path.is_empty()
					&& key_match(e, self.key_config.keys.edit_file)
				{
					self.queue.push(
						InternalEvent::OpenExternalEditor(
							Some(self.current.path.clone()),
							self.current_line_number(),
						),
					);
					Ok(EventState::Consumed)
				} else if key_match(
					e,
					self.key_config.keys.diff_mode_toggle,
				) {
					self.toggle_diff_mode();
					Ok(EventState::Consumed)
				} else if (key_match(
					e,
					self.key_config.keys.file_find,
				) || (e.code == KeyCode::Char('/')
					&& e.modifiers.is_empty()))
					&& self.can_scroll()
				{
					self.start_search();
					Ok(EventState::Consumed)
				} else if !self.search_matches.is_empty()
					&& e.code == KeyCode::Char('n')
					&& e.modifiers == KeyModifiers::CONTROL
				{
					self.move_search_match(true);
					Ok(EventState::Consumed)
				} else if !self.search_matches.is_empty()
					&& e.code == KeyCode::Char('p')
					&& e.modifiers == KeyModifiers::CONTROL
				{
					self.move_search_match(false);
					Ok(EventState::Consumed)
				} else {
					Ok(EventState::NotConsumed)
				};
			}
		}

		Ok(EventState::NotConsumed)
	}

	fn focused(&self) -> bool {
		self.focused
	}
	fn focus(&mut self, focus: bool) {
		self.focused = focus;
	}
}

#[cfg(test)]
mod tests {
	use crate::components::async_delta::pad_line_bg as delta_pad_line_bg;
	use super::*;
	use crate::app::Environment;
	use crate::components::async_delta::wrap_line as delta_wrap_line;
	use crate::queue::InternalEvent;
	use crate::ui::style::Theme;
	use asyncgit::sync::RepoPath;
	use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
	use ratatui::style::{Color, Style};
	use std::io::Write;
	use std::rc::Rc;
	use tempfile::NamedTempFile;

	fn sample_diff(count: u32) -> FileDiff {
		FileDiff {
			hunks: vec![asyncgit::sync::diff::Hunk {
				lines: (1..=count)
					.map(|number| asyncgit::sync::diff::DiffLine {
						content: format!("source_{number}\n")
							.into_boxed_str(),
						line_type: DiffLineType::Add,
						position: DiffLinePosition {
							old_lineno: None,
							new_lineno: Some(number),
						},
					})
					.collect(),
				..Default::default()
			}],
			lines: count as usize,
			..Default::default()
		}
	}

	fn sample_delta(count: usize) -> ProcessedDelta {
		ProcessedDelta {
			display_lines: (0..count)
				.map(|i| Line::from(format!("row {i}")))
				.collect::<Vec<_>>()
				.into(),
			display_hunks: vec![0; count].into(),
			display_positions: vec![
				Some(DiffLinePosition {
					old_lineno: None,
					new_lineno: Some(1)
				});
				count
			]
			.into(),
			line_level_bgs: vec![None; count].into(),
		}
	}

	#[test]
	fn unified_viewport_slices_long_hunks_and_refreshes_metrics() {
		let env = Environment::test_env();
		let mut component = DiffComponent::new(&env, false);
		component.diff_mode = DiffMode::Unified;
		let mut diff = sample_diff(10_000);
		diff.hunks.extend(sample_diff(3).hunks);
		diff.lines += 3;
		component.update(
			"file".into(),
			false,
			diff,
			DiffType::WorkDir,
		);
		assert_eq!(component.get_line_num_width(), 5);
		component.vertical_scroll.update(9_999, 10_003, 2);
		let lines = component.get_text(80, 2);
		assert_eq!(lines.len(), 2);
		assert!(lines[0].to_string().contains("source_9999"));
		assert!(lines[1].to_string().contains("source_10000"));
		component.vertical_scroll.update(10_001, 10_003, 2);
		assert!(component.get_text(80, 2)[0]
			.to_string()
			.contains("source_1"));
		assert!(component.get_text(80, 0).is_empty());
		component.update(
			"file".into(),
			false,
			sample_diff(3),
			DiffType::WorkDir,
		);
		assert_eq!(component.get_line_num_width(), 1);
		component.clear(false);
		assert!(component.hunk_offsets.is_empty());
	}

	#[test]
	fn pending_delta_preserves_view_and_disables_stale_positions() {
		let env = Environment::test_env();
		let mut component = DiffComponent::new(&env, false);
		// Width zero defers process launch until the first layout pass.
		component.update(
			"file".into(),
			false,
			sample_diff(30),
			DiffType::WorkDir,
		);
		component.apply_delta_result(sample_delta(30));
		component.selection = Selection::Single(20);
		component.vertical_scroll.update(20, 30, 5);
		let top = component.vertical_scroll.get_top();
		let old_rows =
			Arc::clone(&component.delta_display_lines.borrow());
		component.update(
			"file".into(),
			false,
			sample_diff(25),
			DiffType::WorkDir,
		);
		assert_eq!(component.selection.get_end(), 20);
		assert_eq!(component.vertical_scroll.get_top(), top);
		assert!(Arc::ptr_eq(
			&old_rows,
			&component.delta_display_lines.borrow()
		));
		assert!(!component.delta_selection_ready());
		assert!(component.selected_lines().is_empty());
		assert!(component.selected_hunk.is_none());
		component.apply_delta_result(sample_delta(25));
		component.reconcile_delta_selection();
		assert_eq!(component.selection.get_end(), 20);
		assert_eq!(component.vertical_scroll.get_top(), top);
		assert_eq!(component.selected_hunk, Some(0));
		assert!(component.delta_selection_ready());
		component.selection = Selection::Multiple(20, 24);
		component.apply_delta_result(sample_delta(8));
		component.reconcile_delta_selection();
		assert_eq!(component.selection.get_start(), 7);
		assert_eq!(component.selection.get_end(), 7);
	}

	#[test]
	fn sync_diff_mode_applies_persisted_option() {
		let env = Environment::test_env();
		let mut diff = DiffComponent::new(&env, false);
		assert_eq!(diff.diff_mode, DiffMode::DeltaSideBySide);

		env.options.borrow_mut().set_diff_mode(DiffMode::Unified);
		diff.sync_diff_mode();

		assert_eq!(diff.diff_mode, DiffMode::Unified);
	}

	/// Build a `FileDiff` by running `git diff` against a real repo.
	fn make_filediff(
		repo: &RepoPath,
		path: &str,
		is_stage: bool,
	) -> FileDiff {
		asyncgit::sync::diff::get_diff(repo, path, is_stage, None)
			.expect("get_diff failed")
	}

	/// Reproduces: delta mode, same file, content changes after stage line.
	/// Cursor should be preserved (clamped to new max), NOT reset to 0.
	#[test]
	fn test_delta_preserves_cursor_on_content_change() {
		use tempfile::TempDir;
		if !DiffComponent::is_delta_available() {
			eprintln!("skipping: delta binary not on PATH");
			return;
		}
		let td = TempDir::new().unwrap();

		// Init git repo
		let mut cmd = std::process::Command::new("git");
		cmd.args(["init"]).current_dir(td.path());
		cmd.output().unwrap();
		let mut cmd = std::process::Command::new("git");
		cmd.args(["config", "user.email", "t@t.t"])
			.current_dir(td.path());
		cmd.output().unwrap();
		let mut cmd = std::process::Command::new("git");
		cmd.args(["config", "user.name", "t"])
			.current_dir(td.path());
		cmd.output().unwrap();

		// Commit initial file
		let file_path = td.path().join("f.txt");
		std::fs::write(
			&file_path,
			"line1\nline2\nline3\nline4\nline5\nline6\nline7\nline8\nline9\nline10\n",
		).unwrap();
		let mut cmd = std::process::Command::new("git");
		cmd.args(["add", "f.txt"]).current_dir(td.path());
		cmd.output().unwrap();
		let mut cmd = std::process::Command::new("git");
		cmd.args(["commit", "-m", "init"]).current_dir(td.path());
		cmd.output().unwrap();

		// Modify file: change line 2 and add lines at end
		std::fs::write(
			&file_path,
			"line1\nLINE2_CHANGED\nline3\nline4\nline5\nline6\nline7\nline8\nline9\nline10\nline11_NEW\nline12_NEW\n",
		).unwrap();

		let repo = RepoPath::Path(td.path().to_path_buf());

		// Build DiffComponent in delta mode
		let env = Environment::test_env();
		let mut diff_comp = DiffComponent::new(&env, false);
		// Point the component at our temp repo
		*diff_comp.repo.borrow_mut() = repo.clone();
		// default is now DeltaSideBySide
		assert!(diff_comp.is_delta_preview());
		diff_comp.current_size.set((120, 40));

		// First update: initial diff (workdir) — file switch path (async).
		// Simulate the async completion by calling request_sync directly
		// to populate the display lines, as the event loop isn't running.
		let diff1 = make_filediff(&repo, "f.txt", false);
		assert!(!diff1.hunks.is_empty(), "should have diff hunks");
		diff_comp.update(
			"f.txt".to_string(),
			false,
			diff1.clone(),
			DiffType::WorkDir,
		);
		// Simulate async delta completion by running sync
		let params1 = DeltaParams {
			path: "f.txt".to_string(),
			diff_type: DiffType::WorkDir,
			width: 120,
			side_by_side: false,
			diff_hash: diff_comp.current.hash,
		};
		if let Some(result) = diff_comp.async_delta.request_sync(
			&params1,
			&repo,
			Some(&diff1),
		) {
			diff_comp.apply_delta_result(result);
		}
		let display_len_after_first =
			diff_comp.delta_display_lines.borrow().len();
		assert!(
			display_len_after_first > 0,
			"should have delta output after first update, got {}",
			display_len_after_first
		);

		// Move cursor down 5 times
		for _ in 0..5 {
			diff_comp.move_selection(ScrollType::Down);
		}
		let sel_after_move = match diff_comp.selection {
			Selection::Single(n) => n,
			_ => panic!("expected Single"),
		};
		assert_eq!(
			sel_after_move, 5,
			"cursor should be at 5 after 5 downs"
		);

		// Stage all changes — workdir diff becomes empty, stage diff has content.
		let mut cmd = std::process::Command::new("git");
		cmd.args(["add", "f.txt"]).current_dir(td.path());
		cmd.output().unwrap();

		// Modify file again so workdir diff is non-empty but different.
		std::fs::write(
			&file_path,
			"line1\nLINE2_CHANGED\nline3\nline4\nline5\nline6\nline7\nline8\nline9\nline10\nline11_NEW\nline12_NEW\nline13_NEW2\n",
		).unwrap();

		let diff2 = make_filediff(&repo, "f.txt", false);
		assert!(
			!diff2.hunks.is_empty(),
			"should still have diff hunks"
		);

		// Call update with new diff — should preserve cursor
		let hash_before = diff_comp.current.hash;
		diff_comp.update(
			"f.txt".to_string(),
			false,
			diff2,
			DiffType::WorkDir,
		);
		let hash_after = diff_comp.current.hash;
		assert_ne!(
			hash_before, hash_after,
			"hash should have changed"
		);

		let sel_after_update = match diff_comp.selection {
			Selection::Single(n) => n,
			_ => panic!("expected Single"),
		};
		// Cursor should still be at 5 (or clamped to new max if max < 5)
		let display_len =
			diff_comp.delta_display_lines.borrow().len();
		let expected_max = display_len.saturating_sub(1);
		assert!(
			sel_after_update <= expected_max,
			"cursor {} should be <= max {}",
			sel_after_update,
			expected_max
		);
		assert!(
			sel_after_update > 0 || expected_max == 0,
			"cursor was reset to 0 but display has {} lines",
			display_len
		);
	}

	#[test]
	fn test_line_break() {
		let diff_line = DiffLine {
			content: "".into(),
			line_type: DiffLineType::Add,
			position: Default::default(),
		};

		{
			let default_theme = Rc::new(Theme::default());

			assert_eq!(
				DiffComponent::get_line_to_add(
					4,
					&diff_line,
					false,
					false,
					false,
					&default_theme,
					0,
					1,
					&[],
					None,
				)
				.spans
				.last()
				.unwrap(),
				&Span::styled(
					Cow::from("¶\n"),
					default_theme
						.diff_line(diff_line.line_type, false)
				)
			);
		}

		{
			let mut file = NamedTempFile::new().unwrap();

			writeln!(
				file,
				r#"
(
	line_break: Some("+")
)
"#
			)
			.unwrap();

			let theme =
				Rc::new(Theme::init(&file.path().to_path_buf()));

			assert_eq!(
				DiffComponent::get_line_to_add(
					4,
					&diff_line,
					false,
					false,
					false,
					&theme,
					0,
					1,
					&[],
					None,
				)
				.spans
				.last()
				.unwrap(),
				&Span::styled(
					Cow::from("+\n"),
					theme.diff_line(diff_line.line_type, false)
				)
			);
		}
	}

	#[test]
	fn test_wrap_line_exact_width() {
		let line = Line::from(Span::raw("a".repeat(40)));
		let wrapped = delta_wrap_line(&line, 40);
		assert_eq!(
			wrapped.len(),
			1,
			"exact width should produce 1 line, got {}",
			wrapped.len()
		);
	}

	/// Reproduces the non-SBS delta preview truncation bug: a long
	/// added line that should wrap into N rows in a narrow preview
	/// must render all N rows. The wrapped line count (from
	/// `rebuild`) must match the number of rows the Paragraph
	/// actually renders inside the bordered rect.
	#[test]
	fn test_delta_preview_renders_all_wrapped_rows() {
		use ratatui::{backend::TestBackend, Terminal};
		use tempfile::TempDir;
		if !DiffComponent::is_delta_available() {
			eprintln!("skipping: delta binary not on PATH");
			return;
		}
		let td = TempDir::new().unwrap();
		for mut c in [
			std::process::Command::new("git"),
			std::process::Command::new("git"),
			std::process::Command::new("git"),
		] {
			let _ = c.current_dir(td.path()).output();
		}
		std::process::Command::new("git")
			.args(["init"])
			.current_dir(td.path())
			.output()
			.unwrap();
		std::process::Command::new("git")
			.args(["config", "user.email", "t@t.t"])
			.current_dir(td.path())
			.output()
			.unwrap();
		std::process::Command::new("git")
			.args(["config", "user.name", "t"])
			.current_dir(td.path())
			.output()
			.unwrap();

		let file_path = td.path().join("f.txt");
		std::fs::write(&file_path, "short\n").unwrap();
		std::process::Command::new("git")
			.args(["add", "f.txt"])
			.current_dir(td.path())
			.output()
			.unwrap();
		std::process::Command::new("git")
			.args(["commit", "-m", "init"])
			.current_dir(td.path())
			.output()
			.unwrap();

		// A long line of CJK characters. Each CJK char occupies 2
		// terminal cells, so 40 chars = 80 cells. At panel width 40,
		// this should wrap into 2 rows (80/40), but `wrap_line` uses
		// chars().count() (treating CJK as width 1), so it thinks the
		// line fits in 1 row — causing truncation.
		let long_line = "中".repeat(40);
		std::fs::write(&file_path, format!("short\n{long_line}\n"))
			.unwrap();

		let repo = RepoPath::Path(td.path().to_path_buf());

		let env = Environment::test_env();
		let mut diff_comp = DiffComponent::new(&env, false);
		*diff_comp.repo.borrow_mut() = repo.clone();
		// default is now DeltaSideBySide
		assert!(diff_comp.is_delta_preview());

		// Narrow preview width: content area = 40 (rect width 42).
		// current_size stores content width/height (rect - 2 borders).
		let rect_width: u16 = 42;
		let rect_height: u16 = 30;
		diff_comp.current_size.set((40, rect_height - 2));
		diff_comp.focus(true);

		let diff = make_filediff(&repo, "f.txt", false);
		assert!(!diff.hunks.is_empty());
		diff_comp.update(
			"f.txt".to_string(),
			false,
			diff.clone(),
			DiffType::WorkDir,
		);
		let params = DeltaParams {
			path: "f.txt".to_string(),
			diff_type: DiffType::WorkDir,
			width: 40,
			side_by_side: false,
			diff_hash: diff_comp.current.hash,
		};
		let result = diff_comp
			.async_delta
			.request_sync(&params, &repo, Some(&diff))
			.expect("delta should produce output");
		diff_comp.apply_delta_result(result);

		let display_len =
			diff_comp.delta_display_lines.borrow().len();
		assert!(
			display_len > 1,
			"should have multiple display lines after wrap, got {display_len}"
		);

		// Render into a TestBackend buffer and count non-empty content
		// rows inside the diff rect.
		let backend = TestBackend::new(rect_width, rect_height);
		let mut terminal = Terminal::new(backend).unwrap();
		terminal
			.draw(|f| {
				diff_comp.draw(f, f.area()).expect("draw failed");
			})
			.unwrap();

		let buffer = terminal.backend().buffer();
		// Find the last non-border row that has content; the
		// trailing wrapped lines of the long CJK line must be
		// visible (not clipped). We check that the last CJK
		// continuation row (the partial 5-char tail) is present.
		let mut saw_cjk_tail = false;
		for y in 1..(rect_height as usize).saturating_sub(1) {
			let mut row_content = String::new();
			for x in 1..(rect_width as usize).saturating_sub(1) {
				let cell = &buffer[(x as u16, y as u16)];
				row_content.push_str(cell.symbol());
			}
			// The wrapped tail row contains 5 CJK "中" chars followed
			// by padding. Count CJK occurrences in the row.
			let cjk_count =
				row_content.chars().filter(|&c| c == '中').count();
			if cjk_count > 0 && cjk_count < 10 {
				saw_cjk_tail = true;
			}
		}

		// The wrapped CJK tail (the partial last row) must be visible.
		// Before the fix, `wrap_line` counted CJK chars as width 1, so
		// the long line wrapped into too few rows and the tail was
		// clipped off-screen.
		assert!(
			saw_cjk_tail,
			"wrapped CJK tail row was not rendered — tail is being truncated (display_len={display_len})"
		);
	}

	#[test]
	fn test_wrap_line_over_width() {
		let line = Line::from(Span::raw("a".repeat(41)));
		let wrapped = delta_wrap_line(&line, 40);
		assert_eq!(wrapped.len(), 2);
	}

	#[test]
	fn test_wrap_line_multi_span_exact_width() {
		let line = Line::from(vec![
			Span::raw("a".repeat(20)),
			Span::raw("b".repeat(20)),
		]);
		let wrapped = delta_wrap_line(&line, 40);
		assert_eq!(
			wrapped.len(),
			1,
			"multi-span exact width should produce 1 line, got {}",
			wrapped.len()
		);
	}

	/// Simulate what rebuild_display_lines does: strip trailing
	/// whitespace-only spans when content exceeds panel width,
	/// then wrap.
	fn simulate_trim_and_wrap(
		line: &Line<'static>,
		panel_width: usize,
	) -> Vec<Line<'static>> {
		let content_len: usize = line
			.spans
			.iter()
			.map(|s| s.content.chars().count())
			.sum();
		let trimmed_line = if content_len > panel_width {
			let mut spans: Vec<Span<'static>> = line.spans.clone();
			while spans
				.last()
				.is_some_and(|s| s.content.trim().is_empty())
			{
				spans.pop();
			}
			Line::from(spans)
		} else {
			line.clone()
		};
		delta_wrap_line(&trimmed_line, panel_width)
	}

	#[test]
	fn test_blank_line_preserves_background() {
		// Simulate: \x1b[42m \x1b[0K \x1b[0m → green bg space
		// ansi_to_lines produces: Span(" ", bg=green) + Span(" ", bg=green, from \x1b[K])
		let green = Style::default().bg(Color::Green);
		let line = Line::from(vec![
			Span::styled(Cow::Owned(" ".to_string()), green),
			Span::styled(Cow::Owned(" ".to_string()), green),
		]);
		let wrapped = simulate_trim_and_wrap(&line, 40);
		// Blank line should be preserved (not stripped)
		assert_eq!(
			wrapped.len(),
			1,
			"blank line with bg should be 1 line"
		);
		// Should have background color
		let has_bg =
			wrapped[0].spans.iter().any(|s| s.style.bg.is_some());
		assert!(has_bg, "blank line should have background color");
	}

	#[test]
	fn test_full_width_line_no_extra_line() {
		// Simulate: 40 chars of content + 1 trailing space from \x1b[K]
		let green = Style::default().bg(Color::Green);
		let mut spans: Vec<Span<'static>> = (0..40)
			.map(|i| {
				Span::styled(
					Cow::Owned(format!("{}", i % 10)),
					Style::default(),
				)
			})
			.collect();
		// Trailing space from \x1b[K]
		spans.push(Span::styled(Cow::Owned(" ".to_string()), green));
		let line = Line::from(spans);
		let wrapped = simulate_trim_and_wrap(&line, 40);
		assert_eq!(
			wrapped.len(),
			1,
			"full-width line + trailing space should produce 1 line, got {}",
			wrapped.len()
		);
	}

	#[test]
	fn test_over_width_line_wraps_correctly() {
		// 41 chars + trailing space from \x1b[K]
		let green = Style::default().bg(Color::Green);
		let mut spans: Vec<Span<'static>> = (0..41)
			.map(|i| {
				Span::styled(
					Cow::Owned(format!("{}", i % 10)),
					Style::default(),
				)
			})
			.collect();
		spans.push(Span::styled(Cow::Owned(" ".to_string()), green));
		let line = Line::from(spans);
		let wrapped = simulate_trim_and_wrap(&line, 40);
		assert_eq!(
			wrapped.len(),
			2,
			"41 chars should wrap into 2 lines"
		);
	}

	#[test]
	fn test_pad_line_bg_scans_backwards_past_reset_span() {
		// Simulate what delta produces:
		// content with bg, then a reset span (no bg), then need padding
		let bg_style = Style::default().bg(Color::Green);
		let reset_style = Style::default();
		let line = Line::from(vec![
			Span::styled(Cow::Owned("hello".to_string()), bg_style),
			Span::styled(Cow::Owned("".to_string()), reset_style),
		]);
		let padded = delta_pad_line_bg(line, 10, false, None);
		let total_width: usize = padded
			.spans
			.iter()
			.map(|s| s.content.chars().count())
			.sum();
		assert_eq!(total_width, 10, "should be padded to width 10");
		// The padding span should have the bg color
		let last = padded.spans.last().unwrap();
		assert_eq!(
			last.style.bg,
			Some(Color::Green),
			"padding span should carry the bg color"
		);
	}

	#[test]
	fn test_pad_line_bg_long_line_sublines_have_bg() {
		// Simulate a 250-char line that wraps into sublines at width=80
		// All spans have bg color (like delta content lines)
		let bg_style = Style::default().bg(Color::Blue);
		let reset_style = Style::default();
		// Build: [gutter(no bg, 10 chars)] [content(bg, 230 chars)] [reset(no bg)]
		let line = Line::from(vec![
			Span::styled(Cow::Owned("G".repeat(10)), reset_style),
			Span::styled(Cow::Owned("C".repeat(230)), bg_style),
			Span::styled(Cow::Owned("".to_string()), reset_style),
		]);
		let wrapped = delta_wrap_line(&line, 80);
		// Should wrap into ceil(240/80)=3 sublines
		assert_eq!(
			wrapped.len(),
			3,
			"240 chars at width=80 → 3 sublines"
		);

		// Each subline that is less than 80 wide should be paddable
		for (i, subline) in wrapped.iter().enumerate() {
			let w: usize = subline
				.spans
				.iter()
				.map(|s| s.content.chars().count())
				.sum();
			let padded =
				delta_pad_line_bg(subline.clone(), 80, false, None);
			let pw: usize = padded
				.spans
				.iter()
				.map(|s| s.content.chars().count())
				.sum();
			if w < 80 {
				assert_eq!(
					pw, 80,
					"subline {i} (w={w}) should be padded to 80"
				);
				assert_eq!(
					padded.spans.last().unwrap().style.bg,
					Some(Color::Blue),
					"subline {i} padding should have bg color"
				);
			} else {
				assert_eq!(
					pw, w,
					"full subline {i} should not be changed"
				);
			}
		}
	}

	#[test]
	fn test_pad_line_bg_trailing_arrow_gets_bg_even_at_full_width() {
		// SBS delta: [content with bg][→ no-bg], total == panel_width.
		// The → should receive the bg color even though no extra padding is needed.
		let bg_style = Style::default().bg(Color::Green);
		let reset_style = Style::default();
		let line = Line::from(vec![
			Span::styled(
				Cow::Owned("123456789".to_string()),
				bg_style,
			),
			Span::styled(Cow::Owned("→".to_string()), reset_style),
		]);
		let padded = delta_pad_line_bg(line, 10, false, None);
		let arrow =
			padded.spans.iter().find(|s| s.content.as_ref() == "→");
		assert!(arrow.is_some(), "should have → span");
		assert_eq!(
			arrow.unwrap().style.bg,
			Some(Color::Green),
			"→ span should have bg applied"
		);
	}

	#[test]
	fn test_pad_line_bg_sbs_no_bleed_across_panels() {
		// Manually constructed SBS line matching real ansi_to_lines output.
		// ansi_to_lines parses \x1b[34m as Color::Blue (not Indexed(34)),
		// and the last_bg_fg mechanism can overwrite the │ span's fg to rgb.
		let red_bg = Style::default()
			.bg(Color::Rgb(74, 46, 50))
			.fg(Color::Rgb(231, 130, 132));
		let blue_gutter = Style::default().fg(Color::Blue);
		let reset = Style::default();
		let line = Line::from(vec![
			// Left panel gutter
			Span::styled(
				Cow::Owned("\u{2502}".to_string()),
				blue_gutter,
			),
			Span::styled(
				Cow::Owned("  1 ".to_string()),
				Style::default().fg(Color::Indexed(88)),
			),
			Span::styled(
				Cow::Owned("\u{2502}".to_string()),
				blue_gutter,
			),
			// Left panel content with red bg
			Span::styled(
				Cow::Owned("deleted content".to_string()),
				red_bg,
			),
			// Reset span (from \x1b[0m)
			Span::styled(Cow::Owned("".to_string()), reset),
			// Middle separator │ (may have fg overwritten by last_bg_fg)
			Span::styled(
				Cow::Owned("\u{2502}".to_string()),
				Style::default().fg(Color::Rgb(231, 130, 132)),
			),
			// Right panel gutter
			Span::styled(
				Cow::Owned("    ".to_string()),
				Style::default().fg(Color::Indexed(28)),
			),
			Span::styled(
				Cow::Owned("\u{2502}".to_string()),
				blue_gutter,
			),
		]);
		let padded = delta_pad_line_bg(line.clone(), 80, true, None);
		// No gutter/decoration span should have left panel's red bg
		for span in &padded.spans {
			if span.style.bg.is_none()
				|| matches!(
					span.style.bg,
					Some(Color::Rgb(74, 46, 50))
				) {
				// Check │ characters
				if span.content.chars().any(|c| c == '\u{2502}') {
					assert_ne!(
						span.style.bg,
						Some(Color::Rgb(74, 46, 50)),
						"│ gutter should not have left panel bg"
					);
				}
				// Check indexed-fg spans (line numbers)
				if matches!(span.style.fg, Some(Color::Indexed(_))) {
					assert_ne!(
						span.style.bg,
						Some(Color::Rgb(74, 46, 50)),
						"indexed-fg span should not have left panel bg"
					);
				}
				// Check Blue-fg spans (│ gutter)
				if span.style.fg == Some(Color::Blue) {
					assert_ne!(
						span.style.bg,
						Some(Color::Rgb(74, 46, 50)),
						"blue-fg │ should not have left panel bg"
					);
				}
			}
		}
	}

	#[test]
	fn test_pad_line_bg_sbs_right_panel_pads_independently() {
		// SBS delta line: left panel empty, right panel has green bg.
		// The right panel should be padded with its own bg color.
		let blue_gutter = Style::default().fg(Color::Indexed(34));
		let green_bg = Style::default()
			.bg(Color::Rgb(73, 111, 74))
			.fg(Color::Rgb(198, 208, 245));
		let reset = Style::default();
		let line = Line::from(vec![
			// Left panel gutter + empty content
			Span::styled(
				Cow::Owned("\u{2502}".to_string()),
				blue_gutter,
			),
			Span::styled(
				Cow::Owned("    ".to_string()),
				Style::default().fg(Color::Indexed(88)),
			),
			Span::styled(
				Cow::Owned("\u{2502}".to_string()),
				blue_gutter,
			),
			Span::styled(
				Cow::Owned(
					"                                  ".to_string(),
				),
				reset,
			),
			// Right panel gutter
			Span::styled(
				Cow::Owned("\u{2502}".to_string()),
				blue_gutter,
			),
			Span::styled(
				Cow::Owned("  1 ".to_string()),
				Style::default().fg(Color::Indexed(28)),
			),
			Span::styled(
				Cow::Owned("\u{2502}".to_string()),
				blue_gutter,
			),
			// Right panel content with green bg
			Span::styled(
				Cow::Owned("added content".to_string()),
				green_bg,
			),
		]);
		let padded = delta_pad_line_bg(line.clone(), 80, true, None);
		// The last bg span should be green
		let last_bg_span = padded
			.spans
			.iter()
			.find(|s| s.style.bg == Some(Color::Rgb(73, 111, 74)));
		assert!(
			last_bg_span.is_some(),
			"should have green bg content"
		);
		// Padding should be green, not from left panel
		if let Some(pad_span) = padded.spans.last() {
			if pad_span.content.chars().all(|c| c == ' ')
				&& !pad_span.content.is_empty()
			{
				assert_eq!(
					pad_span.style.bg,
					Some(Color::Rgb(73, 111, 74)),
					"padding should have green bg from right panel"
				);
			}
		}
	}

	#[test]
	fn test_pad_line_bg_sbs_gutter_not_affected() {
		// Parse real delta SBS output where left has deleted content,
		// right has only gutter (│    │). After ansi_to_lines, the blue
		// │ characters are merged into adjacent spans, leaving only
		// indexed-color spans with no bg as gutter markers.
		let input = concat!(
			"\x1b[34m\x1b[38;5;88m  1 \x1b[34m\x1b[0m",
			"\x1b[48;2;74;46;50;38;2;231;130;132mdeleted content\x1b[0m",
			"\x1b[34m\x1b[38;5;28m    \x1b[34m\x1b[0m",
			"\n",
		);
		let (parsed, _) = crate::ansi::ansi_to_lines(input);
		assert_eq!(parsed.len(), 1);
		let padded =
			delta_pad_line_bg(parsed[0].clone(), 80, true, None);
		// No span with indexed fg should have left panel's red bg
		for span in &padded.spans {
			if matches!(span.style.fg, Some(Color::Indexed(_))) {
				assert_ne!(
					span.style.bg,
					Some(Color::Rgb(74, 46, 50)),
					"indexed-fg gutter span should not have left panel bg"
				);
			}
		}
	}

	#[test]
	fn test_pad_line_bg_sbs_piped_gutter_not_colored() {
		// Parse real delta SBS output with │ gutter characters.
		// Left has red bg content, right has only gutter (│    │).
		// The │ between panels must not get the left panel's red bg.
		let input = concat!(
			"\x1b[34m\u{2502}\x1b[38;5;88m  1 \x1b[34m\u{2502}\x1b[0m",
			"\x1b[48;2;74;46;50;38;2;231;130;132mdeleted content\x1b[0m",
			"\x1b[34m\u{2502}\x1b[38;5;28m    \x1b[34m\u{2502}\x1b[0m",
			"\n",
		);
		let (parsed, _) = crate::ansi::ansi_to_lines(input);
		assert_eq!(parsed.len(), 1);
		let padded =
			delta_pad_line_bg(parsed[0].clone(), 80, true, None);
		// Every │ span and every indexed-fg span must NOT have red bg
		for span in &padded.spans {
			if span.content.chars().any(|c| c == '\u{2502}') {
				assert_ne!(
					span.style.bg,
					Some(Color::Rgb(74, 46, 50)),
					"│ gutter span must not have left panel bg"
				);
			}
			if matches!(span.style.fg, Some(Color::Indexed(_))) {
				assert_ne!(
					span.style.bg,
					Some(Color::Rgb(74, 46, 50)),
					"indexed-fg gutter span must not have left panel bg"
				);
			}
		}
	}

	#[test]
	fn test_pad_line_bg_sbs_both_panels_with_bg() {
		// Parse delta SBS output where both panels have bg content.
		// Left panel: red bg (deleted), Right panel: green bg (added).
		// Each panel should pad with its own bg color.
		let input = concat!(
			"\x1b[34m\u{2502}\x1b[38;5;88m  1 \x1b[34m\u{2502}\x1b[0m",
			"\x1b[48;2;74;46;50;38;2;231;130;132mdeleted\x1b[0m",
			"\x1b[34m\u{2502}\x1b[38;5;28m  1 \x1b[34m\u{2502}\x1b[0m",
			"\x1b[48;2;73;111;74;38;2;198;208;245madded\x1b[0m",
			"\n",
		);
		let (parsed, _) = crate::ansi::ansi_to_lines(input);
		assert_eq!(parsed.len(), 1);
		let padded =
			delta_pad_line_bg(parsed[0].clone(), 80, true, None);
		// Find the green bg span (right panel)
		let green_bg = padded
			.spans
			.iter()
			.find(|s| s.style.bg == Some(Color::Rgb(73, 111, 74)));
		assert!(green_bg.is_some(), "should have green bg content");
		// Find the red bg span (left panel)
		let red_bg = padded
			.spans
			.iter()
			.find(|s| s.style.bg == Some(Color::Rgb(74, 46, 50)));
		assert!(red_bg.is_some(), "should have red bg content");
		// │ gutter spans must not have red bg
		for span in &padded.spans {
			if span.content.chars().any(|c| c == '\u{2502}') {
				assert_ne!(
					span.style.bg,
					Some(Color::Rgb(74, 46, 50)),
					"│ must not have left panel bg"
				);
			}
		}
	}

	#[test]
	fn test_pad_line_bg_sbs_arrow_still_gets_bg() {
		// In non-SBS mode (or within a panel), the ↵ arrow after bg
		// content should still receive the bg color. SBS boundary
		// detection must not break this.
		let bg_style = Style::default()
			.bg(Color::Rgb(74, 46, 50))
			.fg(Color::Rgb(231, 130, 132));
		let reset = Style::default();
		let line = Line::from(vec![
			Span::styled(Cow::Owned("content".to_string()), bg_style),
			Span::styled(Cow::Owned("\u{21b5}".to_string()), reset),
		]);
		// Non-SBS: arrow gets bg
		let padded = delta_pad_line_bg(line.clone(), 20, false, None);
		let arrow = padded
			.spans
			.iter()
			.find(|s| s.content.chars().any(|c| c == '\u{21b5}'));
		assert!(arrow.is_some());
		assert_eq!(
			arrow.unwrap().style.bg,
			Some(Color::Rgb(74, 46, 50)),
			"↵ arrow should get bg in non-SBS mode"
		);
	}

	#[test]
	fn test_pad_line_bg_uses_dominant_bg_not_word_highlight() {
		// A wrapped sub-line where only "ANGED" (word highlight gray bg)
		// has bg. The dominant_bg from the original line (red) is passed
		// explicitly. pad_line_bg should use red for padding.
		let gray_bg = Style::default()
			.bg(Color::Rgb(204, 204, 204))
			.fg(Color::Rgb(255, 0, 0));
		let line = Line::from(vec![
			// Word highlight span (the only bg on this sub-line)
			Span::styled(Cow::Owned("ANGED".to_string()), gray_bg),
		]);
		let padded = delta_pad_line_bg(
			line,
			35,
			false,
			Some(Color::Rgb(74, 46, 50)),
		);
		// Padding span should have red bg (dominant), not gray bg (word highlight)
		for span in &padded.spans {
			if span.content.chars().all(|c| c == ' ')
				&& !span.content.is_empty()
			{
				assert_eq!(
					span.style.bg,
					Some(Color::Rgb(74, 46, 50)),
					"padding should use dominant (red) bg, not word-highlight (gray) bg"
				);
			}
		}
	}

	/// `current_line_number` should resolve the cursor's new-file line
	/// number in unified mode, return the changed line's `new_lineno`
	/// when the cursor sits on it, and `None` when there is no diff.
	#[test]
	fn test_current_line_number_unified() {
		use tempfile::TempDir;
		let td = TempDir::new().unwrap();

		let run = |args: &[&str]| {
			let mut cmd = std::process::Command::new("git");
			cmd.args(args).current_dir(td.path());
			cmd.output().unwrap();
		};
		run(&["init"]);
		run(&["config", "user.email", "t@t.t"]);
		run(&["config", "user.name", "t"]);

		// 10 lines; we will change line 4 (new_lineno == 4).
		let file_path = td.path().join("f.txt");
		std::fs::write(
			&file_path,
			"line1\nline2\nline3\nline4\nline5\nline6\nline7\nline8\nline9\nline10\n",
		)
		.unwrap();
		run(&["add", "f.txt"]);
		run(&["commit", "-m", "init"]);

		std::fs::write(
			&file_path,
			"line1\nline2\nline3\nLINE4_CHANGED\nline5\nline6\nline7\nline8\nline9\nline10\n",
		)
		.unwrap();
		run(&["add", "f.txt"]);

		let repo = RepoPath::Path(td.path().to_path_buf());
		let env = Environment::test_env();
		let mut diff_comp = DiffComponent::new(&env, false);
		*diff_comp.repo.borrow_mut() = repo.clone();
		// default is now DeltaSideBySide; this test exercises the
		// unified renderer's cursor logic, so switch to Unified.
		diff_comp.toggle_diff_mode();
		assert!(!diff_comp.is_delta_preview());
		diff_comp.current_size.set((120, 40));

		let diff = make_filediff(&repo, "f.txt", true);
		assert!(!diff.hunks.is_empty());

		// The changed line (+ LINE4_CHANGED) is the only Add line;
		// find its display index before `update` takes ownership.
		let target = diff
			.hunks
			.iter()
			.flat_map(|h| h.lines.iter())
			.enumerate()
			.find(|(_, l)| l.line_type == DiffLineType::Add)
			.map(|(i, _)| i)
			.expect("an Add line exists");

		diff_comp.update(
			"f.txt".to_string(),
			true,
			diff,
			DiffType::WorkDir,
		);

		for _ in 0..target {
			diff_comp.move_selection(ScrollType::Down);
		}

		assert_eq!(
			diff_comp.current_line_number(),
			Some(4),
			"cursor on changed line should resolve to its new_lineno"
		);

		// Move to the hunk header (index 0) — new_lineno is None there.
		for _ in 0..target {
			diff_comp.move_selection(ScrollType::Up);
		}
		assert_eq!(
			diff_comp.current_line_number(),
			None,
			"hunk header has no new_lineno"
		);
	}

	#[test]
	fn external_diff_uses_current_comparison_and_requires_focus() {
		let env = Environment::test_env();
		let mut diff = DiffComponent::new(&env, false);
		diff.current.path = "file with spaces.rs".into();
		diff.current.diff_type = DiffType::Stage;
		let event = Event::Key(KeyEvent::new(
			KeyCode::Char('d'),
			KeyModifiers::empty(),
		));
		assert!(matches!(
			diff.event(&event).unwrap(),
			EventState::NotConsumed
		));
		assert!(env.queue.pop().is_none());
		diff.focus(true);
		assert!(matches!(
			diff.event(&event).unwrap(),
			EventState::Consumed
		));
		assert!(
			matches!(env.queue.pop(), Some(InternalEvent::OpenExternalDiff(path, DiffType::Stage)) if path == "file with spaces.rs")
		);
		diff.current.path.clear();
		diff.event(&event).unwrap();
		assert!(env.queue.pop().is_none());
	}

	#[test]
	fn diff_component_opens_editor_for_current_file() {
		let env = Environment::test_env();
		let mut diff = DiffComponent::new(&env, false);

		diff.focus(true);
		diff.current.path = String::from("src/main.rs");

		let event = Event::Key(KeyEvent::new(
			KeyCode::Char('e'),
			KeyModifiers::empty(),
		));

		assert!(matches!(
			diff.event(&event).unwrap(),
			EventState::Consumed
		));

		let event = env.queue.pop();
		assert!(matches!(
			event,
			Some(InternalEvent::OpenExternalEditor(Some(path), _))
				if path == "src/main.rs"
		));
	}

	#[test]
	fn diff_auto_unified_downgrades_below_threshold_and_recovers() {
		let env = Environment::test_env();
		let mut diff = DiffComponent::new(&env, false);
		diff.diff_mode = DiffMode::DeltaSideBySide;
		diff.current.path = String::from("src/main.rs");

		// Narrow pane (width 80 < 100) triggers auto-unified.
		diff.current_size.set((78, 20));
		assert!(diff.is_auto_unified());
		assert!(!diff.effective_side_by_side());

		// Wide pane (width 120 >= 100) restores side-by-side.
		diff.current_size.set((118, 20));
		assert!(!diff.is_auto_unified());
		assert!(diff.effective_side_by_side());

		// Explicit Unified mode never reports auto-unified.
		diff.diff_mode = DiffMode::Unified;
		diff.current_size.set((78, 20));
		assert!(!diff.is_auto_unified());
	}

	#[test]
	fn test_word_diff_ranges_highlights_changed_tokens() {
		let (del_ranges, add_ranges) = DiffComponent::word_diff_ranges(
			"let value = foo_old + 1;",
			"let value = bar_new + 1;",
		);
		assert_eq!(del_ranges.len(), 1);
		assert_eq!(add_ranges.len(), 1);
		assert_eq!(&"let value = foo_old + 1;"[del_ranges[0].clone()], "foo_old");
		assert_eq!(&"let value = bar_new + 1;"[add_ranges[0].clone()], "bar_new");
	}

	#[test]
	fn test_trim_spans_horizontal_offsets_utf8() {
		let trimmed = DiffComponent::trim_spans_horizontal(
			vec![
				ratatui::text::Span::raw("abc"),
				ratatui::text::Span::raw("defghi"),
			],
			4,
		);
		let combined: String =
			trimmed.iter().map(|s| s.content.as_ref()).collect();
		assert_eq!(combined, "efghi");
	}

	#[test]
	fn test_unified_diff_search_highlight_marks_active_match() {
		let theme = Rc::new(Theme::default());
		let diff_line = DiffLine {
			content: "hello needle world".into(),
			line_type: DiffLineType::None,
			position: Default::default(),
		};
		let line = DiffComponent::get_line_to_add(
			40,
			&diff_line,
			false,
			false,
			false,
			&theme,
			0,
			1,
			&[],
			Some(("needle", true)),
		);
		let needle_span = line
			.spans
			.iter()
			.find(|s| s.content.as_ref() == "needle")
			.expect("needle span should be split out");
		assert!(needle_span.style.add_modifier.contains(Modifier::REVERSED));
		assert!(needle_span.style.add_modifier.contains(Modifier::BOLD));
	}

	#[test]
	fn test_unified_diff_search_highlight_survives_horizontal_scroll() {
		let theme = Rc::new(Theme::default());
		let diff_line = DiffLine {
			content: "hello needle world".into(),
			line_type: DiffLineType::None,
			position: Default::default(),
		};
		// Scroll past "hello nee" (9 cols), leaving "dle world"
		let line = DiffComponent::get_line_to_add(
			40,
			&diff_line,
			false,
			false,
			false,
			&theme,
			9,
			1,
			&[],
			Some(("needle", false)),
		);
		let dle_span = line
			.spans
			.iter()
			.find(|s| s.content.as_ref() == "dle")
			.expect("remaining portion of match should stay highlighted");
		assert!(dle_span.style.add_modifier.contains(Modifier::REVERSED));
	}

	#[test]
	fn test_delta_copy_selection_out_of_bounds_does_not_panic() {
		let env = Environment::test_env();
		let mut diff = DiffComponent::new(&env, false);
		diff.diff_mode = DiffMode::DeltaSideBySide;
		diff.current.path = "test.rs".into();
		*diff.delta_display_lines.borrow_mut() =
			vec![Line::from("only one line")].into();
		diff.selection = Selection::Multiple(5, 10);
		diff.copy_selection();
	}
}
