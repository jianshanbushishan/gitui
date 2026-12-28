use super::{
	diff_model::DiffModel,
	utils::scroll_horizontal::HorizontalScroll,
	utils::scroll_vertical::VerticalScroll, CommandBlocking,
	Direction, DrawableComponent, HorizontalScrollType, ScrollType,
};
use crate::{
	app::Environment,
	components::{CommandInfo, Component, EventState},
	i18n::tr,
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
	DiffLineType, DiffType, FileDiff,
};
use bytesize::ByteSize;
use crossterm::event::{Event, KeyCode, KeyModifiers};
use ratatui::{
	layout::Rect,
	text::{Line, Span},
	widgets::{Block, BorderType, Borders},
	Frame,
};
use serde::{Deserialize, Serialize};
use std::{borrow::Cow, cell::Cell, cmp, sync::Arc};

/// Minimum total pane width (in terminal columns) to render side-by-side
/// diffs; narrower panes seamlessly downgrade to unified layout.
const AUTO_UNIFIED_WIDTH_THRESHOLD: u16 = 100;

/// Diff display mode (native in-process Unified or Side-by-Side).
#[derive(
	Default, Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize,
)]
pub enum DiffMode {
	Unified,
	#[default]
	#[serde(alias = "DeltaSideBySide")]
	SideBySide,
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

/// Native in-process diff viewer supporting Unified and Side-by-Side modes
/// with syntax highlighting, cached word-diff, and exact line/hunk staging.
pub struct DiffComponent {
	repo: RepoPathRef,
	diff: Option<Arc<FileDiff>>,
	model: Option<DiffModel>,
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
	/// Optional `(index, total)` position of the current file in the parent list.
	file_position: Option<(usize, usize)>,
	/// Tracks the last layout (`true` = SBS, `false` = Unified) so terminal
	/// resizes across `AUTO_UNIFIED_WIDTH_THRESHOLD` remap selection/hunk safely.
	last_effective_sbs: Cell<bool>,
	/// In-diff content search state.
	search_query: String,
	search_needle_lower: String,
	search_matches: Vec<usize>,
	search_cursor: usize,
}

impl DiffComponent {
	///
	pub fn new(env: &Environment, is_immutable: bool) -> Self {
		let diff_mode = env.options.borrow().diff_mode();
		Self {
			focused: false,
			queue: env.queue.clone(),
			current: Current::default(),
			pending: false,
			selected_hunk: None,
			diff: None,
			model: None,
			current_size: Cell::new((0, 0)),
			selection: Selection::Single(0),
			vertical_scroll: VerticalScroll::new(),
			horizontal_scroll: HorizontalScroll::new(),
			theme: env.theme.clone(),
			key_config: env.key_config.clone(),
			is_immutable,
			repo: env.repo.clone(),
			options: env.options.clone(),
			diff_mode,
			file_position: None,
			last_effective_sbs: Cell::new(
				diff_mode == DiffMode::SideBySide,
			),
			search_query: String::new(),
			search_needle_lower: String::new(),
			search_matches: Vec::new(),
			search_cursor: 0,
		}
	}

	/// Rebuild cached syntax-highlighted model (used after live theme switches).
	pub fn rebuild_model(&mut self) {
		if let Some(diff) = &self.diff {
			self.model = Some(self.theme.with(|theme| {
				DiffModel::build(&self.current.path, diff, theme)
			}));
		}
	}

	/// Highest 1-based line number present in the current diff (O(1) lookup).
	pub fn max_line_number(&self) -> usize {
		self.model
			.as_ref()
			.map_or(0, |m| usize::try_from(m.max_lineno).unwrap_or(usize::MAX))
	}

