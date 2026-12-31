use std::time::Instant;

use anyhow::Result;
use asyncgit::AsyncGitNotification;
use crossbeam_channel::{never, tick, unbounded, Receiver};
use scopetime::scope_time;

#[cfg(test)]
use crossterm::event::{KeyCode, KeyModifiers};

use crate::{
	app::App,
	args::CliArgs,
	draw,
	input::{Input, InputEvent, InputState},
	keys::KeyConfig,
	select_event,
	ui::style::Theme,
	watcher::RepoWatcher,
	AsyncAppNotification, AsyncNotification, QueueEvent, Updater,
	SPINNER_INTERVAL, TICK_INTERVAL,
};

pub struct Gitui {
	app: crate::app::App,
	rx_input: Receiver<InputEvent>,
	rx_git: Receiver<AsyncGitNotification>,
	rx_app: Receiver<AsyncAppNotification>,
	rx_ticker: Receiver<Instant>,
	rx_watcher: Receiver<()>,
	_watcher: Option<RepoWatcher>,
}

impl Gitui {
	pub(crate) fn new(
		cliargs: CliArgs,
		theme: Theme,
		key_config: &KeyConfig,
		input: &Input,
		updater: Updater,
	) -> Result<Self, anyhow::Error> {
		let (tx_git, rx_git) = unbounded();
		let (tx_app, rx_app) = unbounded();

		let (rx_ticker, rx_watcher, watcher) = match updater {
			Updater::NotifyWatcher => {
				let resolved = cliargs.repo_path.resolve()?;
				let watch_root = resolved
					.work_dir
					.as_deref()
					.unwrap_or(&resolved.git_dir);
				match RepoWatcher::new(
					watch_root,
					Some(&resolved.git_dir),
				) {
					Ok(repo_watcher) => {
						let rx = repo_watcher.receiver();
						(never(), rx, Some(repo_watcher))
					}
					Err(err) => {
						log::warn!(
							"filesystem watcher unavailable ({err}); falling back to periodic polling"
						);
						(tick(TICK_INTERVAL), never(), None)
					}
				}
			}
			Updater::Ticker => (tick(TICK_INTERVAL), never(), None),
		};

		let app = App::new(
			cliargs,
			tx_git,
			tx_app,
			input.clone(),
			theme,
			key_config.clone(),
		)?;

		Ok(Self {
			app,
			rx_input: input.receiver(),
			rx_git,
			rx_app,
			rx_ticker,
			rx_watcher,
			_watcher: watcher,
		})
	}

	#[allow(clippy::too_many_lines)]
	pub(crate) fn run_main_loop<B: ratatui::backend::Backend>(
		&mut self,
		terminal: &mut ratatui::Terminal<B>,
	) -> Result<()>
	where
		<B as ratatui::backend::Backend>::Error:
			'static + Send + Sync,
	{
		let spinner_ticker = tick(SPINNER_INTERVAL);
		let never_ticker: Receiver<Instant> = never();
		self.app.prepare_first_frame();
		self.draw(terminal)?;

		loop {
			let active_spinner_ticker =
				if self.app.is_spinner_active()
					|| self.app.has_active_timers()
					|| self.app.is_push_in_progress()
				{
					&spinner_ticker
				} else {
					&never_ticker
				};
			let event = select_event(
				&self.rx_input,
				&self.rx_git,
				&self.rx_app,
				&self.rx_ticker,
				&self.rx_watcher,
				active_spinner_ticker,
			)?;

			{
				if matches!(event, QueueEvent::SpinnerUpdate) {
					let spinner_active = self.app.is_spinner_active();
					if spinner_active {
						if self.app.any_work_pending() {
							self.app.advance_spinner();
						} else {
							// Clear even if a background job sent no redraw event.
							self.app.set_spinner_active(false);
						}
					}
					let timers_changed =
						self.app.update_timers(Instant::now());
					// Keep spinner, toast timers, and push elapsed time live inside
					// Ratatui's double buffer without raw escape-code bypasses.
					if spinner_active
						|| self.app.is_push_in_progress()
						|| timers_changed
					{
						self.draw(terminal)?;
					}
					continue;
				}

				scope_time!("loop");

				let mut redraw = true;
				match event {
					QueueEvent::InputEvent(ev) => {
						if matches!(
							ev,
							InputEvent::State(InputState::Polling)
						) {
							//Note: external ed closed, we need to re-hide cursor
							terminal.hide_cursor()?;
						}
						let is_mouse_move = matches!(
							ev,
							InputEvent::Input(
								crossterm::event::Event::Mouse(
									crossterm::event::MouseEvent {
										kind: crossterm::event::MouseEventKind::Moved,
										..
									}
								)
							)
						);
						let consumed = self.app.event(ev)?;
						if is_mouse_move && !consumed {
							redraw = false;
						}
					}
					QueueEvent::Notify => {
						self.app.update()?;
					}
					QueueEvent::AsyncEvent(ev) => {
						// A file can remain Modified while its line counts change.
						// Consume the status even when it needs no immediate draw.
						redraw = match ev {
							AsyncNotification::Git(AsyncGitNotification::FinishUnchanged) => false,
							_ => self.app.update_async(ev)? && ev != AsyncNotification::Git(
								AsyncGitNotification::StatusPairUnchanged,
							),
						};
					}
					QueueEvent::SpinnerUpdate => unreachable!(),
				}

				if self
					.app
					.set_spinner_active(self.app.any_work_pending())
				{
					redraw = true;
				}

				if redraw {
					self.draw(terminal)?;
				}

				if self.app.is_quit() {
					break;
				}
			}
		}

		Ok(())
	}

