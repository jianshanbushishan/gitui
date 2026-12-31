use super::log_mouse::LogMouse;
use crate::{
	app::Environment,
	components::{
		visibility_blocking, CommandBlocking, CommandInfo,
		CommitDetailsComponent, CommitList, Component,
		DrawableComponent, EventState,
	},
	keys::{key_match, SharedKeyConfig},
	options::SharedOptions,
	popups::{FileTreeOpen, InspectCommitOpen},
	queue::{InternalEvent, Queue, StackablePopupOpen},
	strings::{self, order},
	try_or_popup,
	ui::{style::SharedTheme, SplitPane, SplitSlot},
};
use anyhow::Result;
use asyncgit::{
	asyncjob::AsyncSingleJob,
	sync::{
		self, filter_commit_by_search, CommitId, LogFilterSearch,
		LogFilterSearchOptions, RepoPathRef, SearchOptions,
	},
	AsyncBranchesJob, AsyncCommitFilterJob, AsyncGitNotification,
	AsyncLog, AsyncTags, CommitFilesParams, FetchStatus,
	ProgressPercent,
};
use crossbeam_channel::Sender;
use crossterm::event::Event;
use indexmap::IndexSet;
use ratatui::{
	layout::{Alignment, Constraint, Direction, Layout, Rect},
	text::Span,
	widgets::{Block, BorderType, Borders, Paragraph},
	Frame,
};
use std::{
	rc::Rc,
	sync::{
		atomic::{AtomicBool, Ordering},
		Arc,
	},
	time::Duration,
};
use sync::CommitTags;

struct LogSearchResult {
	options: LogFilterSearchOptions,
	duration: Duration,
}

//TODO: deserves its own component
enum LogSearch {
	Off,
	Searching(
		AsyncSingleJob<AsyncCommitFilterJob>,
		LogFilterSearchOptions,
		Option<ProgressPercent>,
		Arc<AtomicBool>,
	),
	Results(LogSearchResult),
}

///
#[allow(clippy::struct_excessive_bools)]
pub struct Revlog {
	repo: RepoPathRef,
	commit_details: CommitDetailsComponent,
	list: CommitList,
	git_log: AsyncLog,
	viewing_branch: Option<String>,
	pending_select_commit: Option<CommitId>,
	search: LogSearch,
	git_tags: AsyncTags,
	git_local_branches: AsyncSingleJob<AsyncBranchesJob>,
	git_remote_branches: AsyncSingleJob<AsyncBranchesJob>,
	queue: Queue,
	visible: bool,
	key_config: SharedKeyConfig,
	sender: Sender<AsyncGitNotification>,
	theme: SharedTheme,
	options: SharedOptions,
	split: SplitPane,
}

impl Revlog {
	///
	pub fn new(env: &Environment) -> Self {
		Self {
			repo: env.repo.clone(),
			queue: env.queue.clone(),
			commit_details: CommitDetailsComponent::new(env),
			list: CommitList::new(
				env,
				&strings::log_title(&env.key_config),
			),
			git_log: AsyncLog::new(
				env.repo.borrow().clone(),
				&env.sender_git,
				None,
			),
			search: LogSearch::Off,
			viewing_branch: None,
			pending_select_commit: None,
			git_tags: AsyncTags::new(
				env.repo.borrow().clone(),
				&env.sender_git,
			),
			git_local_branches: AsyncSingleJob::new(
				env.sender_git.clone(),
			),
			git_remote_branches: AsyncSingleJob::new(
				env.sender_git.clone(),
			),
			visible: false,
			key_config: env.key_config.clone(),
			sender: env.sender_git.clone(),
			theme: env.theme.clone(),
			options: env.options.clone(),
			split: SplitPane::new(SplitSlot::Log),
		}
	}

	pub fn refresh_locale(&mut self) {
		if self.viewing_branch.is_none() {
			self.list.set_title(strings::log_title(&self.key_config));
		}
		self.list.set_empty_hint(crate::i18n::tr(
			"No commits",
			"暂无提交",
		));
	}

	pub const fn marked_count(&self) -> usize {
		self.list.marked_count()
	}

	pub fn finish_details(&mut self) {
		self.commit_details.finish_loading();
	}

	pub fn finish_loading_rows(&mut self) {
		self.list.finish_loading_rows();
	}

	///
	pub fn any_work_pending(&self) -> bool {
		self.git_log.is_pending()
			|| self.list.loading_rows()
			|| self.is_search_pending()
			|| self.git_tags.is_pending()
			|| self.git_local_branches.is_pending()
			|| self.git_remote_branches.is_pending()
			|| self.commit_details.any_work_pending()
	}

	const fn is_search_pending(&self) -> bool {
		matches!(self.search, LogSearch::Searching(_, _, _, _))
	}