	/// Trigger the global `GotoLine` popup for the current diff.
	pub fn start_goto_line(&self) -> bool {
		let max_line = self.max_line_number();
		if max_line > 0 {
			self.queue
				.push(InternalEvent::OpenGotoLinePopup(max_line));
			true
		} else {
			false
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
		self.search_needle_lower.clear();
		self.search_matches.clear();
		self.search_cursor = 0;
	}

	/// Remap selection, selected hunk, and search state if terminal resizing
	/// flipped `effective_sbs()` across `AUTO_UNIFIED_WIDTH_THRESHOLD`.
	fn sync_layout_transition(&mut self) {
		let now_sbs = self.effective_sbs();
		let was_sbs = self.last_effective_sbs.replace(now_sbs);
		if was_sbs == now_sbs {
			return;
		}
		let prev_line = self.model.as_ref().and_then(|model| {
			let sel = self.selection.get_end();
			if was_sbs {
				model.sbs_preferred_lineno(sel)
			} else {
				let row = model.unified.get(sel)?;
				row.position.new_lineno.or(row.position.old_lineno)
			}
		});
		self.reset_search();
		self.horizontal_scroll.reset();
		if let Some(ln) = prev_line {
			self.goto_line(ln);
		} else {
			let cur = self.selection.get_start();
			self.update_selection(cur);
		}
	}

	/// Returns `true` when `SideBySide` is temporarily rendered as unified
	/// because the pane is narrower than `AUTO_UNIFIED_WIDTH_THRESHOLD`.
	pub(crate) fn is_auto_unified(&self) -> bool {
		let inner_w = self.current_size.get().0;
		self.diff_mode == DiffMode::SideBySide
			&& inner_w > 0
			&& inner_w.saturating_add(2) < AUTO_UNIFIED_WIDTH_THRESHOLD
	}

	fn effective_sbs(&self) -> bool {
		self.diff_mode == DiffMode::SideBySide
			&& !self.is_auto_unified()
	}

	fn searchable_lines(&self) -> Vec<String> {
		let Some(model) = &self.model else {
			return Vec::new();
		};
		if self.effective_sbs() {
			(0..model.sbs.len())
				.map(|idx| model.sbs_searchable_text(idx))
				.collect()
		} else {
			model.unified.iter().map(|r| r.plain.clone()).collect()
		}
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
		self.sync_layout_transition();
		self.search_query.clear();
		self.search_query.push_str(query);
		self.search_needle_lower = query.to_lowercase();
		self.search_matches = matching_lines.to_vec();
		self.search_matches.sort_unstable();
		self.search_cursor = self
			.search_matches
			.iter()
			.position(|&m| m >= line)
			.unwrap_or(0);
		self.update_selection(line);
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
		self.update_selection(target);
	}

	/// Jump directly to the row closest to 1-based file line number `target_line`
	/// (works seamlessly in both Unified and Side-by-Side modes).
	pub fn goto_line(&mut self, target_line: u32) {
		self.last_effective_sbs.set(self.effective_sbs());
		let Some(model) = &self.model else {
			return;
		};
		let target_row = if self.effective_sbs() {
			(0..model.sbs.len())
				.filter_map(|idx| {
					model.sbs_preferred_lineno(idx).map(|ln| {
						(ln.abs_diff(target_line), idx)
					})
				})
				.min_by_key(|&(dist, idx)| (dist, idx))
				.map(|(_, idx)| idx)
		} else {
			model
				.unified
				.iter()
				.enumerate()
				.filter_map(|(idx, row)| {
					row.position
						.new_lineno
						.or(row.position.old_lineno)
						.map(|ln| (ln.abs_diff(target_line), idx))
				})
				.min_by_key(|&(dist, idx)| (dist, idx))
				.map(|(_, idx)| idx)
		};
		if let Some(row) = target_row {
			self.update_selection(row);
		}
	}

	fn can_scroll(&self) -> bool {
		self.lines_count() > 1
	}

	pub fn current(&self) -> (String, bool) {
		(self.current.path.clone(), self.current.is_stage)
	}

	pub fn clear(&mut self, pending: bool) {
		self.current = Current::default();
		self.diff = None;
		self.model = None;
		self.vertical_scroll.reset();
		self.horizontal_scroll.reset();
		self.selection = Selection::Single(0);
		self.selected_hunk = None;
		self.reset_search();
		self.pending = pending;
	}

	pub fn update(
		&mut self,
		path: String,
		is_stage: bool,
		diff: Arc<FileDiff>,
		diff_type: DiffType,
	) {
		self.pending = false;

		if self.current.path == path
			&& self.current.is_stage == is_stage
			&& self.current.diff_type == diff_type
			&& self
				.diff
				.as_ref()
				.is_some_and(|cur| Arc::ptr_eq(cur, &diff))
		{
			return;
		}

		let hash = hash(&*diff);

		if self.current.hash != hash
			|| self.current.path != path
			|| self.current.is_stage != is_stage
			|| self.current.diff_type != diff_type
		{
			let reset_selection = self.current.path != path;
			// Row indices change whenever diff content, path, or stage flips.
			self.reset_search();

			let model = self.theme.with(|theme| {
				DiffModel::build(&path, &diff, theme)
			});
			self.current = Current {
				path,
				is_stage,
				hash,
				diff_type,
			};
			self.diff = Some(diff);
			self.model = Some(model);
			self.last_effective_sbs.set(self.effective_sbs());

			if reset_selection {
				self.vertical_scroll.reset();
				self.horizontal_scroll.reset();
				self.selection = Selection::Single(0);
				self.update_selection(0);
			} else {
				let old_selection = self.selection.get_start();
				self.update_selection(old_selection);
			}
		}
	}

	fn move_selection(&mut self, move_type: ScrollType) {
		let total = self.lines_count();
		if total == 0 {
			return;
		}
		let max = total.saturating_sub(1);
		let page = usize::from(self.current_size.get().1.saturating_sub(1));

		let new_start = match move_type {
			ScrollType::Down => {
				cmp::min(self.selection.get_bottom().saturating_add(1), max)
			}
			ScrollType::Up => self.selection.get_top().saturating_sub(1),
			ScrollType::Home => 0,
			ScrollType::End => max,
			ScrollType::PageDown => {
				cmp::min(self.selection.get_bottom().saturating_add(page), max)
			}
			ScrollType::PageUp => {
				self.selection.get_top().saturating_sub(page)
			}
		};

		self.update_selection(new_start);
	}

	fn update_selection(&mut self, new_start: usize) {
		let total = self.lines_count();
		if total == 0 {
			self.selection = Selection::Single(0);
			self.selected_hunk = None;
			return;
		}
		let max = total.saturating_sub(1);
		let target = cmp::min(max, new_start);
		self.selection = Selection::Single(target);
		self.selected_hunk = self.hunk_at_row(target);
	}

	fn hunk_at_row(&self, row: usize) -> Option<usize> {
		let model = self.model.as_ref()?;
		if self.effective_sbs() {
			model.sbs.get(row).map(|r| r.hunk_idx)
		} else {
			model.unified.get(row).map(|r| r.hunk_idx)
		}
	}

	fn lines_count(&self) -> usize {
		let Some(model) = &self.model else {
			return 0;
		};
		if self.effective_sbs() {
			model.sbs.len()
		} else {
			model.unified.len()
		}
	}

	fn max_scroll_right(&self) -> usize {
		let Some(model) = &self.model else {
			return 0;
		};
		let inner_w = usize::from(self.current_size.get().0);
		if self.effective_sbs() {
			let col_w = inner_w.saturating_sub(1) / 2;
			let overhead = model.line_num_width + 2; // marker + num + ' '
			let avail = col_w.saturating_sub(overhead);
			model.longest_sbs_cell.saturating_sub(avail)
		} else {
			let overhead = model.line_num_width * 2 + 3; // marker + old + ' ' + new + ' '
			let avail = inner_w.saturating_sub(overhead);
			model.longest_unified.saturating_sub(avail)
		}
	}

	fn modify_selection(&mut self, direction: Direction) {
		let count = self.lines_count();
		if count > 0 {
			self.selection
				.modify(direction, count.saturating_sub(1));
			self.selected_hunk =
				self.hunk_at_row(self.selection.get_end());
		}
	}

	fn copy_selection(&self) {
		let Some(model) = &self.model else {
			return;
		};
		let top = self.selection.get_top();
		let bottom = self.selection.get_bottom();

		let lines_to_copy: Vec<&str> = if self.effective_sbs() {
			let end = bottom.min(model.sbs.len().saturating_sub(1));
			if model.sbs.is_empty() || top > end {
				Vec::new()
			} else {
				(top..=end)
					.filter_map(|idx| model.sbs_copy_text(idx))
					.collect()
			}
		} else {
			let end =
				bottom.min(model.unified.len().saturating_sub(1));
			if model.unified.is_empty() || top > end {
				Vec::new()
			} else {
				model.unified[top..=end]
					.iter()
					.map(|r| r.plain.as_str())
					.collect()
			}
		};

		if lines_to_copy.is_empty() {
			return;
		}
		let copied_count = lines_to_copy.len();
		match crate::clipboard::copy_string(&lines_to_copy.join("\n")) {
			Ok(()) => {
				let msg = if crate::i18n::current_language()
					== crate::i18n::UiLanguage::Zh
				{
					format!("已复制 {copied_count} 行")
				} else {
					format!(
						"Copied {copied_count} line{}",
						if copied_count == 1 { "" } else { "s" }
					)
				};
				self.queue.push(InternalEvent::ShowToast(msg));
			}
			Err(e) => {
				log::error!("copy to clipboard error: {e}");
				self.queue.push(InternalEvent::ShowErrorMsg(
					format!("copy to clipboard error:\n{e}"),
				));
			}
		}
	}

	fn active_search_params(&self) -> (Option<&str>, Option<usize>) {
		let search_needle = (!self.search_needle_lower.is_empty())
			.then_some(self.search_needle_lower.as_str());
		let active_match_row = (!self.search_matches.is_empty())
			.then(|| {
				self.search_matches.get(self.search_cursor).copied()
			})
			.flatten();
		(search_needle, active_match_row)
	}

	fn get_text_binary(&self, diff: &FileDiff) -> Vec<Line<'static>> {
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
				Cow::from(format!("{sign}{delta_byte_size}")),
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
		if let Some(diff) = &self.diff {
			if let Some(hunk) = self.selected_hunk {
				if let Some(h) = diff.hunks.get(hunk) {
					self.queue.push(InternalEvent::ConfirmAction(
						Action::ResetHunk(
							self.current.path.clone(),
							h.header_hash,
						),
					));
				}
			}
		}
	}

