use super::utils::logitems::{ItemBatch, LogEntry};
use crate::{
	app::Environment,
	components::{
		CommandBlocking, CommandInfo, Component, DrawableComponent,
		EventState, ScrollType,
	},
	keys::{key_match, SharedKeyConfig},
	queue::{InternalEvent, Queue},
	strings::{self, symbol},
	ui::style::SharedTheme,
	ui::{calc_scroll_top, draw_scrollbar, Orientation},
};
use anyhow::Result;
use asyncgit::sync::{
	self, BranchDetails, BranchInfo, CommitId, RepoPathRef, Tags,
};
use chrono::{DateTime, Local};
use crossterm::event::Event;
use indexmap::IndexSet;
use itertools::Itertools;
use ratatui::{
	layout::{Alignment, Rect},
	text::{Line, Span},
	widgets::{Block, BorderType, Borders, Paragraph},
	Frame,
};
use std::{
	borrow::Cow, cell::Cell, cmp, collections::BTreeMap, rc::Rc,
	time::Instant,
};
use unicode_width::UnicodeWidthStr;

const ELEMENTS_PER_LINE: usize = 9;
const SLICE_SIZE: usize = 1200;

///
pub struct CommitList {
	repo: RepoPathRef,
	title: Box<str>,
	selection: usize,
	highlighted_selection: Option<usize>,
	items: ItemBatch,
	highlights: Option<Rc<IndexSet<CommitId>>>,
	all_commits: IndexSet<CommitId>,
	filter: Option<Rc<IndexSet<CommitId>>>,
	commits: IndexSet<CommitId>,
	/// The marked commits.
	/// `self.marked[].0` holds the commit index into `self.items.items` - used for ordering the list.
	/// `self.marked[].1` is the commit id of the marked commit.
	marked: Vec<(usize, CommitId)>,
	scroll_state: (Instant, f32),
	tags: Option<Tags>,
	local_branches: BTreeMap<CommitId, Vec<BranchInfo>>,
	remote_branches: BTreeMap<CommitId, Vec<BranchInfo>>,
	highlight_positions: Vec<usize>,
	current_size: Cell<Option<(u16, u16)>>,
	area: Cell<Rect>,
	scroll_top: Cell<usize>,
	/// When set, the next draw centers the selection in the viewport
	/// instead of just scrolling it into view. Used by highlight jumps
	/// (ctrl+n/p) so the target commit lands mid-screen.
	center_next_scroll: Cell<bool>,
	theme: SharedTheme,
	queue: Queue,
	key_config: SharedKeyConfig,
	empty_hint: String,
}

impl CommitList {
	///
	pub fn new(env: &Environment, title: &str) -> Self {
		Self {
			repo: env.repo.clone(),
			items: ItemBatch::default(),
			marked: Vec::with_capacity(2),
			selection: 0,
			highlighted_selection: None,
			commits: IndexSet::new(),
			all_commits: IndexSet::new(),
			filter: None,
			highlights: None,
			scroll_state: (Instant::now(), 0_f32),
			tags: None,
			local_branches: BTreeMap::default(),
			remote_branches: BTreeMap::default(),
			highlight_positions: Vec::new(),
			current_size: Cell::new(None),
			area: Cell::new(Rect::default()),
			scroll_top: Cell::new(0),
			center_next_scroll: Cell::new(false),
			theme: env.theme.clone(),
			queue: env.queue.clone(),
			key_config: env.key_config.clone(),
			title: title.into(),
			empty_hint: crate::i18n::tr("No commits", "暂无提交")
				.to_owned(),
		}
	}

	pub fn set_title(&mut self, title: impl Into<Box<str>>) {
		self.title = title.into();
	}

	pub fn set_empty_hint(&mut self, hint: impl Into<String>) {
		self.empty_hint = hint.into();
	}

	pub fn len(&self) -> usize {
		self.commits.len()
	}

	///
	pub const fn tags(&self) -> Option<&Tags> {
		self.tags.as_ref()
	}

	///
	pub fn clear(&mut self) {
		self.items.clear();
		self.commits.clear();
		self.all_commits.clear();
		self.highlight_positions.clear();
	}

	/// Start browsing a different history with no previous selection or marks.
	pub fn reset_history(&mut self, title: String) {
		self.clear();
		self.items = ItemBatch::default();
		self.title = title.into_boxed_str();
		self.selection = 0;
		self.highlights = None;
		self.highlight_positions.clear();
		self.filter = None;
		self.highlighted_selection = None;
		self.clear_marked();
		self.scroll_top.set(0);
		self.center_next_scroll.set(false);
		self.scroll_state = (Instant::now(), 0_f32);
	}

