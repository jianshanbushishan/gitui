use crate::{
	app::Environment,
	components::{
		visibility_blocking, CommandBlocking, CommandInfo, Component,
		DrawableComponent, EventState,
	},
	i18n::{current_language, tr, UiLanguage},
	keys::{key_match, GituiKeyEvent, KeyConfig, SharedKeyConfig},
	queue::{Action, InternalEvent, Queue},
	repo_operation::RepoOperation,
	strings, ui,
	ui::style::SharedTheme,
};
use anyhow::Result;
use asyncgit::sync::{
	self, utils::CommitCorrection, CommitId, RepoPathRef,
};
use crossterm::event::{Event, KeyCode, MouseButton, MouseEventKind};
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
	Reword,
	Checkout,
	Revert,
	Undo,
	InteractiveRebase,
	Reset,
}

impl CommitActionKind {
	const fn needs_double_click(self) -> bool {
		// These change the working tree without a follow-up dialog.
		matches!(self, Self::Checkout | Self::Revert)
	}
}

struct ActionEntry {
	kind: CommitActionKind,
	group: RiskGroup,
	label_en: &'static str,
	label_zh: &'static str,
	desc_en: &'static str,
	desc_zh: &'static str,
	binding: fn(&KeyConfig) -> GituiKeyEvent,
}