	fn reset_lines(&self) {
		let lines = self.selected_lines();
		if !lines.is_empty() {
			self.queue.push(InternalEvent::ConfirmAction(
				Action::ResetLines(self.current.path.clone(), lines),
			));
		}
	}

	fn stage_lines(&self) {
		if let Some(diff) = &self.diff {
			let selected_lines = self.selected_lines();
			if selected_lines.is_empty() {
				return;
			}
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

	fn has_selected_change_lines(&self) -> bool {
		let Some(model) = &self.model else {
			return false;
		};
		let top = self.selection.get_top();
		let bottom = self.selection.get_bottom();

		if self.effective_sbs() {
			let end = bottom.min(model.sbs.len().saturating_sub(1));
			!model.sbs.is_empty()
				&& top <= end
				&& (top..=end)
					.any(|idx| model.sbs_has_change_positions(idx))
		} else {
			let end =
				bottom.min(model.unified.len().saturating_sub(1));
			!model.unified.is_empty()
				&& top <= end
				&& model.unified[top..=end].iter().any(|row| {
					matches!(
						row.line_type,
						DiffLineType::Add | DiffLineType::Delete
					)
				})
		}
	}

	fn selected_lines(&self) -> Vec<DiffLinePosition> {
		let Some(model) = &self.model else {
			return Vec::new();
		};
		let top = self.selection.get_top();
		let bottom = self.selection.get_bottom();
		let mut res = Vec::new();

		if self.effective_sbs() {
			let end = bottom.min(model.sbs.len().saturating_sub(1));
			if !model.sbs.is_empty() && top <= end {
				for idx in top..=end {
					model.sbs_push_change_positions(idx, &mut res);
				}
			}
		} else {
			let end =
				bottom.min(model.unified.len().saturating_sub(1));
			if !model.unified.is_empty() && top <= end {
				for row in &model.unified[top..=end] {
					if matches!(
						row.line_type,
						DiffLineType::Add | DiffLineType::Delete
					) {
						res.push(row.position);
					}
				}
			}
		}
		res
	}

	/// Resolve the file line number under the cursor for jumping into an
	/// external editor (works identically in Unified and Side-by-Side).
	fn current_line_number(&self) -> Option<u32> {
		let model = self.model.as_ref()?;
		let sel = self.selection.get_end();
		if self.effective_sbs() {
			model.sbs_preferred_lineno(sel)
		} else {
			let row = model.unified.get(sel)?;
			row.position.new_lineno.or(row.position.old_lineno)
		}
	}

	fn reset_untracked(&self) {
		self.queue.push(InternalEvent::ConfirmAction(Action::Reset(
			ResetItem {
				path: self.current.path.clone(),
			},
		)));
	}

	fn stage_unstage_hunk(&self) -> Result<()> {
		if self.current.is_stage {
			self.unstage_hunk()
		} else {
			self.stage_hunk()
		}
	}

	fn calc_hunk_move_target(&self, direction: isize) -> Option<usize> {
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
			cmp::min(max, target)
		});
		Some(target_index)
	}