	///
	pub fn copy_items(&self) -> Vec<CommitId> {
		self.all_commits.iter().copied().collect_vec()
	}

	///
	pub fn set_tags(&mut self, tags: Tags) {
		self.tags = Some(tags);
	}

	///
	pub fn selected_entry(&self) -> Option<&LogEntry> {
		self.items.iter().nth(
			self.selection.saturating_sub(self.items.index_offset()),
		)
	}

	///
	pub const fn marked_count(&self) -> usize {
		self.marked.len()
	}

	///
	pub fn clear_marked(&mut self) {
		self.marked.clear();
	}

	///
	pub fn marked_commits(&self) -> Vec<CommitId> {
		let (_, commits): (Vec<_>, Vec<CommitId>) =
			self.marked.iter().copied().unzip();

		commits
	}

	/// Build string of marked or selected (if none are marked) commit ids
	fn concat_selected_commit_ids(&self) -> Option<String> {
		match self.marked.as_slice() {
			[] => self
				.items
				.iter()
				.nth(
					self.selection
						.saturating_sub(self.items.index_offset()),
				)
				.map(|e| e.id.to_string()),
			marked => Some(
				marked
					.iter()
					.map(|(_idx, commit)| commit.to_string())
					.join(" "),
			),
		}
	}

	/// Copy currently marked or selected (if none are marked) commit ids
	/// to clipboard
	pub fn copy_commit_hash(&self) -> Result<()> {
		if let Some(yank) = self.concat_selected_commit_ids() {
			crate::clipboard::copy_string(&yank)?;
			self.queue.push(InternalEvent::ShowInfoLabeledMsg(
				strings::popup_success_copy().to_string(),
				strings::copy_success(&yank),
			));
		}
		Ok(())
	}

	///
	pub fn checkout(&self) {
		if let Some(commit_hash) =
			self.selected_entry().map(|entry| entry.id)
		{
			self.queue.push(InternalEvent::RepoOperation(
				crate::repo_operation::RepoOperation::CheckoutCommit(
					commit_hash,
				),
			));
		}
	}

	///
	pub fn set_local_branches(
		&mut self,
		local_branches: Vec<BranchInfo>,
	) {
		self.local_branches.clear();

		for local_branch in local_branches {
			self.local_branches
				.entry(local_branch.top_commit)
				.or_default()
				.push(local_branch);
		}
	}

	///
	pub fn set_remote_branches(
		&mut self,
		remote_branches: Vec<BranchInfo>,
	) {
		self.remote_branches.clear();

		for remote_branch in remote_branches {
			self.remote_branches
				.entry(remote_branch.top_commit)
				.or_default()
				.push(remote_branch);
		}
	}

	///
	pub fn set_commits(&mut self, commits: IndexSet<CommitId>) {
		if commits != self.all_commits {
			self.items.clear();
			self.all_commits = commits;
			self.rebuild_visible_commits();
			self.fetch_commits(false);
		}
	}

	///
	pub fn refresh_extend_data(&mut self, commits: Vec<CommitId>) {
		let new_commits = !commits.is_empty();
		self.all_commits.extend(commits.iter().copied());
		self.commits.extend(commits.into_iter().filter(|id| {
			self.filter
				.as_ref()
				.is_none_or(|filter| filter.contains(id))
		}));
		if new_commits && self.highlights.is_some() {
			self.rebuild_highlight_positions();
		}

		let selection = self.selection();
		let selection_max = self.selection_max();

		if self.needs_data(selection, selection_max) || new_commits {
			self.fetch_commits(false);
		}
	}

	fn rebuild_highlight_positions(&mut self) {
		self.highlight_positions.clear();
		if let Some(highlights) = &self.highlights {
			self.highlight_positions.reserve(highlights.len());
			for id in highlights.iter() {
				if let Some(pos) = self.commits.get_index_of(id) {
					self.highlight_positions.push(pos);
				}
			}
			self.highlight_positions.sort_unstable();
		}
	}

	/// Limit the visible rows to the matching commits, keeping the full
	/// history available for another search and for restoring the list.
	pub fn set_filter(
		&mut self,
		filter: Option<Rc<IndexSet<CommitId>>>,
	) {
		if self.filter.is_none() && filter.is_none() {
			return;
		}
		self.filter = filter;
		self.rebuild_visible_commits();
		self.clear_marked();
		self.items.clear();
		self.fetch_commits(true);
	}