	///
	pub fn update(&mut self) -> Result<()> {
		if self.is_visible() {
			match self.git_log.fetch() {
				Ok(FetchStatus::Started) => self.list.clear(),
				Ok(_) => (),
				Err(error) if self.viewing_branch.is_some() => {
					self.queue.push(InternalEvent::ShowErrorMsg(
						format!(
						"Cannot load branch history: {error}. Returning to HEAD."
					),
					));
					self.return_to_head()?;
				}
				Err(error) => return Err(error.into()),
			}

			self.git_tags.request(Duration::from_secs(3), false)?;
			self.consume_log()?;
		}
		Ok(())
	}

	// A worker notification is not a repository refresh. In particular,
	// finishing a file diff must not re-open HEAD or start another tag poll.
	fn consume_log(&mut self) -> Result<()> {
		self.list.refresh_extend_data(self.git_log.extract_items()?);
		if let Some(target) = self.pending_select_commit {
			if self.list.select_commit(target).is_ok()
				|| !self.git_log.is_pending()
			{
				self.pending_select_commit = None;
			}
		}
		self.update_selection()
	}

	pub fn has_popup(&self) -> bool {
		self.commit_details.is_visible()
			&& self.commit_details.files().has_popup()
	}

	/// Lightweight selection refresh used on list/mouse navigation so scrolling
	/// never re-opens git2 to resolve HEAD or re-polls `AsyncTags` on every keypress.
	fn update_selection(&mut self) -> Result<()> {
		if self.is_visible() && self.commit_details.is_visible() {
			let commit = self.selected_commit();
			let tags = self.selected_commit_tags(commit.as_ref());

			self.commit_details.set_commits(
				commit.map(CommitFilesParams::from),
				tags.as_ref(),
			)?;
		}
		Ok(())
	}

	/// Browse a full branch reference without changing HEAD or the worktree.
	pub fn view_branch(
		&mut self,
		reference: String,
		name: String,
	) -> Result<()> {
		let git_log = AsyncLog::new(
			self.repo.borrow().clone(),
			&self.sender,
			None,
		)
		.with_reference(reference);
		// Validate and start loading before replacing the currently displayed log.
		git_log.fetch()?;
		self.replace_log(git_log, Some(name))
	}

	fn return_to_head(&mut self) -> Result<()> {
		let git_log = AsyncLog::new(
			self.repo.borrow().clone(),
			&self.sender,
			None,
		);
		git_log.fetch()?;
		self.replace_log(git_log, None)
	}

	fn replace_log(
		&mut self,
		git_log: AsyncLog,
		branch: Option<String>,
	) -> Result<()> {
		self.cancel_search();
		self.search = LogSearch::Off;
		// Each loader owns separate result buffers, so a previous walk cannot
		// append commits to the new history even if its notification arrives late.
		self.git_log = git_log;
		let title = branch.as_ref().map_or_else(
			|| strings::log_title(&self.key_config),
			|name| format!("Log: {name} (viewing)"),
		);
		self.viewing_branch = branch;
		self.list.reset_history(title);
		self.commit_details.set_commits(None, None)?;
		self.commit_details.focus_details();
		Ok(())
	}

	///
	pub fn update_git(
		&mut self,
		ev: AsyncGitNotification,
	) -> Result<()> {
		if self.visible {
			match ev {
				AsyncGitNotification::CommitFiles => {
					self.update_selection()?;
				}
				AsyncGitNotification::Log => self.consume_log()?,
				AsyncGitNotification::CommitFilter => {
					let was_pending = self.is_search_pending();
					self.update_search_state();
					if was_pending && !self.is_search_pending() {
						self.update_selection()?;
					}
				}
				AsyncGitNotification::Tags => {
					if let Some(tags) = self.git_tags.last()? {
						self.list.set_tags(tags);
						self.update_selection()?;
					}
				}
				AsyncGitNotification::Branches => {
					if let Some(local_branches) =
						self.git_local_branches.take_last()
					{
						if let Some(Ok(local_branches)) =
							local_branches.result()
						{
							self.list
								.set_local_branches(local_branches);
						}
					}

					if let Some(remote_branches) =
						self.git_remote_branches.take_last()
					{
						if let Some(Ok(remote_branches)) =
							remote_branches.result()
						{
							self.list
								.set_remote_branches(remote_branches);
						}
					}
				}
				_ => (),
			}
		}

		Ok(())
	}

	fn selected_commit(&self) -> Option<CommitId> {
		self.list.selected_entry().map(|e| e.id)
	}

	fn selected_commit_tags(
		&self,
		commit: Option<&CommitId>,
	) -> Option<CommitTags> {
		let tags = self.list.tags();

		commit.and_then(|commit| {
			tags.and_then(|tags| tags.get(commit).cloned())
		})
	}

	///
	pub fn select_commit(&mut self, id: CommitId) -> Result<()> {
		if self.list.select_commit(id).is_ok() {
			self.pending_select_commit = None;
			let _ = self.update_selection();
			return Ok(());
		}
		if self.git_log.is_pending() || self.list.len() == 0 {
			self.pending_select_commit = Some(id);
			return Ok(());
		}
		self.list.select_commit(id)
	}