	fn diff_hunk_move_up_down(&mut self, direction: isize) {
		let Some(model) = &self.model else {
			return;
		};
		let Some(hunk_index) = self.calc_hunk_move_target(direction)
		else {
			return;
		};
		if self.selected_hunk == Some(hunk_index) {
			return;
		}

		let (offsets, total_rows) = if self.effective_sbs() {
			(&model.sbs_hunk_offsets, model.sbs.len())
		} else {
			(&model.unified_hunk_offsets, model.unified.len())
		};
		let start = offsets.get(hunk_index).copied().unwrap_or(0);
		let end = offsets
			.get(hunk_index + 1)
			.copied()
			.unwrap_or(total_rows);
		self.selection = Selection::Single(start);
		self.selected_hunk = Some(hunk_index);
		self.vertical_scroll.move_area_to_visible(
			usize::from(self.current_size.get().1),
			start,
			end,
		);
	}

	/// Cycle: `Unified` <-> `SideBySide` (native in-process, always available).
	pub fn toggle_diff_mode(&mut self) {
		let next = match self.diff_mode {
			DiffMode::Unified => DiffMode::SideBySide,
			DiffMode::SideBySide => DiffMode::Unified,
		};
		self.options.borrow_mut().set_diff_mode(next);
		self.sync_diff_mode();
		self.queue.push(InternalEvent::DiffModeChanged);
	}

