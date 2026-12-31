use crate::{
	args::CliArgs,
	cmdbar::{CommandBar, PrimaryCta},
	components::{
		command_pump, event_pump, CommandInfo,
		Component, DrawableComponent, FuzzyFinderTarget,
	},
	i18n::{current_language, tr, UiLanguage},
	input::{Input, InputEvent, InputState},
	keys::{
		key_match, key_match_punctuation, KeyConfig, SharedKeyConfig,
	},
	options::{Options, SharedOptions},
	overlay_registry,
	popup_stack::PopupStack,
	popups::{
		draw_lfs_progress, AppOption, BlameFilePopup,
		CheckoutOptionPopup, CommitActionsPopup, CommitPopup,
		CompareCommitsPopup, ConfirmPopup, ConflictResolverPopup,
		ContentSearchPopup, CreateBranchPopup, CreateRemotePopup,
		ExternalEditorPopup, FetchPopup, FileRevlogPopup,
		FuzzyFindPopup, GotoLinePopup, InspectCommitPopup,
		InteractiveRebasePopup, LogSearchPopup, MsgPopup,
		OptionsPopup, PullPopup, PushPopup, PushTagsPopup,
		RenameBranchPopup, RenameRemotePopup, ResetPopup,
		RevisionFilesPopup, StashMsgPopup, StashingOptions,
		TagCommitPopup, UpdateRemoteUrlPopup,
	},
	queue::{
		Action, AppTabs, InternalEvent, NeedsUpdate, Queue,
		StackablePopupOpen,
	},
	repo_operation::{
		literal_selection, OperationOutcome, PatchEdit, PendingOperation,
		RepoOperation,
	},
	strings::{self, order},
	tabs::{FilesTab, LfsTab, RefsSubTab, RefsTab, Revlog, StashList, Status},
	try_or_popup,
	ui::{
		style::{SharedTheme, Theme, ThemePreset},
		SplitSlot, Toast,
	},
	AsyncAppNotification, AsyncNotification,
};
use anyhow::{bail, Result};
use asyncgit::{
	sync::{
		self,
		utils::repo_work_dir,
		RepoPathRef, RepoState,
	},
	AsyncGitNotification, PushType,
};
use crossbeam_channel::Sender;
use crossterm::event::{Event, KeyEvent, MouseButton, MouseEventKind};
use unicode_width::UnicodeWidthStr;
use ratatui::{
	layout::{
		Alignment, Constraint, Direction, Layout, Margin, Rect,
	},
	text::{Line, Span},
	widgets::{Block, Borders, Paragraph, Tabs},
	Frame,
};
use std::{
	cell::{Cell, RefCell},
	path::{Path, PathBuf},
	rc::Rc,
	time::Instant,
};

/// the main app type
#[allow(clippy::struct_excessive_bools)]
pub struct App {
	repo: RepoPathRef,
	do_quit: bool,
	msg_popup: MsgPopup,
	confirm_popup: ConfirmPopup,
	conflict_resolver_popup: ConflictResolverPopup,
	interactive_rebase_popup: InteractiveRebasePopup,
	commit_popup: CommitPopup,
	blame_file_popup: BlameFilePopup,
	file_revlog_popup: FileRevlogPopup,
	stashmsg_popup: StashMsgPopup,
	inspect_commit_popup: InspectCommitPopup,
	compare_commits_popup: CompareCommitsPopup,
	external_editor_popup: ExternalEditorPopup,
	revision_files_popup: RevisionFilesPopup,
	fuzzy_find_popup: FuzzyFindPopup,
	log_search_popup: LogSearchPopup,
	content_search_popup: ContentSearchPopup,
	push_popup: PushPopup,
	push_tags_popup: PushTagsPopup,
	pull_popup: PullPopup,
	fetch_popup: FetchPopup,
	tag_commit_popup: TagCommitPopup,
	create_branch_popup: CreateBranchPopup,
	create_remote_popup: CreateRemotePopup,
	rename_remote_popup: RenameRemotePopup,
	update_remote_url_popup: UpdateRemoteUrlPopup,
	rename_branch_popup: RenameBranchPopup,
	commit_actions_popup: CommitActionsPopup,
	options_popup: OptionsPopup,
	reset_popup: ResetPopup,
	checkout_option_popup: CheckoutOptionPopup,
	file_copy: Option<crate::popups::CopyFileContent>,
	repo_operation: Option<PendingOperation>,
	repo_operation_sender: Sender<AsyncAppNotification>,
	cmdbar: RefCell<CommandBar>,
	toast: Toast,
	top_bar_area: Cell<Rect>,
	tab_hit_ranges: RefCell<Vec<(u16, u16)>>,
	repo_uses_lfs: bool,
	lfs_tab_forced: bool,
	tab: usize,
	revlog: Revlog,
	status_tab: Status,
	refs_tab: RefsTab,
	stashlist_tab: StashList,
	files_tab: FilesTab,
	lfs_tab: LfsTab,
	queue: Queue,
	theme: SharedTheme,
	theme_path: PathBuf,
	key_config: SharedKeyConfig,
	input: Input,
	popup_stack: PopupStack,
	options: SharedOptions,
	goto_line_popup: GotoLinePopup,

	// "Flags"
	requires_redraw: Cell<bool>,
	spinner_active: bool,
	spinner_idx: usize,
	file_to_open: Option<(String, Option<u32>)>,
	diff_to_open: Option<(String, asyncgit::DiffType)>,
}

pub struct Environment {
	/// Shared status snapshot for remote commands across tabs and popups.
	pub can_sync: Rc<Cell<bool>>,
	pub can_stash: Rc<Cell<bool>>,
	pub queue: Queue,
	pub theme: SharedTheme,
	pub key_config: SharedKeyConfig,
	pub repo: RepoPathRef,
	pub options: SharedOptions,
	pub sender_git: Sender<AsyncGitNotification>,
	pub sender_app: Sender<AsyncAppNotification>,
}

/// The need to construct a "whatever" environment only arises in testing right now
#[cfg(test)]
impl Environment {
	pub fn test_env() -> Self {
		use crossbeam_channel::unbounded;
		Self {
			can_sync: Rc::default(),
			can_stash: Rc::default(),
			queue: Queue::new(),
			theme: Default::default(),
			key_config: Default::default(),
			repo: RefCell::new(sync::RepoPath::Path(
				Default::default(),
			)),
			options: Rc::new(RefCell::new(Options::test_env())),
			sender_git: unbounded().0,
			sender_app: unbounded().0,
		}
	}
}

/// Only the top visible layer receives pointer events. Even an ignored
/// event must not fall through to a tab underneath a popup.
fn dispatch_input(
	event: &Event,
	layers: &mut [&mut dyn Component],
) -> Result<bool> {
	if matches!(event, Event::Mouse(_)) {
		let Some(view) = layers.iter_mut().find(|c| c.is_visible())
		else {
			return Ok(false);
		};
		return Ok(view.event(event)?.is_consumed());
	}
	Ok(event_pump(event, layers)?.is_consumed())
}

// public interface
impl App {
	///
	#[allow(clippy::too_many_lines)]
	pub fn new(
		cliargs: CliArgs,
		sender_git: Sender<AsyncGitNotification>,
		sender_app: Sender<AsyncAppNotification>,
		input: Input,
		theme: Theme,
		key_config: KeyConfig,
	) -> Result<Self> {
		let repo = RefCell::new(cliargs.repo_path.clone());
		log::trace!("open repo at: {repo:?}");

		let theme_path = cliargs.theme.clone();
		let options = Options::new(repo.clone());
		let persisted_preset = options.borrow().theme_preset();
		let initial_theme = if persisted_preset == ThemePreset::Auto {
			theme
		} else {
			Theme::for_preset(persisted_preset, &theme_path)
		};

		let env = Environment {
			can_sync: Rc::default(),
			can_stash: Rc::default(),
			queue: Queue::new(),
			theme: SharedTheme::new(initial_theme),
			key_config: Rc::new(key_config),
			options,
			repo,
			sender_git,
			sender_app,
		};

		crate::i18n::set_current_language(
			env.options.borrow().ui_language(),
		);

		let mut select_file: Option<PathBuf> = None;
		let tab = if let Some(file) = cliargs.select_file {
			// convert to relative git path
			if let Ok(abs) = file.canonicalize() {
				if let Ok(path) = abs.strip_prefix(
					env.repo.borrow().gitpath().canonicalize()?,
				) {
					select_file = Some(Path::new(".").join(path));
				}
			}
			3
		} else {
			env.options.borrow().current_tab()
		};

		let repo_uses_lfs =
			repo_work_dir(&env.repo.borrow()).is_ok_and(|dir| {
				let root = Path::new(&dir);
				root.join(".lfsconfig").exists()
					|| std::fs::read_to_string(
						root.join(".gitattributes"),
					)
					.is_ok_and(|attrs| attrs.contains("filter=lfs"))
			});

		if env.options.borrow().mouse_support() {
			crate::set_mouse_capture(true);
		}

		let mut app = Self {
			input,
			confirm_popup: ConfirmPopup::new(&env),
			conflict_resolver_popup: ConflictResolverPopup::new(&env),
			interactive_rebase_popup: InteractiveRebasePopup::new(&env),
			commit_popup: CommitPopup::new(&env),
			blame_file_popup: BlameFilePopup::new(
				&env,
				&strings::blame_title(&env.key_config),
			),
			file_revlog_popup: FileRevlogPopup::new(&env),
			revision_files_popup: RevisionFilesPopup::new(&env),
			stashmsg_popup: StashMsgPopup::new(&env),
			inspect_commit_popup: InspectCommitPopup::new(&env),
			compare_commits_popup: CompareCommitsPopup::new(&env),
			external_editor_popup: ExternalEditorPopup::new(&env),
			push_popup: PushPopup::new(&env),
			push_tags_popup: PushTagsPopup::new(&env),
			reset_popup: ResetPopup::new(&env),
			pull_popup: PullPopup::new(&env),
			fetch_popup: FetchPopup::new(&env),
			tag_commit_popup: TagCommitPopup::new(&env),
			create_branch_popup: CreateBranchPopup::new(&env),
			create_remote_popup: CreateRemotePopup::new(&env),
			rename_remote_popup: RenameRemotePopup::new(&env),
			update_remote_url_popup: UpdateRemoteUrlPopup::new(&env),
			rename_branch_popup: RenameBranchPopup::new(&env),
			commit_actions_popup: CommitActionsPopup::new(&env),
			options_popup: OptionsPopup::new(&env),
			log_search_popup: LogSearchPopup::new(&env),
			fuzzy_find_popup: FuzzyFindPopup::new(&env),
			content_search_popup: ContentSearchPopup::new(&env),
			do_quit: false,
			cmdbar: RefCell::new(CommandBar::new(
				env.theme.clone(),
				env.key_config.clone(),
			)),
			toast: Toast::default(),
			top_bar_area: Cell::new(Rect::default()),
			tab_hit_ranges: RefCell::new(Vec::new()),
			repo_uses_lfs,
			lfs_tab_forced: false,
			msg_popup: MsgPopup::new(&env),
			revlog: Revlog::new(&env),
			status_tab: Status::new(&env),
			refs_tab: RefsTab::new(&env),
			stashlist_tab: StashList::new(&env),
			files_tab: FilesTab::new(&env, select_file),
			lfs_tab: LfsTab::new(&env),
			checkout_option_popup: CheckoutOptionPopup::new(&env),
			file_copy: None,
			repo_operation: None,
			repo_operation_sender: env.sender_app.clone(),
			goto_line_popup: GotoLinePopup::new(&env),
			tab: 0,
			queue: env.queue,
			theme: env.theme,
			theme_path,
			options: env.options,
			key_config: env.key_config,
			requires_redraw: Cell::new(false),
			spinner_active: false,
			spinner_idx: 0,
			file_to_open: None,
			diff_to_open: None,
			repo: env.repo,
			popup_stack: PopupStack::default(),
		};

		app.set_tab(tab)?;
		if let Some(warning) =
			app.options.borrow_mut().take_startup_warning()
		{
			app.toast.show_warning(warning);
		}
		app.cmdbar.borrow_mut().set_loading_hint(Some(
			tr("Loading repository…", "正在加载仓库…").to_owned(),
		));

		Ok(app)
	}

