use crate::components::{
	visibility_blocking, CommandBlocking, CommandInfo, Component,
	DrawableComponent, EventState, InputType, TextInputComponent,
};
use crate::{
	app::Environment,
	i18n::tr,
	keys::{key_match, SharedKeyConfig},
	queue::{InternalEvent, Queue},
	repo_operation::RepoOperation,
	strings,
	ui::style::SharedTheme,
};

#[derive(Default, Clone, Copy, Debug)]
pub struct StashingOptions {
	pub stash_untracked: bool,
	pub keep_index: bool,
}
use anyhow::Result;
use crossterm::event::{
	Event, KeyCode, KeyModifiers, MouseButton, MouseEventKind,
};
use ratatui::{
	layout::Rect,
	text::{Line, Span},
	Frame,
};

pub struct StashMsgPopup {
	options: StashingOptions,
	input: TextInputComponent,
	queue: Queue,
	key_config: SharedKeyConfig,
	theme: SharedTheme,
	option_areas: std::cell::Cell<[Rect; 2]>,
}

impl DrawableComponent for StashMsgPopup {
	fn draw(&self, f: &mut Frame, rect: Rect) -> Result<()> {
		if !self.is_visible() {
			return Ok(());
		}
		self.input.draw(f, rect)?;
		let area = self.input.get_area();
		self.option_areas.set([Rect::ZERO; 2]);
		if area.width >= 20 && area.height >= 3 {
			let y = area.y + area.height.saturating_sub(1);
			let inner_x = area.x + 1;
			let inner_w = area.width.saturating_sub(2);
			let mut x = inner_x;
			let bar = Rect::new(inner_x, y, inner_w, 1);
			let options = [
				(
					self.options.stash_untracked,
					tr("untracked", "含未追踪"),
					"^u",
				),
				(
					self.options.keep_index,
					tr("keep index", "保留暂存"),
					"^k",
				),
			];
			self.option_areas.set(options.map(
				|(checked, label, shortcut)| {
					let line = Line::from(vec![
						Span::raw("["),
						Span::styled(
							if checked { "x" } else { " " },
							self.theme.option(checked),
						),
						Span::raw(format!("] {label} [{shortcut}]")),
					]);
					let width = u16::try_from(line.width())
						.unwrap_or_default();
					let hit =
						Rect::new(x, y, width, 1).intersection(bar);
					f.render_widget(line, hit);
					x = x.saturating_add(width + 2);
					hit
				},
			));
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
			if let Event::Mouse(mouse) = ev {
				if mouse.kind
					== MouseEventKind::Down(MouseButton::Left)
				{
					let pos = (mouse.column, mouse.row).into();
					let [untracked, keep] = self.option_areas.get();
					if untracked.contains(pos) {
						self.options.stash_untracked =
							!self.options.stash_untracked;
						return Ok(EventState::Consumed);
					}
					if keep.contains(pos) {
						self.options.keep_index =
							!self.options.keep_index;
						return Ok(EventState::Consumed);
					}
				}
				return Ok(EventState::NotConsumed);
			}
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
					let text = self.input.get_text();
					let message = (!text.is_empty()).then(|| text.to_owned());
					self.queue.push(InternalEvent::RepoOperation(
						RepoOperation::StashSave {
							message,
							include_untracked: self.options.stash_untracked,
							keep_index: self.options.keep_index,
						},
					));
					self.hide();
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
	pub fn clear_message(&mut self) {
		self.input.clear();
	}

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
			option_areas: std::cell::Cell::default(),
		}
	}

	///
	pub const fn options(&mut self, options: StashingOptions) {
		self.options = options;
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn clicking_stash_options_only_changes_the_clicked_flag() {
		let mut popup = StashMsgPopup::new(&Environment::test_env());
		popup.show().unwrap();
		let mut term = ratatui::Terminal::new(
			ratatui::backend::TestBackend::new(100, 24),
		)
		.unwrap();
		term.draw(|f| popup.draw(f, f.area()).unwrap()).unwrap();
		let [first, second] = popup.option_areas.get();
		let click = |area: Rect| {
			crate::ui::mouse_event(
				MouseEventKind::Down(MouseButton::Left),
				area.x + 1,
				area.y,
			)
		};
		popup.event(&click(second)).unwrap();
		assert!(
			popup.options.keep_index && popup.options.stash_untracked
		);
		popup.event(&click(first)).unwrap();
		assert!(
			popup.options.keep_index
				&& !popup.options.stash_untracked
		);
		assert!(popup.is_visible());
	}
}