	fn revert_commit(&self) -> Result<()> {
		if let Some(c) = self.selected_commit() {
			if sync::utils::commit_correction(&self.repo.borrow(), c)?
				== Some(sync::utils::CommitCorrection::Revert)
			{
				self.queue.push(InternalEvent::RepoOperation(
					crate::repo_operation::RepoOperation::Revert(c),
				));
			}
		}

		Ok(())
	}

	fn inspect_commit(&self) {
		self.inspect_commit_file(None);
	}

	fn inspect_commit_file(&self, file: Option<String>) {
		if let Some(commit_id) = self.selected_commit() {
			let tags =
				self.selected_commit_tags(Some(commit_id).as_ref());
			self.queue.push(InternalEvent::OpenPopup(
				StackablePopupOpen::InspectCommit(
					InspectCommitOpen {
						file,
						..InspectCommitOpen::new_with_tags(
							commit_id, tags,
						)
					},
				),
			));
		}
	}

	pub fn search(&mut self, options: LogFilterSearchOptions) {
		if !self.can_start_search() {
			return;
		}

		if matches!(
			self.search,
			LogSearch::Off | LogSearch::Results(_)
		) {
			log::info!("start search: {options:?}");
			if matches!(self.search, LogSearch::Results(_)) {
				self.list.set_filter(None);
			}

			let filter = filter_commit_by_search(
				LogFilterSearch::new(options.clone()),
			);

			let cancellation_flag = Arc::new(AtomicBool::new(false));

			let job = AsyncSingleJob::new(self.sender.clone());
			job.spawn(AsyncCommitFilterJob::new(
				self.repo.borrow().clone(),
				self.list.copy_items(),
				filter,
				Arc::clone(&cancellation_flag),
			));

			self.search = LogSearch::Searching(
				job,
				options,
				None,
				Arc::clone(&cancellation_flag),
			);

			self.list.set_highlighting(None);
		}
	}

	fn cancel_search(&mut self) -> bool {
		if let LogSearch::Searching(_, _, _, cancellation_flag) =
			&self.search
		{
			cancellation_flag.store(true, Ordering::Relaxed);
			self.list.set_highlighting(None);
			return true;
		}

		false
	}

	fn update_search_state(&mut self) {
		match &mut self.search {
			LogSearch::Off | LogSearch::Results(_) => (),
			LogSearch::Searching(
				search,
				options,
				progress,
				cancel,
			) => {
				if search.is_pending() {
					//update progress
					*progress = search.progress();
				} else if let Some(search) = search
					.take_last()
					.and_then(|search| search.result())
				{
					match search {
						Ok(search) => {
							let was_aborted =
								cancel.load(Ordering::Relaxed);

							self.search = if was_aborted {
								LogSearch::Off
							} else {
								let matches = Rc::new(
									search
										.result
										.into_iter()
										.collect::<IndexSet<_>>(),
								);
								self.list.set_highlighting(Some(
									Rc::clone(&matches),
								));
								if options.options.contains(
									SearchOptions::FILTER_RESULTS,
								) {
									self.list
										.set_filter(Some(matches));
								}

								LogSearch::Results(LogSearchResult {
									options: options.clone(),
									duration: search.duration,
								})
							};
						}
						Err(err) => {
							self.queue.push(
								InternalEvent::ShowErrorMsg(format!(
									"search error: {err}",
								)),
							);

							self.search = LogSearch::Off;
						}
					}
				}
			}
		}
	}

	const fn is_in_search_mode(&self) -> bool {
		!matches!(self.search, LogSearch::Off)
	}

	fn draw_search(&self, f: &mut Frame, area: Rect) {
		let (text, title) = match &self.search {
			LogSearch::Searching(_, options, progress, _) => (
				format!("'{}'", options.search_pattern.clone()),
				format!(
					"({}%)",
					progress
						.map(|progress| progress.progress)
						.unwrap_or_default()
				),
			),
			LogSearch::Results(results) => {
				let info = self.list.highlighted_selection_info();

				(
					format!(
						"'{}' (duration: {:?})",
						results.options.search_pattern.clone(),
						results.duration,
					),
					format!(
						"({}/{})",
						self.list.highlighted_selection_display(),
						info.1
					),
				)
			}
			LogSearch::Off => (String::new(), String::new()),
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
						.border_type(BorderType::Rounded)
						.border_style(self.theme.warning()),
				)
				.alignment(Alignment::Left),
			area,
		);
	}

	const fn can_close_search(&self) -> bool {
		self.is_in_search_mode() && !self.is_search_pending()
	}

	fn exit_commands(
		&self,
		out: &mut Vec<CommandInfo>,
		force_all: bool,
	) {
		out.push(
			CommandInfo::new(
				strings::commands::log_return_head(&self.key_config),
				self.viewing_branch.is_some()
					&& !self.is_in_search_mode(),
				self.visible || force_all,
			)
			.order(order::PRIORITY),
		);

		out.push(
			CommandInfo::new(
				strings::commands::log_close_search(&self.key_config),
				true,
				(self.visible
					&& (self.can_close_search()
						|| self.is_search_pending()))
					|| force_all,
			)
			.order(order::PRIORITY),
		);
	}

	fn can_start_search(&self) -> bool {
		!self.git_log.is_pending() && !self.is_search_pending()
	}
}

