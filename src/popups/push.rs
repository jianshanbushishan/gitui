use super::remote_login::RemoteLogin;
use crate::{
	app::Environment,
	components::{
		visibility_blocking, CommandBlocking, CommandInfo, Component,
		CredComponent, DrawableComponent, EventState,
	},
	i18n::tr,
	keys::{key_match, SharedKeyConfig},
	queue::{InternalEvent, Queue},
	strings,
	ui::{self, style::SharedTheme},
};
use anyhow::Result;
use asyncgit::{
	sync::{
		cred::{
			extract_username_password_for_push,
			need_username_password_for_push, BasicAuthCredential,
		},
		get_branch_remote,
		remotes::get_default_remote_for_push,
		RepoPathRef,
	},
	AsyncGitNotification, AsyncPush, PushRequest, PushType,
	RemoteProgress, RemoteProgressState,
};
use crossterm::event::Event;
use ratatui::{
	layout::{Alignment, Constraint, Layout, Rect},
	text::Span,
	widgets::{Block, BorderType, Borders, Gauge, Paragraph},
	Frame,
};
use std::time::Instant;

///
#[derive(PartialEq, Eq)]
enum PushComponentModifier {
	None,
	Force,
	Delete,
	ForceDelete,
}

impl PushComponentModifier {
	pub(crate) fn force(&self) -> bool {
		self == &Self::Force || self == &Self::ForceDelete
	}
	pub(crate) fn delete(&self) -> bool {
		self == &Self::Delete || self == &Self::ForceDelete
	}
}

///
pub struct PushPopup {
	repo: RepoPathRef,
	modifier: PushComponentModifier,
	visible: bool,
	git_push: AsyncPush,
	progress: Option<RemoteProgress>,
	pending: bool,
	branch: String,
	push_type: PushType,
	queue: Queue,
	theme: SharedTheme,
	key_config: SharedKeyConfig,
	input_cred: CredComponent,
	login: RemoteLogin,
	start_time: Option<Instant>,
}

impl PushPopup {
	///
	pub fn new(env: &Environment) -> Self {
		Self {
			repo: env.repo.clone(),
			queue: env.queue.clone(),
			modifier: PushComponentModifier::None,
			pending: false,
			visible: false,
			branch: String::new(),
			push_type: PushType::Branch,
			git_push: AsyncPush::new(
				env.repo.borrow().clone(),
				&env.sender_git,
			),
			progress: None,
			input_cred: CredComponent::new(env),
			login: RemoteLogin::new(env),
			theme: env.theme.clone(),
			key_config: env.key_config.clone(),
			start_time: None,
		}
	}

	///
	pub fn push(
		&mut self,
		branch: String,
		push_type: PushType,
		force: bool,
		delete: bool,
	) -> Result<()> {
		if self.any_work_pending() || self.input_cred.is_visible() {
			return Ok(());
		}
		self.branch = branch;
		self.push_type = push_type;
		self.modifier = match (force, delete) {
			(true, true) => PushComponentModifier::ForceDelete,
			(false, true) => PushComponentModifier::Delete,
			(true, false) => PushComponentModifier::Force,
			(false, false) => PushComponentModifier::None,
		};

		let needs_login =
			need_username_password_for_push(&self.repo.borrow())?;
		self.show()?;
		self.progress = None;
		self.start_time = None;
		if needs_login {
			self.login.start(
				self.repo.borrow().clone(),
				extract_username_password_for_push,
			);
			Ok(())
		} else {
			self.push_to_remote(None, force)
		}
	}

	pub fn update_login(&mut self) -> Result<()> {
		if let Some(cred) = self.login.finish(&mut self.input_cred)? {
			if let Err(error) =
				self.push_to_remote(Some(cred), self.modifier.force())
			{
				self.pending = false;
				self.hide();
				return Err(error);
			}
		}
		Ok(())
	}

	fn push_to_remote(
		&mut self,
		cred: Option<BasicAuthCredential>,
		force: bool,
	) -> Result<()> {
		let remote = if let Ok(Some(remote)) =
			get_branch_remote(&self.repo.borrow(), &self.branch)
		{
			log::info!("push: branch '{}' has upstream for remote '{}' - using that",self.branch,remote);
			remote
		} else {
			log::info!("push: branch '{}' has no upstream - looking up default remote",self.branch);
			let remote =
				get_default_remote_for_push(&self.repo.borrow())?;
			log::info!(
				"push: branch '{}' to remote '{}'",
				self.branch,
				remote
			);
			remote
		};

		self.git_push.request(PushRequest {
			remote,
			branch: self.branch.clone(),
			push_type: self.push_type,
			force,
			delete: self.modifier.delete(),
			basic_credential: cred,
		})?;
		self.pending = true;
		self.progress = None;
		self.start_time = Some(Instant::now());
		Ok(())
	}

