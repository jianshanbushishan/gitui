use super::choice::{mode_line, ChoiceEvent, ChoiceLayout};
use crate::components::{
	visibility_blocking, CommandBlocking, CommandInfo, Component,
	DrawableComponent, EventState,
};
use crate::strings::CheckoutOptions;
use crate::{
	app::Environment,
	keys::{key_match, SharedKeyConfig},
	queue::Queue,
	strings,
	ui::{self, style::SharedTheme},
};
use crate::{queue::InternalEvent, repo_operation::RepoOperation};
use anyhow::{Ok, Result};
use asyncgit::sync::BranchInfo;
use crossterm::event::Event;
use ratatui::{
	layout::Rect,
	text::{Line, Span},
	widgets::{Block, Borders},
	Frame,
};
use std::cell::Cell;

const MODES: [CheckoutOptions; 2] = [
	CheckoutOptions::KeepLocalChanges,
	CheckoutOptions::DiscardAllLocalChanges,
];

pub struct CheckoutOptionPopup {
	queue: Queue,
	branch: Option<BranchInfo>,
	option: CheckoutOptions,
	layout: Cell<Option<ChoiceLayout>>,
	visible: bool,
	key_config: SharedKeyConfig,
	theme: SharedTheme,
}

impl CheckoutOptionPopup {
	///
	pub fn new(env: &Environment) -> Self {
		Self {
			queue: env.queue.clone(),
			branch: None,
			option: CheckoutOptions::KeepLocalChanges,
			layout: Cell::new(None),
			visible: false,
			key_config: env.key_config.clone(),
			theme: env.theme.clone(),
		}
	}

	fn get_text(&self) -> Vec<Line<'_>> {
		let mut txt: Vec<Line> = Vec::with_capacity(10);

		txt.push(Line::from(vec![
			Span::styled(
				crate::i18n::tr("Switch to: ", "切换到："),
				self.theme.text(true, false),
			),
			Span::styled(
				self.branch
					.as_ref()
					.map_or("", |b| b.name.as_str())
					.to_owned(),
				self.theme.commit_hash(false),
			),
		]));

		txt.extend(MODES.map(|mode| {
			mode_line(
				&self.theme,
				mode == self.option,
				mode.to_string_pair(),
			)
		}));

		txt
	}

	///
	pub fn open(&mut self, branch: BranchInfo) -> Result<()> {
		self.option = CheckoutOptions::KeepLocalChanges;
		self.layout.set(None);
		self.show()?;

		self.branch = Some(branch);

		Ok(())
	}

	fn handle_event(&mut self) {
		if let Some(branch) = self.branch.take() {
			self.queue.push(InternalEvent::RepoOperation(
				RepoOperation::CheckoutBranch {
					branch,
					check_changes: false,
					discard: matches!(
						self.option,
						CheckoutOptions::DiscardAllLocalChanges
					),
				},
			));
		}
		self.hide();
	}

	const fn change_kind(&mut self, incr: bool) {
		self.option = if incr {
			self.option.next()
		} else {
			self.option.previous()
		};
	}
}

impl DrawableComponent for CheckoutOptionPopup {
	fn draw(&self, f: &mut Frame, area: Rect) -> Result<()> {
		if self.is_visible() {
			let area = ui::responsive_popup_rect(
				55,
				20,
				ui::Size::new(44, 6),
				ui::Size::new(60, 6),
				area,
			);

			ui::clear_popup_area(f, area);
			let block = Block::default()
				.borders(Borders::ALL)
				.border_type(ratatui::widgets::BorderType::Rounded)
				.title(Span::styled(
					crate::i18n::tr(
						"Checkout options",
						"检出分支选项",
					),
					self.theme.title(true),
				))
				.border_style(self.theme.block(true));
			let discard = self.option
				== CheckoutOptions::DiscardAllLocalChanges;
			let confirm = if discard {
				Span::styled(
					crate::i18n::tr(
						"[ Discard & switch ]",
						"[ 丢弃修改并切换 ]",
					),
					self.theme.text_danger(),
				)
			} else {
				Span::styled(
					crate::i18n::tr("[ Switch ]", "[ 切换 ]"),
					self.theme.primary_cta(),
				)
			};
			self.layout.set(Some(ChoiceLayout::draw(
				f,
				area,
				block,
				&self.get_text(),
				1,
				usize::from(discard),
				Some((&self.theme, confirm)),
			)));
		}

		Ok(())
	}
}