	fn rebuild_visible_commits(&mut self) {
		let selected =
			self.commits.get_index(self.selection).copied();
		self.commits = self
			.all_commits
			.iter()
			.filter(|id| {
				self.filter
					.as_ref()
					.is_none_or(|filter| filter.contains(*id))
			})
			.copied()
			.collect();
		self.selection = selected
			.and_then(|id| self.commits.get_index_of(&id))
			.unwrap_or(0);
		self.scroll_top.set(0);
		self.rebuild_highlight_positions();
		self.set_highlighted_selection_index();
	}

	///
	pub fn set_highlighting(
		&mut self,
		highlighting: Option<Rc<IndexSet<CommitId>>>,
	) {
		//note: set highlights to none if there is no highlight
		self.highlights = if highlighting
			.as_ref()
			.is_some_and(|set| set.is_empty())
		{
			None
		} else {
			highlighting
		};

		self.rebuild_highlight_positions();
		self.select_next_highlight();
		self.set_highlighted_selection_index();
		self.fetch_commits(true);
	}

	///
	pub fn select_commit(&mut self, id: CommitId) -> Result<()> {
		let index = self.commits.get_index_of(&id);

		if let Some(index) = index {
			self.selection = index;
			self.set_highlighted_selection_index();
			Ok(())
		} else {
			anyhow::bail!("Could not select commit. It might not be loaded yet or it might be on a different branch.");
		}
	}

	///
	pub fn highlighted_selection_info(&self) -> (usize, usize) {
		let amount = self
			.highlights
			.as_ref()
			.map(|highlights| highlights.len())
			.unwrap_or_default();
		(self.highlighted_selection.unwrap_or_default(), amount)
	}

	/// Display position of the current selection within the highlights,
	/// for the search status line: the number of highlights at or before
	/// the current selection. Ranges from 0 (before the first highlight)
	/// to the total highlight count (on the last highlight).
	pub fn highlighted_selection_display(&self) -> usize {
		if self.highlights.is_none() {
			return 0;
		}
		self.highlight_positions
			.partition_point(|&p| p <= self.selection)
	}

	fn set_highlighted_selection_index(&mut self) {
		self.highlighted_selection =
			self.highlights.as_ref().and_then(|highlights| {
				let selected =
					self.commits.get_index(self.selection)?;
				highlights.get_index_of(selected)
			});
	}

	const fn selection(&self) -> usize {
		self.selection
	}

	/// will return view size or None before the first render
	const fn current_size(&self) -> Option<(u16, u16)> {
		self.current_size.get()
	}

	fn selection_max(&self) -> usize {
		self.commits.len().saturating_sub(1)
	}

	fn selected_entry_marked(&self) -> bool {
		self.selected_entry()
			.and_then(|e| self.is_marked(&e.id))
			.unwrap_or_default()
	}

	pub fn scroll_mouse(&mut self, down: bool) -> Result<bool> {
		let mut changed = false;
		for _ in 0..3 {
			changed |= self.move_selection(if down {
				ScrollType::Down
			} else {
				ScrollType::Up
			})?;
		}
		Ok(changed)
	}

	/// Select the commit rendered at terminal `row` (for mouse clicks).
	/// Returns `true` when the selection changed.
	pub fn select_at_row(&mut self, row: u16) -> bool {
		let area = self.area.get();
		if area.height <= 2 || self.commits.is_empty() {
			return false;
		}
		let inner_top = area.y.saturating_add(1);
		let inner_bottom = area.bottom().saturating_sub(1);
		if row < inner_top || row >= inner_bottom {
			return false;
		}
		let relative =
			self.scroll_top.get() + usize::from(row - inner_top);
		let target = self.items.index_offset().saturating_add(relative);
		if target >= self.commits.len() {
			return false;
		}
		let changed = target != self.selection;
		self.selection = target;
		self.set_highlighted_selection_index();
		changed
	}

	fn move_selection(&mut self, scroll: ScrollType) -> Result<bool> {
		let needs_update = if self.items.highlighting() {
			self.move_selection_highlighting(scroll)?
		} else {
			self.move_selection_normal(scroll)?
		};

		Ok(needs_update)
	}