	fn draw<B: ratatui::backend::Backend>(
		&self,
		terminal: &mut ratatui::Terminal<B>,
	) -> Result<(), B::Error> {
		draw(terminal, &self.app)
	}

	#[cfg(test)]
	fn update_async(&mut self, event: crate::AsyncNotification) {
		self.app.update_async(event).unwrap();
	}

	#[cfg(test)]
	fn input_event(
		&mut self,
		code: KeyCode,
		modifiers: KeyModifiers,
	) {
		let event = crossterm::event::KeyEvent::new(code, modifiers);
		self.app
			.event(crate::input::InputEvent::Input(
				crossterm::event::Event::Key(event),
			))
			.unwrap();
	}

	#[cfg(test)]
	fn wait_for_async_git_notification(
		&self,
		expected: AsyncGitNotification,
	) {
		loop {
			let actual = self
				.rx_git
				.recv_timeout(std::time::Duration::from_secs(5))
				.unwrap();

			if actual == expected {
				break;
			}
		}
	}

	#[cfg(test)]
	fn update(&mut self) {
		self.app.update().unwrap();
	}
}

#[cfg(test)]
mod tests {
	use std::path::PathBuf;

	use asyncgit::{sync::RepoPath, AsyncGitNotification};
	use crossterm::event::{KeyCode, KeyModifiers};
	use git2_testing::repo_init_suffix;
	use insta::assert_snapshot;
	use ratatui::{backend::TestBackend, Terminal};

	use crate::{
		args::CliArgs, gitui::Gitui, keys::KeyConfig,
		ui::style::Theme, AsyncAppNotification, AsyncNotification,
		Updater,
	};

	// Macro adapted from: https://insta.rs/docs/cmd/
	macro_rules! apply_common_filters {
		{} => {
			let mut settings = insta::Settings::clone_current();
			// Windows and MacOS
			// We don't match on the full path, but on the suffix we pass to `repo_init_suffix` below.
			settings.add_filter(r" *\[…\]\S+-insta/?", "[TEMP_FILE]");
			// Linux Temp Folder
			settings.add_filter(r" */tmp/\.tmp\S+-insta/", "[TEMP_FILE]");
			// Commit ids that follow a vertical bar
			settings.add_filter(r"│[a-z0-9]{7} ", "│[AAAAA] ");
			let _bound = settings.bind_to_scope();
		}
	}

	static I18N_TEST_LOCK: std::sync::Mutex<()> =
		std::sync::Mutex::new(());