	///
	pub fn draw(&self, f: &mut Frame) -> Result<()> {
		let fsize = f.area();

		if fsize.width < 20 || fsize.height < 6 {
			let msg = match current_language() {
				UiLanguage::En => format!(
					"Terminal too small ({}x{})\nResize to >= 60x16 · [q] Quit",
					fsize.width, fsize.height
				),
				UiLanguage::Zh => format!(
					"终端尺寸过小 ({}x{})\n建议调整至 ≥ 60x16 · 按 [q] 退出",
					fsize.width, fsize.height
				),
			};
			f.render_widget(
				ratatui::widgets::Paragraph::new(msg)
					.alignment(ratatui::layout::Alignment::Center)
					.style(self.theme.warning()),
				fsize,
			);
			return Ok(());
		}

		self.cmdbar.borrow_mut().refresh_width(fsize.width);

		let chunks_main = Layout::default()
			.direction(Direction::Vertical)
			.constraints([
				Constraint::Length(2),
				Constraint::Min(2),
				Constraint::Length(self.cmdbar.borrow().height()),
			])
			.split(fsize);

		self.cmdbar.borrow().draw(f, chunks_main[2]);

		self.draw_top_bar(f, chunks_main[0]);

		let fullscreen_popup_open =
			self.any_fullscreen_popup_visible();

		if !fullscreen_popup_open {
			match self.tab {
				0 => self.status_tab.draw(f, chunks_main[1])?,
				1 => self.revlog.draw(f, chunks_main[1])?,
				2 => self.refs_tab.draw(f, chunks_main[1])?,
				3 => self.files_tab.draw(f, chunks_main[1])?,
				4 => self.stashlist_tab.draw(f, chunks_main[1])?,
				5 => self.lfs_tab.draw(f, chunks_main[1])?,
				_ => bail!("unknown tab"),
			}
		}

		let popup_area = Layout::default()
			.direction(Direction::Vertical)
			.constraints([
				Constraint::Min(1),
				Constraint::Length(self.cmdbar.borrow().height()),
			])
			.split(fsize)[0];

		let lfs_progress = self
			.repo_operation
			.as_ref()
			.filter(|op| !op.is_cancelled())
			.and_then(PendingOperation::lfs_progress);

		self.draw_registered_overlays(
			f,
			popup_area,
			lfs_progress.is_some(),
		)?;

		if let (Some(operation), Some(progress)) =
			(&self.repo_operation, lfs_progress)
		{
			self.theme.with(|theme| {
				draw_lfs_progress(f, theme, operation.label, progress);
			});
		}
		let toast_area = Rect {
			height: fsize.height.saturating_sub(
				self.cmdbar.borrow().height().saturating_sub(1),
			),
			..fsize
		};
		self.theme.with(|theme| {
			self.toast.draw(f, toast_area, theme);
		});

		Ok(())
	}

	///
	#[allow(clippy::too_many_lines)]
	pub fn event(&mut self, ev: InputEvent) -> Result<bool> {
		log::trace!("event: {ev:?}");

		let mut consumed_event = false;

		if let InputEvent::Input(ev) = ev {
			if self.check_hard_exit(&ev)
				|| (self.repo_operation.is_none()
					&& self.check_quit(&ev))
			{
				return Ok(true);
			}
			if let Some(operation) = &self.repo_operation {
				if matches!(&ev, Event::Key(k) if key_match(k, self.key_config.keys.exit_popup))
					&& operation.cancel()
				{
					self.update_commands();
					self.requires_redraw.set(true);
					return Ok(true);
				}
				if !self.can_browse_while_busy(&ev) {
					if matches!(ev, Event::Key(_)) {
						self.toast.show_warning(
							self.operation_hint(operation),
						);
					}
					return Ok(true);
				}
			}

			// Allow dismissing toast or toggling bottom command bar via mouse.
			if let Event::Mouse(mouse) = &ev {
				if self.toast.handle_mouse(*mouse)
					|| self.cmdbar.borrow_mut().handle_mouse(*mouse)
				{
					return Ok(true);
				}
			}

			// Handle mouse click on top tab bar when no popup is open.
			if !self.any_popup_visible() && !self.has_tab_popup() {
				if let Event::Mouse(mouse) = &ev {
					if matches!(
						mouse.kind,
						MouseEventKind::Down(MouseButton::Left)
					) {
						let bar = self.top_bar_area.get();
						if mouse.row == bar.y
							&& mouse.column >= bar.x
							&& mouse.column < bar.right()
						{
							let clicked_tab = self
								.tab_hit_ranges
								.borrow()
								.iter()
								.position(|&(start, end)| {
									mouse.column >= start
										&& mouse.column < end
								});
							if let Some(tab_idx) = clicked_tab {
								self.set_tab(tab_idx)?;
								self.process_queue(
									NeedsUpdate::COMMANDS,
								)?;
								return Ok(true);
							}
						}
					}
				}
			}

			let mut flags = NeedsUpdate::empty();

			if dispatch_input(&ev, &mut self.components_mut())? {
				consumed_event = true;
				flags.insert(NeedsUpdate::COMMANDS);
			} else if let Event::Key(k) = &ev {
				let new_flags = if key_match(
					k,
					self.key_config.keys.stashing_save,
				) && self.tab == 0
					&& self.status_tab.can_stash()
					&& !self.any_popup_visible()
				{
					self.stashmsg_popup.options(StashingOptions {
						stash_untracked: true,
						keep_index: false,
					});
					self.stashmsg_popup.show()?;
					NeedsUpdate::COMMANDS
				} else if (key_match_punctuation(
					k,
					self.key_config.keys.split_narrower,
				) || key_match_punctuation(
					k,
					self.key_config.keys.split_wider,
				)) && (!self.any_popup_visible()
					|| self.inspect_commit_popup.is_visible()
					|| self.compare_commits_popup.is_visible()
					|| self.file_revlog_popup.is_visible()
					|| self.revision_files_popup.is_visible())
				{
					let delta = if key_match_punctuation(
						k,
						self.key_config.keys.split_wider,
					) {
						5
					} else {
						-5
					};
					self.adjust_active_split(delta);
					NeedsUpdate::empty()
				} else if key_match(
					k,
					self.key_config.keys.tab_toggle,
				) {
					self.toggle_tabs(false)?;
					NeedsUpdate::COMMANDS
				} else if key_match(
					k,
					self.key_config.keys.tab_toggle_reverse,
				) {
					self.toggle_tabs(true)?;
					NeedsUpdate::COMMANDS
				} else if key_match(
					k,
					self.key_config.keys.tab_status,
				) || key_match(
					k,
					self.key_config.keys.tab_log,
				) || key_match(
					k,
					self.key_config.keys.tab_refs,
				) || key_match(
					k,
					self.key_config.keys.tab_files,
				) || key_match(
					k,
					self.key_config.keys.tab_stashing,
				) || key_match(
					k,
					self.key_config.keys.tab_stashes,
				) || key_match(
					k,
					self.key_config.keys.tab_lfs,
				) {
					self.switch_tab(k)?;
					NeedsUpdate::COMMANDS
				} else if key_match(
					k,
					self.key_config.keys.cmd_bar_toggle,
				) {
					self.cmdbar.borrow_mut().toggle_more();
					NeedsUpdate::empty()
				} else if key_match(
					k,
					self.key_config.keys.open_options,
				) {
					self.options_popup.show()?;
					NeedsUpdate::ALL
				} else if key_match(k, self.key_config.keys.open_lfs)
					&& self.repo_operation.is_none()
					&& !self.any_popup_visible()
				{
					self.open_lfs_tab()?;
					NeedsUpdate::COMMANDS
				} else {
					NeedsUpdate::empty()
				};

				flags.insert(new_flags);
			}

			self.process_queue(flags)?;
		} else if let InputEvent::State(polling_state) = ev {
			self.on_input_state(polling_state)?;
			consumed_event = true;
		}

		Ok(consumed_event)
	}

	fn on_input_state(
		&mut self,
		polling_state: InputState,
	) -> Result<()> {
		self.external_editor_popup.hide();
		if matches!(polling_state, InputState::Paused) {
			let result = if let Some((path, diff_type)) =
				self.diff_to_open.take()
			{
				self.open_external_diff(&path, &diff_type)
			} else if let Some((path, line)) =
				self.file_to_open.take()
			{
				ExternalEditorPopup::open_file_in_editor(
					&self.repo.borrow(),
					Path::new(&path),
					line,
				)
			} else {
				let changes = self.status_tab.get_files_changes()?;
				self.commit_popup.show_editor(changes)
			};

			if let Err(e) = result {
				let msg =
					format!("failed to launch external tool:\n{e}");
				log::error!("{}", msg.as_str());
				self.msg_popup.show_error(msg.as_str())?;
			}

			self.requires_redraw.set(true);
			self.input.set_polling(true);
		}
		Ok(())
	}

