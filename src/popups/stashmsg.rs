use crate::components::{
	visibility_blocking, CommandBlocking, CommandInfo, Component,
	DrawableComponent, EventState, InputType, TextInputComponent,
};
use crate::{
	app::Environment,
	i18n::tr,
	keys::{key_match, SharedKeyConfig},
	queue::{AppTabs, InternalEvent, Queue},
	strings,
	ui::style::SharedTheme,
};

#[derive(Default, Clone, Copy, Debug)]
pub struct StashingOptions {
	pub stash_untracked: bool,
	pub keep_index: bool,
}
use anyhow::Result;
use asyncgit::sync::{self, RepoPathRef};
use crossterm::event::{Event, KeyCode, KeyModifiers};
use ratatui::{
	layout::{Alignment, Rect},
	text::{Line, Span},
	widgets::Paragraph,
	Frame,
};

pub struct StashMsgPopup {
	repo: RepoPathRef,
	options: StashingOptions,
	input: TextInputComponent,
	queue: Queue,
	key_config: SharedKeyConfig,
	theme: SharedTheme,
}

impl DrawableComponent for StashMsgPopup {
	fn draw(&self, f: &mut Frame, rect: Rect) -> Result<()> {
		if !self.is_visible() {
			return Ok(());
		}
		self.input.draw(f, rect)?;
		let area = self.input.get_area();
		if area.width >= 20 && area.height >= 3 {
			let y = area.y + area.height.saturating_sub(1);
			let inner_x = area.x + 1;
			let inner_w = area.width.saturating_sub(2);
			let untracked = if self.options.stash_untracked {
				"x"
			} else {
				" "
			};
			let keep = if self.options.keep_index { "x" } else { " " };
			let spans = vec![
				Span::raw("["),
				Span::styled(
					untracked,
					self.theme.option(self.options.stash_untracked),
				),
				Span::raw(format!(
					"] {} [^u]  [",
					tr("untracked", "含未追踪")
				)),
				Span::styled(
					keep,
					self.theme.option(self.options.keep_index),
				),
				Span::raw(format!(
					"] {} [^k]",
					tr("keep index", "保留暂存")
				)),
			];
			let bar_rect = Rect::new(inner_x, y, inner_w, 1);
			f.render_widget(
				Paragraph::new(Line::from(spans))
					.alignment(Alignment::Left),
				bar_rect,
			);
		}
		Ok(())
	}
}

impl Component for StashMsgPopup {
	fn commands(
		&self,
		out: &mut Vec<CommandInfo>,
		force_all: bool,
	) -> CommandBlocking {
		if self.is_visible() || force_all {
			self.input.commands(out, force_all);

			out.push(CommandInfo::new(
				strings::commands::stashing_confirm_msg(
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
			if let Event::Key(e) = ev {
				if e.modifiers == KeyModifiers::CONTROL {
					match e.code {
						KeyCode::Char('u' | 'U') => {
							self.options.stash_untracked =
								!self.options.stash_untracked;
							return Ok(EventState::Consumed);
						}
						KeyCode::Char('k' | 'K') => {
							self.options.keep_index =
								!self.options.keep_index;
							return Ok(EventState::Consumed);
						}
						_ => {}
					}
				}
			}

			if self.input.event(ev)?.is_consumed() {
				return Ok(EventState::Consumed);
			}

			if let Event::Key(e) = ev {
				if key_match(e, self.key_config.keys.enter) {
					let result = sync::stash_save(
						&self.repo.borrow(),
						if self.input.get_text().is_empty() {
							None
						} else {
							Some(self.input.get_text())
						},
						self.options.stash_untracked,
						self.options.keep_index,
					);
					match result {
						Ok(_) => {
							self.input.clear();
							self.hide();
							self.queue.push(InternalEvent::ShowToast(
								tr("Stash created", "已创建储藏")
									.to_owned(),
							));
							self.queue.push(
								InternalEvent::TabSwitch(
									AppTabs::Stashlist,
								),
							);
						}
						Err(e) => {
							self.hide();
							log::error!(
								"e: {} (options: {:?})",
								e,
								self.options
							);
							self.queue.push(
								InternalEvent::ShowErrorMsg(format!(
									"stash error:\n{}\noptions:\n{:?}",
									e, self.options
								)),
							);
						}
					}
				}

				// stop key event propagation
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
		self.input.set_title(strings::stash_popup_title(
			&self.key_config,
		));
		self.input.show()?;

		Ok(())
	}
}

impl StashMsgPopup {
	///
	pub fn new(env: &Environment) -> Self {
		Self {
			options: StashingOptions {
				stash_untracked: true,
				keep_index: false,
			},
			queue: env.queue.clone(),
			input: TextInputComponent::new(
				env,
				&strings::stash_popup_title(&env.key_config),
				&strings::stash_popup_msg(&env.key_config),
				true,
			)
			.with_input_type(InputType::Singleline),
			key_config: env.key_config.clone(),
			theme: env.theme.clone(),
			repo: env.repo.clone(),
		}
	}

	///
	pub const fn options(&mut self, options: StashingOptions) {
		self.options = options;
	}
}