	#[test]
	fn gitui_starts() {
		let _guard = I18N_TEST_LOCK
			.lock()
			.unwrap_or_else(std::sync::PoisonError::into_inner);
		crate::i18n::set_current_language(crate::i18n::UiLanguage::En);
		apply_common_filters!();

		let (temp_dir, _repo) = repo_init_suffix(Some("-insta"));
		let path: RepoPath = temp_dir.path().to_str().unwrap().into();
		let cliargs = CliArgs {
			theme: PathBuf::from("theme.ron"),
			select_file: None,
			repo_path: path,
			notify_watcher: false,
			key_bindings_path: None,
			key_symbols_path: None,
		};

		let theme = Theme::init(&PathBuf::new());
		let key_config = KeyConfig::default();
		let input = crate::input::Input::new();

		let mut gitui = Gitui::new(
			cliargs,
			theme,
			&key_config,
			&input,
			Updater::Ticker,
		)
		.unwrap();

		let mut terminal =
			Terminal::new(TestBackend::new(90, 12)).unwrap();

		gitui.draw(&mut terminal).unwrap();

		assert_snapshot!("app_loading", terminal.backend());

		gitui.wait_for_async_git_notification(
			AsyncGitNotification::StatusPairChanged,
		);
		let event = AsyncNotification::Git(
			AsyncGitNotification::StatusPairChanged,
		);
		gitui.update_async(event);

		gitui.draw(&mut terminal).unwrap();

		assert_snapshot!("app_loading_finished", terminal.backend());

		gitui.input_event(
			key_config.keys.inline_filter.code,
			key_config.keys.inline_filter.modifiers,
		);
		gitui.draw(&mut terminal).unwrap();
		let input_view = terminal.backend().to_string();
		assert!(input_view.contains("Confirm ["));
		assert!(input_view.contains("Close ["));
		assert!(!input_view.contains("To stage ["));
		gitui.input_event(
			key_config.keys.exit_popup.code,
			key_config.keys.exit_popup.modifiers,
		);

		// Ctrl+L opens the dynamic LFS [6] tab with onboarding on non-LFS repos.
		gitui.input_event(
			key_config.keys.open_lfs.code,
			key_config.keys.open_lfs.modifiers,
		);
		let deadline = std::time::Instant::now()
			+ std::time::Duration::from_secs(5);
		while std::time::Instant::now() < deadline {
			if let Ok(note) = gitui
				.rx_app
				.recv_timeout(std::time::Duration::from_millis(50))
			{
				gitui.update_async(AsyncNotification::App(note));
				if note == AsyncAppNotification::LfsOverview {
					break;
				}
			}
		}
		gitui.update();
		gitui.draw(&mut terminal).unwrap();
		let rendered = terminal.backend().to_string();
		assert!(rendered.contains("LFS [6]"));
		assert!(rendered.contains("Git LFS"));
		assert!(rendered.contains("Init/Repair"));

		// Switch to History [2] and verify streamlined bar + Commit Actions [x].
		gitui.input_event(
			key_config.keys.tab_log.code,
			key_config.keys.tab_log.modifiers,
		);

		gitui.wait_for_async_git_notification(
			AsyncGitNotification::Log,
		);
		gitui.update_async(AsyncNotification::Git(
			AsyncGitNotification::Log,
		));
		// Drain follow-up notifications (e.g. AsyncLog completion + AsyncTags)
		// so the bottom command bar renders deterministically.
		let log_deadline = std::time::Instant::now()
			+ std::time::Duration::from_secs(5);
		while gitui.app.any_work_pending()
			&& std::time::Instant::now() < log_deadline
		{
			crossbeam_channel::select! {
				recv(gitui.rx_git) -> note => gitui.update_async(AsyncNotification::Git(note.unwrap())),
				recv(gitui.rx_app) -> note => gitui.update_async(AsyncNotification::App(note.unwrap())),
				default(std::time::Duration::from_millis(50)) => (),
			}
		}

		gitui.update();

		gitui.draw(&mut terminal).unwrap();

		assert_snapshot!(
			"app_log_tab_showing_one_commit",
			terminal.backend()
		);

		gitui.input_event(
			key_config.keys.log_commit_actions.code,
			key_config.keys.log_commit_actions.modifiers,
		);
		let mut tall =
			Terminal::new(TestBackend::new(90, 24)).unwrap();
		gitui.draw(&mut tall).unwrap();
		let actions_view = tall.backend().to_string();
		assert!(actions_view.contains("Commit Actions"));
		assert!(actions_view.contains("Tag this commit"));
		assert!(actions_view.contains("Interactive rebase"));
		assert!(!actions_view.contains("Undo last commit"));
		assert!(!actions_view.contains("Revert commit"));
		assert!(!actions_view.contains("Reset branch here"));
		assert!(!actions_view.contains("Copy commit hash"));
		gitui.input_event(
			key_config.keys.exit_popup.code,
			key_config.keys.exit_popup.modifiers,
		);
	}