	fn move_selection_highlighting(
		&mut self,
		scroll: ScrollType,
	) -> Result<bool> {
		let (_, selection_max) = self.highlighted_selection_info();

		if selection_max == 0 {
			return Ok(false);
		}

		let positions = &self.highlight_positions;
		if positions.is_empty() {
			return Ok(false);
		}
		let last = positions.len().saturating_sub(1);
		let cur_pos = self.selection;

		let new_index = match scroll {
			ScrollType::Up => {
				let p = positions.partition_point(|&pos| pos < cur_pos);
				p.checked_sub(1).unwrap_or(last)
			}
			ScrollType::Down => {
				let p =
					positions.partition_point(|&pos| pos <= cur_pos);
				if p < positions.len() { p } else { 0 }
			}
			ScrollType::Home => 0,
			ScrollType::End => last,
			_ => return Ok(false),
		};

		let target_pos = positions[new_index];
		// Skip if the target is the highlight we're already on.
		if target_pos == cur_pos {
			return Ok(false);
		}

		let new_selected_commit =
			self.commits.get_index(target_pos).copied();

		if let Some(c) = new_selected_commit {
			self.select_commit(c)?;
			self.center_next_scroll.set(true);
			return Ok(true);
		}

		Ok(false)
	}

	fn move_selection_normal(
		&mut self,
		scroll: ScrollType,
	) -> Result<bool> {
		self.update_scroll_speed();

		#[allow(clippy::cast_possible_truncation)]
		let speed_int = usize::try_from(self.scroll_state.1 as i64)?.max(1);

		let page_offset = usize::from(
			self.current_size.get().unwrap_or_default().1,
		)
		.saturating_sub(1);

		let new_selection = match scroll {
			ScrollType::Up => {
				self.selection.saturating_sub(speed_int)
			}
			ScrollType::Down => {
				self.selection.saturating_add(speed_int)
			}
			ScrollType::PageUp => {
				self.selection.saturating_sub(page_offset)
			}
			ScrollType::PageDown => {
				self.selection.saturating_add(page_offset)
			}
			ScrollType::Home => 0,
			ScrollType::End => self.selection_max(),
		};

		let new_selection =
			cmp::min(new_selection, self.selection_max());
		let needs_update = new_selection != self.selection;

		self.selection = new_selection;
		self.set_highlighted_selection_index();

		Ok(needs_update)
	}

	fn mark(&mut self) {
		if let Some(e) = self.selected_entry() {
			let id = e.id;
			let selected = self
				.selection
				.saturating_sub(self.items.index_offset());
			if self.is_marked(&id).unwrap_or_default() {
				self.marked.retain(|marked| marked.1 != id);
			} else {
				self.marked.push((selected, id));

				self.marked.sort_unstable_by(|first, second| {
					first.0.cmp(&second.0)
				});
			}
		}
	}

	fn update_scroll_speed(&mut self) {
		const REPEATED_SCROLL_THRESHOLD_MILLIS: u128 = 300;
		const SCROLL_SPEED_START: f32 = 0.1_f32;
		const SCROLL_SPEED_MAX: f32 = 10_f32;
		const SCROLL_SPEED_MULTIPLIER: f32 = 1.05_f32;

		let now = Instant::now();

		let since_last_scroll =
			now.duration_since(self.scroll_state.0);

		self.scroll_state.0 = now;

		let speed = if since_last_scroll.as_millis()
			< REPEATED_SCROLL_THRESHOLD_MILLIS
		{
			self.scroll_state.1 * SCROLL_SPEED_MULTIPLIER
		} else {
			SCROLL_SPEED_START
		};

		self.scroll_state.1 = speed.min(SCROLL_SPEED_MAX);
	}

	fn is_marked(&self, id: &CommitId) -> Option<bool> {
		if self.marked.is_empty() {
			None
		} else {
			let found =
				self.marked.iter().any(|entry| entry.1 == *id);
			Some(found)
		}
	}