const ACTIONS: [ActionEntry; 8] = [
	ActionEntry {
		kind: CommitActionKind::Tag,
		group: RiskGroup::Safe,
		label_en: "Tag this commit",
		label_zh: "为此提交打标签",
		desc_en: "Create lightweight or annotated tag",
		desc_zh: "创建轻量或附注标签",
		binding: |config| config.keys.log_tag_commit,
	},
	ActionEntry {
		kind: CommitActionKind::CreateBranch,
		group: RiskGroup::Safe,
		label_en: "Create branch here",
		label_zh: "从此提交新建分支",
		desc_en: "Create a local branch without switching HEAD",
		desc_zh: "不影响当前工作区与 HEAD",
		binding: |config| config.keys.select_branch,
	},
	ActionEntry {
		kind: CommitActionKind::Reword,
		group: RiskGroup::Caution,
		label_en: "Reword commit message",
		label_zh: "修改提交说明 (Reword)",
		desc_en: "Edit commit summary and body",
		desc_zh: "编辑该提交的说明文本",
		binding: |config| config.keys.log_reword_commit,
	},
	ActionEntry {
		kind: CommitActionKind::Checkout,
		group: RiskGroup::Caution,
		label_en: "Checkout commit (detached)",
		label_zh: "检出此提交 (Detached)",
		desc_en: "Switch working tree to detached HEAD",
		desc_zh: "进入游离 HEAD 状态",
		binding: |config| config.keys.log_checkout_commit,
	},
	ActionEntry {
		kind: CommitActionKind::Revert,
		group: RiskGroup::Caution,
		label_en: "Revert commit",
		label_zh: "回滚此提交 (Revert)",
		desc_en: "Stage inverse changes, keep history",
		desc_zh: "暂存反向改动，保留原提交",
		binding: |config| config.keys.status_reset_item,
	},
	ActionEntry {
		kind: CommitActionKind::Undo,
		group: RiskGroup::Danger,
		label_en: "Undo last commit",
		label_zh: "撤销最近一次提交",
		desc_en: "Move HEAD back, keep changes staged",
		desc_zh: "HEAD 后退一步，改动保留在暂存区",
		binding: |config| config.keys.undo_commit,
	},
	ActionEntry {
		kind: CommitActionKind::InteractiveRebase,
		group: RiskGroup::Danger,
		label_en: "Interactive rebase",
		label_zh: "交互式变基至此 (Rebase -i)",
		desc_en: "pick / reword / squash / fixup / drop",
		desc_zh: "重排 / 改说明 / 压缩 / 丢弃提交",
		binding: |config| config.keys.log_interactive_rebase,
	},
	ActionEntry {
		kind: CommitActionKind::Reset,
		group: RiskGroup::Danger,
		label_en: "Reset branch here",
		label_zh: "重置当前分支至此 (Reset)",
		desc_en: "Soft / Mixed / Hard reset",
		desc_zh: "支持 Soft / Mixed / Hard 模式",
		binding: |config| config.keys.log_reset_commit,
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
	tracked_clean: Option<bool>,
	actions: Vec<&'static ActionEntry>,
	summary: String,
	selected: usize,
	visible: bool,
	last_area: Cell<Rect>,
	row_hits: RefCell<Vec<(u16, usize)>>,
	double_click: ui::DoubleClick,
}

impl CommitActionsPopup {
	pub fn new(env: &Environment) -> Self {
		Self {
			repo: env.repo.clone(),
			queue: env.queue.clone(),
			theme: env.theme.clone(),
			key_config: env.key_config.clone(),
			commit_id: None,
			tracked_clean: None,
			actions: Vec::new(),
			summary: String::new(),
			selected: 0,
			visible: false,
			last_area: Cell::new(Rect::default()),
			row_hits: RefCell::new(Vec::new()),
			double_click: ui::DoubleClick::default(),
		}
	}

	pub fn open(
		&mut self,
		id: CommitId,
		summary: String,
		tracked_clean: Option<bool>,
	) -> Result<()> {
		self.commit_id = Some(id);
		self.summary = summary;
		self.selected = 0;
		self.last_area.set(Rect::default());
		self.rebuild_actions(id, tracked_clean);
		self.show()
	}

	pub fn update_status(&mut self, tracked_clean: Option<bool>) {
		if !self.visible || self.tracked_clean == tracked_clean {
			return;
		}
		if let Some(id) = self.commit_id {
			// Adding Rebase can shift Reset to a different row.
			let selected = self.actions[self.selected].kind;
			self.rebuild_actions(id, tracked_clean);
			self.selected = self
				.actions
				.iter()
				.position(|entry| entry.kind == selected)
				.unwrap_or(0);
		}
	}

	fn rebuild_actions(
		&mut self,
		id: CommitId,
		tracked_clean: Option<bool>,
	) {
		self.tracked_clean = tracked_clean;
		let available = sync::utils::history_actions(
			&self.repo.borrow(),
			id,
			tracked_clean,
		)
		.unwrap_or_default();
		self.actions = ACTIONS
			.iter()
			.filter(|entry| match entry.kind {
				CommitActionKind::Undo => {
					available.correction
						== Some(CommitCorrection::Undo)
				}
				CommitActionKind::Revert => {
					available.correction
						== Some(CommitCorrection::Revert)
				}
				CommitActionKind::Reword => available.reword,
				CommitActionKind::InteractiveRebase => {
					available.rebase
				}
				CommitActionKind::Reset => available.reset,
				CommitActionKind::Tag
				| CommitActionKind::CreateBranch
				| CommitActionKind::Checkout => true,
			})
			.collect();
		self.row_hits.get_mut().clear();
		self.double_click.reset();
	}

	fn handle_click(&mut self, mouse: crossterm::event::MouseEvent) {
		let area = self.last_area.get();
		let pos = Position::new(mouse.column, mouse.row);
		if !area.is_empty() && !area.contains(pos) {
			self.hide();
			return;
		}
		let inner = area.inner(Margin {
			horizontal: 2,
			vertical: 1,
		});
		let hit = self
			.row_hits
			.borrow()
			.iter()
			.find(|(y, _)| *y == mouse.row && inner.contains(pos))
			.map(|(_, idx)| *idx);
		let Some(idx) = hit else {
			self.double_click.reset();
			return;
		};
		if self.selected != idx {
			self.double_click.reset();
		}
		self.selected = idx;
		let kind = self.actions[idx].kind;
		if !kind.needs_double_click()
			|| self.double_click.click(mouse)
		{
			self.execute_kind(kind);
		}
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
			CommitActionKind::Undo => {
				self.queue.push(InternalEvent::ConfirmAction(
					Action::UndoCommit(id),
				));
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
				self.queue.push(InternalEvent::RepoOperation(
					RepoOperation::Revert(id),
				));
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
			self.last_area.set(Rect::default());
			self.row_hits.borrow_mut().clear();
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

		let width = area
			.width
			.saturating_sub(4)
			.clamp(32, 68)
			.min(area.width);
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
		for (idx, entry) in self.actions.iter().enumerate() {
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
			let key = (entry.binding)(&self.key_config);
			let key_badge =
				format!("[{}]", self.key_config.get_hint(key));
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
		let double_click = if self
			.actions
			.get(self.selected)
			.is_some_and(|entry| entry.kind.needs_double_click())
		{
			tr(" / double-click", " / 双击")
		} else {
			""
		};
		let footer = format!(
			"↑/↓ {} · ⏎{double_click} {} · Esc {}",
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

		let block = Block::default()
			.title(Span::styled(title, self.theme.title(true)))
			.borders(Borders::ALL)
			.border_type(BorderType::Rounded)
			.border_style(self.theme.block(true))
			.padding(Padding::horizontal(1));
		let inner = block.inner(rect);
		let top =
			row_hits.get(self.selected).map_or(0, |(row, _)| {
				row.saturating_sub(inner.height.saturating_sub(1))
			});
		// Group headings and spacers count toward scrolling, but never receive clicks.
		row_hits.retain_mut(|(row, _)| {
			if *row < top || *row - top >= inner.height {
				return false;
			}
			*row = inner.y + (*row - top);
			true
		});
		f.render_widget(Clear, rect);
		ui::render_block_text(
			f.buffer_mut(),
			rect,
			block,
			lines.iter().skip(usize::from(top)),
		);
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
			let area = self.last_area.get();
			match mouse.kind {
				MouseEventKind::Down(MouseButton::Left) => {
					self.handle_click(*mouse);
				}
				MouseEventKind::ScrollDown if area.contains(pos) => {
					self.double_click.reset();
					self.selected = (self.selected + 1)
						.min(self.actions.len().saturating_sub(1));
				}
				MouseEventKind::ScrollUp if area.contains(pos) => {
					self.double_click.reset();
					self.selected = self.selected.saturating_sub(1);
				}
				MouseEventKind::Down(MouseButton::Right) => {
					self.hide();
				}
				MouseEventKind::Down(_) | MouseEventKind::Drag(_) => {
					self.double_click.reset();
				}
				_ => {}
			}
			return Ok(EventState::Consumed);
		}

		if matches!(event, Event::Resize(..)) {
			self.row_hits.get_mut().clear();
			self.last_area.set(Rect::default());
			self.double_click.reset();
		}
		if let Event::Key(key) = event {
			self.double_click.reset();
			let keys = &self.key_config.keys;
			if key_match(key, keys.exit_popup)
				|| key_match(key, keys.log_commit_actions)
			{
				self.hide();
			} else if key_match(key, keys.move_down)
				|| key_match(key, keys.popup_down)
			{
				self.selected = (self.selected + 1)
					.min(self.actions.len().saturating_sub(1));
			} else if key_match(key, keys.move_up)
				|| key_match(key, keys.popup_up)
			{
				self.selected = self.selected.saturating_sub(1);
			} else if key_match(key, keys.home) {
				self.selected = 0;
			} else if key_match(key, keys.end) {
				self.selected = self.actions.len().saturating_sub(1);
			} else if key_match(key, keys.enter) {
				let kind = self.actions[self.selected].kind;
				self.execute_kind(kind);
			} else if let Some(entry) =
				self.actions.iter().find(|entry| {
					key_match(key, (entry.binding)(&self.key_config))
						|| (entry.kind
							== CommitActionKind::CreateBranch
							&& key.code == KeyCode::Char('b')
							&& key.modifiers.is_empty())
				}) {
				self.execute_kind(entry.kind);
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
	use crate::ui::mouse_event as mouse;
	use crossterm::event::KeyModifiers;
	use ratatui::{backend::TestBackend, Terminal};

	#[test]
	fn mouse_hits_follow_scrolled_actions_and_ignore_borders() {
		let env = Environment::test_env();
		let mut popup = CommitActionsPopup::new(&env);
		let id =
			CommitId::from_str_unchecked(&"b".repeat(40)).unwrap();
		popup.open(id, "summary".into(), Some(true)).unwrap();
		let mut terminal =
			Terminal::new(TestBackend::new(40, 6)).unwrap();
		terminal.draw(|f| popup.draw(f, f.area()).unwrap()).unwrap();
		let click = MouseEventKind::Down(MouseButton::Left);
		// At this height only the tag action fits below the summary and heading.
		popup.event(&mouse(click, 2, 4)).unwrap();
		popup.event(&mouse(click, 8, 5)).unwrap();
		assert!(popup.is_visible());
		assert!(env.queue.pop().is_none());
		popup
			.event(&mouse(MouseEventKind::ScrollDown, 8, 4))
			.unwrap();
		terminal.draw(|f| popup.draw(f, f.area()).unwrap()).unwrap();
		assert!(terminal.backend().to_string().contains("[b]"));
		popup.event(&mouse(click, 8, 4)).unwrap();
		assert!(
			matches!(env.queue.pop(), Some(InternalEvent::CreateBranchAt(target)) if target == id)
		);
	}

	#[test]
	fn checkout_requires_a_double_click_even_on_the_selected_row() {
		let env = Environment::test_env();
		let mut popup = CommitActionsPopup::new(&env);
		let id =
			CommitId::from_str_unchecked(&"c".repeat(40)).unwrap();
		popup.open(id, String::new(), Some(true)).unwrap();
		let mut terminal =
			Terminal::new(TestBackend::new(80, 24)).unwrap();
		terminal.draw(|f| popup.draw(f, f.area()).unwrap()).unwrap();
		let (row, index) = *popup.row_hits.borrow().last().unwrap();
		assert_eq!(
			popup.actions[index].kind,
			CommitActionKind::Checkout
		);
		let click =
			mouse(MouseEventKind::Down(MouseButton::Left), 15, row);
		popup.event(&click).unwrap();
		assert_eq!(popup.selected, index);
		assert!(env.queue.pop().is_none());
		terminal.draw(|f| popup.draw(f, f.area()).unwrap()).unwrap();
		assert!(terminal
			.backend()
			.to_string()
			.contains(tr("double-click", "双击")));
		popup
			.event(&mouse(MouseEventKind::ScrollDown, 15, row))
			.unwrap();
		popup.event(&click).unwrap();
		assert!(env.queue.pop().is_none());
		popup.event(&click).unwrap();
		assert!(matches!(
			env.queue.pop(),
			Some(InternalEvent::RepoOperation(RepoOperation::CheckoutCommit(actual))) if actual == id
		));
	}

	#[test]
	fn renders_grouped_actions_and_dispatches_shortcuts() {
		let env = Environment::test_env();
		let mut popup = CommitActionsPopup::new(&env);
		let id = CommitId::from_str_unchecked(&"a".repeat(40)).unwrap();
		popup.open(id, "水系降雨蓄力动画修复".into(), Some(true)).unwrap();

		let mut terminal =
			Terminal::new(TestBackend::new(80, 24)).unwrap();
		terminal
			.draw(|f| popup.draw(f, f.area()).unwrap())
			.unwrap();
		let rendered = terminal.backend().to_string();
		assert!(rendered.contains("aaaaaaa"));
		assert!(rendered.contains("[t]"));
		assert!(rendered.contains("[b]"));
		assert!(!rendered.contains("[Unavailable]"));
		assert!(!rendered.contains("[y]"));
		popup
			.event(&Event::Key((&env.key_config.keys.copy).into()))
			.unwrap();
		assert!(popup.is_visible());
		assert!(env.queue.pop().is_none());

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
	fn status_updates_preserve_the_selected_action_and_discard_old_hits(
	) {
		let (dir, _repo) = git2_testing::repo_init();
		let mut env = Environment::test_env();
		let path = sync::RepoPath::from(dir.path().to_path_buf());
		*env.repo.get_mut() = path.clone();
		let initial = sync::get_head(&path).unwrap();
		let file = std::path::Path::new("tracked");
		std::fs::write(dir.path().join(file), "one").unwrap();
		sync::stage_add_file(&path, file).unwrap();
		let head = sync::commit(&path, "first").unwrap();

		let mut popup = CommitActionsPopup::new(&env);
		popup.open(initial, "initial".into(), Some(false)).unwrap();
		popup
			.event(&Event::Key((&env.key_config.keys.end).into()))
			.unwrap();
		let reset = popup.selected;
		assert_eq!(
			popup.actions[reset].kind,
			CommitActionKind::Reset
		);
		popup.row_hits.get_mut().push((10, reset));
		popup.update_status(Some(true));
		assert_eq!(popup.selected, reset + 1);
		assert_eq!(
			popup.actions[popup.selected].kind,
			CommitActionKind::Reset
		);
		assert!(popup.row_hits.borrow().is_empty());

		popup.open(head, "first".into(), None).unwrap();
		let has = |popup: &CommitActionsPopup, kind| {
			popup.actions.iter().any(|entry| entry.kind == kind)
		};
		assert!(has(&popup, CommitActionKind::Undo));
		assert!(!has(&popup, CommitActionKind::Reset));
		assert!(!has(&popup, CommitActionKind::InteractiveRebase));
		popup.update_status(Some(true));
		assert!(has(&popup, CommitActionKind::InteractiveRebase));
		assert!(!has(&popup, CommitActionKind::Reset));
		popup
			.event(&Event::Key((&env.key_config.keys.end).into()))
			.unwrap();
		popup.update_status(Some(false));
		assert_eq!(popup.selected, 0);
		assert!(!has(&popup, CommitActionKind::InteractiveRebase));
		assert!(has(&popup, CommitActionKind::Reset));
		popup.hide();
		popup.update_status(Some(true));
		assert!(!popup.is_visible());
		assert!(env.queue.pop().is_none());
	}

	#[test]
	fn undo_requires_the_selected_head_and_confirmation() {
		let (dir, repo) = git2_testing::repo_init();
		let env = Environment::test_env();
		let path = sync::RepoPath::from(dir.path().to_path_buf());
		*env.repo.borrow_mut() = path.clone();
		let mut popup = CommitActionsPopup::new(&env);
		let undo =
			Event::Key((&env.key_config.keys.undo_commit).into());
		let initial = sync::get_head(&path).unwrap();
		popup.open(initial, "initial".into(), Some(true)).unwrap();
		popup.event(&undo).unwrap();
		assert!(popup.is_visible());
		assert!(env.queue.pop().is_none());

		let file = std::path::Path::new("change.txt");
		std::fs::write(dir.path().join(file), "one").unwrap();
		sync::stage_add_file(&path, file).unwrap();
		let first = sync::commit(&path, "first").unwrap();
		popup.open(first, "first".into(), Some(true)).unwrap();
		assert!(popup
			.actions
			.iter()
			.any(|a| a.kind == CommitActionKind::Undo));
		popup
			.event(&Event::Key(
				(&env.key_config.keys.status_reset_item).into(),
			))
			.unwrap();
		assert!(popup.is_visible());
		assert!(env.queue.pop().is_none());
		popup.event(&undo).unwrap();
		assert!(!popup.is_visible());
		assert!(matches!(
			env.queue.pop(),
			Some(InternalEvent::ConfirmAction(Action::UndoCommit(id))) if id == first
		));
		assert_eq!(sync::get_head(&path).unwrap(), first);

		// A push while the confirmation is open must also block undo.
		repo.reference(
			"refs/remotes/origin/topic/test",
			first.into(),
			true,
			"publish",
		)
		.unwrap();
		assert!(
			sync::utils::undo_commit_if_head(&path, first).is_err()
		);
		assert_eq!(sync::get_head(&path).unwrap(), first);

		// Moving HEAD while the confirmation is open must not undo a different commit.
		std::fs::write(dir.path().join(file), "two").unwrap();
		sync::stage_add_file(&path, file).unwrap();
		let second = sync::commit(&path, "second").unwrap();
		assert!(
			sync::utils::undo_commit_if_head(&path, first).is_err()
		);
		assert_eq!(sync::get_head(&path).unwrap(), second);
		popup.open(first, "first".into(), Some(true)).unwrap();
		assert!(popup
			.actions
			.iter()
			.any(|a| a.kind == CommitActionKind::Revert));
		popup.event(&undo).unwrap();
		assert!(popup.is_visible());
		assert!(env.queue.pop().is_none());

		sync::utils::undo_commit_if_head(&path, second).unwrap();
		assert_eq!(sync::get_head(&path).unwrap(), first);
		let (staged, workdir) =
			sync::status::get_status_split(&path, None).unwrap();
		assert_eq!(staged.len(), 1);
		assert!(workdir.is_empty());
		assert_eq!(
			std::fs::read(dir.path().join(file)).unwrap(),
			b"two"
		);
	}

	#[test]
	fn revert_keeps_head_and_stages_the_inverse() {
		let (dir, repo) = git2_testing::repo_init();
		let env = Environment::test_env();
		let path = sync::RepoPath::from(dir.path().to_path_buf());
		*env.repo.borrow_mut() = path.clone();
		let file = std::path::Path::new("change.txt");
		std::fs::write(dir.path().join(file), "one").unwrap();
		sync::stage_add_file(&path, file).unwrap();
		let id = sync::commit(&path, "add file").unwrap();
		let mut popup = CommitActionsPopup::new(&env);
		repo.reference(
			"refs/remotes/origin/main",
			id.into(),
			true,
			"publish",
		)
		.unwrap();
		popup.open(id, "add file".into(), Some(true)).unwrap();
		assert!(!popup.actions.iter().any(|a| matches!(
			a.kind,
			CommitActionKind::Undo | CommitActionKind::Reset
		)));
		popup
			.event(&Event::Key(
				(&env.key_config.keys.undo_commit).into(),
			))
			.unwrap();
		assert!(popup.is_visible());
		assert!(env.queue.pop().is_none());
		popup
			.event(&Event::Key(
				(&env.key_config.keys.status_reset_item).into(),
			))
			.unwrap();
		let Some(InternalEvent::RepoOperation(op)) = env.queue.pop() else {
			panic!("expected queued revert");
		};
		assert!(sync::revert_head(&path).is_err());
		let (tx, rx) = crossbeam_channel::unbounded();
		let pending = crate::repo_operation::PendingOperation::start(path.clone(), op, tx).unwrap();
		rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
		assert!(matches!(pending.result().unwrap(), crate::repo_operation::OperationOutcome::ShowStatus));
		assert_eq!(sync::get_head(&path).unwrap(), id);
		assert_eq!(sync::revert_head(&path).unwrap(), id);
		let (staged, workdir) =
			sync::status::get_status_split(&path, None).unwrap();
		assert!(workdir.is_empty());
		assert_eq!(
			staged[0].status,
			asyncgit::StatusItemType::Deleted
		);
		let reverted =
			sync::commit_revert(&path, "revert add file").unwrap();
		assert_ne!(reverted, id);
		// The remote has moved past HEAD on a different branch.
		repo.reference(
			"refs/remotes/other/next",
			reverted.into(),
			true,
			"publish",
		)
		.unwrap();
		repo.find_reference("refs/remotes/origin/main")
			.unwrap()
			.delete()
			.unwrap();
		repo.reset(
			repo.find_commit(id.into()).unwrap().as_object(),
			git2::ResetType::Soft,
			None,
		)
		.unwrap();
		assert_eq!(
			sync::utils::commit_correction(&path, id).unwrap(),
			Some(CommitCorrection::Revert)
		);
		repo.reset(
			repo.find_commit(reverted.into()).unwrap().as_object(),
			git2::ResetType::Soft,
			None,
		)
		.unwrap();
		assert_eq!(
			CommitId::from_revision(&path, "HEAD~").unwrap(),
			id
		);
	}

	#[test]
	fn navigation_and_escape_work() {
		let env = Environment::test_env();
		let mut popup = CommitActionsPopup::new(&env);
		let id = CommitId::from_str_unchecked(&"b".repeat(40)).unwrap();
		popup.open(id, "test".into(), Some(true)).unwrap();

		popup
			.event(&Event::Key((&env.key_config.keys.end).into()))
			.unwrap();
		assert_eq!(popup.selected, popup.actions.len() - 1);
		popup
			.event(&Event::Key((&env.key_config.keys.enter).into()))
			.unwrap();
		assert!(!popup.is_visible());
		assert!(matches!(
			env.queue.pop(),
			Some(InternalEvent::RepoOperation(RepoOperation::CheckoutCommit(actual))) if actual == id
		));

		popup.open(id, "test".into(), Some(true)).unwrap();
		popup
			.event(&Event::Key(
				(&env.key_config.keys.exit_popup).into(),
			))
			.unwrap();
		assert!(!popup.is_visible());
		assert!(env.queue.pop().is_none());
	}
}
