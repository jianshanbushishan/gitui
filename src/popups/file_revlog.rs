use super::detail_mouse::DetailMouse;
use crate::{
	app::Environment,
	components::{
		event_pump, visibility_blocking, CommandBlocking,
		CommandInfo, Component, DiffComponent, DrawableComponent,
		EventState, ItemBatch, ScrollType,
	},
	keys::{key_match, SharedKeyConfig},
	options::SharedOptions,
	queue::{InternalEvent, NeedsUpdate, Queue, StackablePopupOpen},
	strings,
	ui::{
		draw_scrollbar,
		style::SharedTheme,
		Orientation, SplitPane, SplitSlot,
	},
};
use anyhow::Result;
use asyncgit::{
	sync::{
		diff_contains_file, filter_commit_by_search, CommitId,
		LogFilterSearch, LogFilterSearchOptions, RepoPathRef,
		SearchFields, SharedCommitFilterFn,
	},
	AsyncDiff, AsyncGitNotification, AsyncLog, DiffParams, DiffType,
	FetchStatus,
};
use chrono::{DateTime, Local};
use crossbeam_channel::Sender;
use crossterm::event::{Event, KeyEvent, MouseEvent, MouseEventKind};
use ratatui::{
	layout::{Alignment, Constraint, Direction, Layout, Rect},
	text::{Line, Span, Text},
	widgets::{
		Block, Borders, Cell, Clear, Paragraph, Row, Table,
		TableState,
	},
	Frame,
};
use std::sync::Arc;

use super::{BlameFileOpen, InspectCommitOpen};

fn history_filter(
	file_path: String,
	search: Option<LogFilterSearchOptions>,
) -> SharedCommitFilterFn {
	let file_filter = diff_contains_file(file_path);
	if let Some(options) = search {
		let search_checks_filenames =
			options.fields.contains(SearchFields::FILENAMES);
		let search_filter =
			filter_commit_by_search(LogFilterSearch::new(options));
		if search_checks_filenames {
			Arc::new(Box::new(move |repo, id| {
				Ok(file_filter(repo, id)? && search_filter(repo, id)?)
			}))
		} else {
			// When search only inspects cheap commit metadata (summary/body/author/hash),
			// run it before the expensive tree-to-tree file diff filter.
			Arc::new(Box::new(move |repo, id| {
				Ok(search_filter(repo, id)? && file_filter(repo, id)?)
			}))
		}
	} else {
		file_filter
	}
}

#[derive(Clone, Debug)]
pub struct FileRevOpen {
	pub file_path: String,
	pub selection: Option<usize>,
	pub is_directory: bool,
	pub search: Option<LogFilterSearchOptions>,
}

impl FileRevOpen {
	pub const fn new(file_path: String) -> Self {
		Self {
			file_path,
			selection: None,
			is_directory: false,
			search: None,
		}
	}

	pub const fn new_directory(file_path: String) -> Self {
		Self {
			file_path,
			selection: None,
			is_directory: true,
			search: None,
		}
	}
}

///
pub struct FileRevlogPopup {
	git_log: Option<AsyncLog>,
	git_diff: AsyncDiff,
	theme: SharedTheme,
	queue: Queue,
	sender: Sender<AsyncGitNotification>,
	diff: DiffComponent,
	visible: bool,
	repo_path: RepoPathRef,
	open_request: Option<FileRevOpen>,
	search_options: Option<LogFilterSearchOptions>,
	table_state: std::cell::Cell<TableState>,
	items: ItemBatch,
	count_total: usize,
	key_config: SharedKeyConfig,
	options: SharedOptions,
	current_width: std::cell::Cell<usize>,
	current_height: std::cell::Cell<usize>,
	split: SplitPane,
	clicks: crate::ui::DoubleClick,
}

impl FileRevlogPopup {
	///
	pub fn new(env: &Environment) -> Self {
		Self {
			theme: env.theme.clone(),
			queue: env.queue.clone(),
			sender: env.sender_git.clone(),
			diff: DiffComponent::new(env, true),
			git_log: None,
			git_diff: AsyncDiff::new(
				env.repo.borrow().clone(),
				&env.sender_git,
			),
			visible: false,
			repo_path: env.repo.clone(),
			open_request: None,
			search_options: None,
			table_state: std::cell::Cell::new(TableState::default()),
			items: ItemBatch::new(env.sender_app.clone()),
			count_total: 0,
			key_config: env.key_config.clone(),
			current_width: std::cell::Cell::new(0),
			current_height: std::cell::Cell::new(0),
			options: env.options.clone(),
			split: SplitPane::new(SplitSlot::Detail),
			clicks: crate::ui::DoubleClick::default(),
		}
	}