	#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
	fn get_entry_to_add<'a>(
		&self,
		e: &'a LogEntry,
		selected: bool,
		tags: Option<String>,
		local_branches: Option<String>,
		remote_branches: Option<String>,
		theme: &SharedTheme,
		width: usize,
		now: DateTime<Local>,
		marked: Option<bool>,
	) -> Line<'a> {
		let mut txt: Vec<Span> = Vec::with_capacity(
			ELEMENTS_PER_LINE + if marked.is_some() { 2 } else { 0 },
		);

		let normal = !self.items.highlighting()
			|| (self.items.highlighting() && e.highlighted);

		let splitter_txt = Cow::from(symbol::EMPTY_SPACE);
		let splitter = Span::styled(
			splitter_txt,
			if normal {
				theme.text(true, selected)
			} else {
				theme.commit_unhighlighted(selected)
			},
		);

		// marker
		if let Some(marked) = marked {
			txt.push(Span::styled(
				Cow::from(if marked {
					symbol::CHECKMARK
				} else {
					symbol::EMPTY_SPACE
				}),
				theme.log_marker(selected),
			));
			txt.push(splitter.clone());
		}

		let style_hash = if normal {
			theme.commit_hash(selected)
		} else {
			theme.commit_unhighlighted(selected)
		};
		let style_time = if normal {
			theme.commit_time(selected)
		} else {
			theme.commit_unhighlighted(selected)
		};
		let style_author = if normal {
			theme.commit_author(selected)
		} else {
			theme.commit_unhighlighted(selected)
		};
		let style_tags = if normal {
			theme.tags(selected)
		} else {
			theme.commit_unhighlighted(selected)
		};
		let style_branches = if normal {
			theme.branch(selected, true)
		} else {
			theme.commit_unhighlighted(selected)
		};
		let style_msg = if normal {
			theme.text(true, selected)
		} else {
			theme.commit_unhighlighted(selected)
		};

		// commit hash
		txt.push(Span::styled(Cow::from(&*e.hash_short), style_hash));

		txt.push(splitter.clone());

		// commit timestamp
		txt.push(Span::styled(e.time_to_string(now), style_time));

		txt.push(splitter.clone());

		// commit author (pre-aligned to AUTHOR_WIDTH in LogEntry)
		txt.push(Span::styled(
			Cow::Borrowed(&*e.author_aligned),
			style_author,
		));

		txt.push(splitter.clone());

		// commit tags / branches (budgeted so commit message stays visible)
		let refs_budget = width / 2;
		let mut refs_used = 0_usize;
		let mut push_ref_pill =
			|pill: String, style: ratatui::style::Style| {
				if refs_used >= refs_budget {
					return;
				}
				let avail =
					refs_budget.saturating_sub(refs_used).saturating_sub(1);
				let w = pill.width();
				let display = if w <= avail {
					pill
				} else if avail >= 4 {
					let mut out = String::new();
					let mut used = 0;
					for ch in pill.chars() {
						let cw = unicode_width::UnicodeWidthChar::width(ch)
							.unwrap_or(0);
						if used + cw + 1 > avail {
							break;
						}
						out.push(ch);
						used += cw;
					}
					out.push('…');
					out
				} else {
					return;
				};
				refs_used += display.width() + 1;
				txt.push(splitter.clone());
				txt.push(Span::styled(display, style));
			};

		if let Some(tags) = tags {
			push_ref_pill(tags, style_tags);
		}
		if let Some(local_branches) = local_branches {
			push_ref_pill(local_branches, style_branches);
		}
		if let Some(remote_branches) = remote_branches {
			push_ref_pill(remote_branches, style_branches);
		}

		txt.push(splitter);

		// commit msg: only pad full row width when selected (to paint selection bg)
		if selected {
			let prefix_width: usize = txt
				.iter()
				.map(|span| span.content.as_ref().width())
				.sum();
			let msg_w = e.msg.width();
			let pad = width
				.saturating_sub(prefix_width)
				.saturating_sub(msg_w);
			txt.push(Span::styled(
				Cow::Borrowed(&*e.msg),
				style_msg,
			));
			if pad > 0 {
				txt.push(Span::styled(
					" ".repeat(pad),
					style_msg,
				));
			}
		} else {
			txt.push(Span::styled(
				Cow::Borrowed(&*e.msg),
				style_msg,
			));
		}

		Line::from(txt)
	}

	fn get_text(&self, height: usize, width: usize) -> Vec<Line<'_>> {
		let selection = self.relative_selection();

		let mut txt: Vec<Line> = Vec::with_capacity(height);

		let now = Local::now();

		let any_marked = !self.marked.is_empty();

		for (idx, e) in self
			.items
			.iter()
			.skip(self.scroll_top.get())
			.take(height)
			.enumerate()
		{
			let tags =
				self.tags.as_ref().and_then(|t| t.get(&e.id)).map(
					|tags| {
						tags.iter()
							.map(|t| format!("<{}>", t.name))
							.join(" ")
					},
				);

			let local_branches =
				self.local_branches.get(&e.id).map(|local_branch| {
					local_branch
						.iter()
						.map(|local_branch| {
							format!("{{{0}}}", local_branch.name)
						})
						.join(" ")
				});

			let marked = if any_marked {
				self.is_marked(&e.id)
			} else {
				None
			};

			txt.push(self.get_entry_to_add(
				e,
				idx + self.scroll_top.get() == selection,
				tags,
				local_branches,
				self.remote_branches_string(e),
				&self.theme,
				width,
				now,
				marked,
			));
		}

		txt
	}

	fn remote_branches_string(&self, e: &LogEntry) -> Option<String> {
		let local_branches = self.local_branches.get(&e.id);
		self.remote_branches.get(&e.id).and_then(|remote_branches| {
			let filtered_branches: Vec<_> = remote_branches
				.iter()
				.filter(|remote_branch| {
					local_branches.is_none_or(|local_branch| {
						local_branch.iter().any(|local_branch| {
							let has_corresponding_local_branch =
								match &local_branch.details {
									BranchDetails::Local(details) => {
										details
											.upstream
											.as_ref()
											.is_some_and(|upstream| {
												upstream.reference
													== remote_branch
														.reference
											})
									}
									BranchDetails::Remote(_) => false,
								};

							!has_corresponding_local_branch
						})
					})
				})
				.map(|remote_branch| {
					format!("[{0}]", remote_branch.name)
				})
				.collect();

			if filtered_branches.is_empty() {
				None
			} else {
				Some(filtered_branches.join(" "))
			}
		})
	}

	fn relative_selection(&self) -> usize {
		self.selection.saturating_sub(self.items.index_offset())
	}

	fn select_next_highlight(&mut self) {
		if self.highlights.is_none() {
			return;
		}

		let old_selection = self.selection;

		let mut offset = 0;
		loop {
			let hit_upper_bound =
				old_selection + offset > self.selection_max();
			let hit_lower_bound = offset > old_selection;

			if !hit_upper_bound {
				self.selection = old_selection + offset;

				if self.selection_highlighted() {
					break;
				}
			}

			if !hit_lower_bound {
				self.selection = old_selection - offset;

				if self.selection_highlighted() {
					break;
				}
			}

			if hit_lower_bound && hit_upper_bound {
				self.selection = old_selection;
				break;
			}

			offset += 1;
		}
	}

	fn selection_highlighted(&self) -> bool {
		self.commits
			.get_index(self.selection)
			.is_some_and(|commit| {
				self.highlights.as_ref().is_some_and(|highlights| {
					highlights.contains(commit)
				})
			})
	}

	fn needs_data(&self, idx: usize, idx_max: usize) -> bool {
		self.items.needs_data(idx, idx_max)
	}

	// checks if first entry in items is the same commit as we expect
	fn is_list_in_sync(&self) -> bool {
		self.items
			.index_offset_raw()
			.and_then(|index| {
				self.items
					.iter()
					.next()
					.map(|item| item.id == self.commits[index])
			})
			.unwrap_or_default()
	}

	fn fetch_commits(&mut self, force: bool) {
		let want_min =
			self.selection().saturating_sub(SLICE_SIZE / 2);
		let commits = self.commits.len();

		let want_min = want_min.min(commits);

		let index_in_sync = self
			.items
			.index_offset_raw()
			.is_some_and(|index| want_min == index);

		if !index_in_sync || !self.is_list_in_sync() || force {
			let commits = sync::get_commits_info(
				&self.repo.borrow(),
				self.commits
					.iter()
					.skip(want_min)
					.take(SLICE_SIZE)
					.copied()
					.collect_vec()
					.as_slice(),
				self.current_size()
					.map_or(100u16, |size| size.0)
					.into(),
			);

			if let Ok(commits) = commits {
				self.items.set_items(
					want_min,
					commits,
					self.highlights.as_ref(),
				);
			}
		}
	}
}

