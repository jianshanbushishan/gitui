use super::choice::{mode_line, ChoiceEvent, ChoiceLayout};
use crate::components::{
	visibility_blocking, CommandBlocking, CommandInfo, Component,
	DrawableComponent, EventState,
};
use crate::{
	app::Environment,
	i18n::tr,
	keys::{key_match, SharedKeyConfig},
	queue::{InternalEvent, Queue},
	repo_operation::RepoOperation,
	strings,
	ui::{self, style::SharedTheme},
};
use anyhow::Result;
use asyncgit::{
	cached,
	sync::{CommitId, ResetType},
};
use crossterm::event::Event;
use ratatui::{
	layout::Rect,
	text::{Line, Span},
	widgets::{Block, Borders},
	Frame,
};
use std::cell::Cell;

const MODES: [ResetType; 3] =
	[ResetType::Soft, ResetType::Mixed, ResetType::Hard];

fn type_to_string(kind: ResetType) -> (&'static str, &'static str) {
	match kind {
		ResetType::Soft => (
			"Soft",
			tr(
				"  🟢 Keep all changes. Stage differences",
				"  🟢 保留全部修改，差异留在暂存区",
			),
		),
		ResetType::Mixed => (
			"Mixed",
			tr(
				" 🟡 Keep all changes. Unstage differences",
				" 🟡 保留全部修改，取消暂存差异",
			),
		),
		ResetType::Hard => (
			"Hard",
			tr(
				"  🔴 Discard all local changes",
				"  🔴 丢弃所有本地未提交变更",
			),
		),
	}
}

pub struct ResetPopup {
	queue: Queue,
	commit: Option<CommitId>,
	kind: ResetType,
	layout: Cell<Option<ChoiceLayout>>,
	git_branch_name: cached::BranchName,
	visible: bool,
	key_config: SharedKeyConfig,
	theme: SharedTheme,
}

impl ResetPopup {
	///
	pub fn new(env: &Environment) -> Self {
		Self {
			queue: env.queue.clone(),
			commit: None,
			kind: ResetType::Soft,
			layout: Cell::new(None),
			git_branch_name: cached::BranchName::new(
				env.repo.clone(),
			),
			visible: false,
			key_config: env.key_config.clone(),
			theme: env.theme.clone(),
		}
	}

	fn selected(&self) -> usize {
		MODES
			.iter()
			.position(|kind| *kind == self.kind)
			.unwrap_or_default()
	}

	fn get_text(&self) -> Vec<Line<'_>> {
		let mut txt: Vec<Line> = Vec::with_capacity(10);

		txt.push(Line::from(vec![
			Span::styled(
				tr("Branch: ", "分支："),
				self.theme.text(true, false),
			),
			Span::styled(
				self.git_branch_name.last().unwrap_or_default(),
				self.theme.branch(false, true),
			),
		]));

		txt.push(Line::from(vec![
			Span::styled(
				tr("Reset to: ", "重置到："),
				self.theme.text(true, false),
			),
			Span::styled(
				self.commit
					.map(|c| c.to_string())
					.unwrap_or_default(),
				self.theme.commit_hash(false),
			),
		]));

		txt.extend(MODES.map(|kind| {
			mode_line(
				&self.theme,
				kind == self.kind,
				type_to_string(kind),
			)
		}));

		txt
	}

	///
	pub fn open(&mut self, id: CommitId) -> Result<()> {
		self.kind = ResetType::Soft;
		self.layout.set(None);
		self.show()?;

		self.commit = Some(id);
		self.update()
	}

	///
	#[allow(clippy::unnecessary_wraps)]
	pub fn update(&mut self) -> Result<()> {
		if self.visible {
			self.git_branch_name.lookup().ok();
		}

		Ok(())
	}

	fn reset(&mut self) {
		if let Some(id) = self.commit.take() {
			self.queue.push(InternalEvent::RepoOperation(
				RepoOperation::ResetRepo {
					id,
					kind: self.kind,
				},
			));
		}

		self.hide();
	}

	const fn change_kind(&mut self, incr: bool) {
		self.kind = if incr {
			match self.kind {
				ResetType::Soft => ResetType::Mixed,
				ResetType::Mixed => ResetType::Hard,
				ResetType::Hard => ResetType::Soft,
			}
		} else {
			match self.kind {
				ResetType::Soft => ResetType::Hard,
				ResetType::Mixed => ResetType::Soft,
				ResetType::Hard => ResetType::Mixed,
			}
		};
	}
}

