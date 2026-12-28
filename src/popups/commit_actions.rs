use crate::{
	app::Environment,
	components::{
		visibility_blocking, CommandBlocking, CommandInfo, Component,
		DrawableComponent, EventState,
	},
	i18n::{current_language, tr, UiLanguage},
	keys::{key_match, SharedKeyConfig},
	queue::{InternalEvent, Queue},
	repo_operation::RepoOperation,
	strings, try_or_popup, ui,
	ui::style::SharedTheme,
};
use anyhow::Result;
use asyncgit::sync::{self, CommitId, RepoPathRef};
use crossterm::event::{
	Event, KeyCode, MouseButton, MouseEventKind,
};
use ratatui::{
	layout::{Margin, Position, Rect},
	style::Modifier,
	text::{Line, Span},
	widgets::{Block, BorderType, Borders, Clear, Padding},
	Frame,
};
use std::cell::{Cell, RefCell};
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RiskGroup {
	Safe,
	Caution,
	Danger,
}

impl RiskGroup {
	fn label(self) -> &'static str {
		match self {
			Self::Safe => tr("Safe", "安全操作"),
			Self::Caution => tr("Caution", "修改提交 / 工作区"),
			Self::Danger => tr("History Rewrite", "改写历史（高危）"),
		}
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CommitActionKind {
	Tag,
	CreateBranch,
	CopyHash,
	Reword,
	Checkout,
	Revert,
	InteractiveRebase,
	Reset,
}

struct ActionEntry {
	kind: CommitActionKind,
	group: RiskGroup,
	label_en: &'static str,
	label_zh: &'static str,
	desc_en: &'static str,
	desc_zh: &'static str,
	key_hint: &'static str,
}

const ACTIONS: [ActionEntry; 8] = [
	ActionEntry {
		kind: CommitActionKind::Tag,
		group: RiskGroup::Safe,
		label_en: "Tag this commit",
		label_zh: "为此提交打标签",
		desc_en: "Create lightweight or annotated tag",
		desc_zh: "创建轻量或附注标签",
		key_hint: "t",
	},
	ActionEntry {
		kind: CommitActionKind::CreateBranch,
		group: RiskGroup::Safe,
		label_en: "Create branch here",
		label_zh: "从此提交新建分支",
		desc_en: "Create a local branch without switching HEAD",
		desc_zh: "不影响当前工作区与 HEAD",
		key_hint: "b",
	},
	ActionEntry {
		kind: CommitActionKind::CopyHash,
		group: RiskGroup::Safe,
		label_en: "Copy commit hash",
		label_zh: "复制提交哈希",
		desc_en: "Copy full SHA-1 to clipboard",
		desc_zh: "复制完整 SHA 哈希到剪贴板",
		key_hint: "y",
	},
	ActionEntry {
		kind: CommitActionKind::Reword,
		group: RiskGroup::Caution,
		label_en: "Reword commit message",
		label_zh: "修改提交说明 (Reword)",
		desc_en: "Edit commit summary and body",
		desc_zh: "编辑该提交的说明文本",
		key_hint: "r",
	},
	ActionEntry {
		kind: CommitActionKind::Checkout,
		group: RiskGroup::Caution,
		label_en: "Checkout commit (detached)",
		label_zh: "检出此提交 (Detached)",
		desc_en: "Switch working tree to detached HEAD",
		desc_zh: "进入游离 HEAD 状态",
		key_hint: "⇧S",
	},
	ActionEntry {
		kind: CommitActionKind::Revert,
		group: RiskGroup::Caution,
		label_en: "Revert commit",
		label_zh: "回滚此提交 (Revert)",
		desc_en: "Stage inverse changes while preserving history",
		desc_zh: "生成反向变更并保留历史",
		key_hint: "⇧D",
	},
	ActionEntry {
		kind: CommitActionKind::InteractiveRebase,
		group: RiskGroup::Danger,
		label_en: "Interactive rebase",
		label_zh: "交互式变基至此 (Rebase -i)",
		desc_en: "pick / reword / squash / fixup / drop",
		desc_zh: "重排 / 改说明 / 压缩 / 丢弃提交",
		key_hint: "i",
	},
	ActionEntry {
		kind: CommitActionKind::Reset,
		group: RiskGroup::Danger,
		label_en: "Reset branch here",
		label_zh: "重置当前分支至此 (Reset)",
		desc_en: "Soft / Mixed / Hard reset",
		desc_zh: "支持 Soft / Mixed / Hard 模式",
		key_hint: "⇧R",
	},
];

impl ActionEntry {
	fn label(&self) -> &'static str {
		match current_language() {
			UiLanguage::En => self.label_en,
			UiLanguage::Zh => self.label_zh,
		}
	}