impl DrawableComponent for CommitList {
	fn draw(&self, f: &mut Frame, area: Rect) -> Result<()> {
		self.area.set(area);
		let current_size = (
			area.width.saturating_sub(2),
			area.height.saturating_sub(2),
		);
		self.current_size.set(Some(current_size));

		let height_in_lines = current_size.1 as usize;
		let selection = self.relative_selection();
		let current_top = self.scroll_top.get();
		let in_view = current_top <= selection
			&& selection
				< current_top.saturating_add(height_in_lines);

		let new_top = if self.center_next_scroll.take() && !in_view {
			selection.saturating_sub(height_in_lines / 2)
		} else {
			calc_scroll_top(current_top, height_in_lines, selection)
		};
		self.scroll_top.set(new_top);

		let title = format!(
			"{} {}/{}",
			self.title,
			self.commits.len().saturating_sub(self.selection),
			self.commits.len(),
		);

		let lines = if self.commits.is_empty() {
			let hint = if self.filter.is_some() {
				"No matching commits"
			} else {
				self.empty_hint.as_str()
			};
			vec![Line::from(Span::styled(
				hint,
				self.theme.text(false, false),
			))]
		} else {
			self.get_text(height_in_lines, current_size.0 as usize)
		};

		f.render_widget(
			Paragraph::new(lines)
				.block(
					Block::default()
						.borders(Borders::ALL)
						.border_type(BorderType::Rounded)
						.title(Span::styled(
							title.as_str(),
							self.theme.title(true),
						))
						.border_style(self.theme.block(true)),
				)
				.alignment(Alignment::Left),
			area,
		);

		draw_scrollbar(
			f,
			area,
			&self.theme,
			self.commits.len(),
			self.selection,
			Orientation::Vertical,
		);

		Ok(())
	}
}

