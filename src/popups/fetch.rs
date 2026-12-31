use super::remote_login::RemoteLogin;
use crate::{
	app::Environment,
	components::{
		visibility_blocking, CommandBlocking, CommandInfo, Component,
		CredComponent, DrawableComponent, EventState,
	},
	i18n::tr,
	keys::{key_match, SharedKeyConfig},
	queue::{InternalEvent, NeedsUpdate, Queue},
	strings,
	ui::{self, style::SharedTheme},
};
use anyhow::Result;
use asyncgit::{
	asyncjob::AsyncSingleJob,
	sync::{
		cred::{
			extract_username_password, need_username_password,
			BasicAuthCredential,
		},
		RepoPathRef,
	},
	AsyncFetchJob, AsyncGitNotification, FetchProgress,
	FetchProgressStage,
};
use crossterm::event::Event;
use ratatui::{
	layout::Rect,
	text::Span,
	widgets::{Block, BorderType, Borders, Gauge},
	Frame,
};

///
pub struct FetchPopup {
	repo: RepoPathRef,
	visible: bool,
	async_fetch: AsyncSingleJob<AsyncFetchJob>,
	progress: Option<FetchProgress>,
	pending: bool,
	queue: Queue,
	theme: SharedTheme,
	key_config: SharedKeyConfig,
	input_cred: CredComponent,
	login: RemoteLogin,
	started_at: Option<std::time::Instant>,
}

impl FetchPopup {
	///
	pub fn new(env: &Environment) -> Self {
		Self {
			queue: env.queue.clone(),
			pending: false,
			visible: false,
			async_fetch: AsyncSingleJob::new(env.sender_git.clone()),
			progress: None,
			input_cred: CredComponent::new(env),
			login: RemoteLogin::new(env),
			theme: env.theme.clone(),
			key_config: env.key_config.clone(),
			repo: env.repo.clone(),
			started_at: None,
		}
	}

	///
	pub fn fetch(&mut self) -> Result<()> {
		if self.any_work_pending() || self.input_cred.is_visible() {
			return Ok(());
		}
		let needs_login =
			need_username_password(&self.repo.borrow())?;
		self.show()?;
		self.progress = None;
		if needs_login {
			self.login.start(
				self.repo.borrow().clone(),
				extract_username_password,
			);
		} else {
			self.fetch_all(None);
		}
		Ok(())
	}

	pub fn update_login(&mut self) -> Result<()> {
		if let Some(cred) = self.login.finish(&mut self.input_cred)? {
			self.fetch_all(Some(cred));
		}
		Ok(())
	}

	fn fetch_all(&mut self, cred: Option<BasicAuthCredential>) {
		self.pending = true;
		self.started_at = Some(std::time::Instant::now());
		self.progress = Some(FetchProgress::default());
		self.async_fetch.spawn_io(AsyncFetchJob::new(
			self.repo.borrow().clone(),
			cred,
		));
	}

	///
	pub const fn any_work_pending(&self) -> bool {
		self.pending || self.login.pending()
	}

	///
	pub fn update_git(&mut self, ev: AsyncGitNotification) {
		if self.pending && ev == AsyncGitNotification::Fetch {
			self.update();
		}
	}

	///
	fn update(&mut self) {
		self.pending = self.async_fetch.is_pending();
		self.progress = self.async_fetch.progress();

		if !self.pending {
			self.hide();
			let fetch_result = self
				.async_fetch
				.take_last()
				.and_then(|job| job.result());
			if let Some(Err(error)) = fetch_result {
				self.queue.push(InternalEvent::ShowErrorMsg(
					format!(
						"{}\n{error}",
						tr("Fetch failed", "抓取失败")
					),
				));
			} else {
				self.queue.push(InternalEvent::Update(
					NeedsUpdate::BRANCHES,
				));
				self.queue.push(InternalEvent::ShowToast(
					tr("Fetch complete", "抓取完成").to_owned(),
				));
			}
		}
	}
}