	fn desc(&self) -> &'static str {
		match current_language() {
			UiLanguage::En => self.desc_en,
			UiLanguage::Zh => self.desc_zh,
		}
	}
}

/// Risk-grouped modal action sheet for commit operations triggered from
/// History (`x`), keeping the bottom command bar compact and single-line.
pub struct CommitActionsPopup {
	repo: RepoPathRef,
	queue: Queue,
	theme: SharedTheme,
	key_config: SharedKeyConfig,
	commit_id: Option<CommitId>,
	summary: String,
	selected: usize,
	visible: bool,
	last_area: Cell<Rect>,
	row_hits: RefCell<Vec<(u16, usize)>>,
}

impl CommitActionsPopup {
	pub fn new(env: &Environment) -> Self {
		Self {
			repo: env.repo.clone(),
			queue: env.queue.clone(),
			theme: env.theme.clone(),
			key_config: env.key_config.clone(),
			commit_id: None,
			summary: String::new(),
			selected: 0,
			visible: false,
			last_area: Cell::new(Rect::default()),
			row_hits: RefCell::new(Vec::new()),
		}
	}

	pub fn open(
		&mut self,
		id: CommitId,
		summary: String,
	) -> Result<()> {
		self.commit_id = Some(id);
		self.summary = summary;
		self.selected = 0;
		self.show()
	}

	fn execute_kind(&mut self, kind: CommitActionKind) {
		let Some(id) = self.commit_id else {
			self.hide();
			return;
		};
		self.hide();
		match kind {
			CommitActionKind::Tag => {
				self.queue.push(InternalEvent::TagCommit(id));
			}
			CommitActionKind::CreateBranch => {
				self.queue.push(InternalEvent::CreateBranchAt(id));
			}
			CommitActionKind::CopyHash => {
				let hash = id.to_string();
				if let Err(err) = crate::clipboard::copy_string(&hash)
				{
					self.queue.push(InternalEvent::ShowErrorMsg(
						format!(
							"{}: {err}",
							strings::popup_fail_copy()
						),
					));
				} else {
					self.queue.push(
						InternalEvent::ShowInfoLabeledMsg(
							strings::popup_success_copy().to_string(),
							strings::copy_success(&hash),
						),
					);
				}
			}
			CommitActionKind::Reword => {
				self.queue.push(InternalEvent::RewordCommit(id));
			}
			CommitActionKind::Checkout => {
				self.queue.push(InternalEvent::RepoOperation(
					RepoOperation::CheckoutCommit(id),
				));
			}
			CommitActionKind::Revert => {
				try_or_popup!(
					self,
					"revert error:",
					sync::revert_commit(&self.repo.borrow(), id)
						.map(|()| {
							self.queue.push(
								InternalEvent::TabSwitchStatus,
							);
						})
				);
			}
			CommitActionKind::InteractiveRebase => {
				self.queue
					.push(InternalEvent::OpenInteractiveRebase(id));
			}
			CommitActionKind::Reset => {
				self.queue.push(InternalEvent::OpenResetPopup(id));
			}
		}
	}

	fn group_header_style(&self, group: RiskGroup) -> ratatui::style::Style {
		let base = match group {
			RiskGroup::Safe => self
				.theme
				.diff_line(asyncgit::DiffLineType::Add, false),
			RiskGroup::Caution => self.theme.warning(),
			RiskGroup::Danger => self.theme.text_danger(),
		};
		base.add_modifier(Modifier::BOLD)
	}
}