impl Component for CommitList {
	fn event(&mut self, ev: &Event) -> Result<EventState> {
		if let Event::Key(k) = ev {
			let selection_changed =
				if key_match(k, self.key_config.keys.move_up) {
					self.move_selection_normal(ScrollType::Up)?
				} else if key_match(k, self.key_config.keys.move_down)
				{
					self.move_selection_normal(ScrollType::Down)?
				} else if key_match(k, self.key_config.keys.popup_up)
				{
					self.move_selection(ScrollType::Up)?
				} else if key_match(
					k,
					self.key_config.keys.popup_down,
				) {
					self.move_selection(ScrollType::Down)?
				} else if key_match(k, self.key_config.keys.shift_up)
					|| key_match(k, self.key_config.keys.home)
				{
					self.move_selection_normal(ScrollType::Home)?
				} else if key_match(
					k,
					self.key_config.keys.shift_down,
				) || key_match(k, self.key_config.keys.end)
				{
					self.move_selection_normal(ScrollType::End)?
				} else if key_match(k, self.key_config.keys.page_up) {
					self.move_selection_normal(ScrollType::PageUp)?
				} else if key_match(k, self.key_config.keys.page_down)
				{
					self.move_selection_normal(ScrollType::PageDown)?
				} else if key_match(
					k,
					self.key_config.keys.log_mark_commit,
				) {
					self.mark();
					true
				} else if key_match(
					k,
					self.key_config.keys.log_checkout_commit,
				) {
					self.checkout();
					true
				} else {
					false
				};
			return Ok(selection_changed.into());
		}

		Ok(EventState::NotConsumed)
	}

	fn commands(
		&self,
		out: &mut Vec<CommandInfo>,
		_force_all: bool,
	) -> CommandBlocking {
		out.push(
			CommandInfo::new(
				strings::commands::scroll(&self.key_config),
				self.selected_entry().is_some(),
				true,
			)
			.hidden(),
		);
		out.push(CommandInfo::new(
			strings::commands::commit_list_mark(
				&self.key_config,
				self.selected_entry_marked(),
			),
			true,
			true,
		));
		CommandBlocking::PassingOn
	}
}

#[cfg(test)]
mod tests {
	use crate::components::utils::string_width_align;
	use asyncgit::sync::CommitInfo;

	use super::*;

	impl Default for CommitList {
		fn default() -> Self {
			Self {
				title: String::new().into_boxed_str(),
				selection: 0,
				highlighted_selection: Option::None,
				highlights: Option::None,
				tags: Option::None,
				items: ItemBatch::default(),
				commits: IndexSet::default(),
				all_commits: IndexSet::default(),
				filter: None,
				marked: Vec::default(),
				scroll_top: Cell::default(),
				center_next_scroll: Cell::default(),
				local_branches: BTreeMap::default(),
				remote_branches: BTreeMap::default(),
				highlight_positions: Vec::default(),
				theme: SharedTheme::default(),
				key_config: SharedKeyConfig::default(),
				scroll_state: (Instant::now(), 0.0),
				current_size: Cell::default(),
				area: Cell::default(),
				repo: RepoPathRef::new(sync::RepoPath::Path(
					std::path::PathBuf::default(),
				)),
				queue: Queue::default(),
				empty_hint: "No commits".to_owned(),
			}
		}
	}