	fn components_mut(&mut self) -> Vec<&mut dyn Component> {
		vec![&mut self.diff]
	}

	///
	pub fn open(&mut self, open_request: FileRevOpen) -> Result<()> {
		self.open_request = Some(open_request.clone());
		self.search_options.clone_from(&open_request.search);
		self.reset_log(
			open_request.search,
			open_request.selection.unwrap_or(0),
		);

		self.show()?;

		self.diff.focus(false);

		self.update()?;

		Ok(())
	}

	/// Search only commits that changed the file or directory being viewed.
	pub fn search(
		&mut self,
		options: LogFilterSearchOptions,
	) -> Result<()> {
		if self.open_request.is_some() && self.visible {
			self.reset_log(Some(options.clone()), 0);
			self.search_options = Some(options);
			self.update()?;
		}
		Ok(())
	}

	fn reset_log(
		&mut self,
		search: Option<LogFilterSearchOptions>,
		selection: usize,
	) {
		let Some(open_request) = &self.open_request else {
			return;
		};
		let filter =
			history_filter(open_request.file_path.clone(), search);

		self.git_log = Some(AsyncLog::new(
			self.repo_path.borrow().clone(),
			&self.sender,
			Some(filter),
		));

		self.clicks.reset();
		self.items.clear();
		self.count_total = 0;
		self.set_selection(selection);
		self.diff.clear(false);
	}

	///
	pub fn any_work_pending(&self) -> bool {
		self.visible
			&& (self.git_diff.is_pending()
				|| self.items.loading()
				|| self
					.git_log
					.as_ref()
					.is_some_and(AsyncLog::is_pending))
	}

	pub fn finish_loading_rows(&mut self) {
		self.items.finish_loading(&self.repo_path.borrow());
	}

	///
	pub fn update(&mut self) -> Result<()> {
		if let Some(ref mut git_log) = self.git_log {
			if git_log.fetch()? == FetchStatus::Started {
				self.items.clear();
			}

			self.fetch_commits_if_needed()?;
			self.update_diff()?;
		}

		Ok(())
	}

	///
	pub fn update_git(
		&mut self,
		event: AsyncGitNotification,
	) -> Result<()> {
		if self.visible {
			match event {
				AsyncGitNotification::Log => {
					self.fetch_commits_if_needed()?;
					self.update_diff()?;
				}
				AsyncGitNotification::Diff => self.update_diff()?,
				_ => (),
			}
		}

		Ok(())
	}

	pub fn update_diff(&mut self) -> Result<()> {
		if self
			.open_request
			.as_ref()
			.is_some_and(|request| request.is_directory)
		{
			return Ok(());
		}
		if self.is_visible() {
			if let Some(commit_id) = self.selected_commit() {
				if let Some(open_request) = &self.open_request {
					let diff_params = DiffParams {
						path: open_request.file_path.clone(),
						diff_type: DiffType::Commit(commit_id),
						options: self.options.borrow().diff_options(),
					};

					if let Some((params, last)) =
						self.git_diff.last_arc()?
					{
						if params == diff_params {
							self.diff.update(
								open_request.file_path.clone(),
								false,
								last,
								diff_params.diff_type,
							);

							return Ok(());
						}
					}

					let diff_type = diff_params.diff_type.clone();
					if let Some(diff) =
						self.git_diff.request_arc(diff_params)?
					{
						self.diff.update(
							open_request.file_path.clone(),
							false,
							diff,
							diff_type,
						);
					} else {
						self.diff.clear(true);
					}

					return Ok(());
				}
			}

			self.git_diff.cancel()?;
			self.diff.clear(false);
		}

		Ok(())
	}

	/// Apply a diff mode changed through the options popup.
	pub fn sync_diff_mode(&mut self) {
		self.diff.sync_diff_mode();
	}

