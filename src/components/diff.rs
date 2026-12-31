#[cfg(test)]
mod bench;
#[cfg(test)]
mod regression;
use super::{
	diff_model::{write_lines, DiffModel, ModelSlot},
	utils::scroll_horizontal::HorizontalScroll,
	utils::scroll_vertical::VerticalScroll,
	CommandBlocking, Direction, DrawableComponent,
	HorizontalScrollType, ScrollType,
};
use crate::{
	app::Environment,
	components::{CommandInfo, Component, EventState},
	i18n::tr,
	keys::{key_match, GituiKeyEvent, SharedKeyConfig},
	options::SharedOptions,
	queue::{Action, InternalEvent, Queue, ResetItem},
	repo_operation::{PatchEdit, RepoOperation},
	strings,
	ui::{self, style::SharedTheme},
};
use anyhow::Result;
use asyncgit::{
	sync::diff::DiffLinePosition, sync::PairedEdit, DiffLineType,
	DiffType, FileDiff, StatusItemType,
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
	Old,
	New,
}

struct Current {
	path: String,
	is_stage: bool,

	diff_type: DiffType,
}

impl Default for Current {
	fn default() -> Self {
		Self {
			path: String::new(),
			is_stage: false,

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

// Do not accept queued keystrokes for an unseen revision or reuse a
// selection after its underlying lines changed.
#[derive(Default)]
struct EditGuard {
	painted: Cell<bool>,
	reselect: bool,
}

/// Native in-process diff viewer supporting Unified and Side-by-Side modes
/// with syntax highlighting, cached word-diff, and exact line/hunk staging.
#[allow(clippy::struct_excessive_bools)]
pub struct DiffComponent {
	diff: Option<Arc<FileDiff>>,
	model: ModelSlot,
	pending: bool,
	edit_guard: EditGuard,
	selection: Selection,
	selection_layout: DiffMode,
	copy_side: Side,
	search_open: Cell<bool>,
	current_size: Cell<(u16, u16)>,
	focused: bool,
	current: Current,
	vertical_scroll: VerticalScroll,
	horizontal_scroll: HorizontalScroll,
	queue: Queue,
	theme: SharedTheme,
	key_config: SharedKeyConfig,
	is_immutable: bool,
	allow_external_diff: bool,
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
			edit_guard: EditGuard::default(),
			selection_layout: diff_mode,
			copy_side: Side::New,
			search_open: Cell::new(false),
			diff: None,
			model: ModelSlot::new(env.sender_app.clone()),
			current_size: Cell::new((0, 0)),
			selection: Selection::Single(0),
			vertical_scroll: VerticalScroll::new(),
			horizontal_scroll: HorizontalScroll::new(),
			theme: env.theme.clone(),
			key_config: env.key_config.clone(),
			is_immutable,
			allow_external_diff: true,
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

	/// Only the token colors depend on the syntax theme.
	pub fn rebuild_model(&self) {
		self.model.retheme();
	}

	/// Highest 1-based line number present in the current diff (O(1) lookup).
	pub fn max_line_number(&self) -> usize {
		self.model.as_ref().map_or(0, |m| {
			usize::try_from(m.max_lineno).unwrap_or(usize::MAX)
		})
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

	pub fn click(
		&mut self,
		area: Rect,
		mouse: crossterm::event::MouseEvent,
	) {
		let inner = area.inner(ratatui::layout::Margin::new(1, 1));
		if inner.contains((mouse.column, mouse.row).into()) {
			let row = self.vertical_scroll.get_top()
				+ usize::from(mouse.row - inner.y);
			if row < self.lines_count() {
				self.sync_layout_transition();
				self.update_selection(row);
				self.copy_side = if self.effective_sbs()
					&& mouse.column - inner.x
						< inner.width.saturating_sub(1) / 2
				{
					Side::Old
				} else {
					Side::New
				};
			}
		}
	}

	pub fn scroll_mouse(&mut self, down: bool) {
		self.sync_layout_transition();
		let direction = if down {
			ScrollType::Down
		} else {
			ScrollType::Up
		};
		// An unfocused preview has no visible cursor. Scroll its viewport
		// immediately instead of waiting for the cursor to reach an edge.
		for _ in 0..3 {
			if !self.focused() {
				self.vertical_scroll.move_top(direction);
			}
			self.move_selection(direction);
		}
	}

	fn reset_search(&mut self) {
		self.search_query.clear();
		self.search_needle_lower.clear();
		self.search_matches.clear();
		self.search_cursor = 0;
	}

	// Keep the selection in its originating layout. One split row may map
	// to two non-contiguous source lines, so converting a range loses data.
	fn source_at(&self, index: usize) -> Option<usize> {
		let m = self.model.as_ref()?;
		if self.paired_selection() {
			m.sbs
				.get(index.min(m.sbs.len().saturating_sub(1)))?
				.primary(self.copy_side == Side::Old)
		} else {
			(!m.unified.is_empty())
				.then(|| index.min(m.unified.len() - 1))
		}
	}
	fn projected(&self, sbs: bool) -> Selection {
		let map = |index| {
			self.source_at(index).map_or(0, |u| {
				if sbs {
					self.model
						.as_ref()
						.map_or(0, |m| m.unified[u].split)
				} else {
					u
				}
			})
		};
		match self.selection {
			Selection::Single(i) => Selection::Single(map(i)),
			Selection::Multiple(a, b) => {
				Selection::Multiple(map(a), map(b))
			}
		}
	}
	fn selected_hunk(&self) -> Option<usize> {
		let u = self.source_at(self.selection.get_end())?;
		Some(self.model.as_ref()?.unified[u].hunk_idx)
	}
	fn selected_cells(
		&self,
		model: &DiffModel,
		index: usize,
		sbs: bool,
	) -> (bool, bool) {
		if !self.focused() || self.edit_guard.reselect {
			return (false, false);
		}
		if sbs == self.paired_selection() {
			let selected = self.selection.contains(index);
			return (selected, selected);
		}
		if sbs {
			let (l, r) = model.sbs[index].cells();
			(
				l.is_some_and(|u| self.selection.contains(u)),
				r.is_some_and(|u| self.selection.contains(u)),
			)
		} else {
			let selected =
				self.selection.contains(model.unified[index].split);
			(selected, selected)
		}
	}
	fn sync_layout_transition(&self) {
		let now = self.effective_sbs();
		let was = self.last_effective_sbs.replace(now);
		if now != was {
			let offset = self
				.projected(was)
				.get_end()
				.saturating_sub(self.vertical_scroll.get_top());
			self.vertical_scroll.set_top(
				self.projected(now).get_end().saturating_sub(offset),
			);
			self.horizontal_scroll.reset();
			self.reveal_match();
		}
	}

	/// Returns `true` when `SideBySide` is temporarily rendered as unified
	/// because the pane is narrower than `AUTO_UNIFIED_WIDTH_THRESHOLD`.
	pub(crate) fn is_auto_unified(&self) -> bool {
		let inner_w = self.current_size.get().0;
		self.diff_mode == DiffMode::SideBySide
			&& inner_w > 0
			&& inner_w.saturating_add(2)
				< AUTO_UNIFIED_WIDTH_THRESHOLD
	}

	fn layout(&self) -> DiffMode {
		if self.effective_sbs() {
			DiffMode::SideBySide
		} else {
			DiffMode::Unified
		}
	}
	fn paired_selection(&self) -> bool {
		self.selection_layout == DiffMode::SideBySide
	}
	fn effective_sbs(&self) -> bool {
		self.diff_mode == DiffMode::SideBySide
			&& !self.is_auto_unified()
	}

	pub fn start_search(&self) {
		if let Some(model) = self.model.shared() {
			if !model.unified.is_empty() {
				self.search_open.set(true);
				self.queue.push(InternalEvent::OpenDiffSearch(model));
			}
		}
	}
	pub fn content_search_selected(
		&mut self,
		query: &str,
		line: usize,
		matching_lines: &[usize],
	) {
		if !self.search_open.replace(false) {
			return;
		}
		let Some(model) = self.model.as_ref() else {
			return;
		};
		query.clone_into(&mut self.search_query);
		self.search_needle_lower = query.to_lowercase();
		self.search_matches = matching_lines
			.iter()
			.copied()
			.filter(|&i| i < model.unified.len())
			.collect();
		self.search_matches.sort_unstable();
		self.search_cursor =
			self.search_matches.binary_search(&line).unwrap_or(0);
		self.select_match();
	}
	fn move_search_match(&mut self, forward: bool) {
		let len = self.search_matches.len();
		if len == 0 {
			return;
		}
		self.search_cursor = if forward {
			(self.search_cursor + 1) % len
		} else {
			(self.search_cursor + len - 1) % len
		};
		self.select_match();
	}
	fn select_source(&mut self, source: usize) {
		let Some(row) =
			self.model.as_ref().and_then(|m| m.unified.get(source))
		else {
			return;
		};
		let left = row.line_type == DiffLineType::Delete;
		self.update_selection(if self.effective_sbs() {
			row.split
		} else {
			source
		});
		self.copy_side = if left { Side::Old } else { Side::New };
	}
	fn select_match(&mut self) {
		if let Some(&source) =
			self.search_matches.get(self.search_cursor)
		{
			self.select_source(source);
			self.reveal_match();
		}
	}
	fn reveal_match(&self) {
		let Some(&u) = self.search_matches.get(self.search_cursor)
		else {
			return;
		};
		if self.source_at(self.selection.get_end()) != Some(u) {
			return;
		}
		let Some(m) = self.model.as_ref() else {
			return;
		};
		let Some(col) = m.match_column(u, &self.search_needle_lower)
		else {
			return;
		};
		let width = usize::from(self.current_size.get().0);
		let avail = if self.effective_sbs() {
			(width.saturating_sub(1) / 2)
				.saturating_sub(m.line_num_width + 2)
		} else {
			width.saturating_sub(m.line_num_width * 2 + 3)
		};
		self.horizontal_scroll.set_right(
			col.saturating_sub(avail / 4)
				.min(self.max_scroll_right()),
		);
	}
	fn row_search(
		&self,
		m: &DiffModel,
		index: usize,
		sbs: bool,
	) -> Option<(&str, bool, Option<usize>)> {
		let &active = self.search_matches.get(self.search_cursor)?;
		let (left, right) = if sbs {
			m.sbs[index].cells()
		} else {
			(Some(index), None)
		};
		let hit =
			|u: &usize| self.search_matches.binary_search(u).is_ok();
		let (l, r) = (left.filter(hit), right.filter(hit));
		let target = l.or(r)?;
		let active_here = Some(active) == l || Some(active) == r;
		Some((
			&self.search_needle_lower,
			active_here,
			if active_here {
				Some(active)
			} else if l.is_some() && r.is_some() {
				None
			} else {
				Some(target)
			},
		))
	}
	pub fn goto_line(&mut self, target_line: u32) {
		if let Some(source) =
			self.model.as_ref().and_then(|m| m.closest(target_line))
		{
			self.select_source(source);
		}
	}

	fn can_scroll(&self) -> bool {
		self.lines_count() > 1
	}

	pub const fn supports_diff_actions(
		status: StatusItemType,
	) -> bool {
		!matches!(
			status,
			StatusItemType::New | StatusItemType::Deleted
		)
	}

	pub const fn set_allow_external_diff(&mut self, allow: bool) {
		self.allow_external_diff = allow;
	}

	pub fn current(&self) -> (String, bool) {
		(self.current.path.clone(), self.current.is_stage)
	}

	pub fn clear(&mut self, pending: bool) {
		self.current = Current::default();
		self.diff = None;
		self.model.clear();
		self.edit_guard.painted.set(false);
		self.edit_guard.reselect = false;
		self.search_open.set(false);
		self.vertical_scroll.reset();
		self.horizontal_scroll.reset();
		self.selection = Selection::Single(0);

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

		let reset = self.current.path != path
			|| self.current.is_stage != is_stage
			|| self.current.diff_type != diff_type;
		// A line number in a new revision can identify unrelated content.
		self.edit_guard.painted.set(false);
		self.edit_guard.reselect = !reset
			&& !self.is_immutable
			&& (self.edit_guard.reselect
				|| self.has_selected_change_lines());
		let old = self.selection.get_end();
		self.reset_search();
		self.search_open.set(false);
		self.model.load(Arc::clone(&diff));
		self.current = Current {
			path,
			is_stage,
			diff_type,
		};
		self.diff = Some(diff);
		self.last_effective_sbs.set(self.effective_sbs());
		if reset {
			self.vertical_scroll.reset();
			self.horizontal_scroll.reset();
			self.update_selection(0);
		} else {
			self.selection = Selection::Single(old);
		}
	}

	fn move_selection(&mut self, move_type: ScrollType) {
		let total = self.lines_count();
		if total == 0 {
			return;
		}
		let max = total.saturating_sub(1);
		let page =
			usize::from(self.current_size.get().1.saturating_sub(1));

		let selection = self.projected(self.effective_sbs());
		let new_start = match move_type {
			ScrollType::Down => cmp::min(
				selection.get_bottom().saturating_add(1),
				max,
			),
			ScrollType::Up => selection.get_top().saturating_sub(1),
			ScrollType::Home => 0,
			ScrollType::End => max,
			ScrollType::PageDown => cmp::min(
				selection.get_bottom().saturating_add(page),
				max,
			),
			ScrollType::PageUp => {
				selection.get_top().saturating_sub(page)
			}
		};

		self.update_selection(new_start);
	}

	fn update_selection(&mut self, new_start: usize) {
		self.edit_guard.reselect = false;
		self.selection_layout = self.layout();
		self.copy_side = Side::New;
		let total = self.lines_count();
		if total == 0 {
			self.selection = Selection::Single(0);

			return;
		}
		let max = total.saturating_sub(1);
		let target = cmp::min(max, new_start);
		self.selection = Selection::Single(target);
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
		let Some(model) = self.model.as_ref() else {
			return 0;
		};
		if self.effective_sbs() {
			model.sbs.len()
		} else {
			model.unified.len()
		}
	}

	fn max_scroll_right(&self) -> usize {
		let Some(model) = self.model.as_ref() else {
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
			self.selection = self.projected(self.effective_sbs());
			self.edit_guard.reselect = false;
			self.selection_layout = self.layout();
			self.selection.modify(direction, count - 1);
		}
	}
	fn copy_text(&self) -> Vec<&str> {
		if self.edit_guard.reselect {
			return Vec::new();
		}
		let Some(m) = self.model.as_ref() else {
			return Vec::new();
		};
		(self.selection.get_top()..=self.selection.get_bottom())
			.filter_map(|i| {
				self.source_at(i).map(|u| m.unified[u].plain.as_str())
			})
			.collect()
	}
	fn copy_selection(&self) {
		let lines_to_copy = self.copy_text();
		if lines_to_copy.is_empty() {
			return;
		}
		let copied_count = lines_to_copy.len();
		match crate::clipboard::copy_string(&lines_to_copy.join("\n"))
		{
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

	fn queue_patch(&self, edit: PatchEdit) {
		self.queue.push(InternalEvent::RepoOperation(
			RepoOperation::Patch(self.current.path.clone(), edit),
		));
	}

	fn reset_hunk(&self) {
		if let Some(diff) = &self.diff {
			if let Some(hunk) = self.selected_hunk() {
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

	fn change_at(&self, i: usize) -> Option<DiffLinePosition> {
		let model = self.model.as_ref()?;
		if self.paired_selection() {
			return model.change(i);
		}
		let row = model.unified.get(i)?;
		(matches!(
			row.line_type,
			DiffLineType::Add | DiffLineType::Delete
		) && row.position != DiffLinePosition::default())
		.then_some(row.position)
	}

	// Preserve the layout where selection began. In unified mode an
	// independent deletion or addition is simply a one-sided edit.
	fn line_edit(&self) -> Option<PairedEdit> {
		if !self.has_selected_change_lines() {
			return None;
		}
		let model = self.model.as_ref()?;
		let len = if self.paired_selection() {
			model.sbs.len()
		} else {
			model.unified.len()
		};
		let rows = (0..len)
			.filter_map(|i| {
				self.change_at(i)
					.map(|p| (p, self.selection.contains(i)))
			})
			.collect();
		Some(PairedEdit {
			diff: Arc::clone(self.diff.as_ref()?),
			options: self.options.borrow().diff_options(),
			rows,
		})
	}

	fn reset_lines(&self) {
		if let Some(edit) = self.line_edit() {
			self.queue.push(InternalEvent::ConfirmAction(
				Action::ResetLines(self.current.path.clone(), edit),
			));
		}
	}

	fn stage_lines(&self) {
		if let Some(edit) = self.line_edit() {
			self.queue_patch(if self.is_stage() {
				PatchEdit::UnstageLines(edit)
			} else {
				PatchEdit::StageLines(edit)
			});
		}
	}

	fn positions(
		&self,
	) -> impl Iterator<Item = DiffLinePosition> + '_ {
		(self.selection.get_top()..=self.selection.get_bottom())
			.filter_map(|i| self.change_at(i))
	}

	fn has_selected_change_lines(&self) -> bool {
		self.positions().next().is_some()
	}

	#[cfg(test)]
	fn selected_lines(&self) -> Vec<DiffLinePosition> {
		self.positions()
			.flat_map(|p| {
				[
					p.old_lineno.map(|n| DiffLinePosition {
						old_lineno: Some(n),
						new_lineno: None,
					}),
					p.new_lineno.map(|n| DiffLinePosition {
						old_lineno: None,
						new_lineno: Some(n),
					}),
				]
				.into_iter()
				.flatten()
			})
			.collect()
	}
	fn current_line_number(&self) -> Option<u32> {
		let u = self.source_at(self.selection.get_end())?;
		let row = &self.model.as_ref()?.unified[u];
		row.position.new_lineno.or(row.position.old_lineno)
	}

	fn reset_untracked(&self) {
		self.queue.push(InternalEvent::ConfirmAction(Action::Reset(
			ResetItem {
				path: self.current.path.clone(),
			},
		)));
	}

	fn stage_unstage_hunk(&self) {
		let (Some(diff), Some(index)) =
			(&self.diff, self.selected_hunk())
		else {
			return;
		};
		if diff.untracked && !self.is_stage() {
			self.queue.push(InternalEvent::RepoOperation(
				RepoOperation::Stage {
					path: self.current.path.clone().into(),
					removed: false,
					last: false,
				},
			));
		} else if let Some(hunk) = diff.hunks.get(index) {
			let options = self.options.borrow().diff_options();
			self.queue_patch(if self.is_stage() {
				PatchEdit::UnstageHunk(hunk.header_hash, options)
			} else {
				PatchEdit::StageHunk(hunk.header_hash, options)
			});
		}
	}

	fn calc_hunk_move_target(
		&self,
		direction: isize,
	) -> Option<usize> {
		let diff = self.diff.as_ref()?;
		if diff.hunks.is_empty() {
			return None;
		}
		let max = diff.hunks.len() - 1;
		let target_index = self.selected_hunk().map_or(0, |i| {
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
		let Some(model) = self.model.as_ref() else {
			return;
		};
		let Some(hunk_index) = self.calc_hunk_move_target(direction)
		else {
			return;
		};
		if self.selected_hunk() == Some(hunk_index) {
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
		self.update_selection(start);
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
		self.diff_mode = mode;
		self.sync_layout_transition();
	}

	fn edit_commands(&self, out: &mut Vec<CommandInfo>) {
		if !self.is_immutable {
			let has_hunk = !self.edit_guard.reselect
				&& self.selected_hunk().is_some();
			let has_selected_changes = self.focused()
				&& !self.edit_guard.reselect
				&& self.has_selected_change_lines();
			let is_untracked =
				self.diff.as_ref().is_some_and(|d| d.untracked);
			out.push(CommandInfo::new(
				strings::commands::diff_hunk_remove(&self.key_config),
				has_hunk,
				self.focused() && self.is_stage(),
			));
			out.push(CommandInfo::new(
				strings::commands::diff_hunk_add(&self.key_config),
				has_hunk,
				self.focused() && !self.is_stage(),
			));
			out.push(CommandInfo::new(
				strings::commands::diff_hunk_revert(&self.key_config),
				has_hunk,
				self.focused() && !self.is_stage(),
			));
			out.push(CommandInfo::new(
				strings::commands::diff_lines_revert(
					&self.key_config,
				),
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
		self.sync_layout_transition();
		let clamped_sel_end = self
			.projected(sbs)
			.get_end()
			.min(lines_count.saturating_sub(1));
		let effective_selected_hunk = self.selected_hunk();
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
				self.selected_hunk().map_or_else(String::new, |s| {
					format!(" [{}/{}]", s + 1, diff.hunks.len())
				})
			});

		let line_stats =
			self.model.as_ref().map_or_else(String::new, |m| {
				if m.added == 0 && m.deleted == 0 {
					String::new()
				} else {
					format!(" (+{} -{})", m.added, m.deleted)
				}
			});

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
				" [{} {}/{}]",
				self.search_query,
				self.search_cursor + 1,
				self.search_matches.len()
			)
		};

		let side_tag = if self.edit_guard.reselect && self.focused() {
			tr(" [changed, reselect]", " [内容已变，请重新选择]")
		} else if sbs
			&& self.focused()
			&& self.has_selected_change_lines()
		{
			let old = self
				.source_at(self.selection.get_end())
				.and_then(|u| self.model.as_ref()?.unified.get(u))
				.is_some_and(|r| r.line_type == DiffLineType::Delete);
			let pair = self.paired_selection()
				&& !self.is_immutable
				&& self
					.change_at(self.selection.get_end())
					.is_some_and(|p| {
						p.old_lineno.is_some()
							&& p.new_lineno.is_some()
					});
			match (old, pair) {
				(true, true) => tr(
					" [copy L · edit pair]",
					" [复制左栏 · 成对编辑]",
				),
				(false, true) => tr(
					" [copy R · edit pair]",
					" [复制右栏 · 成对编辑]",
				),
				(true, false) => tr(" [L]", " [左]"),
				(false, false) => tr(" [R]", " [右]"),
			}
		} else {
			""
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
				"{focus_dot}{base_title}{side_tag}: {path_disp}{file_pos_info}{line_stats}{hunk_info}{mode_tag}{search_info}"
			)
		};

		let lines: Vec<Line<'_>> = if self.pending
			|| (self.diff.is_some() && self.model.as_ref().is_none())
		{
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
		} else if self.diff.is_none() && self.current.path.is_empty()
		{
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
			} else if let Some(model) = self.model.as_ref() {
				let scroll = self.vertical_scroll.get_top();
				let scrolled_right =
					self.horizontal_scroll.get_right();
				let vis_end = scroll
					.saturating_add(usize::from(inner_h))
					.min(lines_count);
				self.model.decorate(
					&self.current.path,
					&self.theme,
					scroll..vis_end,
					sbs,
				);
				self.edit_guard
					.painted
					.set(inner_w > 0 && scroll < vis_end);
				let mut out = Vec::with_capacity(
					vis_end.saturating_sub(scroll),
				);
				self.theme.with(|theme| {
					for row_idx in scroll..vis_end {
						let selected =
							self.selected_cells(model, row_idx, sbs);
						let hunk_idx = self.hunk_at_row(row_idx);
						let hunk_selected = self.focused()
							&& effective_selected_hunk
								.is_some_and(|h| hunk_idx == Some(h));
						let search =
							self.row_search(model, row_idx, sbs);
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
								selected.0,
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
		write_lines(f.buffer_mut(), inner, &lines);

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
			self.calc_hunk_move_target(1) != self.selected_hunk(),
			self.focused(),
		));
		out.push(CommandInfo::new(
			strings::commands::diff_hunk_prev(&self.key_config),
			self.calc_hunk_move_target(-1) != self.selected_hunk(),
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

		self.edit_commands(out);

		out.push(CommandInfo::new(
			strings::commands::external_diff(&self.key_config),
			self.allow_external_diff && !self.current.path.is_empty(),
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
			strings::commands::search_content(&self.key_config),
			self.lines_count() > 0,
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
				let keys = &self.key_config.keys;
				if !self.is_immutable
					&& (!self.edit_guard.painted.get()
						|| self.edit_guard.reselect)
					&& [
						keys.stage_unstage_item,
						keys.status_reset_item,
						keys.diff_stage_lines,
						keys.diff_reset_lines,
					]
					.into_iter()
					.any(|k| key_match(e, k))
				{
					return Ok(EventState::Consumed);
				}
				return if self.allow_external_diff
					&& !self.current.path.is_empty()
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
					self.stage_unstage_hunk();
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
				} else if key_match(e, self.key_config.keys.file_find)
					&& self.lines_count() > 0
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

	pub(super) fn sample_file_diff() -> FileDiff {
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
			..FileDiff::default()
		}
	}

	#[test]
	fn diff_mode_serde_preserves_legacy_delta_alias() {
		let mode: DiffMode =
			ron::from_str("DeltaSideBySide").unwrap();
		assert_eq!(mode, DiffMode::SideBySide);
		let unified: DiffMode = ron::from_str("Unified").unwrap();
		assert_eq!(unified, DiffMode::Unified);
	}

	#[test]
	fn diff_search_uses_f_without_a_slash_alias() -> Result<()> {
		use crossterm::event::KeyEvent;
		let env = Environment::test_env();
		let mut diff = DiffComponent::new(&env, false);
		diff.focus(true);
		diff.update(
			"src/lib.rs".into(),
			false,
			Arc::new(sample_file_diff()),
			DiffType::WorkDir,
		);
		let key = |ch| {
			Event::Key(KeyEvent::new(
				KeyCode::Char(ch),
				KeyModifiers::NONE,
			))
		};
		assert!(!diff.event(&key('/'))?.is_consumed());
		assert!(diff.event(&key('f'))?.is_consumed());
		assert!(diff.search_open.get());
		Ok(())
	}

	#[test]
	fn native_side_by_side_supports_selection_line_numbers_and_goto()
	{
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
		terminal.draw(|f| diff.draw(f, f.area()).unwrap()).unwrap();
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
	fn preview_wheel_scrolls_immediately_and_click_uses_visible_offset(
	) {
		let mut diff =
			DiffComponent::new(&Environment::test_env(), true);
		diff.update(
			"file".into(),
			false,
			Arc::new(sample_file_diff()),
			DiffType::WorkDir,
		);
		let mut terminal =
			Terminal::new(TestBackend::new(120, 4)).unwrap();
		terminal.draw(|f| diff.draw(f, f.area()).unwrap()).unwrap();
		diff.scroll_mouse(true);
		terminal.draw(|f| diff.draw(f, f.area()).unwrap()).unwrap();
		let top = diff.vertical_scroll.get_top();
		assert!(top > 0);
		let click = |diff: &mut DiffComponent, row| {
			let Event::Mouse(mouse) = crate::ui::mouse_event(
				crossterm::event::MouseEventKind::Down(
					crossterm::event::MouseButton::Left,
				),
				6,
				row,
			) else {
				unreachable!()
			};
			diff.click(Rect::new(0, 0, 120, 4), mouse);
		};
		click(&mut diff, 1);
		assert_eq!(diff.selection.get_end(), top);
		click(&mut diff, 3);
		assert_eq!(diff.selection.get_end(), top);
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