	///
	pub fn update_git(
		&mut self,
		ev: AsyncGitNotification,
	) -> Result<()> {
		if self.pending && ev == AsyncGitNotification::Push {
			self.update()?;
		}

		Ok(())
	}

	///
	fn update(&mut self) -> Result<()> {
		self.pending = self.git_push.is_pending()?;
		self.progress = self.git_push.progress()?;

		if !self.pending {
			if let Some(err) = self.git_push.last_result()? {
				self.queue.push(InternalEvent::ShowErrorMsg(
					format!(
						"{}\n{err}",
						tr("Push failed", "推送失败")
					),
				));
			} else {
				self.queue.push(InternalEvent::ShowToast(
					tr("Push complete", "推送完成").to_owned(),
				));
			}
			self.start_time = None;
			self.hide();
		}

		Ok(())
	}

	///
	pub const fn any_work_pending(&self) -> bool {
		self.pending || self.login.pending()
	}

	/// a push is running right now (for ticker-driven redraws)
	pub const fn is_active(&self) -> bool {
		self.visible && self.pending
	}

	///
	pub fn get_progress(
		progress: Option<&RemoteProgress>,
	) -> (String, u8) {
		progress.as_ref().map_or_else(
			|| (strings::push_popup_progress_none().into(), 0),
			|progress| {
				(
					Self::progress_state_name(&progress.state),
					progress.get_progress_percent(),
				)
			},
		)
	}

	fn progress_state_name(state: &RemoteProgressState) -> String {
		match state {
			RemoteProgressState::PackingAddingObject => {
				strings::push_popup_states_adding()
			}
			RemoteProgressState::PackingDeltafiction => {
				strings::push_popup_states_deltas()
			}
			RemoteProgressState::Pushing => {
				strings::push_popup_states_pushing()
			}
			RemoteProgressState::Transfer => {
				strings::push_popup_states_transfer()
			}
			RemoteProgressState::Done => {
				strings::push_popup_states_done()
			}
		}
		.into()
	}

	fn elapsed_suffix(&self) -> String {
		self.start_time
			.map(|start| {
				format!(" · {:.1}s", start.elapsed().as_secs_f32())
			})
			.unwrap_or_default()
	}

	fn gauge_content(&self) -> (String, u16) {
		if self.login.pending() {
			return (RemoteLogin::label().into(), 0);
		}
		if self.git_push.hook_progress().ok().flatten().is_some() {
			return ("Pre-push / LFS".into(), 0);
		}
		self.progress.as_ref().map_or_else(
			|| (strings::push_popup_progress_none().into(), 0),
			|progress| {
				// libgit2 reports no total while counting objects
				let percent = if progress.total == 0
					&& matches!(
						progress.state,
						RemoteProgressState::PackingAddingObject
					) {
					0
				} else {
					progress.get_progress_percent()
				};
				(
					Self::progress_state_name(&progress.state),
					u16::from(percent),
				)
			},
		)
	}

	fn detail_line(&self) -> String {
		if self.login.pending() {
			return String::new();
		}
		if let Ok(Some(message)) = self.git_push.hook_progress() {
			return format!("{message}{}", self.elapsed_suffix());
		}
		self.progress.as_ref().map_or_else(
			|| {
				if self.start_time.is_some() {
					format!("connecting{}", self.elapsed_suffix())
				} else {
					String::new()
				}
			},
			|progress| {
				if matches!(progress.state, RemoteProgressState::Done)
				{
					return format!("done{}", self.elapsed_suffix());
				}

				let counts = if progress.total > 0 {
					format!(
						"{}/{} objects",
						group_digits(progress.current),
						group_digits(progress.total)
					)
				} else {
					format!(
						"{} objects",
						group_digits(progress.current)
					)
				};

				let bytes =
					progress.bytes.map_or_else(String::new, |b| {
						format!(" · {}", format_bytes(b))
					});

				format!("{counts}{bytes}{}", self.elapsed_suffix())
			},
		)
	}
}

fn group_digits(n: usize) -> String {
	let s = n.to_string();
	let mut out = String::with_capacity(s.len() + s.len() / 3);
	for (i, c) in s.chars().enumerate() {
		if i > 0 && (s.len() - i).is_multiple_of(3) {
			out.push(',');
		}
		out.push(c);
	}
	out
}

fn format_bytes(bytes: u64) -> String {
	const KB: u64 = 1024;
	const MB: u64 = KB * KB;
	const GB: u64 = MB * KB;

	let (factor, unit) = if bytes >= GB {
		(GB, "GB")
	} else if bytes >= MB {
		(MB, "MB")
	} else if bytes >= KB {
		(KB, "KB")
	} else {
		return format!("{bytes} B");
	};

	let tenths = bytes.saturating_mul(10) / factor;
	let whole = tenths / 10;
	let frac = tenths % 10;
	format!("{whole}.{frac} {unit}")
}