	#[test]
	fn refs_enter_finishes_after_lfs_branch_switch() {
		if !std::process::Command::new("git")
			.args(["lfs", "version"])
			.output()
			.is_ok_and(|output| output.status.success())
		{
			assert!(
				std::env::var_os("GITUI_REQUIRE_LFS_TESTS").is_none()
			);
			return;
		}
		let _guard = I18N_TEST_LOCK
			.lock()
			.unwrap_or_else(std::sync::PoisonError::into_inner);
		crate::i18n::set_current_language(
			crate::i18n::UiLanguage::En,
		);
		let (dir, repo) = git2_testing::repo_init();
		let path = RepoPath::from(dir.path().to_path_buf());
		repo.config()
			.unwrap()
			.set_str("core.hooksPath", ".git/hooks")
			.unwrap();
		asyncgit::sync::lfs::initialize(&path).unwrap();
		std::fs::write(
			dir.path().join(".gitattributes"),
			"*.bin filter=lfs -text\n",
		)
		.unwrap();
		asyncgit::sync::stage_add_all(&path, "*", None).unwrap();
		asyncgit::sync::commit(&path, "track assets").unwrap();
		let head = repo.head().unwrap().peel_to_commit().unwrap();
		repo.branch("dev", &head, false).unwrap();

		let mut ui = Gitui::new(
			CliArgs {
				theme: PathBuf::from("theme.ron"),
				select_file: None,
				repo_path: path,
				notify_watcher: false,
				key_bindings_path: None,
				key_symbols_path: None,
			},
			Theme::default(),
			&KeyConfig::default(),
			&crate::input::Input::new(),
			Updater::Ticker,
		)
		.unwrap();
		let mut terminal =
			Terminal::new(TestBackend::new(120, 16)).unwrap();
		let deadline = std::time::Instant::now()
			+ std::time::Duration::from_secs(15);
		let next = |ui: &mut Gitui| {
			let note = ui.rx_app.recv_deadline(deadline).unwrap();
			ui.update_async(AsyncNotification::App(note));
			note
		};
		ui.input_event(KeyCode::Char('3'), KeyModifiers::NONE);
		while next(&mut ui) != AsyncAppNotification::RefsData {}
		ui.input_event(KeyCode::Enter, KeyModifiers::NONE);
		ui.draw(&mut terminal).unwrap();
		let pending = terminal.backend().to_string();
		assert!(pending.contains("Checking out"));
		assert!(!pending.contains("Checking out [Esc]"));

		let mut switched = None;
		loop {
			match next(&mut ui) {
				AsyncAppNotification::LfsHeadUpdated(id) => {
					switched = Some(id);
					assert_eq!(
						repo.head().unwrap().shorthand().unwrap(),
						"dev"
					);
					ui.draw(&mut terminal).unwrap();
					let view = terminal.backend().to_string();
					assert!(view.contains("Restoring LFS files"));
					assert!(!view.contains("Checking out"));
				}
				AsyncAppNotification::RepoOperation(id) => {
					assert_eq!(switched, Some(id));
					break;
				}
				_ => {}
			}
		}
		ui.draw(&mut terminal).unwrap();
		let view = terminal.backend().to_string();
		assert!(!view.contains("Checking out"));
		assert!(!view.contains("Restoring LFS files"));
	}