impl Component for CheckoutOptionPopup {
	fn commands(
		&self,
		out: &mut Vec<CommandInfo>,
		force_all: bool,
	) -> CommandBlocking {
		if self.is_visible() || force_all {
			out.push(
				CommandInfo::new(
					strings::commands::close_popup(&self.key_config),
					true,
					true,
				)
				.order(1),
			);

			out.push(
				CommandInfo::new(
					strings::commands::confirm_action(
						&self.key_config,
					),
					true,
					true,
				)
				.order(1),
			);

			out.push(
				CommandInfo::new(
					crate::components::CommandText::with_key(
						crate::i18n::tr("Switch Mode", "切换选项"),
						&format!(
							"{}{}",
							self.key_config.get_hint(
								self.key_config.keys.move_up
							),
							self.key_config.get_hint(
								self.key_config.keys.move_down
							),
						),
						crate::i18n::tr(
							"choose how to handle local changes",
							"选择如何处理本地未提交变更",
						),
						crate::i18n::tr(
							"-- Branches --",
							"-- 分支 --",
						),
					),
					true,
					true,
				)
				.order(1),
			);
		}

		visibility_blocking(self)
	}

	fn event(
		&mut self,
		event: &crossterm::event::Event,
	) -> Result<EventState> {
		if self.is_visible() {
			if matches!(event, Event::Resize(..)) {
				self.layout.set(None);
			}
			if let Event::Mouse(mouse) = event {
				let selected = usize::from(
					self.option
						== CheckoutOptions::DiscardAllLocalChanges,
				);
				match self
					.layout
					.get()
					.and_then(|layout| layout.hit(*mouse, selected))
				{
					Some(ChoiceEvent::Select(index)) => {
						self.option = MODES[index];
					}
					Some(ChoiceEvent::Confirm) => self.handle_event(),
					Some(ChoiceEvent::Cancel) => self.hide(),
					None => {}
				}
			}
			if let Event::Key(key) = &event {
				if key_match(key, self.key_config.keys.exit_popup) {
					self.hide();
				} else if key_match(
					key,
					self.key_config.keys.move_down,
				) || key_match(
					key,
					self.key_config.keys.popup_down,
				) {
					self.change_kind(true);
				} else if key_match(key, self.key_config.keys.move_up)
					|| key_match(key, self.key_config.keys.popup_up)
				{
					self.change_kind(false);
				} else if key_match(key, self.key_config.keys.enter) {
					self.handle_event();
				}
			}

			return Ok(EventState::Consumed);
		}

		Ok(EventState::NotConsumed)
	}

	fn is_visible(&self) -> bool {
		self.visible
	}

	fn hide(&mut self) {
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
	use crate::ui::mouse_event as mouse;
	use crossterm::event::{MouseButton, MouseEventKind};
	use ratatui::{backend::TestBackend, Terminal};

	#[test]
	fn selecting_discard_does_not_checkout() {
		let env = Environment::test_env();
		let mut popup = CheckoutOptionPopup::new(&env);
		let (dir, _repo) = git2_testing::repo_init();
		let path =
			asyncgit::sync::RepoPath::from(dir.path().to_path_buf());
		let branch = asyncgit::sync::get_branches_info(&path, true)
			.unwrap()
			.pop()
			.unwrap();
		popup.open(branch.clone()).unwrap();
		let mut terminal =
			Terminal::new(TestBackend::new(44, 6)).unwrap();
		terminal.draw(|f| popup.draw(f, f.area()).unwrap()).unwrap();
		let click = MouseEventKind::Down(MouseButton::Left);
		popup.event(&mouse(click, 4, 3)).unwrap();
		assert!(
			popup.option == CheckoutOptions::DiscardAllLocalChanges
		);
		terminal.draw(|f| popup.draw(f, f.area()).unwrap()).unwrap();
		popup.event(&mouse(click, 4, 4)).unwrap();
		assert!(!popup.is_visible());
		assert!(env.queue.pop().is_none());
		popup.open(branch).unwrap();
		assert!(popup.option == CheckoutOptions::KeepLocalChanges);
		terminal.draw(|f| popup.draw(f, f.area()).unwrap()).unwrap();
		popup.event(&mouse(click, 14, 4)).unwrap();
		assert!(matches!(
			env.queue.pop(),
			Some(InternalEvent::RepoOperation(
				RepoOperation::CheckoutBranch { discard: false, .. }
			))
		));
	}
}