impl DrawableComponent for FetchPopup {
	fn draw(&self, f: &mut Frame, rect: Rect) -> Result<()> {
		if self.visible {
			let progress = self.progress.clone().unwrap_or_default();
			let stage = match progress.stage {
				FetchProgressStage::Preparing => "preparing",
				FetchProgressStage::Branches => "receiving branches",
				FetchProgressStage::IndexingBranches => {
					"indexing branches"
				}
				FetchProgressStage::Tags => "receiving tags",
				FetchProgressStage::IndexingTags => "indexing tags",
				FetchProgressStage::UpdatingRefs => "updating refs",
				FetchProgressStage::Done => "done",
			};
			let key = self
				.key_config
				.get_hint(self.key_config.keys.exit_popup);
			let action = if self.pending {
				tr("Hide", "隐藏")
			} else {
				tr("Cancel", "取消")
			};
			let title = if progress.remote.is_empty() {
				format!(
					" {} · [{key}] {action} ",
					strings::fetch_popup_msg(),
				)
			} else {
				format!(
					" {} {} ({}/{}) · [{key}] {action} ",
					strings::fetch_popup_msg(),
					progress.remote,
					progress.current,
					progress.total,
				)
			};

			let area = ui::responsive_popup_rect(
				50,
				15,
				ui::Size::new(34, 3),
				ui::Size::new(56, 3),
				f.area(),
			);

			let label = if self.login.pending() {
				RemoteLogin::label().to_owned()
			} else if let Some(started) = self.started_at {
				let secs = started.elapsed().as_secs();
				format!("{stage} {}% ({secs}s)", progress.percent)
			} else {
				format!("{stage} {}%", progress.percent)
			};

			ui::clear_popup_area(f, area);
			f.render_widget(
				Gauge::default()
					.label(label)
					.block(
						Block::default()
							.title(Span::styled(
								title,
								self.theme.title(true),
							))
							.borders(Borders::ALL)
							.border_type(BorderType::Rounded)
							.border_style(self.theme.block(true)),
					)
					.gauge_style(self.theme.push_gauge())
					.percent(u16::from(progress.percent)),
				area,
			);
			self.input_cred.draw(f, rect)?;
		}

		Ok(())
	}
}

impl Component for FetchPopup {
	fn commands(
		&self,
		out: &mut Vec<CommandInfo>,
		force_all: bool,
	) -> CommandBlocking {
		if self.is_visible() || force_all {
			if !force_all {
				out.clear();
			}

			if self.input_cred.is_visible() {
				return self.input_cred.commands(out, force_all);
			}
			out.push(CommandInfo::new(
				strings::commands::close_popup(&self.key_config),
				true,
				self.visible,
			));
		}

		visibility_blocking(self)
	}

	fn event(&mut self, ev: &Event) -> Result<EventState> {
		if self.visible {
			if let Event::Key(e) = ev {
				if self.input_cred.is_visible() {
					self.input_cred.event(ev)?;

					if self.input_cred.get_cred().is_complete() {
						self.fetch_all(Some(
							self.input_cred.get_cred().clone(),
						));
						self.input_cred.hide();
					} else if !self.input_cred.is_visible() {
						self.hide();
					}
				} else if key_match(
					e,
					self.key_config.keys.exit_popup,
				) {
					if self.pending {
						let message = tr(
							"Fetch continues in the background",
							"抓取将在后台继续",
						);
						self.queue.push(
							InternalEvent::ShowInfoToast(
								message.to_owned(),
							),
						);
					}
					self.hide();
				}
			}
			return Ok(EventState::Consumed);
		}
		Ok(EventState::NotConsumed)
	}

	fn is_visible(&self) -> bool {
		self.visible
	}

	fn is_input_mode(&self) -> bool {
		self.input_cred.is_input_mode()
	}

	fn hide(&mut self) {
		self.login.cancel();
		self.visible = false;
		self.started_at = None;
	}

	fn show(&mut self) -> Result<()> {
		self.visible = true;

		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

	#[test]
	fn hidden_fetch_still_reports_failure_once() {
		let (dir, repo) = git2_testing::repo_init();
		repo.remote(
			"origin",
			dir.path().join("missing").to_str().unwrap(),
		)
		.unwrap();
		let mut env = Environment::test_env();
		*env.repo.borrow_mut() = dir.path().to_path_buf().into();
		let (sender, receiver) = crossbeam_channel::unbounded();
		env.sender_git = sender;
		let mut popup = FetchPopup::new(&env);
		popup.show().unwrap();
		popup.fetch_all(None);
		popup
			.event(&Event::Key(KeyEvent::new(
				KeyCode::Esc,
				KeyModifiers::empty(),
			)))
			.unwrap();
		assert!(!popup.is_visible());
		assert!(popup.any_work_pending());
		assert!(matches!(
			env.queue.pop(),
			Some(InternalEvent::ShowInfoToast(_))
		));
		popup.fetch().unwrap();
		assert!(!popup.is_visible());
		while popup.any_work_pending() {
			let event = receiver
				.recv_timeout(std::time::Duration::from_secs(10))
				.unwrap();
			popup.update_git(event);
		}
		popup.update_git(AsyncGitNotification::Fetch);
		assert!(matches!(
			env.queue.pop(),
			Some(InternalEvent::ShowErrorMsg(_))
		));
		assert!(env.queue.pop().is_none());
	}

	#[test]
	fn escape_from_credentials_cancels_fetch() {
		let env = Environment::test_env();
		let mut popup = FetchPopup::new(&env);
		popup.show().unwrap();
		popup.input_cred.show().unwrap();

		popup
			.event(&Event::Key(KeyEvent::new(
				KeyCode::Esc,
				KeyModifiers::empty(),
			)))
			.unwrap();

		assert!(!popup.is_visible());
		assert!(!popup.any_work_pending());
	}
}