	fn open_external_diff(
		&self,
		path: &str,
		diff_type: &asyncgit::DiffType,
	) -> Result<()> {
		let command =
			self.options.borrow().external_diff_command()?;
		crate::external_diff::open(
			&self.repo.borrow(),
			path,
			diff_type,
			&command,
		)
	}

	/// `set_tab` has already started the selected tab's initial jobs.
	pub fn prepare_first_frame(&mut self) {
		if !self.status_tab.is_visible() {
			self.status_tab.refresh_repo_context();
		}
		self.update_commands();
		self.set_spinner_active(self.any_work_pending());
	}

	/// forward ticking to components that require it
	pub fn update(&mut self) -> Result<()> {
		log::trace!("update");

		self.commit_popup.update();
		self.status_tab.update()?;
		if self.refs_tab.is_visible()
			|| self.stashlist_tab.is_visible()
		{
			self.status_tab.refresh_status()?;
		}
		if !self.status_tab.is_visible() {
			self.status_tab.refresh_repo_context();
		}
		self.revlog.update()?;
		self.refs_tab.update();
		self.files_tab.update()?;
		self.stashlist_tab.update();
		self.reset_popup.update()?;

		self.update_commands();

		Ok(())
	}

	fn finish_background_read(
		&mut self,
		note: AsyncAppNotification,
	) -> Result<()> {
		match note {
			AsyncAppNotification::CopyFileContent => {
				if self
					.file_copy
					.as_ref()
					.is_some_and(|job| job.finish(&self.queue))
				{
					self.file_copy = None;
				}
			}
			AsyncAppNotification::RevisionResolved => {
				self.log_search_popup.finish_revision();
			}
			AsyncAppNotification::CommitDetails => {
				self.revlog.finish_details();
				self.stashlist_tab.finish_details();
				self.inspect_commit_popup.finish_details();
				self.compare_commits_popup.finish_details();
			}
			AsyncAppNotification::CommitRows => {
				self.revlog.finish_loading_rows();
				self.stashlist_tab.finish_loading_rows();
				self.file_revlog_popup.finish_loading_rows();
			}
			AsyncAppNotification::StashesLoaded => {
				self.stashlist_tab.finish_loading()?;
			}
			_ => (),
		}
		Ok(())
	}

	/// Whether this notification requires another frame.
	pub fn update_async(
		&mut self,
		ev: AsyncNotification,
	) -> Result<bool> {
		log::trace!("update_async: {ev:?}");
		if let AsyncNotification::App(
			AsyncAppNotification::LfsHeadUpdated(id),
		) = ev
		{
			return Ok(self.lfs_head_updated(id));
		}
		if ev
			== AsyncNotification::App(AsyncAppNotification::DiffReady)
		{
			self.update_commands();
			return Ok(true);
		}
		if ev
			== AsyncNotification::App(
				AsyncAppNotification::LfsDownloadProgress,
			) {
			if let Some(operation) = &self.repo_operation {
				operation.acknowledge_lfs_progress();
			}
			self.update_commands();
			return Ok(true);
		}
		if ev
			== AsyncNotification::App(
				AsyncAppNotification::RemoteLogin,
			) {
			for result in [
				self.fetch_popup.update_login(),
				self.pull_popup.update_login(),
				self.push_popup.update_login(),
				self.push_tags_popup.update_login(),
			] {
				if let Err(error) = result {
					self.queue.push(InternalEvent::ShowErrorMsg(
						error.to_string(),
					));
				}
			}
		}
		if !self.status_tab.update_async(ev)? {
			return Ok(false);
		}
		self.repo_uses_lfs |= self.status_tab.has_lfs_paths();
		if let AsyncNotification::App(
			AsyncAppNotification::RepoOperation(id),
		) = ev
		{
			self.finish_repo_operation(id)?;
		}
		if self.lfs_tab.update_async(ev) {
			self.repo_uses_lfs = true;
		}
		if let AsyncNotification::App(note) = ev {
			self.finish_background_read(note)?;
		}
		self.refs_tab.update_async(ev);
		self.commit_popup.update_async(ev);
		self.interactive_rebase_popup.update_async(ev);
		self.inspect_commit_popup.update_async(ev);

		if let AsyncNotification::Git(ev) = ev {
			self.status_tab.update_git(ev)?;
			if self.commit_actions_popup.is_visible()
				&& matches!(
					ev,
					AsyncGitNotification::StatusPairChanged
						| AsyncGitNotification::StatusPairUnchanged
						| AsyncGitNotification::StatusPairFailed
				) {
				self.commit_actions_popup
					.update_status(self.status_tab.tracked_clean());
			}
			self.revlog.update_git(ev)?;
			self.stashlist_tab.update_git(ev)?;
			self.file_revlog_popup.update_git(ev)?;
			self.inspect_commit_popup.update_git(ev)?;
			self.compare_commits_popup.update_git(ev)?;
			let syncing = self.remote_sync_pending();
			self.push_popup.update_git(ev)?;
			self.push_tags_popup.update_git(ev)?;
			self.pull_popup.update_git(ev);
			self.fetch_popup.update_git(ev);
			if syncing && !self.remote_sync_pending() {
				self.status_tab.refresh_sync();
			}
		}

		self.files_tab.update_async(ev);
		self.fuzzy_find_popup.update(ev);
		self.content_search_popup.update(ev);
		self.blame_file_popup.update_async(ev)?;
		self.revision_files_popup.update(ev);

		//TODO: better system for this
		// can we simply process the queue here and everyone just uses the queue to schedule a cmd update?
		self.process_queue(NeedsUpdate::COMMANDS)?;

		Ok(true)
	}

	///
	pub fn is_quit(&self) -> bool {
		self.do_quit || self.input.is_aborted()
	}

	///
	pub fn any_work_pending(&self) -> bool {
		// Background scans for hidden tabs (notably the LFS badge) must
		// not make a fully loaded Changes tab look busy.
		(self.status_tab.is_visible()
			&& self.status_tab.foreground_pending())
			|| self.repo_operation.is_some()
			|| self.file_copy.is_some()
			|| self.commit_popup.any_work_pending()
			|| self.interactive_rebase_popup.any_work_pending()
			|| self.stashlist_tab.loading()
			|| (self.revlog.is_visible()
				&& self.revlog.any_work_pending())
			|| (self.refs_tab.is_visible()
				&& self.refs_tab.any_work_pending())
			|| (self.lfs_tab.is_visible()
				&& self.lfs_tab.any_work_pending())
			|| (self.files_tab.is_visible()
				&& self.files_tab.anything_pending())
			|| self.blame_file_popup.any_work_pending()
			|| self.file_revlog_popup.any_work_pending()
			|| self.inspect_commit_popup.any_work_pending()
			|| self.compare_commits_popup.any_work_pending()
			|| self.input.is_state_changing()
			|| self.remote_sync_pending()
			|| self.push_tags_popup.any_work_pending()
			|| self.revision_files_popup.any_work_pending()
	}

	const fn remote_sync_pending(&self) -> bool {
		self.push_popup.any_work_pending()
			|| self.pull_popup.any_work_pending()
			|| self.fetch_popup.any_work_pending()
	}

	/// a push is currently running (drives ticker-based popup redraws)
	pub const fn is_push_in_progress(&self) -> bool {
		self.push_popup.is_active()
	}

	/// Whether any timer-driven UI element needs the periodic animation tick.
	pub fn has_active_timers(&self) -> bool {
		self.log_search_popup.is_visible()
			|| self.commit_popup.any_work_pending()
			|| self.toast.is_active()
	}

	/// Advance periodic UI animations/timers (search cursor blink, AI
	/// elapsed indicator, toast expiration) on the existing spinner tick.
	pub fn update_timers(&mut self, now: Instant) -> bool {
		let cursor = self.log_search_popup.update_cursor_blink(now);
		let ai = self.commit_popup.update_ai_indicator(now);
		let toast = self.toast.tick(now);
		cursor || ai || toast
	}

	fn adjust_active_split(&mut self, delta: i16) {
		let slot = if self.inspect_commit_popup.is_visible()
			|| self.compare_commits_popup.is_visible()
			|| self.file_revlog_popup.is_visible()
			|| self.revision_files_popup.is_visible()
		{
			SplitSlot::Detail
		} else {
			match self.tab {
				0 => SplitSlot::Status,
				1 => SplitSlot::Log,
				2 => SplitSlot::Refs,
				3 => SplitSlot::Files,
				4 => SplitSlot::Stashes,
				5 => SplitSlot::Lfs,
				_ => return,
			}
		};
		let ratio =
			self.options.borrow_mut().adjust_split_ratio(slot, delta);
		self.toast.show(format!("Split ratio: {ratio}%"));
	}

	///
	pub fn requires_redraw(&self) -> bool {
		if self.requires_redraw.get() {
			self.requires_redraw.set(false);
			true
		} else {
			false
		}
	}

	pub const fn is_spinner_active(&self) -> bool {
		self.spinner_active
	}

	/// Update spinner active state; returns `true` when visibility toggled.
	pub const fn set_spinner_active(&mut self, active: bool) -> bool {
		if self.spinner_active == active {
			return false;
		}
		self.spinner_active = active;
		if !active {
			self.spinner_idx = 0;
		}
		true
	}

	/// Advance the top-bar Ratatui spinner by one animation frame.
	pub const fn advance_spinner(&mut self) {
		self.spinner_idx = (self.spinner_idx + 1) % SPINNER_CHARS.len();
	}
}

const SPINNER_CHARS: &[char] =
	&['⣷', '⣯', '⣟', '⡿', '⢿', '⣻', '⣽', '⣾'];

// private impls
impl App {
	// Single canonical bottom-to-top Z-order table:
	// - `draw_overlays` renders fullscreen then modal bottom-to-top.
	// - `components` / `components_mut` dispatches events in exact reverse
	//   (top-most overlay first), followed by the main tabs.
	overlay_registry!(
		self,
		fullscreen: [
			inspect_commit_popup,
			compare_commits_popup,
			blame_file_popup,
			file_revlog_popup,
			revision_files_popup,
			conflict_resolver_popup,
			interactive_rebase_popup,
		],
		modal: [
			options_popup,
			commit_actions_popup,
			rename_branch_popup,
			update_remote_url_popup,
			rename_remote_popup,
			create_remote_popup,
			create_branch_popup,
			checkout_option_popup,
			reset_popup,
			tag_commit_popup,
			fetch_popup,
			pull_popup,
			push_tags_popup,
			push_popup,
			external_editor_popup,
			stashmsg_popup,
			commit_popup,
			content_search_popup,
			fuzzy_find_popup,
			log_search_popup,
			goto_line_popup,
			confirm_popup,
			msg_popup,
		],
		tabs: [
			revlog,
			status_tab,
			refs_tab,
			files_tab,
			stashlist_tab,
			lfs_tab,
		]
	);