	#[test]
	fn light_theme_selected_commit_message_uses_selection_colors() {
		use crate::ui::style::Theme;
		use ratatui::buffer::Buffer;

		let theme = Theme::default_light();
		let mut list = CommitList::default();
		list.theme.replace(theme.clone());
		list.items.set_items(
			0,
			vec![CommitInfo {
				message: "调整布局".into(),
				time: 0,
				author: "author".into(),
				id: CommitId::default(),
			}],
			None,
		);

		let mut buffer = Buffer::empty(Rect::new(0, 0, 80, 1));
		buffer.set_line(0, 0, &list.get_text(1, 80)[0], 80);
		let message = buffer
			.content
			.iter()
			.find(|cell| cell.symbol() == "调")
			.unwrap();
		assert_eq!(Some(message.fg), theme.selection_fg());
		assert_eq!(message.bg, theme.selection_bg());
	}

	#[test]
	fn test_string_width_align() {
		assert_eq!(string_width_align("123", 3), "123");
		assert_eq!(string_width_align("123", 2), "..");
		assert_eq!(string_width_align("123", 3), "123");
		assert_eq!(string_width_align("12345", 6), "12345 ");
		assert_eq!(string_width_align("1234556", 4), "12..");
	}

	#[test]
	fn test_string_width_align_unicode() {
		assert_eq!(string_width_align("äste", 3), "ä..");
		assert_eq!(
			string_width_align("wüsten äste", 10),
			"wüsten ä.."
		);
		assert_eq!(
			string_width_align("Jon Grythe Stødle", 19),
			"Jon Grythe Stødle  "
		);
	}

	/// Build a commit list with a few commits loaded
	fn build_commit_list_with_some_commits() -> CommitList {
		let mut items = ItemBatch::default();
		let basic_commit_info = CommitInfo {
			message: String::default(),
			time: 0,
			author: String::default(),
			id: CommitId::default(),
		};
		// This just creates a sequence of fake ordered ids
		// 0000000000000000000000000000000000000000
		// 0000000000000000000000000000000000000001
		// 0000000000000000000000000000000000000002
		// ...
		items.set_items(
			2, /* randomly choose an offset */
			(0..20)
				.map(|idx| CommitInfo {
					id: CommitId::from_str_unchecked(&format!(
						"{idx:040}",
					))
					.unwrap(),
					..basic_commit_info.clone()
				})
				.collect(),
			None,
		);
		CommitList {
			items,
			selection: 4, // Randomly select one commit
			..Default::default()
		}
	}

	/// Build a value for cl.marked based on indices into cl.items
	fn build_marked_from_indices(
		cl: &CommitList,
		marked_indices: &[usize],
	) -> Vec<(usize, CommitId)> {
		let offset = cl.items.index_offset();
		marked_indices
			.iter()
			.map(|idx| {
				(*idx, cl.items.iter().nth(*idx - offset).unwrap().id)
			})
			.collect()
	}

	#[test]
	fn test_copy_commit_list_empty() {
		assert_eq!(
			CommitList::default().concat_selected_commit_ids(),
			None
		);
	}

	#[test]
	fn test_copy_commit_none_marked() {
		let cl = CommitList {
			selection: 4,
			..build_commit_list_with_some_commits()
		};
		// ids from build_commit_list_with_some_commits() are
		// offset by two, so we expect commit id 2 for
		// selection = 4
		assert_eq!(
			cl.concat_selected_commit_ids(),
			Some(String::from(
				"0000000000000000000000000000000000000002"
			))
		);
	}

	#[test]
	fn test_copy_commit_one_marked() {
		let cl = build_commit_list_with_some_commits();
		let cl = CommitList {
			marked: build_marked_from_indices(&cl, &[3]),
			..cl
		};
		assert_eq!(
			cl.concat_selected_commit_ids(),
			Some(String::from(
				"0000000000000000000000000000000000000001",
			))
		);
	}

	#[test]
	fn test_copy_commit_range_marked() {
		let cl = build_commit_list_with_some_commits();
		let cl = CommitList {
			marked: build_marked_from_indices(&cl, &[4, 5, 6, 7]),
			..cl
		};
		assert_eq!(
			cl.concat_selected_commit_ids(),
			Some(String::from(concat!(
				"0000000000000000000000000000000000000002 ",
				"0000000000000000000000000000000000000003 ",
				"0000000000000000000000000000000000000004 ",
				"0000000000000000000000000000000000000005"
			)))
		);
	}

	#[test]
	fn test_copy_commit_random_marked() {
		let cl = build_commit_list_with_some_commits();
		let cl = CommitList {
			marked: build_marked_from_indices(&cl, &[4, 7]),
			..cl
		};
		assert_eq!(
			cl.concat_selected_commit_ids(),
			Some(String::from(concat!(
				"0000000000000000000000000000000000000002 ",
				"0000000000000000000000000000000000000005"
			)))
		);
	}
}