	pub fn content_search_selected(
		&mut self,
		query: &str,
		line: usize,
		matching_lines: &[usize],
	) {
		self.diff.content_search_selected(
			query,
			line,
			matching_lines,
		);
	}

	pub fn goto_line(&mut self, line: usize) {
		self.diff
			.goto_line(u32::try_from(line).unwrap_or(u32::MAX));
	}

	pub fn refresh_theme(&self) {
		self.diff.rebuild_model();
	}

	fn selected_commit(&self) -> Option<CommitId> {
		let table_state = self.table_state.take();

		let commit_id = table_state.selected().and_then(|selected| {
			let local =
				selected.checked_sub(self.items.index_offset())?;
			self.items.iter().nth(local).map(|entry| entry.id)
		});

		self.table_state.set(table_state);

		commit_id
	}

	fn can_focus_diff(&self) -> bool {
		self.selected_commit().is_some()
			&& self
				.open_request
				.as_ref()
				.is_some_and(|request| !request.is_directory)
	}

	fn open_external_diff(&self) {
		if !self.can_focus_diff() {
			return;
		}
		if let (Some(request), Some(commit_id)) =
			(&self.open_request, self.selected_commit())
		{
			self.queue.push(InternalEvent::OpenExternalDiff(
				request.file_path.clone(),
				DiffType::Commit(commit_id),
			));
		}
	}

	fn get_title(&self) -> String {
		let selected = {
			let table = self.table_state.take();
			let res = table.selected().unwrap_or_default();
			self.table_state.set(table);
			res
		};
		let revisions = self.get_revisions_count();

		self.open_request.as_ref().map_or_else(
			|| "<no history available>".into(),
			|open_request| {
				// `selected` is a 0-based index into the commit list;
				// show it 1-based so the title reads (1/total) at the
				// first revision and (total/total) at the last.
				let position = if revisions == 0 {
					0
				} else {
					selected.saturating_add(1).min(revisions)
				};
				strings::file_log_title(
					&open_request.file_path,
					position,
					revisions,
				)
			},
		)
	}

	fn search_panel_content(&self) -> Option<(String, String)> {
		let options = self.search_options.as_ref()?;
		let log = self.git_log.as_ref()?;
		if log.is_pending() {
			return Some((
				format!("'{}'", options.search_pattern),
				"(0%)".into(),
			));
		}
		let count = self.get_revisions_count();
		let position = if count == 0 {
			0
		} else {
			self.get_selection()
				.unwrap_or_default()
				.saturating_add(1)
				.min(count)
		};
		let duration = log.get_last_duration().unwrap_or_default();
		Some((
			format!(
				"'{}' (duration: {:?})",
				options.search_pattern, duration
			),
			format!("({position}/{count})"),
		))
	}

	fn draw_search(&self, f: &mut Frame, area: Rect) {
		let Some((text, title)) = self.search_panel_content() else {
			return;
		};
		f.render_widget(
			Paragraph::new(text)
				.block(
					Block::default()
						.title(Span::styled(
							format!(
								"{} {}",
								strings::popup_title_log_search(),
								title
							),
							self.theme.title(true),
						))
						.borders(Borders::ALL)
						.border_type(ratatui::widgets::BorderType::Rounded)
						.border_style(self.theme.warning()),
				)
				.alignment(Alignment::Left),
			area,
		);
	}