	fn has_tab_popup(&self) -> bool {
		match self.tab {
			0 => self.status_tab.has_popup(),
			1 => self.revlog.has_popup(),
			3 => self.files_tab.has_popup(),
			_ => false,
		}
	}

	fn apply_locale_refresh(&mut self) {
		let lang = self.options.borrow().ui_language();
		self.status_tab.refresh_locale();
		self.revlog.refresh_locale();
		self.refs_tab.refresh_locale();
		self.stashlist_tab.refresh_locale();
		self.lfs_tab.refresh_locale();
		self.blame_file_popup.refresh_locale();
		self.cmdbar.borrow_mut().refresh_locale();
		self.toast.show(format!(
			"{}: {}",
			tr("Language", "界面语言"),
			lang.label()
		));
	}

	fn apply_theme_refresh(&mut self) {
		let preset = self.options.borrow().theme_preset();
		let next = Theme::for_preset(preset, &self.theme_path);
		self.theme.replace(next);
		self.status_tab.refresh_theme();
		self.files_tab.refresh_theme();
		self.revision_files_popup.refresh_theme();
		self.inspect_commit_popup.refresh_theme();
		self.compare_commits_popup.refresh_theme();
		self.file_revlog_popup.refresh_theme();
		self.blame_file_popup.refresh_theme();
		self.cmdbar.borrow_mut().refresh_theme();
		self.requires_redraw.set(true);
		self.toast.show(format!(
			"{}: {}",
			tr("Theme", "界面主题"),
			preset.label()
		));
	}

	fn check_quit(&mut self, ev: &Event) -> bool {
		// while a text input is focused the quit key is a regular
		// character, so let it be typed instead of quitting
		let typing =
			self.components().iter().any(|c| c.is_input_mode());
		if typing {
			return false;
		}
		if let Event::Key(e) = ev {
			if key_match(e, self.key_config.keys.quit) {
				self.commit_popup.persist_draft();
				self.do_quit = true;
				return true;
			}
		}
		false
	}

	fn check_hard_exit(&mut self, ev: &Event) -> bool {
		if let Event::Key(e) = ev {
			if key_match(e, self.key_config.keys.exit) {
				self.commit_popup.persist_draft();
				self.do_quit = true;
				return true;
			}
		}
		false
	}

	fn show_lfs_tab(&self) -> bool {
		self.repo_uses_lfs
			|| self.status_tab.has_lfs_paths()
			|| self.lfs_tab.has_lfs_repo()
			|| self.lfs_tab_forced
	}

	fn visible_tab_count(&self) -> usize {
		if self.show_lfs_tab() {
			6
		} else {
			5
		}
	}

	fn get_tabs(&mut self) -> Vec<&mut dyn Component> {
		vec![
			&mut self.status_tab,
			&mut self.revlog,
			&mut self.refs_tab,
			&mut self.files_tab,
			&mut self.stashlist_tab,
			&mut self.lfs_tab,
		]
	}

	fn toggle_tabs(&mut self, reverse: bool) -> Result<()> {
		let tabs_len = self.visible_tab_count();
		let new_tab = if reverse {
			self.tab.wrapping_sub(1).min(tabs_len.saturating_sub(1))
		} else {
			self.tab.saturating_add(1) % tabs_len
		};

		self.set_tab(new_tab)
	}

	fn switch_tab(&mut self, k: &KeyEvent) -> Result<()> {
		if key_match(k, self.key_config.keys.tab_status) {
			self.switch_to_tab(&AppTabs::Status)?;
		} else if key_match(k, self.key_config.keys.tab_log) {
			self.switch_to_tab(&AppTabs::Log)?;
		} else if key_match(k, self.key_config.keys.tab_refs) {
			self.switch_to_tab(&AppTabs::Refs)?;
		} else if key_match(k, self.key_config.keys.tab_files) {
			self.switch_to_tab(&AppTabs::Files)?;
		} else if key_match(k, self.key_config.keys.tab_stashing)
			|| key_match(k, self.key_config.keys.tab_stashes)
		{
			self.switch_to_tab(&AppTabs::Stashlist)?;
		} else if key_match(k, self.key_config.keys.tab_lfs) {
			self.switch_to_tab(&AppTabs::Lfs)?;
		}

		Ok(())
	}

	fn set_tab(&mut self, tab: usize) -> Result<()> {
		let max_tabs = self.visible_tab_count();
		let tab = tab.min(max_tabs.saturating_sub(1));
		let tabs = self.get_tabs();
		for (i, t) in tabs.into_iter().enumerate() {
			if tab == i {
				t.show()?;
			} else {
				t.hide();
			}
		}

		if self.refs_tab.is_visible()
			|| self.stashlist_tab.is_visible()
		{
			self.status_tab.refresh_status()?;
		}
		self.tab = tab;
		self.options.borrow_mut().set_current_tab(tab);

		Ok(())
	}

	fn switch_to_tab(&mut self, tab: &AppTabs) -> Result<()> {
		match tab {
			AppTabs::Status => self.set_tab(0)?,
			AppTabs::Log => self.set_tab(1)?,
			AppTabs::Refs => self.set_tab(2)?,
			AppTabs::Files => self.set_tab(3)?,
			AppTabs::Stashlist => {
				self.set_tab(4)?;
			}
			AppTabs::Lfs => {
				if self.show_lfs_tab() {
					self.set_tab(5)?;
				}
			}
		}
		Ok(())
	}

	fn inline_input_active(&self) -> bool {
		self.status_tab.is_input_mode()
			|| self.refs_tab.is_input_mode()
			|| self.lfs_tab.is_input_mode()
	}

	#[allow(clippy::too_many_lines)]
	fn compute_primary_cta(&self) -> Option<PrimaryCta> {
		use strings::commands;
		let kc = &self.key_config;
		if self.any_popup_visible() || self.inline_input_active() {
			return None;
		}
		if self.tab == 1 {
			let (command, label) = match self.revlog.marked_count() {
				1 => (
					commands::compare_with_head(kc),
					tr("Compare HEAD", "对比 HEAD"),
				),
				2 => (
					commands::compare_commits(kc),
					tr("Compare 2 commits", "对比 2 个提交"),
				),
				_ => return None,
			};
			return Some(PrimaryCta::new(
				command,
				format!("▶ {label}"),
				false,
			));
		}
		if self.tab == 2 {
			let unpushed = self.refs_tab.unpushed_tags_count();
			return (self.refs_tab.is_tags_subtab() && unpushed > 0)
				.then(|| {
					PrimaryCta::new(
						commands::push_tags(kc),
						match current_language() {
							UiLanguage::En => {
								format!("↑ Push {unpushed} tags")
							}
							UiLanguage::Zh => {
								format!("↑ 推送 {unpushed} 个标签")
							}
						},
						false,
					)
				});
		}
		if self.tab == 5 {
			return self.lfs_tab.primary_cta();
		}
		if self.tab != 0 {
			return None;
		}
		if self.status_tab.has_conflicted_files() {
			return Some(PrimaryCta::new(
				commands::resolve_conflicts(),
				format!("▶ {}", tr("Resolve Conflicts", "解决冲突")),
				true,
			));
		}
		let state = self.status_tab.repo_state();
		if *state != RepoState::Clean {
			let (command, label) = match state {
				RepoState::Rebase => (
					commands::continue_rebase(kc),
					tr("Continue Rebase", "继续变基"),
				),
				RepoState::Merge => (
					commands::commit_open(kc),
					tr("Complete Merge", "完成合并提交"),
				),
				RepoState::Revert => (
					commands::commit_open(kc),
					tr("Complete Revert", "完成回滚提交"),
				),
				RepoState::Clean | RepoState::Other => return None,
			};
			return Some(PrimaryCta::new(
				command,
				format!("▶ {label}"),
				true,
			));
		}
		let (staged, _) = self.status_tab.dirty_counts();
		if staged > 0 {
			return Some(PrimaryCta::new(
				commands::commit_open(kc),
				match current_language() {
					UiLanguage::En => {
						format!("▶ Commit {staged} staged")
					}
					UiLanguage::Zh => {
						format!("▶ 提交 {staged} 个已暂存")
					}
				},
				false,
			));
		}
		if self.status_tab.can_pull() {
			let (_, behind) =
				self.status_tab.branch_ahead_behind()?;
			return Some(PrimaryCta::new(
				commands::status_pull(kc),
				match current_language() {
					UiLanguage::En => format!("↓ Pull {behind}"),
					UiLanguage::Zh => {
						format!("↓ 拉取 {behind} 个提交")
					}
				},
				false,
			));
		}
		let asyncgit::BranchPush::FastForward(ahead) =
			self.status_tab.push_kind()?
		else {
			return None;
		};
		Some(PrimaryCta::new(
			commands::status_push(kc),
			match current_language() {
				UiLanguage::En => format!("↑ Push {ahead}"),
				UiLanguage::Zh => {
					format!("↑ 推送 {ahead} 个提交")
				}
			},
			false,
		))
	}

	fn operation_hint(&self, op: &PendingOperation) -> String {
		if op.is_cancelled() {
			return tr("Cancelling download…", "正在取消下载…")
				.into();
		}
		if op.can_cancel() {
			return format!(
				"{}… · [{}] {}",
				op.label,
				self.key_config
					.get_hint(self.key_config.keys.exit_popup),
				tr("Cancel", "取消")
			);
		}
		let label = if op.lfs_progress()
			== Some(asyncgit::sync::lfs::DownloadProgress::Restoring)
		{
			tr("Restoring LFS files", "正在恢复 LFS 文件")
		} else {
			op.status_label().unwrap_or(op.label)
		};
		format!("{label}…")
	}

	fn update_commands(&self) {
		let mut cmdbar = self.cmdbar.borrow_mut();
		if let Some(op) = &self.repo_operation {
			cmdbar.set_loading_hint(Some(self.operation_hint(op)));
			cmdbar.set_cmds(Vec::new(), None);
			return;
		}
		cmdbar.set_loading_hint(
			(self.tab == 0 && self.status_tab.loading_status()).then(
				|| {
					tr("Loading repository…", "正在加载仓库…")
						.to_owned()
				},
			),
		);
		cmdbar.set_cmds(self.commands(), self.compute_primary_cta());
	}