	/// Apply the persisted diff mode and preserve current cursor's hunk/line.
	pub fn sync_diff_mode(&mut self) {
		let mode = self.options.borrow().diff_mode();
		if self.diff_mode == mode {
			return;
		}
		let prev_line = self.current_line_number();
		self.diff_mode = mode;
		self.last_effective_sbs.set(self.effective_sbs());
		self.reset_search();
		self.horizontal_scroll.reset();
		if let Some(ln) = prev_line {
			self.goto_line(ln);
		} else {
			let cur = self.selection.get_start();
			self.update_selection(cur);
		}
	}

	const fn is_stage(&self) -> bool {
		self.current.is_stage
	}
}

impl DrawableComponent for DiffComponent {
	#[allow(clippy::too_many_lines)]
	fn draw(&self, f: &mut Frame, r: Rect) -> Result<()> {
		let inner_w = r.width.saturating_sub(2);
		let inner_h = r.height.saturating_sub(2);
		self.current_size.set((inner_w, inner_h));

		let sbs = self.effective_sbs();
		let lines_count = self.lines_count();
		let clamped_sel_end =
			self.selection.get_end().min(lines_count.saturating_sub(1));
		let layout_desynced = self.last_effective_sbs.get() != sbs;
		let effective_selected_hunk = if layout_desynced {
			self.hunk_at_row(clamped_sel_end)
		} else {
			self.selected_hunk
		};

		self.vertical_scroll.update(
			clamped_sel_end,
			lines_count,
			usize::from(inner_h),
		);

		let max_horiz = self.max_scroll_right();
		let content_w = self.model.as_ref().map_or(0, |model| {
			if sbs {
				model.longest_sbs_cell
			} else {
				model.longest_unified
			}
		});
		let viewport_horiz = content_w.saturating_sub(max_horiz);
		self.horizontal_scroll
			.update_no_selection(content_w, viewport_horiz);

		let hunk_info =
			self.diff.as_ref().map_or_else(String::new, |diff| {
				if diff.hunks.is_empty() {
					return String::new();
				}
				self.selected_hunk.map_or_else(String::new, |s| {
					format!(" [{}/{}]", s + 1, diff.hunks.len())
				})
			});

		let line_stats = self.model.as_ref().map_or_else(
			String::new,
			|m| {
				if m.added == 0 && m.deleted == 0 {
					String::new()
				} else {
					format!(" (+{} -{})", m.added, m.deleted)
				}
			},
		);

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

		let mode_tag = if self.current.path.is_empty() {
			""
		} else if self.is_auto_unified() {
			tr(" (auto-unified)", " (自动单栏)")
		} else if sbs {
			tr(" (side-by-side)", " (双栏)")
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
			let path_disp = ui::truncate_middle_display(
				&self.current.path,
				max_path_w,
			);
			format!(
				"{focus_dot}{base_title}: {path_disp}{file_pos_info}{line_stats}{hunk_info}{mode_tag}{search_info}"
			)
		};

		let lines: Vec<Line<'_>> = if self.pending {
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
		} else if self.diff.is_none() && self.current.path.is_empty() {
			vec![Line::from(vec![Span::styled(
				Cow::Borrowed(tr(
					"Select a file to view diff.",
					"选中变更文件以查看差异。",
				)),
				self.theme.text(false, false),
			)])]
		} else if let Some(diff) = &self.diff {
			if diff.hunks.is_empty() {
				self.get_text_binary(diff)
			} else if let Some(model) = &self.model {
				let scroll = self.vertical_scroll.get_top();
				let scrolled_right = self.horizontal_scroll.get_right();
				let (search_needle, active_match_row) =
					self.active_search_params();
				let vis_end = scroll
					.saturating_add(usize::from(inner_h))
					.min(lines_count);
				let mut out = Vec::with_capacity(
					vis_end.saturating_sub(scroll),
				);
				self.theme.with(|theme| {
					for row_idx in scroll..vis_end {
						let selected = self.focused()
							&& if layout_desynced {
								row_idx == clamped_sel_end
							} else {
								self.selection.contains(row_idx)
							};
						let hunk_idx = self.hunk_at_row(row_idx);
						let hunk_selected = self.focused()
							&& effective_selected_hunk
								.is_some_and(|h| hunk_idx == Some(h));
						let search = if layout_desynced {
							None
						} else {
							search_needle.and_then(|n| {
								self.search_matches
									.binary_search(&row_idx)
									.ok()
									.map(|_| {
										(n, active_match_row == Some(row_idx))
									})
							})
						};
						let rendered = if sbs {
							model.render_sbs_row(
								row_idx,
								inner_w,
								selected,
								hunk_selected,
								scrolled_right,
								theme,
								search,
							)
						} else {
							model.render_unified_row(
								row_idx,
								inner_w,
								selected,
								hunk_selected,
								scrolled_right,
								theme,
								search,
							)
						};
						if let Some(line) = rendered {
							out.push(line);
						}
					}
				});
				out
			} else {
				Vec::new()
			}
		} else {
			Vec::new()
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
		ui::render_lines(f.buffer_mut(), inner, &lines);

		if self.focused() {
			self.vertical_scroll.draw(f, r, &self.theme);
			if max_horiz > 0 {
				self.horizontal_scroll.draw(f, r, &self.theme);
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
			let has_selected_changes =
				self.focused() && self.has_selected_change_lines();
			let is_untracked =
				self.diff.as_ref().is_some_and(|d| d.untracked);
			out.push(CommandInfo::new(
				strings::commands::diff_hunk_remove(&self.key_config),
				self.selected_hunk.is_some(),
				self.focused() && self.is_stage(),
			));
			out.push(CommandInfo::new(
				strings::commands::diff_hunk_add(&self.key_config),
				self.selected_hunk.is_some(),
				self.focused() && !self.is_stage(),
			));
			out.push(CommandInfo::new(
				strings::commands::diff_hunk_revert(&self.key_config),
				self.selected_hunk.is_some(),
				self.focused() && !self.is_stage(),
			));
			out.push(CommandInfo::new(
				strings::commands::diff_lines_revert(&self.key_config),
				has_selected_changes && !is_untracked,
				self.focused() && !self.is_stage(),
			));
			out.push(CommandInfo::new(
				strings::commands::diff_lines_stage(&self.key_config),
				has_selected_changes,
				self.focused() && !self.is_stage(),
			));
			out.push(CommandInfo::new(
				strings::commands::diff_lines_unstage(
					&self.key_config,
				),
				has_selected_changes,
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
		out.push(CommandInfo::new(
			strings::commands::open_line_number_popup(
				&self.key_config,
			),
			self.max_line_number() > 0,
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
			self.sync_layout_transition();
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
				} else if key_match(
					e,
					self.key_config.keys.move_right,
				) {
					self.horizontal_scroll
						.move_right(HorizontalScrollType::Right);
					Ok(EventState::Consumed)
				} else if key_match(e, self.key_config.keys.move_left)
				{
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
				{
					if let Some(diff) = &self.diff {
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
				} else if key_match(e, self.key_config.keys.goto_line)
					&& self.start_goto_line()
				{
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
	use super::*;
	use crate::app::Environment;
	use asyncgit::sync::diff::Hunk;
	use asyncgit::DiffLine;
	use ratatui::{backend::TestBackend, Terminal};

	fn sample_file_diff() -> FileDiff {
		FileDiff {
			hunks: vec![Hunk {
				header_hash: 42,
				lines: vec![
					DiffLine {
						content: "@@ -1,3 +1,3 @@".into(),
						line_type: DiffLineType::Header,
						position: DiffLinePosition::default(),
					},
					DiffLine {
						content: "let a = 1;".into(),
						line_type: DiffLineType::None,
						position: DiffLinePosition {
							old_lineno: Some(1),
							new_lineno: Some(1),
						},
					},
					DiffLine {
						content: "let b = 2;".into(),
						line_type: DiffLineType::Delete,
						position: DiffLinePosition {
							old_lineno: Some(2),
							new_lineno: None,
						},
					},
					DiffLine {
						content: "let b = 3;".into(),
						line_type: DiffLineType::Add,
						position: DiffLinePosition {
							old_lineno: None,
							new_lineno: Some(2),
						},
					},
				],
			}],
			lines: 4,
			size_delta: 0,
			sizes: (30, 30),
			untracked: false,
		}
	}

	#[test]
	fn diff_mode_serde_preserves_legacy_delta_alias() {
		let mode: DiffMode = ron::from_str("DeltaSideBySide").unwrap();
		assert_eq!(mode, DiffMode::SideBySide);
		let unified: DiffMode = ron::from_str("Unified").unwrap();
		assert_eq!(unified, DiffMode::Unified);
	}

	#[test]
	fn native_side_by_side_supports_selection_line_numbers_and_goto() {
		let env = Environment::test_env();
		let mut diff = DiffComponent::new(&env, false);
		assert_eq!(diff.diff_mode, DiffMode::SideBySide);
		diff.focus(true);
		diff.update(
			"src/lib.rs".into(),
			false,
			Arc::new(sample_file_diff()),
			DiffType::WorkDir,
		);

		let mut terminal =
			Terminal::new(TestBackend::new(120, 12)).unwrap();
		terminal
			.draw(|f| diff.draw(f, f.area()).unwrap())
			.unwrap();
		let rendered = terminal.backend().to_string();
		assert!(rendered.contains("2 let b = 2;"));
		assert!(rendered.contains("2 let b = 3;"));
		assert!(!rendered.contains("-let b = 2;"));
		assert!(!rendered.contains("+let b = 3;"));
		assert!(rendered.contains('│'));

		// GotoLine jumps directly to line 2 in Side-by-Side mode.
		diff.goto_line(2);
		assert_eq!(diff.current_line_number(), Some(2));
		// Selected lines include BOTH old line 2 and new line 2 for exact staging/resetting!
		let positions = diff.selected_lines();
		assert_eq!(positions.len(), 2);
		assert_eq!(positions[0].old_lineno, Some(2));
		assert_eq!(positions[1].new_lineno, Some(2));

		// Toggling to Unified preserves line 2.
		diff.toggle_diff_mode();
		assert_eq!(diff.diff_mode, DiffMode::Unified);
		assert_eq!(diff.current_line_number(), Some(2));
	}

	#[test]
	fn narrow_terminal_auto_downgrades_sbs_to_unified() {
		let env = Environment::test_env();
		let mut diff = DiffComponent::new(&env, false);
		diff.update(
			"src/lib.rs".into(),
			false,
			Arc::new(sample_file_diff()),
			DiffType::WorkDir,
		);

		let mut narrow =
			Terminal::new(TestBackend::new(70, 12)).unwrap();
		narrow.draw(|f| diff.draw(f, f.area()).unwrap()).unwrap();
		assert!(diff.is_auto_unified());
		let text = narrow.backend().to_string();
		assert!(text.contains("2   let b = 2;"));
		assert!(text.contains("  2 let b = 3;"));
		assert!(!text.contains("-let b = 2;"));
		assert!(!text.contains("+let b = 3;"));
	}
}