	#[test]
	fn key_five_alias_and_bilingual_switch_work_end_to_end() {
		let _guard = I18N_TEST_LOCK
			.lock()
			.unwrap_or_else(std::sync::PoisonError::into_inner);
		crate::i18n::set_current_language(crate::i18n::UiLanguage::En);
		let (temp_dir, _repo) = repo_init_suffix(Some("-bilingual"));
		let path: RepoPath = temp_dir.path().to_str().unwrap().into();
		let cliargs = CliArgs {
			theme: PathBuf::from("theme.ron"),
			select_file: None,
			repo_path: path.clone(),
			notify_watcher: false,
			key_bindings_path: None,
			key_symbols_path: None,
		};

		let theme = Theme::default();
		let key_config = KeyConfig::default();
		let input = crate::input::Input::new();
		let mut gitui = Gitui::new(
			cliargs,
			theme,
			&key_config,
			&input,
			Updater::Ticker,
		)
		.unwrap();

		let mut terminal =
			Terminal::new(TestBackend::new(96, 14)).unwrap();

		let wait_for_stashes = |ui: &mut Gitui| loop {
			let note = ui
				.rx_app
				.recv_timeout(std::time::Duration::from_secs(5))
				.unwrap();
			ui.update_async(AsyncNotification::App(note));
			if note == AsyncAppNotification::StashesLoaded {
				break;
			}
		};

		// Key [5] routes to unified Stashes [5] workspace.
		gitui.input_event(
			key_config.keys.tab_stashes.code,
			key_config.keys.tab_stashes.modifiers,
		);
		wait_for_stashes(&mut gitui);
		gitui.draw(&mut terminal).unwrap();
		let en_view = terminal.backend().to_string();
		assert!(en_view.contains("Refs [3]"));
		assert!(en_view.contains("Files [4]"));
		assert!(en_view.contains("Stashes [5]"));
		assert!(en_view.contains("No stashes"));

		// A populated stash list must not add a count to the tab.
		std::fs::write(temp_dir.path().join("file.txt"), "change")
			.unwrap();
		asyncgit::sync::stash_save(&path, None, true, false).unwrap();
		gitui.update();
		wait_for_stashes(&mut gitui);
		gitui.draw(&mut terminal).unwrap();
		let populated = terminal.backend().to_string();
		assert!(!populated.contains("No stashes"));
		assert!(!populated.contains("Stashes [5] ("));

		// Key [3] routes to dedicated Refs workspace.
		gitui.input_event(
			key_config.keys.tab_refs.code,
			key_config.keys.tab_refs.modifiers,
		);
		gitui.draw(&mut terminal).unwrap();
		let refs_view = terminal.backend().to_string();
		assert!(refs_view.contains("Local ("));
		assert!(refs_view.contains("Tags ("));

		// Switch UI language to Simplified Chinese at runtime.
		crate::i18n::set_current_language(crate::i18n::UiLanguage::Zh);
		gitui.draw(&mut terminal).unwrap();
		let zh_view = terminal.backend().to_string();
		assert!(zh_view.contains("变更 [1]"));
		assert!(zh_view.contains("历史 [2]"));
		assert!(zh_view.contains("分支 [3]"));
		assert!(zh_view.contains("文件 [4]"));
		assert!(zh_view.contains("储藏 [5]"));
		assert!(!zh_view.contains("储藏 [5] ("));

		// Restore English default for subsequent tests.
		crate::i18n::set_current_language(crate::i18n::UiLanguage::En);
	}

	#[test]
	fn top_bar_and_keys_omit_help_and_command_palette() {
		let _guard = I18N_TEST_LOCK
			.lock()
			.unwrap_or_else(std::sync::PoisonError::into_inner);
		let (temp_dir, _repo) = repo_init_suffix(Some("-no-help-cmd"));
		let path: RepoPath = temp_dir.path().to_str().unwrap().into();
		let cliargs = CliArgs {
			theme: PathBuf::from("theme.ron"),
			select_file: None,
			repo_path: path,
			notify_watcher: false,
			key_bindings_path: None,
			key_symbols_path: None,
		};

		let theme = Theme::default();
		let key_config = KeyConfig::default();
		let input = crate::input::Input::new();
		let mut gitui = Gitui::new(
			cliargs,
			theme,
			&key_config,
			&input,
			Updater::Ticker,
		)
		.unwrap();

		let mut terminal =
			Terminal::new(TestBackend::new(160, 14)).unwrap();

		for (lang, expect_opt, expect_quit) in [
			(crate::i18n::UiLanguage::En, "Options", "Quit"),
			(crate::i18n::UiLanguage::Zh, "设置", "退出"),
		] {
			crate::i18n::set_current_language(lang);
			gitui.draw(&mut terminal).unwrap();
			let top_bar = terminal
				.backend()
				.to_string()
				.lines()
				.next()
				.unwrap_or_default()
				.to_owned();
			assert!(top_bar.contains(expect_opt));
			assert!(top_bar.contains(expect_quit));
			for forbidden in [
				"Help",
				"帮助",
				"Commands",
				"命令",
				"[h]",
				"[^p]",
			] {
				assert!(
					!top_bar.contains(forbidden),
					"top bar unexpectedly contained `{forbidden}`: {top_bar}"
				);
			}
		}

		// Pressing `h` or `Ctrl+P` must not open Help or Command Palette.
		for (code, mods) in [
			(KeyCode::Char('h'), KeyModifiers::empty()),
			(KeyCode::Char('p'), KeyModifiers::CONTROL),
		] {
			gitui.input_event(code, mods);
			gitui.draw(&mut terminal).unwrap();
			let rendered = terminal.backend().to_string();
			for forbidden in [
				"Help:",
				"Command Palette",
				"帮助",
				"命令面板",
			] {
				assert!(
					!rendered.contains(forbidden),
					"unexpected overlay text `{forbidden}` after key {code:?}/{mods:?}"
				);
			}
		}

		crate::i18n::set_current_language(crate::i18n::UiLanguage::En);
	}
}