	fn get_rows_slice(
		&self,
		now: DateTime<Local>,
		start: usize,
		count: usize,
	) -> Vec<Row<'_>> {
		self.items
			.iter()
			.skip(start)
			.take(count)
			.map(|entry| {
				let spans = Line::from(vec![
					Span::styled(
						entry.hash_short.as_ref(),
						self.theme.commit_hash(false),
					),
					Span::raw(" "),
					Span::styled(
						entry.time_to_string(now),
						self.theme.commit_time(false),
					),
					Span::raw(" "),
					Span::styled(
						entry.author.as_ref(),
						self.theme.commit_author(false),
					),
				]);

				let mut text = Text::from(spans);
				text.extend(Text::raw(entry.msg.as_ref()));

				let cells = vec![Cell::from(""), Cell::from(text)];

				Row::new(cells).height(2)
			})
			.collect()
	}

	const fn get_max_selection(&self) -> usize {
		self.count_total.saturating_sub(1)
	}

	/// Total number of revisions in the file history, used for the
	/// title count. Unlike [`get_max_selection`](Self::get_max_selection)
	/// this is the actual count, not the 0-based index of the last item.
	const fn get_revisions_count(&self) -> usize {
		self.count_total
	}

	fn move_selection(
		&mut self,
		scroll_type: ScrollType,
	) -> Result<()> {
		let old_selection =
			self.table_state.get_mut().selected().unwrap_or(0);
		let max_selection = self.get_max_selection();
		let height_in_items = self.current_height.get() / 2;

		let new_selection = match scroll_type {
			ScrollType::Up => old_selection.saturating_sub(1),
			ScrollType::Down => {
				old_selection.saturating_add(1).min(max_selection)
			}
			ScrollType::Home => 0,
			ScrollType::End => max_selection,
			ScrollType::PageUp => old_selection
				.saturating_sub(height_in_items.saturating_sub(2)),
			ScrollType::PageDown => old_selection
				.saturating_add(height_in_items.saturating_sub(2))
				.min(max_selection),
		};

		self.clicks.reset();
		self.select_revision(new_selection)
	}

	fn select_revision(
		&mut self,
		new_selection: usize,
	) -> Result<()> {
		if self.get_selection() != Some(new_selection) {
			self.queue.push(InternalEvent::Update(NeedsUpdate::DIFF));
		}

		self.set_selection(new_selection);
		self.fetch_commits_if_needed()?;

		Ok(())
	}

	fn set_selection(&mut self, selection: usize) {
		let height_in_items =
			(self.current_height.get().saturating_sub(2)) / 2;

		let offset = *self.table_state.get_mut().offset_mut();
		let min_offset = selection
			.saturating_sub(height_in_items.saturating_sub(1));

		let new_offset = offset.clamp(min_offset, selection);

		*self.table_state.get_mut().offset_mut() = new_offset;
		self.table_state.get_mut().select(Some(selection));
	}

	fn fetch_commits_if_needed(&mut self) -> Result<()> {
		let Some(log) = &self.git_log else {
			return Ok(());
		};
		self.count_total = log.count()?;
		let selection =
			self.table_state.get_mut().selected().unwrap_or(0);
		let height_in_items =
			(self.current_height.get().saturating_sub(2)) / 2;
		let Some(range) = self.items.missing_range(
			selection,
			height_in_items,
			self.count_total,
		) else {
			return Ok(());
		};
		let ids = log.get_slice(range.start, range.len())?;
		self.items.request(
			&self.repo_path.borrow(),
			range.start,
			&ids,
			self.current_width.get().max(100),
			None,
		);

		Ok(())
	}

	fn get_selection(&self) -> Option<usize> {
		let table_state = self.table_state.take();
		let selection = table_state.selected();
		self.table_state.set(table_state);

		selection
	}

	fn draw_revlog(&self, f: &mut Frame, area: Rect) {
		let constraints = [
			// type of change: (A)dded, (M)odified, (D)eleted
			Constraint::Length(1),
			// commit details
			Constraint::Percentage(100),
		];

		let now = Local::now();

		let title = self.get_title();
		let mut table_state = self.table_state.take();
		let base_offset = self.items.index_offset();
		let inner_height = usize::from(area.height.saturating_sub(2));
		// Each row has height 2.
		let visible_rows = inner_height / 2;
		let selected_local = table_state
			.selected()
			.map(|s| s.saturating_sub(base_offset));
		let mut local_offset =
			table_state.offset().saturating_sub(base_offset);
		if let Some(sel) = selected_local.filter(|_| visible_rows > 0) {
			if sel < local_offset {
				local_offset = sel;
			} else if sel >= local_offset + visible_rows {
				local_offset = sel + 1 - visible_rows;
			}
		}
		*table_state.offset_mut() =
			base_offset.saturating_add(local_offset);

		let rows =
			self.get_rows_slice(now, local_offset, visible_rows);

		let table = Table::new(rows, constraints)
			.column_spacing(1)
			.row_highlight_style(self.theme.text(true, true))
			.block(
				Block::default()
					.borders(Borders::ALL)
					.border_type(ratatui::widgets::BorderType::Rounded)
					.title(Span::styled(
						title,
						self.theme.title(true),
					))
					.border_style(self.theme.block(true)),
			);

		let mut adjusted_table_state = TableState::default()
			.with_selected(
				selected_local.map(|s| s.saturating_sub(local_offset)),
			)
			.with_offset(0);

		f.render_widget(Clear, area);
		f.render_stateful_widget(
			table,
			area,
			&mut adjusted_table_state,
		);

		draw_scrollbar(
			f,
			area,
			&self.theme,
			self.count_total,
			table_state.selected().unwrap_or(0),
			Orientation::Vertical,
		);

		self.table_state.set(table_state);
		self.current_width.set(area.width.into());
		self.current_height.set(area.height.into());
	}

	fn back(&mut self) -> Result<()> {
		if self.diff.focused() {
			self.diff.focus(false);
		} else if self.search_options.is_some() {
			self.reset_log(None, 0);
			self.search_options = None;
			self.update()?;
		} else {
			self.hide_stacked(false);
		}
		Ok(())
	}

	fn inspect(&mut self) {
		if let Some(commit_id) = self.selected_commit() {
			self.hide_stacked(true);
			self.queue.push(InternalEvent::OpenPopup(
				StackablePopupOpen::InspectCommit(
					InspectCommitOpen::new(commit_id),
				),
			));
		}
	}

	fn click_revision(&mut self, mouse: MouseEvent) -> Result<()> {
		let inner = self
			.split
			.left_area()
			.inner(ratatui::layout::Margin::new(1, 1));
		if !inner.contains((mouse.column, mouse.row).into()) {
			self.clicks.reset();
			return Ok(());
		}
		// Each revision occupies two complete terminal rows.
		let row = (mouse.row - inner.y) / 2;
		let idx =
			self.table_state.get_mut().offset() + usize::from(row);
		let local = idx.checked_sub(self.items.index_offset());
		if row >= inner.height / 2
			|| local.is_none_or(|i| i >= self.items.iter().len())
		{
			self.clicks.reset();
		} else if self.clicks.click(mouse)
			&& self.get_selection() == Some(idx)
		{
			self.inspect();
		} else {
			self.select_revision(idx)?;
		}
		Ok(())
	}

	fn mouse(&mut self, mouse: MouseEvent) -> Result<EventState> {
		match DetailMouse::route(
			&mut self.split,
			&self.options,
			mouse,
			self.diff.focused(),
		) {
			DetailMouse::Done(state) => return Ok(state),
			DetailMouse::Back => self.back()?,
			DetailMouse::ScrollPreview(down) => {
				self.diff.scroll_mouse(down);
			}
			DetailMouse::Preview => {
				if self.can_focus_diff() {
					self.diff.click(self.split.right_area(), mouse);
					self.diff.focus(true);
				}
			}
			DetailMouse::Left => match mouse.kind {
				MouseEventKind::ScrollDown => {
					self.move_selection(ScrollType::Down)?;
				}
				MouseEventKind::ScrollUp => {
					self.move_selection(ScrollType::Up)?;
				}
				_ => self.click_revision(mouse)?,
			},
		}
		Ok(EventState::Consumed)
	}

	fn event_key(&mut self, key: &KeyEvent) -> Result<()> {
		if key_match(key, self.key_config.keys.exit_popup) {
			self.back()?;
		} else if !self.diff.focused()
			&& key_match(key, self.key_config.keys.log_find)
		{
			self.queue
				.push(InternalEvent::OpenFileHistorySearchPopup);
		} else if key_match(key, self.key_config.keys.move_right)
			&& self.can_focus_diff()
		{
			self.diff.focus(true);
		} else if !self.diff.focused()
			&& key_match(key, self.key_config.keys.external_diff)
		{
			self.open_external_diff();
		} else if key_match(key, self.key_config.keys.enter) {
			self.inspect();
		} else if key_match(key, self.key_config.keys.blame)
			&& self
				.open_request
				.as_ref()
				.is_some_and(|request| !request.is_directory)
		{
			if let Some(open_request) = self.open_request.clone() {
				self.hide_stacked(true);
				self.queue.push(InternalEvent::OpenPopup(
					StackablePopupOpen::BlameFile(BlameFileOpen {
						file_path: open_request.file_path,
						commit_id: self.selected_commit(),
						selection: None,
					}),
				));
			}
		} else if key_match(key, self.key_config.keys.move_up)
			|| key_match(key, self.key_config.keys.popup_up)
		{
			self.move_selection(ScrollType::Up)?;
		} else if key_match(key, self.key_config.keys.move_down)
			|| key_match(key, self.key_config.keys.popup_down)
		{
			self.move_selection(ScrollType::Down)?;
		} else if key_match(key, self.key_config.keys.shift_up)
			|| key_match(key, self.key_config.keys.home)
		{
			self.move_selection(ScrollType::Home)?;
		} else if key_match(key, self.key_config.keys.shift_down)
			|| key_match(key, self.key_config.keys.end)
		{
			self.move_selection(ScrollType::End)?;
		} else if key_match(key, self.key_config.keys.page_up) {
			self.move_selection(ScrollType::PageUp)?;
		} else if key_match(key, self.key_config.keys.page_down) {
			self.move_selection(ScrollType::PageDown)?;
		} else if key_match(
			key,
			self.key_config.keys.diff_mode_toggle,
		) {
			self.diff.toggle_diff_mode();
		}
		Ok(())
	}

	fn hide_stacked(&mut self, stack: bool) {
		self.hide();

		if stack {
			if let Some(open_request) = self.open_request.clone() {
				self.queue.push(InternalEvent::PopupStackPush(
					StackablePopupOpen::FileRevlog(FileRevOpen {
						file_path: open_request.file_path,
						selection: self.get_selection(),
						is_directory: open_request.is_directory,
						search: self.search_options.clone(),
					}),
				));
			}
		} else {
			self.queue.push(InternalEvent::PopupStackPop);
		}
	}
}