impl DrawableComponent for ResetPopup {
	fn draw(&self, f: &mut Frame, area: Rect) -> Result<()> {
		if self.is_visible() {
			let area = ui::responsive_popup_rect(
				55,
				25,
				ui::Size::new(52, 8),
				ui::Size::new(60, 8),
				area,
			);

			ui::clear_popup_area(f, area);
			let block = Block::default()
				.borders(Borders::ALL)
				.border_type(ratatui::widgets::BorderType::Rounded)
				.title(Span::styled("Reset", self.theme.title(true)))
				.border_style(self.theme.block(true));
			let confirm = if self.kind == ResetType::Hard {
				Span::styled(
					tr("[ Hard reset ]", "[ 丢弃修改并重置 ]"),
					self.theme.text_danger(),
				)
			} else {
				Span::styled(
					tr("[ Reset ]", "[ 重置 ]"),
					self.theme.primary_cta(),
				)
			};
			self.layout.set(Some(ChoiceLayout::draw(
				f,
				area,
				block,
				&self.get_text(),
				2,
				self.selected(),
				Some((&self.theme, confirm)),
			)));
		}

		Ok(())
	}
}

impl Component for ResetPopup {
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
					strings::commands::reset_commit(&self.key_config),
					true,
					true,
				)
				.order(1),
			);

			out.push(
				CommandInfo::new(
					strings::commands::reset_type(&self.key_config),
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
				match self.layout.get().and_then(|layout| {
					layout.hit(*mouse, self.selected())
				}) {
					Some(ChoiceEvent::Select(index)) => {
						self.kind = MODES[index];
					}
					Some(ChoiceEvent::Confirm) => self.reset(),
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
					self.reset();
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
	fn hard_reset_requires_a_visible_confirmation() {
		let env = Environment::test_env();
		let mut popup = ResetPopup::new(&env);
		let id =
			CommitId::from_str_unchecked(&"a".repeat(40)).unwrap();
		popup.open(id).unwrap();
		let mut terminal =
			Terminal::new(TestBackend::new(52, 8)).unwrap();
		terminal.draw(|f| popup.draw(f, f.area()).unwrap()).unwrap();
		let click = MouseEventKind::Down(MouseButton::Left);
		popup.event(&mouse(click, 0, 5)).unwrap();
		popup.event(&mouse(MouseEventKind::ScrollUp, 3, 3)).unwrap();
		assert_eq!(popup.kind, ResetType::Soft);
		popup
			.event(&mouse(MouseEventKind::ScrollDown, 3, 3))
			.unwrap();
		assert_eq!(popup.kind, ResetType::Mixed);
		popup.event(&mouse(click, 3, 5)).unwrap();
		assert_eq!(popup.kind, ResetType::Hard);
		// A batched click on the old button must not authorize the new mode.
		popup.event(&mouse(click, 14, 6)).unwrap();
		assert!(env.queue.pop().is_none());
		terminal.draw(|f| popup.draw(f, f.area()).unwrap()).unwrap();
		popup.event(&mouse(click, 14, 6)).unwrap();
		assert!(!popup.is_visible());
		assert!(
			matches!(env.queue.pop(), Some(InternalEvent::RepoOperation(RepoOperation::ResetRepo { id: target, kind: ResetType::Hard })) if target == id)
		);
		popup.open(id).unwrap();
		assert_eq!(popup.kind, ResetType::Soft);
		popup.event(&mouse(click, 14, 6)).unwrap();
		assert!(env.queue.pop().is_none());
	}
}