impl DrawableComponent for CommitActionsPopup {
	#[allow(clippy::too_many_lines)]
	fn draw(&self, f: &mut Frame, area: Rect) -> Result<()> {
		if !self.visible || area.width < 10 || area.height < 6 {
			return Ok(());
		}

		let short = self
			.commit_id
			.as_ref()
			.map_or_else(String::new, CommitId::get_short_string);
		let title = match current_language() {
			UiLanguage::En => format!(" Commit Actions · {short} "),
			UiLanguage::Zh => format!(" 提交操作 · {short} "),
		};

		let mut lines: Vec<Line<'static>> = Vec::with_capacity(18);
		let mut row_hits = self.row_hits.borrow_mut();
		row_hits.clear();

		let width = area.width.saturating_sub(4).clamp(32, 68);
		let inner_width = usize::from(width.saturating_sub(4));

		if !self.summary.is_empty() {
			let truncated =
				ui::truncate_display(&self.summary, inner_width);
			lines.push(Line::from(Span::styled(
				truncated,
				self.theme.text(false, false),
			)));
			lines.push(Line::default());
		}

		let mut last_group: Option<RiskGroup> = None;
		for (idx, entry) in ACTIONS.iter().enumerate() {
			if last_group != Some(entry.group) {
				if last_group.is_some() {
					lines.push(Line::default());
				}
				lines.push(Line::from(Span::styled(
					entry.group.label(),
					self.group_header_style(entry.group),
				)));
				last_group = Some(entry.group);
			}
			let is_sel = idx == self.selected;
			let row_style = self.theme.text(true, is_sel);
			let marker = if is_sel { "› " } else { "  " };
			let label = entry.label();
			let key_badge = format!("[{}]", entry.key_hint);
			let desc = entry.desc();

			let left_w = marker.width() + label.width();
			let right_w = key_badge.width();
			let show_desc = inner_width
				> left_w + right_w + 6 && !desc.is_empty();
			let desc_budget = if show_desc {
				inner_width.saturating_sub(left_w + right_w + 3)
			} else {
				0
			};
			let desc_text = if show_desc && desc_budget >= 6 {
				ui::truncate_display(desc, desc_budget)
			} else {
				String::new()
			};
			let desc_w = if desc_text.is_empty() {
				0
			} else {
				desc_text.width() + 2
			};
			let pad = inner_width
				.saturating_sub(left_w + desc_w + right_w);

			let mut spans = vec![
				Span::styled(marker, row_style),
				Span::styled(label, row_style),
			];
			if !desc_text.is_empty() {
				spans.push(Span::styled(
					format!("  {desc_text}"),
					if is_sel {
						row_style
					} else {
						self.theme.text(false, false)
					},
				));
			}
			spans.push(Span::styled(" ".repeat(pad), row_style));
			spans.push(Span::styled(
				key_badge,
				if is_sel {
					row_style.add_modifier(Modifier::BOLD)
				} else {
					self.theme.commandbar_key()
				},
			));
			row_hits.push((
				u16::try_from(lines.len()).unwrap_or(0),
				idx,
			));
			lines.push(Line::from(spans));
		}

		lines.push(Line::default());
		let footer = format!(
			"↑/↓ {} · ⏎ {} · Esc {}",
			tr("Move", "移动"),
			tr("Run", "执行"),
			tr("Close", "关闭"),
		);
		lines.push(Line::from(Span::styled(
			footer,
			self.theme.text(false, false),
		)));

		let height = u16::try_from(lines.len())
			.unwrap_or(u16::MAX)
			.saturating_add(2)
			.min(area.height);
		let rect = ui::centered_rect_absolute(width, height, area);
		self.last_area.set(rect);

		// Convert relative line offsets into absolute screen rows for mouse hits.
		let inner = rect.inner(Margin {
			vertical: 1,
			horizontal: 1,
		});
		for (row, _) in row_hits.iter_mut() {
			*row = inner.y.saturating_add(*row);
		}
		drop(row_hits);

		let block = Block::default()
			.title(Span::styled(title, self.theme.title(true)))
			.borders(Borders::ALL)
			.border_type(BorderType::Rounded)
			.border_style(self.theme.block(true))
			.padding(Padding::horizontal(1));
		f.render_widget(Clear, rect);
		ui::render_block_text(f.buffer_mut(), rect, block, &lines);
		Ok(())
	}
}

impl Component for CommitActionsPopup {
	fn commands(
		&self,
		out: &mut Vec<CommandInfo>,
		_force_all: bool,
	) -> CommandBlocking {
		if self.visible {
			out.push(CommandInfo::new(
				strings::commands::confirm_action(&self.key_config),
				true,
				true,
			));
			out.push(CommandInfo::new(
				strings::commands::close_popup(&self.key_config),
				true,
				true,
			));
		}
		visibility_blocking(self)
	}