	fn process_queue(&mut self, flags: NeedsUpdate) -> Result<()> {
		let mut flags = flags;
		let new_flags = self.process_internal_events()?;
		flags.insert(new_flags);

		if flags.contains(NeedsUpdate::ALL) {
			self.update()?;
		}
		//TODO: make this a queue event?
		//NOTE: set when any tree component changed selection
		if flags.contains(NeedsUpdate::DIFF) {
			self.status_tab.update_diff()?;
			self.inspect_commit_popup.update_diff()?;
			self.compare_commits_popup.update_diff()?;
			self.file_revlog_popup.update_diff()?;
		}
		if flags.contains(NeedsUpdate::COMMANDS)
			&& !flags.contains(NeedsUpdate::ALL)
		{
			self.update_commands();
		}
		if flags.contains(NeedsUpdate::BRANCHES) {
			self.refs_tab.update_branches();
		}
		if flags.contains(NeedsUpdate::REMOTES) {
			self.status_tab.refresh_sync();
			self.refs_tab.update_remotes();
		}

		Ok(())
	}

	fn open_popup(
		&mut self,
		popup: StackablePopupOpen,
	) -> Result<()> {
		match popup {
			StackablePopupOpen::BlameFile(params) => {
				self.blame_file_popup.open(params)?;
			}
			StackablePopupOpen::FileRevlog(param) => {
				self.file_revlog_popup.open(param)?;
			}
			StackablePopupOpen::FileTree(param) => {
				self.revision_files_popup.open(param)?;
			}
			StackablePopupOpen::InspectCommit(param) => {
				self.inspect_commit_popup.open(param)?;
			}
			StackablePopupOpen::CompareCommits(param) => {
				self.compare_commits_popup.open(param)?;
			}
		}

		Ok(())
	}

	fn process_internal_events(&mut self) -> Result<NeedsUpdate> {
		let mut flags = NeedsUpdate::empty();

		loop {
			let front = self.queue.pop();
			if let Some(e) = front {
				flags.insert(self.process_internal_event(e)?);
			} else {
				break;
			}
		}
		self.queue.clear();

		Ok(flags)
	}

	#[allow(clippy::too_many_lines)]
	fn process_internal_event(
		&mut self,
		ev: InternalEvent,
	) -> Result<NeedsUpdate> {
		let mut flags = NeedsUpdate::empty();
		if matches!(
			ev,
			InternalEvent::Push(..)
				| InternalEvent::Pull(_)
				| InternalEvent::FetchRemotes
				| InternalEvent::ConfirmedAction(Action::PushTags)
		) && (self.remote_sync_pending()
			|| self.push_tags_popup.any_work_pending()
			|| self.repo_operation.is_some())
		{
			self.toast.show_warning(tr(
				"Wait for the current operation to finish.",
				"请等待当前操作完成。",
			));
			return Ok(NeedsUpdate::COMMANDS);
		}
		// A confirmation can outlive the clean snapshot that opened it.
		if !self.status_tab.can_sync()
			&& matches!(
				ev,
				InternalEvent::Push(_, _, _, false)
					| InternalEvent::Pull(_)
					| InternalEvent::PullCurrentBranch
					| InternalEvent::FetchRemotes
					| InternalEvent::ConfirmedAction(
						Action::PushTags
							| Action::PullMerge { .. }
							| Action::ForcePush(..)
					)
			) {
			self.toast.show_warning(tr(
				"Commit or stash local changes before syncing.",
				"请先提交或储藏本地修改，再同步远程仓库。",
			));
			return Ok(NeedsUpdate::COMMANDS);
		}
		match ev {
			InternalEvent::CopyFileContent(request) => {
				if self.file_copy.is_some() {
					self.toast.show_warning(tr(
						"File copy already in progress",
						"正在复制文件内容，请稍候",
					));
				} else {
					request.start();
					self.file_copy = Some(request);
				}
			}
			InternalEvent::StatusLastFileMoved => {
				self.status_tab.last_file_moved()?;
			}
			InternalEvent::RepoOperation(operation) => {
				self.start_repo_operation(operation);
			}
			InternalEvent::ConfirmedAction(action) => {
				self.process_confirmed_action(action, &mut flags)?;
			}
			InternalEvent::ConfirmAction(action) => {
				self.confirm_popup.open(action)?;
				flags.insert(NeedsUpdate::COMMANDS);
			}
			InternalEvent::ShowErrorMsg(msg) => {
				self.msg_popup.show_error(msg.as_str())?;
				flags
					.insert(NeedsUpdate::ALL | NeedsUpdate::COMMANDS);
			}
			InternalEvent::ShowInfoLabeledMsg(label, msg) => {
				self.toast.show(format!("{label}: {msg}"));
				flags.insert(NeedsUpdate::COMMANDS);
			}
			InternalEvent::ShowToast(msg) => {
				self.toast.show(msg);
			}
			InternalEvent::ShowInfoToast(msg) => {
				self.toast.show_info(msg);
			}
			InternalEvent::ShowWarningToast(msg) => {
				self.toast.show_warning(msg);
			}
			InternalEvent::PullCurrentBranch => {
				if let Some(branch) = self.status_tab.current_branch() {
					self.queue.push(InternalEvent::Pull(branch));
				}
				flags.insert(NeedsUpdate::ALL | NeedsUpdate::COMMANDS);
			}
			InternalEvent::Update(u) => flags.insert(u),
			InternalEvent::OpenCommit => {
				self.commit_popup
					.set_staged_summary(self.status_tab.staged_summary());
				self.commit_popup.show()?;
			}
			InternalEvent::RewordCommit(id) => {
				try_or_popup!(
					self,
					tr("Reword commit", "修改提交说明"),
					self.commit_popup.open(Some(id))
				);
			}
			InternalEvent::OpenInteractiveRebase(id) => {
				if let Err(err) = self.interactive_rebase_popup.open(id)
				{
					self.queue.push(InternalEvent::ShowErrorMsg(
						format!(
							"{}:\n{err}",
							tr(
								"Cannot start interactive rebase",
								"无法启动交互式变基"
							)
						),
					));
				}
				flags.insert(NeedsUpdate::COMMANDS);
			}
			InternalEvent::PopupStashing(opts) => {
				self.stashmsg_popup.options(opts);
				self.stashmsg_popup.show()?;
			}
			InternalEvent::TagCommit(id) => {
				self.tag_commit_popup.open(id)?;
			}
			InternalEvent::CreateRemote => {
				self.create_remote_popup.open()?;
			}
			InternalEvent::RenameRemote(cur_name) => {
				self.rename_remote_popup.open(cur_name)?;
			}
			InternalEvent::UpdateRemoteUrl(remote_name, cur_url) => {
				self.update_remote_url_popup
					.open(remote_name, cur_url)?;
			}
			InternalEvent::CreateBranch => {
				self.create_branch_popup.open()?;
			}
			InternalEvent::CreateBranchAt(id) => {
				self.create_branch_popup.open_at(id)?;
			}
			InternalEvent::OpenCommitActions { id, summary } => {
				self.commit_actions_popup.open(
					id,
					summary,
					self.status_tab.tracked_clean(),
				)?;
				// Reconcile changes made since leaving Status without blocking input.
				self.status_tab.refresh_status()?;
			}
			InternalEvent::RenameBranch(branch_ref, cur_name) => {
				self.rename_branch_popup
					.open(branch_ref, cur_name)?;
			}
			InternalEvent::SelectBranch => {
				self.refs_tab.open_sub_tab(RefsSubTab::Local);
				self.set_tab(2)?;
				flags.insert(NeedsUpdate::COMMANDS);
			}
			InternalEvent::ViewBranchLog { reference, name } => {
				match self.revlog.view_branch(reference, name) {
					Ok(()) => self.switch_to_tab(&AppTabs::Log)?,
					Err(error) => {
						self.queue.push(InternalEvent::ShowErrorMsg(
							error.to_string(),
						));
					}
				}
				flags
					.insert(NeedsUpdate::ALL | NeedsUpdate::COMMANDS);
			}
			InternalEvent::Tags => {
				self.refs_tab.open_sub_tab(RefsSubTab::Tags);
				self.set_tab(2)?;
				flags.insert(NeedsUpdate::COMMANDS);
			}
			InternalEvent::TabSwitchStatus => self.set_tab(0)?,
			InternalEvent::TabSwitch(tab) => {
				self.switch_to_tab(&tab)?;
				flags.insert(NeedsUpdate::ALL);
			}
			InternalEvent::SelectCommitInRevlog(id) => {
				self.set_tab(1)?;
				if let Err(error) = self.revlog.select_commit(id) {
					self.queue.push(InternalEvent::ShowErrorMsg(
						error.to_string(),
					));
				} else {
					flags.insert(
						NeedsUpdate::ALL | NeedsUpdate::COMMANDS,
					);
				}
			}
			InternalEvent::OpenExternalDiff(path, diff_type) => {
				let tool = self.options.borrow().external_diff_tool();
				let cmd_res =
					self.options.borrow().external_diff_command();
				match cmd_res {
					Ok(command) if command.is_terminal(tool) => {
						self.diff_to_open = Some((path, diff_type));
						self.input.set_polling(false);
						self.external_editor_popup.show()?;
					}
					Ok(command) => {
						if let Err(error) =
							crate::external_diff::open_gui(
								&self.repo.borrow(),
								&path,
								&diff_type,
								&command,
							) {
							self.msg_popup.show_error(&format!(
								"failed to launch external diff tool:\n{error:#}"
							))?;
						} else {
							let label = tool.label();
							self.toast.show_info(format!(
								"{} ({label})",
								tr(
									"Opened external diff",
									"已打开外部差异对比"
								)
							));
						}
					}
					Err(error) => {
						self.msg_popup.show_error(&format!(
							"failed to launch external diff tool:\n{error:#}"
						))?;
					}
				}
				flags.insert(NeedsUpdate::ALL);
			}
			InternalEvent::OpenExternalEditor(path, line) => {
				self.input.set_polling(false);
				self.external_editor_popup.show()?;
				self.file_to_open = path.map(|p| (p, line));
				flags.insert(NeedsUpdate::COMMANDS);
			}
			InternalEvent::Push(branch, push_type, force, delete) => {
				self.push_popup
					.push(branch, push_type, force, delete)?;
				flags.insert(NeedsUpdate::ALL);
			}
			InternalEvent::Pull(branch) => {
				if let Err(error) = self.pull_popup.fetch(branch) {
					self.queue.push(InternalEvent::ShowErrorMsg(
						error.to_string(),
					));
				}
				flags.insert(NeedsUpdate::ALL);
			}
			InternalEvent::FetchRemotes => {
				if let Err(error) = self.fetch_popup.fetch() {
					self.queue.push(InternalEvent::ShowErrorMsg(
						error.to_string(),
					));
				}
				flags.insert(NeedsUpdate::ALL);
			}
			InternalEvent::OpenFuzzyFinder(contents, target) => {
				self.fuzzy_find_popup.open(contents, target)?;
				flags
					.insert(NeedsUpdate::ALL | NeedsUpdate::COMMANDS);
			}
			InternalEvent::OpenLogSearchPopup => {
				self.log_search_popup.open()?;
				flags
					.insert(NeedsUpdate::ALL | NeedsUpdate::COMMANDS);
			}
			InternalEvent::OpenFileHistorySearchPopup => {
				self.log_search_popup.open_for_file_history()?;
				flags
					.insert(NeedsUpdate::ALL | NeedsUpdate::COMMANDS);
			}
			InternalEvent::OpenDiffSearch(model) => {
				self.content_search_popup.open_diff(model)?;
				flags.insert(NeedsUpdate::COMMANDS);
			}
			InternalEvent::OpenContentSearch(lines) => {
				self.content_search_popup.open(lines)?;
				flags
					.insert(NeedsUpdate::ALL | NeedsUpdate::COMMANDS);
			}
			InternalEvent::ContentSearchSelected(
				query,
				line,
				matching_lines,
			) => {
				if self.inspect_commit_popup.is_visible() {
					self.inspect_commit_popup.content_search_selected(
						&query,
						line,
						&matching_lines,
					);
				} else if self.compare_commits_popup.is_visible() {
					self.compare_commits_popup.content_search_selected(
						&query,
						line,
						&matching_lines,
					);
				} else if self.file_revlog_popup.is_visible() {
					self.file_revlog_popup.content_search_selected(
						&query,
						line,
						&matching_lines,
					);
				} else if self.revision_files_popup.is_visible() {
					self.revision_files_popup.content_search_selected(
						&query,
						line,
						&matching_lines,
					);
				} else if self.files_tab.is_visible() {
					self.files_tab.content_search_selected(
						&query,
						line,
						&matching_lines,
					);
				} else if self.status_tab.is_visible() {
					self.status_tab.content_search_selected(
						&query,
						line,
						&matching_lines,
					);
				}
				flags.insert(NeedsUpdate::COMMANDS);
			}
			InternalEvent::OptionSwitched(o) => {
				match o {
					AppOption::ExternalDiffTool
					| AppOption::AiCommitBackend
					| AppOption::Split(_) => {}
					AppOption::ThemePreset => {
						self.apply_theme_refresh();
						return Ok(NeedsUpdate::COMMANDS);
					}
					AppOption::UiLanguage => {
						self.apply_locale_refresh();
						flags.insert(NeedsUpdate::COMMANDS);
					}
					AppOption::MouseSupport => {
						let enabled =
							self.options.borrow().mouse_support();
						crate::set_mouse_capture(enabled);
						self.toast.show(if enabled {
							tr(
								"Mouse support enabled",
								"已开启鼠标支持",
							)
						} else {
							tr(
								"Mouse support disabled",
								"已关闭鼠标支持",
							)
						});
					}
					AppOption::StatusShowUntracked => {
						self.status_tab.update()?;
					}
					AppOption::DiffMode => {
						self.status_tab.sync_diff_mode();
						self.file_revlog_popup.sync_diff_mode();
						self.inspect_commit_popup.sync_diff_mode();
						self.compare_commits_popup.sync_diff_mode();
						return Ok(NeedsUpdate::COMMANDS);
					}
					AppOption::DiffContextLines
					| AppOption::DiffIgnoreWhitespaces
					| AppOption::DiffInterhunkLines => {
						self.status_tab.update_diff()?;
						self.inspect_commit_popup.update_diff()?;
						self.compare_commits_popup.update_diff()?;
						self.file_revlog_popup.update_diff()?;
					}
				}

				flags.insert(NeedsUpdate::ALL);
			}
			InternalEvent::DiffModeChanged => {
				self.status_tab.sync_diff_mode();
				self.file_revlog_popup.sync_diff_mode();
				self.inspect_commit_popup.sync_diff_mode();
				self.compare_commits_popup.sync_diff_mode();
				flags.insert(NeedsUpdate::COMMANDS);
			}
			InternalEvent::FuzzyFinderChanged(
				idx,
				content,
				target,
			) => {
				match target {
					FuzzyFinderTarget::Branches => self
						.refs_tab
						.branch_finder_update(idx),
					FuzzyFinderTarget::Files => {
						self.files_tab.file_finder_update(
							&PathBuf::from(content.clone()),
						);
						self.revision_files_popup.file_finder_update(
							&PathBuf::from(content),
						);
					}
				}

				flags
					.insert(NeedsUpdate::ALL | NeedsUpdate::COMMANDS);
			}
			InternalEvent::OpenPopup(popup) => {
				self.open_popup(popup)?;
				flags
					.insert(NeedsUpdate::ALL | NeedsUpdate::COMMANDS);
			}
			InternalEvent::PopupStackPop => {
				if let Some(popup) = self.popup_stack.pop() {
					self.open_popup(popup)?;
					flags.insert(
						NeedsUpdate::ALL | NeedsUpdate::COMMANDS,
					);
				}
			}
			InternalEvent::PopupStackPush(popup) => {
				self.popup_stack.push(popup);
				flags
					.insert(NeedsUpdate::ALL | NeedsUpdate::COMMANDS);
			}
			InternalEvent::OpenResetPopup(id) => {
				self.reset_popup.open(id)?;
			}
			InternalEvent::CommitSearch(options) => {
				self.revlog.search(options);
			}
			InternalEvent::FileHistorySearch(options) => {
				self.file_revlog_popup.search(options)?;
				flags
					.insert(NeedsUpdate::ALL | NeedsUpdate::COMMANDS);
			}
			InternalEvent::OpenGotoLinePopup(max_line) => {
				self.goto_line_popup.open(max_line);
			}
			InternalEvent::GotoLine(line) => {
				if self.blame_file_popup.is_visible() {
					self.blame_file_popup.goto_line(line);
				} else if self.inspect_commit_popup.is_visible() {
					self.inspect_commit_popup.goto_line(line);
				} else if self.compare_commits_popup.is_visible() {
					self.compare_commits_popup.goto_line(line);
				} else if self.file_revlog_popup.is_visible() {
					self.file_revlog_popup.goto_line(line);
				} else if self.revision_files_popup.is_visible() {
					self.revision_files_popup.goto_line(line);
				} else if self.files_tab.is_visible() {
					self.files_tab.goto_line(line);
				} else if self.status_tab.is_visible() {
					self.status_tab.goto_line(line);
				}
			}
			InternalEvent::OpenConflictResolver(path) => {
				if let Err(err) =
					self.conflict_resolver_popup.open(path)
				{
					self.queue.push(InternalEvent::ShowErrorMsg(
						format!(
							"{}: {err}",
							tr(
								"Failed to open conflict resolver",
								"打开冲突解决助手失败"
							)
						),
					));
				}
				flags
					.insert(NeedsUpdate::ALL | NeedsUpdate::COMMANDS);
			}
		}

		Ok(flags)
	}