impl DrawableComponent for FileRevlogPopup {
	fn draw(&self, f: &mut Frame, area: Rect) -> Result<()> {
		if self.visible {
			let search_chunks =
				self.search_options.as_ref().map(|_| {
					Layout::default()
						.direction(Direction::Vertical)
						.constraints([
							Constraint::Min(1),
							Constraint::Length(3),
						])
						.split(area)
				});
			let history_area = search_chunks
				.as_ref()
				.map_or(area, |chunks| chunks[0]);
			let is_directory = self
				.open_request
				.as_ref()
				.is_some_and(|request| request.is_directory);
			let right_zoomed = !is_directory && self.diff.focused();
			let (left_rect, right_rect) = self.split.split(
				history_area,
				&self.options,
				!is_directory,
				right_zoomed,
			);

			f.render_widget(Clear, area);

			if !right_zoomed {
				self.draw_revlog(f, left_rect);
			}
			if !is_directory {
				self.diff.draw(f, right_rect)?;
				self.split.draw_handle(
					f.buffer_mut(),
					&self.options,
					&self.theme,
					!right_zoomed,
				);
			}
			if let Some(chunks) = search_chunks {
				self.draw_search(f, chunks[1]);
			}
		}

		Ok(())
	}
}

impl Component for FileRevlogPopup {
	fn event(&mut self, event: &Event) -> Result<EventState> {
		if self.is_visible() {
			if let Event::Mouse(mouse) = event {
				return self.mouse(*mouse);
			}

			if event_pump(
				event,
				self.components_mut().as_mut_slice(),
			)?
			.is_consumed()
			{
				return Ok(EventState::Consumed);
			}

			if let Event::Key(key) = event {
				self.event_key(key)?;
			}

			return Ok(EventState::Consumed);
		}

		Ok(EventState::NotConsumed)
	}