impl DrawableComponent for Revlog {
	fn draw(&self, f: &mut Frame, area: Rect) -> Result<()> {
		let area = if self.is_in_search_mode() {
			Layout::default()
				.direction(Direction::Vertical)
				.constraints([
					Constraint::Min(1),
					Constraint::Length(3),
				])
				.split(area)
		} else {
			Rc::new([area])
		};

		let details_visible = self.commit_details.is_visible();
		let zoomed = details_visible && self.split.is_zoomed();
		let (list_rect, details_rect) = self.split.split(
			area[0],
			&self.options,
			details_visible,
			zoomed,
		);

		if details_visible {
			if zoomed {
				self.commit_details.draw(f, details_rect)?;
			} else {
				self.list.draw(f, list_rect)?;
				self.commit_details.draw(f, details_rect)?;
				self.split.draw_handle(
					f.buffer_mut(),
					&self.options,
					&self.theme,
					true,
				);
			}
			self.commit_details.files().draw_popup(f)?;
		} else {
			self.list.draw(f, list_rect)?;
		}

		if self.is_in_search_mode() {
			self.draw_search(f, area[1]);
		}

		Ok(())
	}
}

impl Component for Revlog {
	//TODO: cleanup
	#[allow(clippy::too_many_lines)]
	fn event(&mut self, ev: &Event) -> Result<EventState> {
		if self.visible {
			if self.has_popup() {
				return self.commit_details.event(ev);
			}
			if let Event::Mouse(mouse) = ev {
				match LogMouse::route(
					*mouse,
					&mut self.split,
					&self.options,
					&mut self.list,
					&mut self.commit_details,
				)? {
					LogMouse::Done(state) => return Ok(state),
					LogMouse::SelectionChanged => {
						self.update_selection()?;
					}
					LogMouse::Inspect(file) => {
						self.inspect_commit_file(file);
					}
				}
				return Ok(EventState::Consumed);
			}

			if let Event::Key(k) = ev {
				if self.viewing_branch.is_some()
					&& key_match(
						k,
						self.key_config.keys.log_checkout_commit,
					) {
					return Ok(EventState::Consumed);
				}
			}
			let event_used = self.list.event(ev)?;

			if event_used.is_consumed() {
				self.update_selection()?;
				return Ok(EventState::Consumed);
			}

			// Route to the inline details panel (message window /
			// file tree) when it's visible, so focused keys reach it
			// before the tab-level copy-hash handler below. The panel
			// opens unfocused, so `y` copies the hash; to copy the
			// message, open the fullscreen `InspectCommit` popup.
			if self.commit_details.is_visible() {
				let details_used = self.commit_details.event(ev)?;
				if details_used.is_consumed() {
					self.update_selection()?;
					return Ok(EventState::Consumed);
				}
			}

			if let Event::Key(k) = ev {
				if self.viewing_branch.is_some()
					&& [
						self.key_config.keys.log_tag_commit,
						self.key_config.keys.status_reset_item,
						self.key_config.keys.log_reset_commit,
						self.key_config.keys.log_reword_commit,
						self.key_config.keys.log_interactive_rebase,
						self.key_config.keys.log_commit_actions,
					]
					.iter()
					.any(|binding| key_match(k, *binding))
				{
					return Ok(EventState::Consumed);
				}
				if key_match(k, self.key_config.keys.pane_zoom)
					&& self.commit_details.is_visible()
				{
					if self.split.toggle_zoom() {
						self.commit_details.focus_details();
					}
					return Ok(EventState::Consumed);
				}
				if key_match(k, self.key_config.keys.enter)
					&& (self.selected_commit().is_some()
						|| self.commit_details.is_visible())
				{
					self.commit_details.toggle_visible()?;
					if self.commit_details.is_visible() {
						self.commit_details.focus_details();
					} else {
						self.split.set_zoomed(false);
					}
					self.update_selection()?;
					return Ok(EventState::Consumed);
				} else if key_match(
					k,
					self.key_config.keys.exit_popup,
				) {
					if self.is_search_pending() {
						self.cancel_search();
					} else if self.can_close_search() {
						self.list.set_highlighting(None);
						self.list.set_filter(None);
						self.search = LogSearch::Off;
						self.update_selection()?;
					} else if self.viewing_branch.is_some() {
						self.return_to_head()?;
						self.update()?;
					}
					return Ok(EventState::Consumed);
				} else if key_match(k, self.key_config.keys.copy) {
					try_or_popup!(
						self,
						strings::popup_fail_copy(),
						self.list.copy_commit_hash()
					);
					return Ok(EventState::Consumed);
				} else if key_match(
					k,
					self.key_config.keys.log_commit_actions,
				) && !self.is_search_pending()
				{
					return self.list.selected_entry().map_or(
						Ok(EventState::NotConsumed),
						|entry| {
							self.queue.push(
								InternalEvent::OpenCommitActions {
									id: entry.id,
									summary: entry.msg.to_string(),
								},
							);
							Ok(EventState::Consumed)
						},
					);
				} else if key_match(
					k,
					self.key_config.keys.log_tag_commit,
				) {
					return self.selected_commit().map_or(
						Ok(EventState::NotConsumed),
						|id| {
							self.queue
								.push(InternalEvent::TagCommit(id));
							Ok(EventState::Consumed)
						},
					);
				} else if key_match(
					k,
					self.key_config.keys.move_right,
				) && self.commit_details.is_visible()
				{
					self.inspect_commit();
					return Ok(EventState::Consumed);
				} else if key_match(
					k,
					self.key_config.keys.select_branch,
				) && !self.is_search_pending()
				{
					self.queue.push(InternalEvent::SelectBranch);
					return Ok(EventState::Consumed);
				} else if key_match(
					k,
					self.key_config.keys.status_reset_item,
				) && !self.is_search_pending()
				{
					try_or_popup!(
						self,
						"revert error:",
						self.revert_commit()
					);

					return Ok(EventState::Consumed);
				} else if key_match(
					k,
					self.key_config.keys.open_file_tree,
				) && !self.is_search_pending()
				{
					return self.selected_commit().map_or(
						Ok(EventState::NotConsumed),
						|id| {
							self.queue.push(
								InternalEvent::OpenPopup(
									StackablePopupOpen::FileTree(
										FileTreeOpen::new(id),
									),
								),
							);
							Ok(EventState::Consumed)
						},
					);
				} else if key_match(k, self.key_config.keys.tags) {
					self.queue.push(InternalEvent::Tags);
					return Ok(EventState::Consumed);
				} else if key_match(
					k,
					self.key_config.keys.log_reset_commit,
				) && !self.is_search_pending()
				{
					return self.selected_commit().map_or(
						Ok(EventState::NotConsumed),
						|id| {
							self.queue.push(
								InternalEvent::OpenResetPopup(id),
							);
							Ok(EventState::Consumed)
						},
					);
				} else if key_match(
					k,
					self.key_config.keys.log_reword_commit,
				) && !self.is_search_pending()
				{
					return self.selected_commit().map_or(
						Ok(EventState::NotConsumed),
						|id| {
							self.queue.push(
								InternalEvent::RewordCommit(id),
							);
							Ok(EventState::Consumed)
						},
					);
				} else if key_match(
					k,
					self.key_config.keys.log_interactive_rebase,
				) && !self.is_search_pending()
				{
					return self.selected_commit().map_or(
						Ok(EventState::NotConsumed),
						|id| {
							self.queue.push(
								InternalEvent::OpenInteractiveRebase(
									id,
								),
							);
							Ok(EventState::Consumed)
						},
					);
				} else if key_match(k, self.key_config.keys.log_find)
					&& self.can_start_search()
				{
					self.queue
						.push(InternalEvent::OpenLogSearchPopup);
					return Ok(EventState::Consumed);
				} else if key_match(
					k,
					self.key_config.keys.compare_commits,
				) && self.list.marked_count() > 0
					&& !self.is_search_pending()
				{
					if self.list.marked_count() == 1 {
						// compare against head
						self.queue.push(InternalEvent::OpenPopup(
							StackablePopupOpen::CompareCommits(
								InspectCommitOpen::new(
									self.list.marked_commits()[0],
								),
							),
						));
						return Ok(EventState::Consumed);
					} else if self.list.marked_count() == 2 {
						//compare two marked commits
						let marked = self.list.marked_commits();
						self.queue.push(InternalEvent::OpenPopup(
							StackablePopupOpen::CompareCommits(
								InspectCommitOpen {
									commit_id: marked[0],
									compare_id: Some(marked[1]),
									tags: None,
									file: None,
								},
							),
						));
						return Ok(EventState::Consumed);
					}
				}
			}
		}

		Ok(EventState::NotConsumed)
	}