	#[allow(clippy::too_many_lines)]
	fn process_confirmed_action(
		&mut self,
		action: Action,
		flags: &mut NeedsUpdate,
	) -> Result<()> {
		match action {
			Action::Reset(r) => {
				self.start_repo_operation(RepoOperation::Discard(
					literal_selection(r.path),
				));
			}
			Action::ResetAll => {
				self.start_repo_operation(RepoOperation::Discard(
					"*".into(),
				));
			}
			Action::StashDrop(ids) => {
				self.start_repo_operation(RepoOperation::StashDrop(ids));
			}
			Action::StashPop(id) => {
				self.start_repo_operation(RepoOperation::StashPop(id));
			}
			Action::StashApply(id) => {
				self.start_repo_operation(RepoOperation::StashApply(id));
			}
			Action::ResetHunk(path, hash) => {
				let options = self.options.borrow().diff_options();
				self.start_repo_operation(RepoOperation::Patch(
					path, PatchEdit::DiscardHunk(hash, options),
				));
			}
			Action::ResetLines(path, lines) => {
				self.start_repo_operation(RepoOperation::Patch(
					path, PatchEdit::DiscardLines(lines),
				));
			}
			Action::DeleteLocalBranch(branch_ref) => {
				if let Err(e) = sync::delete_branch(
					&self.repo.borrow(),
					&branch_ref,
				) {
					self.queue.push(InternalEvent::ShowErrorMsg(
						e.to_string(),
					));
				}

				self.refs_tab.update_branches();
			}
			Action::DeleteRemoteBranch(branch_ref) => {
				self.delete_remote_branch(&branch_ref);
			}
			Action::MergeBranch(branch, kind) => {
				self.start_repo_operation(RepoOperation::MergeBranch(branch, kind));
			}
			Action::RebaseBranch(branch, kind) => {
				self.start_repo_operation(RepoOperation::RebaseBranch(branch, kind));
			}
			Action::DeleteRemote(remote_name) => {
				self.delete_remote(&remote_name);
			}
			Action::DeleteTag(tag_name) => {
				self.delete_tag(tag_name)?;
			}
			Action::DeleteRemoteTag(tag_name, _remote) => {
				self.queue.push(InternalEvent::Push(
					tag_name,
					PushType::Tag,
					false,
					true,
				));
			}
			Action::ForcePush(branch, force) => {
				self.queue.push(InternalEvent::Push(
					branch,
					PushType::Branch,
					force,
					false,
				));
			}
			Action::PullMerge { rebase, .. } => {
				self.pull_popup.try_conflict_free_merge(rebase);
			}
			Action::AbortRevert | Action::AbortMerge => {
				self.start_repo_operation(RepoOperation::AbortPending);
			}
			Action::AbortRebase => {
				self.start_repo_operation(RepoOperation::AbortRebase);
			}
			Action::UndoCommit(id) => {
				self.start_repo_operation(RepoOperation::Undo(id));
			}
			Action::PushTags => {
				self.push_tags_popup.push_tags()?;
			}
			Action::LfsUntrack(pattern) => {
				self.start_repo_operation(
					RepoOperation::UntrackLfsPattern(pattern),
				);
			}
			Action::LfsPrune => {
				self.start_repo_operation(RepoOperation::PruneLfs);
			}
		}

		// The completion notification refreshes the repository after the write.
		if self.repo_operation.is_none() {
			flags.insert(NeedsUpdate::ALL);
		} else {
			flags.insert(NeedsUpdate::COMMANDS);
		}

		Ok(())
	}