	fn event(&mut self, event: &Event) -> Result<EventState> {
		if !self.visible {
			return Ok(EventState::NotConsumed);
		}
		if let Event::Mouse(mouse) = event {
			let pos = Position::new(mouse.column, mouse.row);
			match mouse.kind {
				MouseEventKind::Down(MouseButton::Left) => {
					let area = self.last_area.get();
					if !area.is_empty() && !area.contains(pos) {
						self.hide();
						return Ok(EventState::Consumed);
					}
					let hit = self
						.row_hits
						.borrow()
						.iter()
						.find(|(y, _)| *y == mouse.row)
						.map(|(_, idx)| *idx);
					if let Some(idx) = hit {
						self.selected = idx;
						self.execute_kind(ACTIONS[idx].kind);
					}
				}
				MouseEventKind::ScrollDown => {
					self.selected = (self.selected + 1)
						.min(ACTIONS.len().saturating_sub(1));
				}
				MouseEventKind::ScrollUp => {
					self.selected = self.selected.saturating_sub(1);
				}
				_ => {}
			}
			return Ok(EventState::Consumed);
		}

		if let Event::Key(key) = event {
			let keys = &self.key_config.keys;
			if key_match(key, keys.exit_popup)
				|| key_match(key, keys.log_commit_actions)
			{
				self.hide();
			} else if key_match(key, keys.move_down)
				|| key_match(key, keys.popup_down)
			{
				self.selected = (self.selected + 1)
					.min(ACTIONS.len().saturating_sub(1));
			} else if key_match(key, keys.move_up)
				|| key_match(key, keys.popup_up)
			{
				self.selected = self.selected.saturating_sub(1);
			} else if key_match(key, keys.home) {
				self.selected = 0;
			} else if key_match(key, keys.end) {
				self.selected = ACTIONS.len().saturating_sub(1);
			} else if key_match(key, keys.enter) {
				let kind = ACTIONS[self.selected].kind;
				self.execute_kind(kind);
			} else if key_match(key, keys.log_tag_commit) {
				self.execute_kind(CommitActionKind::Tag);
			} else if key_match(key, keys.select_branch)
				|| (key.code == KeyCode::Char('b')
					&& key.modifiers.is_empty())
			{
				self.execute_kind(CommitActionKind::CreateBranch);
			} else if key_match(key, keys.copy) {
				self.execute_kind(CommitActionKind::CopyHash);
			} else if key_match(key, keys.log_reword_commit) {
				self.execute_kind(CommitActionKind::Reword);
			} else if key_match(key, keys.log_checkout_commit) {
				self.execute_kind(CommitActionKind::Checkout);
			} else if key_match(key, keys.status_reset_item) {
				self.execute_kind(CommitActionKind::Revert);
			} else if key_match(key, keys.log_interactive_rebase) {
				self.execute_kind(
					CommitActionKind::InteractiveRebase,
				);
			} else if key_match(key, keys.log_reset_commit) {
				self.execute_kind(CommitActionKind::Reset);
			}
		}
		Ok(EventState::Consumed)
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
	use crossterm::event::KeyModifiers;
	use ratatui::{backend::TestBackend, Terminal};

	#[test]
	fn renders_grouped_actions_and_dispatches_shortcuts() {
		let env = Environment::test_env();
		let mut popup = CommitActionsPopup::new(&env);
		let id = CommitId::from_str_unchecked(&"a".repeat(40)).unwrap();
		popup.open(id, "水系降雨蓄力动画修复".into()).unwrap();

		let mut terminal =
			Terminal::new(TestBackend::new(80, 24)).unwrap();
		terminal
			.draw(|f| popup.draw(f, f.area()).unwrap())
			.unwrap();
		let rendered = terminal.backend().to_string();
		assert!(rendered.contains("aaaaaaa"));
		assert!(rendered.contains("[t]"));
		assert!(rendered.contains("[b]"));
		assert!(rendered.contains("[i]"));

		// Pressing 'b' dispatches CreateBranchAt without closing app.
		popup
			.event(&Event::Key(crossterm::event::KeyEvent::new(
				KeyCode::Char('b'),
				KeyModifiers::NONE,
			)))
			.unwrap();
		assert!(!popup.is_visible());
		assert!(matches!(
			env.queue.pop(),
			Some(InternalEvent::CreateBranchAt(actual)) if actual == id
		));
	}

	#[test]
	fn navigation_and_escape_work() {
		let env = Environment::test_env();
		let mut popup = CommitActionsPopup::new(&env);
		let id = CommitId::from_str_unchecked(&"b".repeat(40)).unwrap();
		popup.open(id, "test".into()).unwrap();

		popup
			.event(&Event::Key((&env.key_config.keys.end).into()))
			.unwrap();
		assert_eq!(popup.selected, ACTIONS.len() - 1);
		popup
			.event(&Event::Key((&env.key_config.keys.enter).into()))
			.unwrap();
		assert!(!popup.is_visible());
		assert!(matches!(
			env.queue.pop(),
			Some(InternalEvent::OpenResetPopup(actual)) if actual == id
		));

		popup.open(id, "test".into()).unwrap();
		popup
			.event(&Event::Key(
				(&env.key_config.keys.exit_popup).into(),
			))
			.unwrap();
		assert!(!popup.is_visible());
		assert!(env.queue.pop().is_none());
	}
}