	fn commands(
		&self,
		out: &mut Vec<CommandInfo>,
		force_all: bool,
	) -> CommandBlocking {
		if self.is_visible() || force_all {
			out.push(
				CommandInfo::new(
					strings::commands::log_find_commit(
						&self.key_config,
					),
					true,
					!self.diff.focused(),
				)
				.order(1),
			);
			out.push(
				CommandInfo::new(
					if self.search_options.is_some() {
						strings::commands::log_close_search(
							&self.key_config,
						)
					} else {
						strings::commands::close_popup(
							&self.key_config,
						)
					},
					true,
					true,
				)
				.order(1),
			);
			out.push(
				CommandInfo::new(
					strings::commands::log_details_toggle(
						&self.key_config,
					),
					true,
					self.selected_commit().is_some(),
				)
				.order(1),
			);
			if self
				.open_request
				.as_ref()
				.is_some_and(|request| !request.is_directory)
			{
				out.push(
					CommandInfo::new(
						strings::commands::blame_file(
							&self.key_config,
						),
						true,
						self.selected_commit().is_some(),
					)
					.order(1),
				);
			}

			out.push(CommandInfo::new(
				strings::commands::diff_focus_right(&self.key_config),
				self.can_focus_diff(),
				!self.diff.focused(),
			));
			out.push(CommandInfo::new(
				strings::commands::external_diff(&self.key_config),
				self.can_focus_diff(),
				!self.diff.focused(),
			));
			out.push(CommandInfo::new(
				strings::commands::diff_focus_left(&self.key_config),
				true,
				self.diff.focused(),
			));
			out.push(
				CommandInfo::new(
					strings::commands::diff_toggle_mode(
						&self.key_config,
					),
					true,
					true,
				)
				.hidden(),
			);
		}

		visibility_blocking(self)
	}