impl DrawableComponent for PushPopup {
	fn draw(&self, f: &mut Frame, rect: Rect) -> Result<()> {
		if self.visible {
			let (label, percent) = self.gauge_content();
			let detail = self.detail_line();

			let area = ui::responsive_popup_rect(
				52,
				20,
				ui::Size::new(36, 4),
				ui::Size::new(56, 4),
				f.area(),
			);

			let title = format!(
				" {} · [{}] {} ",
				if self.modifier.force() {
					strings::force_push_popup_msg()
				} else {
					strings::push_popup_msg()
				},
				self.key_config
					.get_hint(self.key_config.keys.exit_popup),
				if self.pending {
					tr("Hide", "隐藏")
				} else {
					tr("Cancel", "取消")
				},
			);
			let block = Block::default()
				.title(Span::styled(title, self.theme.title(true)))
				.borders(Borders::ALL)
				.border_type(BorderType::Rounded)
				.border_style(self.theme.block(true));

			let inner = block.inner(area);
			ui::clear_popup_area(f, area);
			f.render_widget(block, area);

			let rows = Layout::default()
				.constraints([
					Constraint::Length(1),
					Constraint::Length(1),
				])
				.split(inner);

			f.render_widget(
				Gauge::default()
					.label(label)
					.gauge_style(self.theme.push_gauge())
					.percent(percent),
				rows[0],
			);

			f.render_widget(
				Paragraph::new(Span::styled(
					detail,
					self.theme.text(true, false),
				))
				.alignment(Alignment::Center),
				rows[1],
			);

			self.input_cred.draw(f, rect)?;
		}

		Ok(())
	}
}

impl Component for PushPopup {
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
						self.push_to_remote(
							Some(self.input_cred.get_cred().clone()),
							self.modifier.force(),
						)?;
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
							"Push continues in the background",
							"推送将在后台继续",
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
	fn escape_before_helper_notification_prevents_push() {
		let mut env = Environment::test_env();
		let (sender, events) = crossbeam_channel::unbounded();
		env.sender_app = sender;
		let mut popup = PushPopup::new(&env);
		popup.show().unwrap();
		popup.login.start(env.repo.borrow().clone(), |_| {
			Err(asyncgit::Error::UnknownRemote)
		});
		events
			.recv_timeout(std::time::Duration::from_secs(10))
			.unwrap();
		assert!(popup.any_work_pending());
		popup.update_git(AsyncGitNotification::Push).unwrap();
		assert!(popup.is_visible());
		popup
			.event(&Event::Key(KeyEvent::new(
				KeyCode::Esc,
				KeyModifiers::empty(),
			)))
			.unwrap();
		popup.update_login().unwrap();
		assert!(!popup.is_visible());
		assert!(!popup.input_cred.is_visible());
		assert!(!popup.any_work_pending());
		assert!(env.queue.pop().is_none());
	}

	#[test]
	fn escape_from_credentials_cancels_push() {
		let env = Environment::test_env();
		let mut popup = PushPopup::new(&env);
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

	#[test]
	fn hidden_push_stays_busy_until_one_completion() {
		let env = Environment::test_env();
		let mut popup = PushPopup::new(&env);
		popup.show().unwrap();
		popup.pending = true;

		popup
			.event(&Event::Key(KeyEvent::new(
				KeyCode::Esc,
				KeyModifiers::empty(),
			)))
			.unwrap();

		assert!(!popup.is_visible());
		assert!(popup.any_work_pending());
		assert!(!popup.is_active());
		assert!(matches!(
			env.queue.pop(),
			Some(InternalEvent::ShowInfoToast(_))
		));
		popup
			.push("retry".into(), PushType::Branch, false, false)
			.unwrap();
		assert!(popup.branch.is_empty());
		assert!(!popup.is_visible());

		popup.update_git(AsyncGitNotification::Push).unwrap();
		assert!(!popup.any_work_pending());
		assert!(matches!(
			env.queue.pop(),
			Some(InternalEvent::ShowToast(_))
		));
		popup.update_git(AsyncGitNotification::Push).unwrap();
		assert!(env.queue.pop().is_none());
	}

	#[test]
	fn test_group_digits() {
		assert_eq!(group_digits(0), "0");
		assert_eq!(group_digits(999), "999");
		assert_eq!(group_digits(1_000), "1,000");
		assert_eq!(group_digits(12_345_678), "12,345,678");
	}

	#[test]
	fn test_format_bytes() {
		assert_eq!(format_bytes(512), "512 B");
		assert_eq!(format_bytes(2_048), "2.0 KB");
		assert_eq!(format_bytes(1_500_000), "1.4 MB");
		assert_eq!(format_bytes(3_221_225_472), "3.0 GB");
	}
}
