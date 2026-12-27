use std::time::Instant;

use anyhow::Result;
use asyncgit::AsyncGitNotification;
use crossbeam_channel::{never, tick, unbounded, Receiver};
use scopetime::scope_time;

#[cfg(test)]
use crossterm::event::{KeyCode, KeyModifiers};

use crate::{
	app::{App, QuitState},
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
	) -> Result<QuitState, anyhow::Error>
	where
		<B as ratatui::backend::Backend>::Error:
			'static + Send + Sync,
	{
		let spinner_ticker = tick(SPINNER_INTERVAL);
		let never_ticker: Receiver<Instant> = never();
		let mut first_update = true;

		loop {
			let event = if first_update {
				first_update = false;
				QueueEvent::Notify
			} else {
				let active_spinner_ticker = if self
					.app
					.is_spinner_active()
					|| self.app.has_active_timers()
					|| self.app.is_push_in_progress()
				{
					&spinner_ticker
				} else {
					&never_ticker
				};
				select_event(
					&self.rx_input,
					&self.rx_git,
					&self.rx_app,
					&self.rx_ticker,
					&self.rx_watcher,
					active_spinner_ticker,
				)?
			};

			{
				if matches!(event, QueueEvent::SpinnerUpdate) {
					let spinner_active =
						self.app.is_spinner_active();
					if spinner_active {
						self.app.advance_spinner();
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
						if matches!(
							ev,
							AsyncNotification::Git(
								AsyncGitNotification::FinishUnchanged
									| AsyncGitNotification::StatusPairUnchanged
							)
						) {
							redraw = false;
						} else {
							self.app.update_async(ev)?;
						}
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

		Ok(self.app.quit_state())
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
				.recv_timeout(std::time::Duration::from_millis(100))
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
		ui::style::Theme, AsyncNotification, Updater,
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

		let event = AsyncNotification::Git(
			AsyncGitNotification::StatusPairChanged,
		);
		gitui.update_async(event);

		gitui.draw(&mut terminal).unwrap();

		assert_snapshot!("app_loading_finished", terminal.backend());

		gitui.input_event(
			key_config.keys.open_lfs.code,
			key_config.keys.open_lfs.modifiers,
		);
		gitui.draw(&mut terminal).unwrap();
		let rendered = terminal.backend().to_string();
		let footer = rendered
			.lines()
			.skip_while(|line| {
				!line.contains("↑/↓ Move · ⏎ Run · ⎋ Close")
			})
			.collect::<Vec<_>>();
		assert!(footer[0].contains('│'));
		let bottom = footer[1]
			.split_once('╰')
			.unwrap()
			.1
			.split_once('╯')
			.unwrap()
			.0;
		assert!(
			!bottom.is_empty() && bottom.chars().all(|ch| ch == '─')
		);
		assert!(rendered.contains("› Download checkout"));
		assert!(rendered.contains("Restore from cache"));
		assert!(rendered.contains("Initialize LFS"));
		assert!(rendered.contains(
			"Fetch LFS objects and restore file contents."
		));
		let buffer = terminal.backend().buffer();
		// Backdrop behind modal popup should be dimmed.
		assert!(buffer[(1, 3)]
			.modifier
			.contains(ratatui::style::Modifier::DIM));
		let marker = buffer
			.content
			.iter()
			.find(|cell| cell.symbol() == "›")
			.unwrap();
		assert_eq!(
			Some(marker.bg),
			Theme::default().text(true, true).bg
		);
		let top = rendered
			.lines()
			.find(|line| line.contains("╭ Git LFS ─"))
			.unwrap();
		assert!(top.chars().filter(|&c| c == '─').count() < 60);

		gitui.input_event(
			key_config.keys.popup_down.code,
			key_config.keys.popup_down.modifiers,
		);
		let mut narrow =
			Terminal::new(TestBackend::new(28, 8)).unwrap();
		gitui.draw(&mut narrow).unwrap();
		let rendered = narrow.backend().to_string();
		assert!(rendered.contains("› Restore from cache"));
		assert!(rendered.contains("Replace pointers with"));
		assert!(rendered.contains("↑/↓ · ⏎ · ⎋"));
		gitui.input_event(
			key_config.keys.exit_popup.code,
			key_config.keys.exit_popup.modifiers,
		);

		gitui.input_event(KeyCode::Char('2'), KeyModifiers::empty());
		gitui.input_event(
			key_config.keys.tab_log.code,
			key_config.keys.tab_log.modifiers,
		);

		gitui.wait_for_async_git_notification(
			AsyncGitNotification::Log,
		);

		gitui.update();

		gitui.draw(&mut terminal).unwrap();

		assert_snapshot!(
			"app_log_tab_showing_one_commit",
			terminal.backend()
		);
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
			Terminal::new(TestBackend::new(96, 14)).unwrap();

		// Legacy key [5] routes cleanly to unified Stashes [4] workspace.
		gitui.input_event(
			key_config.keys.tab_stashes.code,
			key_config.keys.tab_stashes.modifiers,
		);
		gitui.draw(&mut terminal).unwrap();
		let en_view = terminal.backend().to_string();
		assert!(en_view.contains("Stashes [4]"));
		assert!(en_view.contains("No stashes"));

		// Switch UI language to Simplified Chinese at runtime.
		crate::i18n::set_current_language(crate::i18n::UiLanguage::Zh);
		gitui.draw(&mut terminal).unwrap();
		let zh_view = terminal.backend().to_string();
		assert!(zh_view.contains("变更 [1]"));
		assert!(zh_view.contains("历史 [2]"));
		assert!(zh_view.contains("文件 [3]"));
		assert!(zh_view.contains("储藏 [4]"));

		// Restore English default for subsequent tests.
		crate::i18n::set_current_language(crate::i18n::UiLanguage::En);
	}
}