	#[allow(clippy::too_many_lines)]
	fn commands(
		&self,
		out: &mut Vec<CommandInfo>,
		force_all: bool,
	) -> CommandBlocking {
		if self.visible || force_all {
			self.list.commands(out, force_all);
		}

		self.exit_commands(out, force_all);

		out.push(CommandInfo::new(
			strings::commands::log_details_toggle(&self.key_config),
			self.selected_commit().is_some()
				|| self.commit_details.is_visible(),
			self.visible,
		));

		out.push(
			CommandInfo::new(
				strings::commands::commit_details_open(
					&self.key_config,
				),
				true,
				(self.visible && self.commit_details.is_visible())
					|| force_all,
			)
			.hidden(),
		);

		out.push(
			CommandInfo::new(
				strings::commands::compare_with_head(
					&self.key_config,
				),
				self.list.marked_count() == 1,
				(self.visible
					&& !self.is_search_pending()
					&& self.list.marked_count() <= 1)
					|| force_all,
			)
			.hidden(),
		);

		out.push(
			CommandInfo::new(
				strings::commands::compare_commits(&self.key_config),
				true,
				(self.visible
					&& !self.is_search_pending()
					&& self.list.marked_count() == 2)
					|| force_all,
			)
			.hidden(),
		);

		out.push(CommandInfo::new(
			strings::commands::copy_hash(&self.key_config),
			self.selected_commit().is_some(),
			self.visible || force_all,
		));

		out.push(
			CommandInfo::new(
				strings::commands::log_tag_commit(&self.key_config),
				self.selected_commit().is_some()
					&& self.viewing_branch.is_none(),
				self.visible || force_all,
			)
			.hidden(),
		);

		out.push(
			CommandInfo::new(
				strings::commands::log_checkout_commit(
					&self.key_config,
				),
				self.selected_commit().is_some()
					&& self.viewing_branch.is_none(),
				self.visible || force_all,
			)
			.hidden(),
		);

		out.push(CommandInfo::new(
			strings::commands::inspect_file_tree(&self.key_config),
			self.selected_commit().is_some(),
			(self.visible && !self.is_search_pending()) || force_all,
		));

		out.push(
			CommandInfo::new(
				strings::commands::revert_commit(&self.key_config),
				self.selected_commit().is_some()
					&& self.viewing_branch.is_none(),
				(self.visible && !self.is_search_pending())
					|| force_all,
			)
			.hidden(),
		);

		out.push(
			CommandInfo::new(
				strings::commands::log_reset_commit(&self.key_config),
				self.selected_commit().is_some()
					&& self.viewing_branch.is_none(),
				(self.visible && !self.is_search_pending())
					|| force_all,
			)
			.hidden(),
		);
		out.push(
			CommandInfo::new(
				strings::commands::log_reword_commit(
					&self.key_config,
				),
				self.selected_commit().is_some()
					&& self.viewing_branch.is_none(),
				(self.visible && !self.is_search_pending())
					|| force_all,
			)
			.hidden(),
		);
		out.push(
			CommandInfo::new(
				strings::commands::log_interactive_rebase(
					&self.key_config,
				),
				self.selected_commit().is_some()
					&& self.viewing_branch.is_none(),
				(self.visible && !self.is_search_pending())
					|| force_all,
			)
			.hidden(),
		);
		out.push(CommandInfo::new(
			strings::commands::log_find_commit(&self.key_config),
			self.can_start_search(),
			self.visible || force_all,
		));
		out.push(
			CommandInfo::new(
				strings::commands::log_commit_actions(
					&self.key_config,
				),
				self.selected_commit().is_some()
					&& self.viewing_branch.is_none(),
				(self.visible
					&& !self.is_search_pending()
					&& self.viewing_branch.is_none())
					|| force_all,
			)
			.order(order::AVERAGE),
		);

		visibility_blocking(self)
	}

