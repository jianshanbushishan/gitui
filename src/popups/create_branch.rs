use crate::components::{
	visibility_blocking, CommandBlocking, CommandInfo, Component,
	DrawableComponent, EventState, InputType, TextInputComponent,
};
use crate::{
	app::Environment,
	keys::{key_match, SharedKeyConfig},
	queue::{InternalEvent, NeedsUpdate, Queue},
	strings,
	ui::style::SharedTheme,
};
use anyhow::Result;
use asyncgit::sync::{self, CommitId, RepoPathRef};
use crossterm::event::{Event, KeyCode, KeyEvent};
use ratatui::{layout::Rect, Frame};
use std::borrow::Cow;

pub struct CreateBranchPopup {
	repo: RepoPathRef,
	input: TextInputComponent,
	base_commit: Option<CommitId>,
	queue: Queue,
	key_config: SharedKeyConfig,
	theme: SharedTheme,
}

impl DrawableComponent for CreateBranchPopup {
	fn draw(&self, f: &mut Frame, rect: Rect) -> Result<()> {
		if self.is_visible() {
			self.input.draw(f, rect)?;
			self.draw_warnings(f);
		}

		Ok(())
	}
}

impl Component for CreateBranchPopup {
	fn commands(
		&self,
		out: &mut Vec<CommandInfo>,
		force_all: bool,
	) -> CommandBlocking {
		if self.is_visible() || force_all {
			self.input.commands(out, force_all);

			out.push(CommandInfo::new(
				strings::commands::create_branch_confirm_msg(
					&self.key_config,
				),
				true,
				true,
			));
		}

		visibility_blocking(self)
	}

	fn event(&mut self, ev: &Event) -> Result<EventState> {
		if self.is_visible() {
			let ev = match ev {
				Event::Key(KeyEvent {
					code: KeyCode::Char(c),
					modifiers,
					kind,
					state,
				}) => Cow::Owned(Event::Key(KeyEvent {
					code: KeyCode::Char(
						strings::normalize_branch_name_char(*c),
					),
					modifiers: *modifiers,
					kind: *kind,
					state: *state,
				})),
				_ => Cow::Borrowed(ev),
			};

			if self.input.event(&ev)?.is_consumed() {
				return Ok(EventState::Consumed);
			}

			if let Event::Key(e) = ev.as_ref() {
				if key_match(e, self.key_config.keys.enter) {
					self.create_branch();
				}

				return Ok(EventState::Consumed);
			}
		}
		Ok(EventState::NotConsumed)
	}

	fn is_visible(&self) -> bool {
		self.input.is_visible()
	}

	fn is_input_mode(&self) -> bool {
		self.input.is_input_mode()
	}

	fn hide(&mut self) {
		self.input.hide();
	}

	fn show(&mut self) -> Result<()> {
		self.input.show()?;

		Ok(())
	}
}

impl CreateBranchPopup {
	///
	pub fn new(env: &Environment) -> Self {
		Self {
			queue: env.queue.clone(),
			input: TextInputComponent::new(
				env,
				&strings::create_branch_popup_title(&env.key_config),
				&strings::create_branch_popup_msg(&env.key_config),
				true,
			)
			.with_input_type(InputType::Singleline),
			theme: env.theme.clone(),
			key_config: env.key_config.clone(),
			repo: env.repo.clone(),
			base_commit: None,
		}
	}

	///
	pub fn open(&mut self) -> Result<()> {
		self.base_commit = None;
		self.show()?;

		Ok(())
	}

	/// Open the create-branch dialog targeting a specific commit without
	/// moving `HEAD`.
	pub fn open_at(&mut self, commit: CommitId) -> Result<()> {
		self.base_commit = Some(commit);
		self.show()?;

		Ok(())
	}

	///
	pub fn create_branch(&mut self) {
		let name = self.input.get_text().to_owned();
		if name.is_empty()
			|| !sync::validate_branch_name(&name).unwrap_or_default()
		{
			return;
		}
		let base = self.base_commit.take();
		let res = if let Some(commit) = base {
			sync::create_branch_at(&self.repo.borrow(), &name, commit)
		} else {
			sync::create_branch(&self.repo.borrow(), &name)
		};

		self.input.clear();
		self.hide();

		match res {
			Ok(_) => {
				if let Some(commit) = base {
					let short = commit.get_short_string();
					self.queue.push(InternalEvent::ShowToast(format!(
						"{} '{name}' @ {short}",
						crate::i18n::tr(
							"Created branch",
							"已创建分支"
						)
					)));
				}
				self.queue.push(InternalEvent::Update(
					NeedsUpdate::ALL | NeedsUpdate::BRANCHES,
				));
			}
			Err(e) => {
				log::error!("create branch: {e}");
				self.queue.push(InternalEvent::ShowErrorMsg(
					format!("create branch error:\n{e}"),
				));
			}
		}
	}

	fn draw_warnings(&self, f: &mut Frame) {
		let current_text = self.input.get_text();
		if !current_text.is_empty()
			&& !sync::validate_branch_name(current_text)
				.unwrap_or_default()
		{
			crate::ui::draw_input_warning(
				f,
				self.input.get_area(),
				strings::branch_name_invalid(),
				&self.theme,
			);
		}
	}
}