	fn is_visible(&self) -> bool {
		self.visible
	}

	fn hide(&mut self) {
		self.visible = false;
		let _ = self.git_diff.cancel();
		self.diff.clear(false);
		self.items.clear();
		self.split.reset_interaction();
		self.clicks.reset();
	}

	fn show(&mut self) -> Result<()> {
		self.visible = true;

		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use asyncgit::sync::{CommitInfo, SearchFields, SearchOptions};
	use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
	use std::{fs, path::Path};

	#[test]
	fn search_only_matches_commits_in_file_history() {
		let (dir, repo) = git2_testing::repo_init();
		let commit = |path: &str, message: &str| {
			fs::write(dir.path().join(path), message).unwrap();
			let mut index = repo.index().unwrap();
			index.add_path(Path::new(path)).unwrap();
			let tree_id = index.write_tree().unwrap();
			let tree = repo.find_tree(tree_id).unwrap();
			let parent =
				repo.head().unwrap().peel_to_commit().unwrap();
			let sig = repo.signature().unwrap();
			repo.commit(
				Some("HEAD"),
				&sig,
				&sig,
				message,
				&tree,
				&[&parent],
			)
			.unwrap()
		};
		let first: CommitId = commit("tracked.txt", "first").into();
		let other: CommitId = commit("other.txt", "needle").into();
		let match_id: CommitId =
			commit("tracked.txt", "needle").into();
		let options = LogFilterSearchOptions {
			search_pattern: "needle".into(),
			fields: SearchFields::MESSAGE_SUMMARY,
			options: SearchOptions::FILTER_RESULTS,
		};
		let filter = history_filter(
			"tracked.txt".into(),
			Some(options.clone()),
		);
		assert!(!filter(&repo, &first).unwrap());
		assert!(!filter(&repo, &other).unwrap());
		assert!(filter(&repo, &match_id).unwrap());
		let unfiltered = history_filter("tracked.txt".into(), None);
		assert!(unfiltered(&repo, &first).unwrap());

		let mut env = Environment::test_env();
		*env.repo.get_mut() = dir.path().to_path_buf().into();
		let (sender, receiver) = crossbeam_channel::unbounded();
		env.sender_app = sender;
		let mut popup = FileRevlogPopup::new(&env);
		let finish_loading = |popup: &mut FileRevlogPopup| {
			let deadline = std::time::Instant::now()
				+ std::time::Duration::from_secs(10);
			while popup.git_log.as_ref().unwrap().is_pending() {
				assert!(std::time::Instant::now() < deadline);
				std::thread::sleep(std::time::Duration::from_millis(
					5,
				));
			}
			popup.update().unwrap();
			while popup.items.loading() {
				let event = receiver
					.recv_timeout(std::time::Duration::from_secs(10))
					.unwrap();
				if event == crate::AsyncAppNotification::CommitRows {
					popup.finish_loading_rows();
				}
			}
		};
		popup.open(FileRevOpen::new("tracked.txt".into())).unwrap();
		finish_loading(&mut popup);
		assert_eq!(popup.get_revisions_count(), 2);
		assert_eq!(
			popup.items.iter().next().unwrap().msg.as_ref(),
			"needle"
		);
		assert_eq!(popup.items.missing_range(1, 12, 2), None);
		popup.search(options).unwrap();
		finish_loading(&mut popup);
		assert_eq!(popup.get_revisions_count(), 1);
		assert_eq!(popup.selected_commit(), Some(match_id));
		let (text, title) = popup.search_panel_content().unwrap();
		assert!(text.starts_with("'needle' (duration: "));
		assert_eq!(title, "(1/1)");
		let mut terminal = ratatui::Terminal::new(
			ratatui::backend::TestBackend::new(80, 20),
		)
		.unwrap();
		terminal
			.draw(|frame| popup.draw(frame, frame.area()).unwrap())
			.unwrap();
		let buffer = terminal.backend().buffer();
		let title_row: String =
			(0..80).map(|x| buffer[(x, 17)].symbol()).collect();
		let text_row: String =
			(0..80).map(|x| buffer[(x, 18)].symbol()).collect();
		assert!(title_row.contains("Search (1/1)"));
		assert!(text_row.contains("'needle' (duration: "));
		popup
			.event(&Event::Key(KeyEvent::new(
				KeyCode::Esc,
				KeyModifiers::empty(),
			)))
			.unwrap();
		finish_loading(&mut popup);
		assert_eq!(popup.get_revisions_count(), 2);
		assert!(popup.is_visible());
		assert!(popup.search_panel_content().is_none());
	}

	#[test]
	fn mouse_uses_scrolled_two_line_history_rows_and_ignores_partial_rows(
	) {
		use crate::ui::mouse_event;
		use crossterm::event::MouseButton;
		let env = Environment::test_env();
		let mut popup = FileRevlogPopup::new(&env);
		popup.visible = true;
		popup.open_request =
			Some(FileRevOpen::new_directory("src".into()));
		popup.items.set_items(
			7,
			(0..8)
				.map(|i| CommitInfo {
					message: format!("change {i}"),
					time: 0,
					author: "A".into(),
					id: CommitId::default(),
				})
				.collect(),
			None,
		);
		popup.current_height.set(9);
		popup.set_selection(11);
		let mut terminal = ratatui::Terminal::new(
			ratatui::backend::TestBackend::new(80, 9),
		)
		.unwrap();
		terminal.draw(|f| popup.draw(f, f.area()).unwrap()).unwrap();
		let click = |row| {
			mouse_event(
				MouseEventKind::Down(MouseButton::Left),
				10,
				row,
			)
		};
		popup.event(&click(2)).unwrap();
		assert_eq!(popup.get_selection(), Some(9));
		popup.event(&click(7)).unwrap();
		assert_eq!(popup.get_selection(), Some(9));
		popup.event(&click(3)).unwrap();
		assert_eq!(popup.get_selection(), Some(10));
		popup.event(&click(3)).unwrap();
		assert!(!popup.is_visible());
	}

	#[test]
	fn find_opens_search_from_history() {
		let env = Environment::test_env();
		let mut popup = FileRevlogPopup::new(&env);
		popup.visible = true;
		popup.open_request = Some(FileRevOpen::new("file.rs".into()));
		let event = Event::Key(KeyEvent::new(
			KeyCode::Char('f'),
			KeyModifiers::empty(),
		));
		popup.event(&event).unwrap();
		assert!(matches!(
			env.queue.pop(),
			Some(InternalEvent::OpenFileHistorySearchPopup)
		));
	}

	#[test]
	fn external_diff_uses_selected_revision_before_preview_loads() {
		let env = Environment::test_env();
		let mut popup = FileRevlogPopup::new(&env);
		popup.visible = true;
		popup.open_request = Some(FileRevOpen::new("file.rs".into()));
		let commit_id = CommitId::default();
		popup.items.set_items(
			0,
			vec![CommitInfo {
				message: "change".into(),
				time: 0,
				author: "author".into(),
				id: commit_id,
			}],
			None,
		);
		popup.set_selection(0);
		let event = Event::Key(KeyEvent::new(
			KeyCode::Char('d'),
			KeyModifiers::empty(),
		));
		popup.event(&event).unwrap();
		assert!(matches!(
			env.queue.pop(),
			Some(InternalEvent::OpenExternalDiff(path, DiffType::Commit(id)))
				if path == "file.rs" && id == commit_id
		));
		popup.items.clear();
		popup.event(&event).unwrap();
		assert!(env.queue.pop().is_none());
	}
}