	fn is_visible(&self) -> bool {
		self.visible
	}

	fn hide(&mut self) {
		self.visible = false;
		self.git_log.set_background();
	}

	fn show(&mut self) -> Result<()> {
		self.visible = true;

		// The final CommitFilter notification may have arrived while hidden.
		// Apply the result before update() refreshes the selection and details.
		self.update_search_state();

		self.git_local_branches.spawn(AsyncBranchesJob::new(
			self.repo.borrow().clone(),
			true,
		));

		self.git_remote_branches.spawn(AsyncBranchesJob::new(
			self.repo.borrow().clone(),
			false,
		));

		self.update()?;

		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::keys::GituiKeyEvent;
	use asyncgit::sync::SearchFields;
	use crossbeam_channel::{unbounded, Receiver};
	use std::time::Instant;

	fn fixture() -> (
		tempfile::TempDir,
		Environment,
		Receiver<AsyncGitNotification>,
		CommitId,
		CommitId,
	) {
		let (dir, repo) = git2_testing::repo_init();
		let parent = repo.head().unwrap().peel_to_commit().unwrap();
		let tree = parent.tree().unwrap();
		let signature = repo.signature().unwrap();
		let head = repo
			.commit(
				Some("HEAD"),
				&signature,
				&signature,
				"current branch",
				&tree,
				&[&parent],
			)
			.unwrap();
		repo.reference(
			"refs/heads/feature",
			parent.id(),
			false,
			"test",
		)
		.unwrap();
		let branch = repo
			.commit(
				Some("refs/heads/feature"),
				&signature,
				&signature,
				"feature only",
				&tree,
				&[&parent],
			)
			.unwrap();
		let mut env = Environment::test_env();
		*env.repo.borrow_mut() = dir.path().to_str().unwrap().into();
		let (sender, receiver) = unbounded();
		env.sender_git = sender;
		(dir, env, receiver, head.into(), branch.into())
	}

	fn finish_loading(log: &mut Revlog) {
		let deadline = Instant::now() + Duration::from_secs(10);
		while log.git_log.is_pending() {
			assert!(
				Instant::now() < deadline,
				"log did not finish loading"
			);
			std::thread::sleep(Duration::from_millis(5));
		}
		log.update().unwrap();
	}

	fn press(log: &mut Revlog, key: GituiKeyEvent) {
		assert!(log
			.event(&Event::Key((&key).into()))
			.unwrap()
			.is_consumed());
	}

	fn finish_search(log: &mut Revlog) {
		let deadline = Instant::now() + Duration::from_secs(10);
		while log.is_search_pending() {
			assert!(
				Instant::now() < deadline,
				"search did not finish"
			);
			log.update_search_state();
			std::thread::sleep(Duration::from_millis(5));
		}
	}

	#[test]
	fn direct_revert_skips_unpublished_head() {
		let (_dir, env, _receiver, head, _branch) = fixture();
		let mut log = Revlog::new(&env);
		log.show().unwrap();
		finish_loading(&mut log);
		assert_eq!(log.selected_commit(), Some(head));
		env.queue.clear();
		press(&mut log, env.key_config.keys.status_reset_item);
		assert!(env.queue.pop().is_none());
		assert!(sync::revert_head(&env.repo.borrow()).is_err());
	}

	#[test]
	fn search_finished_while_hidden_is_resolved_on_return() {
		for cancel in [false, true] {
			let (_dir, env, receiver, head, _branch) = fixture();
			let mut log = Revlog::new(&env);
			log.visible = true;
			log.update().unwrap();
			finish_loading(&mut log);
			let parent = log.list.copy_items()[1];

			log.search(LogFilterSearchOptions {
				search_pattern: "current branch".into(),
				fields: SearchFields::MESSAGE_SUMMARY,
				options: SearchOptions::FILTER_RESULTS,
			});
			if cancel {
				press(&mut log, env.key_config.keys.exit_popup);
			}
			log.hide();

			// Progress and completion share a notification. Wait for
			// the worker to finish before returning to the log.
			let deadline = Instant::now() + Duration::from_secs(10);
			loop {
				let event = receiver.recv_deadline(deadline).unwrap();
				log.update_git(event).unwrap();
				if event == AsyncGitNotification::CommitFilter
					&& !matches!(
						&log.search,
						LogSearch::Searching(job, ..) if job.is_pending()
					) {
					break;
				}
			}

			log.show().unwrap();
			assert!(log.can_start_search());
			assert_eq!(log.is_in_search_mode(), !cancel);
			assert_eq!(log.selected_commit(), Some(head));
			assert_eq!(
				log.list.select_commit(parent).is_ok(),
				cancel
			);
		}
	}

	#[test]
	fn search_filter_shows_matches_and_restores_full_history() {
		let (_dir, env, _receiver, head, _branch) = fixture();
		let mut log = Revlog::new(&env);
		log.visible = true;
		log.update().unwrap();
		finish_loading(&mut log);
		let all_commits = log.list.copy_items();
		assert!(all_commits.len() > 1);

		let options =
			|pattern: &str, filter| LogFilterSearchOptions {
				search_pattern: pattern.into(),
				fields: SearchFields::MESSAGE_SUMMARY,
				options: if filter {
					SearchOptions::FILTER_RESULTS
				} else {
					SearchOptions::empty()
				},
			};

		log.search(options("current branch", true));
		finish_search(&mut log);
		assert_eq!(log.selected_commit(), Some(head));
		assert!(log.list.select_commit(all_commits[1]).is_err());
		assert_eq!(log.list.copy_items(), all_commits);

		log.search(options("never-matches-this-commit", true));
		finish_search(&mut log);
		assert!(log.list.selected_entry().is_none());
		assert!(log.list.select_commit(head).is_err());
		assert_eq!(log.list.copy_items(), all_commits);

		press(&mut log, env.key_config.keys.exit_popup);
		assert_eq!(log.list.copy_items(), all_commits);
		assert!(log.list.select_commit(all_commits[1]).is_ok());

		log.search(options("current branch", false));
		finish_search(&mut log);
		assert!(log.list.select_commit(all_commits[1]).is_ok());
		assert_eq!(log.list.highlighted_selection_info().1, 1);
	}

	#[test]
	fn branch_history_clears_marks_and_search_before_returning_to_head(
	) {
		let (_dir, env, _receiver, head, branch) = fixture();
		let mut log = Revlog::new(&env);
		log.visible = true;
		log.update().unwrap();
		finish_loading(&mut log);
		assert_eq!(log.selected_commit(), Some(head));
		press(&mut log, env.key_config.keys.log_mark_commit);
		assert_eq!(log.list.marked_count(), 1);
		log.search = LogSearch::Results(LogSearchResult {
			options: LogFilterSearchOptions::default(),
			duration: Duration::ZERO,
		});

		log.view_branch(
			"refs/heads/feature".into(),
			"feature".into(),
		)
		.unwrap();
		assert!(!log.is_in_search_mode());
		assert_eq!(log.list.marked_count(), 0);
		assert!(log.list.copy_items().is_empty());
		finish_loading(&mut log);
		assert_eq!(log.selected_commit(), Some(branch));
		assert!(!log.list.copy_items().contains(&head));
		assert_eq!(sync::get_head(&env.repo.borrow()).unwrap(), head);

		log.search = LogSearch::Results(LogSearchResult {
			options: LogFilterSearchOptions::default(),
			duration: Duration::ZERO,
		});
		press(&mut log, env.key_config.keys.exit_popup);
		assert!(!log.is_in_search_mode());
		assert!(log.viewing_branch.is_some());
		press(&mut log, env.key_config.keys.exit_popup);
		finish_loading(&mut log);
		assert!(log.viewing_branch.is_none());
		assert_eq!(log.selected_commit(), Some(head));
		assert!(!log.list.copy_items().contains(&branch));
	}

	#[test]
	fn branch_history_blocks_mutations_but_keeps_inspection() {
		let (_dir, env, _receiver, head, branch) = fixture();
		let mut log = Revlog::new(&env);
		log.visible = true;
		log.view_branch(
			"refs/heads/feature".into(),
			"feature".into(),
		)
		.unwrap();
		finish_loading(&mut log);
		assert_eq!(log.selected_commit(), Some(branch));
		env.queue.clear();
		for key in [
			env.key_config.keys.log_checkout_commit,
			env.key_config.keys.log_reset_commit,
			env.key_config.keys.log_reword_commit,
			env.key_config.keys.log_interactive_rebase,
			env.key_config.keys.status_reset_item,
			env.key_config.keys.log_tag_commit,
			env.key_config.keys.log_commit_actions,
		] {
			press(&mut log, key);
			assert!(env.queue.pop().is_none());
			assert_eq!(
				sync::get_head(&env.repo.borrow()).unwrap(),
				head
			);
		}
		let mut commands = Vec::new();
		log.commands(&mut commands, false);
		for text in [
			strings::commands::log_checkout_commit(&env.key_config),
			strings::commands::log_reset_commit(&env.key_config),
			strings::commands::log_reword_commit(&env.key_config),
			strings::commands::log_interactive_rebase(
				&env.key_config,
			),
			strings::commands::revert_commit(&env.key_config),
			strings::commands::log_tag_commit(&env.key_config),
			strings::commands::log_commit_actions(&env.key_config),
		] {
			assert!(
				!commands
					.iter()
					.find(|c| c.text == text)
					.unwrap()
					.enabled
			);
		}
		press(&mut log, env.key_config.keys.open_file_tree);
		assert!(matches!(
			env.queue.pop(),
			Some(InternalEvent::OpenPopup(
				StackablePopupOpen::FileTree(_)
			))
		));
		press(&mut log, env.key_config.keys.exit_popup);
		finish_loading(&mut log);
		env.queue.clear();
		press(&mut log, env.key_config.keys.log_reword_commit);
		assert!(
			matches!(env.queue.pop(), Some(InternalEvent::RewordCommit(id)) if id == head)
		);
	}

	#[test]
	fn invalid_branch_preserves_history_and_deleted_branch_returns_to_head(
	) {
		let (_dir, env, _receiver, head, branch) = fixture();
		let mut log = Revlog::new(&env);
		log.visible = true;
		log.view_branch(
			"refs/heads/feature".into(),
			"feature".into(),
		)
		.unwrap();
		finish_loading(&mut log);
		assert!(log
			.view_branch(
				"refs/heads/missing".into(),
				"missing".into()
			)
			.is_err());
		assert_eq!(log.viewing_branch.as_deref(), Some("feature"));
		assert_eq!(log.selected_commit(), Some(branch));
		sync::delete_branch(&env.repo.borrow(), "refs/heads/feature")
			.unwrap();
		env.queue.clear();
		log.update().unwrap();
		assert!(log.viewing_branch.is_none());
		assert!(matches!(
			env.queue.pop(),
			Some(InternalEvent::ShowErrorMsg(_))
		));
		finish_loading(&mut log);
		assert_eq!(log.selected_commit(), Some(head));
	}
}