	fn can_browse_while_busy(&self, event: &Event) -> bool {
		let Event::Key(key) = event else {
			return false;
		};
		self.key_config.keys.can_browse_while_busy(key)
	}

	fn open_lfs_tab(&mut self) -> Result<()> {
		let path = if self.status_tab.is_visible() {
			self.status_tab
				.selected_status_item()
				.map(|(item, _)| item.path)
		} else if self.files_tab.is_visible() {
			self.files_tab.selected_file_path()
		} else {
			None
		};
		self.lfs_tab_forced = true;
		self.lfs_tab.select_path(path);
		self.set_tab(5)
	}

	fn start_repo_operation(&mut self, operation: RepoOperation) {
		if let Some(pending) = &self.repo_operation {
			self.queue.push(InternalEvent::ShowErrorMsg(format!(
				"{} is still in progress.",
				pending.label
			)));
		} else if self.remote_sync_pending()
			|| self.push_tags_popup.any_work_pending()
		{
			self.queue.push(InternalEvent::ShowErrorMsg(
				"Wait for the current remote operation to finish."
					.into(),
			));
		} else {
			match PendingOperation::start(
				self.repo.borrow().clone(),
				operation,
				self.repo_operation_sender.clone(),
			) {
				Ok(pending) => {
					self.repo_operation = Some(pending);
					self.update_commands();
				}
				Err(error) => self.queue.push(
					InternalEvent::ShowErrorMsg(error.to_string()),
				),
			}
		}
		self.requires_redraw.set(true);
	}

	fn lfs_head_updated(&mut self, id: u64) -> bool {
		let Some(pending) =
			self.repo_operation.as_mut().filter(|op| op.id == id)
		else {
			return false;
		};
		pending.phase = Some(if pending.is_pull {
			tr("Updating LFS files", "正在更新 LFS 文件")
		} else {
			tr("Restoring LFS files", "正在恢复 LFS 文件")
		});
		if self.refs_tab.is_visible() {
			self.refs_tab.update_branches();
		}
		self.status_tab.refresh_repo_context();
		self.update_commands();
		true
	}

	#[allow(clippy::too_many_lines)]
	fn finish_repo_operation(&mut self, completed_id: u64) -> Result<()> {
		if self
			.repo_operation
			.as_ref()
			.is_some_and(|op| op.id != completed_id)
		{
			// Ignore a stale completion notification belonging to a
			// previous operation so it cannot disrupt the active one.
			return Ok(());
		}
		let Some(operation) = self.repo_operation.take() else {
			self.queue.push(InternalEvent::Update(
				NeedsUpdate::ALL
					| NeedsUpdate::DIFF
					| NeedsUpdate::COMMANDS,
			));
			self.requires_redraw.set(true);
			return Ok(());
		};
		if operation.is_pull {
			self.status_tab.request_branch_compare();
		}
		let label = operation.label;
		let refresh_lfs = operation.refresh_lfs;
		let cancelled = operation.is_cancelled();
		let outcome = operation.result();
		// A failed or cancelled transfer can still have added cache objects
		// or restored part of the selection. Never keep the old badge.
		if refresh_lfs
			&& !matches!(
				outcome,
				Ok(OperationOutcome::CheckoutOptions(_))
			) {
			self.lfs_tab.refresh_if_visible();
		}
		match outcome {
			Ok(OperationOutcome::Cancelled) => {
				if cancelled {
					self.toast
						.show(tr("Download cancelled", "已取消下载"));
				}
			}
			Ok(OperationOutcome::Done) => {
				self.toast.show(format!("{label} done"));
			}
			Ok(OperationOutcome::ShowStatus) => {
				self.queue.push(InternalEvent::TabSwitchStatus);
			}
			Ok(OperationOutcome::StashSaved) => {
				self.stashmsg_popup.clear_message();
				self.toast.show(tr("Stash created", "已创建储藏"));
				self.queue.push(InternalEvent::TabSwitch(AppTabs::Stashlist));
			}
			Ok(OperationOutcome::StashDropped) => {
				self.stashlist_tab.clear_marked();
			}
			Ok(OperationOutcome::StashPopped) => {
				self.stashlist_tab.clear_marked();
				self.queue.push(InternalEvent::TabSwitchStatus);
			}
			Ok(OperationOutcome::LastFileMoved) => {
				self.status_tab.last_file_moved()?;
				self.toast.show(format!("{label} done"));
			}
			Ok(OperationOutcome::CheckoutOptions(branch)) => {
				self.checkout_option_popup.open(branch)?;
			}
			Ok(OperationOutcome::CheckoutDone {
				reopen_branches,
			}) => {
				self.toast.show(tr("Branch switched", "已切换分支"));
				if reopen_branches {
					self.refs_tab.open_sub_tab(RefsSubTab::Local);
					self.set_tab(2)?;
				}
			}
			Ok(OperationOutcome::PullMerge { incoming, rebase }) => {
				self.queue.push(InternalEvent::ConfirmAction(
					Action::PullMerge { incoming, rebase },
				));
			}
			Ok(OperationOutcome::LfsDone { title, message }) => {
				if message.contains('\n') {
					self.msg_popup
						.show_success(title, message.as_str())?;
				} else {
					self.toast.show(format!("{title}: {message}"));
				}
			}
			Ok(OperationOutcome::InteractiveRebaseDone {
				new_head,
			}) => {
				let short = new_head.get_short_string();
				let msg = match current_language() {
					UiLanguage::En => format!(
						"Interactive rebase finished (HEAD {short})"
					),
					UiLanguage::Zh => {
						format!("交互式变基已完成（HEAD {short}）")
					}
				};
				self.toast.show(msg);
			}
			Err(error) => {
				self.queue.push(InternalEvent::ShowErrorMsg(
					format!("{label} failed\n{error}"),
				));
			}
		}
		self.queue.push(InternalEvent::Update(
			NeedsUpdate::ALL
				| NeedsUpdate::DIFF
				| NeedsUpdate::COMMANDS,
		));
		self.requires_redraw.set(true);
		Ok(())
	}

	fn delete_tag(&mut self, tag_name: String) -> Result<()> {
		if let Err(error) =
			sync::delete_tag(&self.repo.borrow(), &tag_name)
		{
			self.queue
				.push(InternalEvent::ShowErrorMsg(error.to_string()));
		} else {
			let remote =
				sync::get_default_remote(&self.repo.borrow())?;

			self.queue.push(InternalEvent::ConfirmAction(
				Action::DeleteRemoteTag(tag_name, remote),
			));

			self.refs_tab.update_tags();
		}
		Ok(())
	}

	fn delete_remote_branch(&mut self, branch_ref: &str) {
		self.queue.push(
			//TODO: check if this is correct based on the fix in `c6abbaf`
			branch_ref.rsplit('/').next().map_or_else(
				|| {
					InternalEvent::ShowErrorMsg(format!(
						    "Failed to find the branch name in {branch_ref}"
					    ))
				},
				|name| {
					InternalEvent::Push(
						name.to_string(),
						PushType::Branch,
						false,
						true,
					)
				},
			),
		);

		self.refs_tab.update_branches();
	}

	fn delete_remote(&self, remote_name: &str) {
		let res =
			sync::delete_remote(&self.repo.borrow(), remote_name);
		match res {
			Ok(()) => {
				self.queue.push(InternalEvent::Update(
					NeedsUpdate::ALL | NeedsUpdate::REMOTES,
				));
			}
			Err(e) => {
				log::error!("delete remote: {e:?}");
				self.queue.push(InternalEvent::ShowErrorMsg(
					format!("delete remote error:\n{e}"),
				));
			}
		}
	}

	fn commands(&self) -> Vec<CommandInfo> {
		let mut res = Vec::new();

		if !self.any_popup_visible() && self.inline_input_active() {
			return vec![
				CommandInfo::new(
					strings::commands::confirm_action(
						&self.key_config,
					),
					true,
					true,
				),
				CommandInfo::new(
					strings::commands::close_popup(&self.key_config),
					true,
					true,
				),
			];
		}
		command_pump(&mut res, false, &self.components());

		res.push(
			CommandInfo::new(
				strings::commands::toggle_tabs(&self.key_config),
				true,
				!self.any_popup_visible(),
			)
			.order(order::NAV)
			.hidden(),
		);
		res.push(
			CommandInfo::new(
				strings::commands::toggle_tabs_direct(
					&self.key_config,
				),
				true,
				!self.any_popup_visible(),
			)
			.order(order::NAV)
			.hidden(),
		);
		res.push(
			CommandInfo::new(
				strings::commands::options_popup(&self.key_config),
				true,
				!self.any_popup_visible(),
			)
			.order(order::NAV)
			.hidden(),
		);

		res.push(
			CommandInfo::new(
				strings::commands::open_lfs(&self.key_config),
				self.repo_operation.is_none(),
				!self.any_popup_visible(),
			)
			.order(order::NAV)
			.hidden(),
		);

		res.push(
			CommandInfo::new(
				crate::components::CommandText::new(
					"Split [< / >]".to_owned(),
					"adjust left/right pane split ratio",
					"-- General --",
				),
				true,
				!self.any_popup_visible(),
			)
			.order(order::NAV)
			.hidden(),
		);

		res.push(
			CommandInfo::new(
				strings::commands::quit(&self.key_config),
				true,
				true,
			)
			.order(100)
			.hidden(),
		);

		res
	}

	const fn repo_state_badge(
		state: &RepoState,
	) -> Option<&'static str> {
		match state {
			RepoState::Clean => None,
			RepoState::Merge => Some("MERGE"),
			RepoState::Rebase => Some("REBASE"),
			RepoState::Revert => Some("REVERT"),
			RepoState::Other => Some("PENDING"),
		}
	}

	#[allow(clippy::too_many_lines)]
	fn build_global_context_spans(
		&self,
		max_width: usize,
	) -> Vec<Span<'static>> {
		let mut spans: Vec<Span<'static>> = Vec::new();
		let mut remaining = max_width;

		if let Some(badge) =
			Self::repo_state_badge(self.status_tab.repo_state())
		{
			let badge_text = format!("[{badge}]");
			let badge_w = badge_text.width();
			if badge_w <= remaining {
				spans.push(Span::styled(
					badge_text,
					self.theme
						.warning()
						.add_modifier(ratatui::style::Modifier::BOLD),
				));
				remaining = remaining.saturating_sub(badge_w + 1);
			}
		}

		if let Some(branch) = self.status_tab.branch_name_cached() {
			let ab = self.status_tab.branch_ahead_behind();
			let ab_str = ab.map_or_else(String::new, |(a, b)| {
				format!(" \u{2191}{a} \u{2193}{b}")
			});
			let overhead = 2 + ab_str.width();
			let include_ab = remaining > overhead + 3;
			let name_budget = if include_ab {
				remaining.saturating_sub(overhead).min(40)
			} else {
				remaining.saturating_sub(2).min(40)
			};

			if name_budget >= 2 {
				if !spans.is_empty() {
					spans.push(Span::raw(" "));
				}
				let display_branch =
					crate::ui::truncate_display(&branch, name_budget);
				let branch_w = display_branch.width();
				spans.push(Span::styled(
					"(",
					self.theme.text(false, false),
				));
				spans.push(Span::styled(
					display_branch,
					self.theme.branch(false, true),
				));
				if include_ab {
					if let Some((ahead, behind)) = ab {
						spans.push(Span::styled(
							format!(" \u{2191}{ahead}"),
							self.theme.diff_line(
								asyncgit::DiffLineType::Add,
								false,
							),
						));
						spans.push(Span::styled(
							format!(" \u{2193}{behind}"),
							self.theme.diff_line(
								asyncgit::DiffLineType::Delete,
								false,
							),
						));
					}
				}
				spans.push(Span::styled(
					")",
					self.theme.text(false, false),
				));
				let used_branch_w = 2
					+ branch_w
					+ if include_ab { ab_str.width() } else { 0 };
				remaining = remaining.saturating_sub(used_branch_w);
			}
		}

		let (staged, unstaged) = self.status_tab.dirty_counts();
		if staged > 0 || unstaged > 0 {
			let staged_str = if staged > 0 {
				format!(" +{staged}")
			} else {
				String::new()
			};
			let unstaged_str = if unstaged > 0 {
				format!(" ~{unstaged}")
			} else {
				String::new()
			};
			let dirty_w = staged_str.width() + unstaged_str.width();
			if dirty_w > 0 && dirty_w <= remaining {
				if !staged_str.is_empty() {
					spans.push(Span::styled(
						staged_str,
						self.theme.diff_line(
							asyncgit::DiffLineType::Add,
							false,
						),
					));
				}
				if !unstaged_str.is_empty() {
					spans.push(Span::styled(
						unstaged_str,
						self.theme.warning(),
					));
				}
			}
		}

		spans
	}

	#[allow(clippy::too_many_lines)]
	fn draw_top_bar(&self, f: &mut Frame, outer: Rect) {
		if self.spinner_active && outer.width > 0 && outer.height > 0 {
			if let Some(cell) =
				f.buffer_mut().cell_mut((outer.x, outer.y))
			{
				cell.set_char(SPINNER_CHARS[self.spinner_idx]);
			}
		}
		let r = outer.inner(Margin {
			vertical: 0,
			horizontal: 1,
		});
		self.top_bar_area.set(r);

		let mut status_tab = strings::tab_status(&self.key_config);
		if let Some(label) = self
			.repo_operation
			.as_ref()
			.and_then(PendingOperation::status_label)
		{
			status_tab.push_str(" · ");
			status_tab.push_str(label);
		}
		let show_lfs = self.show_lfs_tab();
		let mut tab_strings: Vec<String> = vec![
			status_tab,
			strings::tab_log(&self.key_config),
			strings::tab_refs(&self.key_config),
			strings::tab_files(&self.key_config),
			strings::tab_stashes(&self.key_config),
		];
		if show_lfs {
			let (pending, needs_repair) = self.lfs_tab.badge_info();
			let lfs_label = if needs_repair {
				format!("{} (!)", strings::tab_lfs(&self.key_config))
			} else if pending > 0 {
				format!(
					"{} ({pending}↓)",
					strings::tab_lfs(&self.key_config)
				)
			} else {
				strings::tab_lfs(&self.key_config)
			};
			tab_strings.push(lfs_label);
		}
		let divider = strings::tab_divider(&self.key_config);
		let divider_w = divider.width();
		let full_tabs_w: usize = tab_strings
			.iter()
			.map(|s| s.width() + 2)
			.sum::<usize>()
			+ divider_w * tab_strings.len().saturating_sub(1);
		if full_tabs_w > usize::from(r.width) {
			let mut short = match current_language() {
				UiLanguage::En => vec![
					"1:Chg".to_owned(),
					"2:His".to_owned(),
					"3:Ref".to_owned(),
					"4:Fil".to_owned(),
					"5:Sth".to_owned(),
				],
				UiLanguage::Zh => vec![
					"1:变更".to_owned(),
					"2:历史".to_owned(),
					"3:分支".to_owned(),
					"4:文件".to_owned(),
					"5:储藏".to_owned(),
				],
			};
			if show_lfs {
				short.push("6:LFS".to_owned());
			}
			tab_strings = short;
		}

		// Record each tab's horizontal hit range for mouse click switching.
		let mut hit_ranges = self.tab_hit_ranges.borrow_mut();
		hit_ranges.clear();
		let mut cursor_x = r.x;
		for (i, label) in tab_strings.iter().enumerate() {
			if i > 0 {
				cursor_x = cursor_x
					.saturating_add(u16::try_from(divider_w).unwrap_or(3));
			}
			// ratatui Tabs adds 1-space padding on each side of every tab.
			let w = u16::try_from(label.width() + 2).unwrap_or(0);
			hit_ranges.push((cursor_x, cursor_x.saturating_add(w)));
			cursor_x = cursor_x.saturating_add(w);
		}
		let tabs_total_w =
			usize::from(cursor_x.saturating_sub(r.x));
		drop(hit_ranges);

		let right_budget =
			usize::from(r.width).saturating_sub(tabs_total_w + 1);
		let context_spans =
			self.build_global_context_spans(right_budget);
		let context_w: usize =
			context_spans.iter().map(Span::width).sum();

		// Shared shortcut hints pinned to the right edge. Progressively
		// trim less-essential hints on narrow terminals so they never
		// overwrite the tab strip or the global repository context.
		let kc = &self.key_config;
		let all_quick = [
			strings::commands::toggle_tabs_direct(kc),
			strings::commands::toggle_tabs(kc),
			strings::commands::options_popup(kc),
			strings::commands::quit(kc),
		];
		let all_quick = if self.any_popup_visible()
			|| self.inline_input_active()
			|| self.repo_operation.is_some()
		{
			&[][..]
		} else {
			&all_quick[..]
		};
		let sep_before_quick = if context_w > 0 { 3 } else { 0 };
		let available_for_quick = right_budget
			.saturating_sub(context_w)
			.saturating_sub(sep_before_quick);
		let mut chosen: &[crate::components::CommandText] = &[];
		for start_idx in 0..=all_quick.len() {
			let slice = &all_quick[start_idx..];
			let needed = if slice.is_empty() {
				0
			} else {
				slice
					.iter()
					.map(|c| c.name.width())
					.sum::<usize>()
					+ slice.len().saturating_sub(1) * 3
			};
			if needed <= available_for_quick {
				chosen = slice;
				break;
			}
		}

		let tab_labels: Vec<Line> = tab_strings
			.iter()
			.map(|s| Line::from(Span::raw(s.as_str())))
			.collect();

		f.render_widget(
			Tabs::new(tab_labels)
				.block(
					Block::default()
						.borders(Borders::BOTTOM)
						.border_style(self.theme.block(false)),
				)
				.style(self.theme.tab(false))
				.highlight_style(self.theme.tab(true))
				.divider(divider)
				.select(self.tab),
			r,
		);

		if !context_spans.is_empty() || !chosen.is_empty() {
			let mut right_spans: Vec<Span<'static>> = context_spans;
			if !right_spans.is_empty() && !chosen.is_empty() {
				right_spans.push(Span::styled(
					" · ",
					self.theme.commandbar_splitter(),
				));
			}
			for (i, cmd) in chosen.iter().enumerate() {
				if i > 0 {
					right_spans.push(Span::styled(
						" · ",
						self.theme.commandbar_splitter(),
					));
				}
				cmd.push_styled_spans(
					&mut right_spans,
					self.theme.commandbar_label(),
					self.theme.commandbar_key(),
				);
			}
			let right_len: usize =
				right_spans.iter().map(Span::width).sum();
			let areas = Layout::default()
				.direction(Direction::Horizontal)
				.constraints([
					Constraint::Min(0),
					Constraint::Length(
						u16::try_from(right_len).unwrap_or(r.width),
					),
				])
				.split(r);

			f.render_widget(
				Paragraph::new(Line::from(right_spans))
					.alignment(Alignment::Right),
				areas[1],
			);
		}
	}
}

#[cfg(test)]
mod mouse_tests {
	use super::*;

	#[test]
	fn ignored_mouse_events_do_not_reach_the_layer_below() {
		let env = Environment::test_env();
		let mut top = StashMsgPopup::new(&env);
		let mut below = LogSearchPopup::new(&env);
		top.show().unwrap();
		below.open().unwrap();
		let back = crate::ui::mouse_event(
			MouseEventKind::Down(MouseButton::Right),
			5,
			5,
		);
		assert!(!dispatch_input(&back, &mut [&mut top, &mut below])
			.unwrap());
		assert!(below.is_visible());
		top.hide();
		assert!(dispatch_input(&back, &mut [&mut top, &mut below])
			.unwrap());
		assert!(!below.is_visible());
	}
}

#[cfg(test)]
mod diff_refresh_tests {
	use super::*;
	#[test]
	fn changing_layout_only_refreshes_commands() -> Result<()> {
		let (dir, _repo) = git2_testing::repo_init();
		let cliargs = CliArgs {
			repo_path: sync::RepoPath::from(dir.path().to_path_buf()),
			theme: dir.path().join("theme.ron"),
			notify_watcher: false,
			select_file: None,
			key_bindings_path: None,
			key_symbols_path: None,
		};
		let (git, _git_rx) = crossbeam_channel::unbounded();
		let (app, _app_rx) = crossbeam_channel::unbounded();
		let mut ui = App::new(
			cliargs,
			git,
			app,
			Input::new(),
			Theme::default(),
			KeyConfig::default(),
		)?;
		for event in [
			InternalEvent::DiffModeChanged,
			InternalEvent::OptionSwitched(AppOption::DiffMode),
		] {
			let flags = ui.process_internal_event(event)?;
			assert_eq!(flags.bits(), NeedsUpdate::COMMANDS.bits());
		}
		Ok(())
	}
}
