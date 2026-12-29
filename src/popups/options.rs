use crate::{
	app::Environment,
	components::{
		visibility_blocking, CommandBlocking, CommandInfo, Component,
		DiffMode, DrawableComponent, EventState, VerticalScroll,
	},
	i18n::tr,
	keys::{key_match, SharedKeyConfig},
	options::{AiCommitBackend, ExternalDiffTool, SharedOptions},
	queue::{InternalEvent, Queue},
	strings,
	ui::{self, style::SharedTheme, SplitSlot},
};
use anyhow::Result;
use asyncgit::sync::ShowUntrackedFilesConfig;
use crossterm::event::{Event, KeyCode, MouseButton, MouseEventKind};
use ratatui::{
	layout::Rect,
	style::Modifier,
	text::{Line, Span},
	widgets::{Block, Borders, Padding},
	Frame,
};
use std::cell::Cell;
use unicode_width::UnicodeWidthStr;

const POPUP_WIDTH: u16 = 48;
const SECTION_COUNT: usize = 5;
const LIST_HEIGHT: usize = AppOption::ORDER.len() + SECTION_COUNT;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppOption {
	StatusShowUntracked,
	DiffMode,
	DiffIgnoreWhitespaces,
	DiffContextLines,
	DiffInterhunkLines,
	ExternalDiffTool,
	AiCommitBackend,
	ThemePreset,
	UiLanguage,
	MouseSupport,
	Split(SplitSlot),
}

impl AppOption {
	const ORDER: [Self; 17] = [
		Self::StatusShowUntracked,
		Self::DiffMode,
		Self::DiffIgnoreWhitespaces,
		Self::DiffContextLines,
		Self::DiffInterhunkLines,
		Self::ExternalDiffTool,
		Self::AiCommitBackend,
		Self::ThemePreset,
		Self::UiLanguage,
		Self::MouseSupport,
		Self::Split(SplitSlot::Status),
		Self::Split(SplitSlot::Log),
		Self::Split(SplitSlot::Refs),
		Self::Split(SplitSlot::Files),
		Self::Split(SplitSlot::Stashes),
		Self::Split(SplitSlot::Lfs),
		Self::Split(SplitSlot::Detail),
	];

	fn description(self) -> &'static str {
		match self {
			Self::StatusShowUntracked => tr(
				"Choose which untracked files to show.",
				"选择在变更列表中显示哪些未追踪文件。",
			),
			Self::DiffMode => tr(
				"Show changes inline or side by side.",
				"选择单栏或双栏并排显示差异。",
			),
			Self::DiffIgnoreWhitespaces => tr(
				"Ignore whitespace-only changes in diffs.",
				"在差异预览中忽略纯空白字符变更。",
			),
			Self::DiffContextLines => tr(
				"Lines shown before and after each change.",
				"每个差异块前后显示的未改动行数。",
			),
			Self::DiffInterhunkLines => tr(
				"Merge hunks up to this many lines apart.",
				"相邻差异块的间距不超过此行数时合并。",
			),
			Self::ExternalDiffTool => tr(
				"Press [d] to compare files in this tool.",
				"按 [d] 用此工具对比完整文件。",
			),
			Self::AiCommitBackend => tr(
				"Draft commit messages with [Ctrl+g].",
				"在提交弹窗中按 [Ctrl+g] 生成提交说明。",
			),
			Self::ThemePreset => tr(
				"Change UI and syntax colors immediately.",
				"立即切换界面和语法高亮配色。",
			),
			Self::UiLanguage => tr(
				"Switch between English and Chinese.",
				"在英语和简体中文之间切换。",
			),
			Self::MouseSupport => tr(
				"Hold Shift to select text when enabled.",
				"启用点击和滚动后，按住 Shift 选取文字。",
			),
			Self::Split(SplitSlot::Detail) => tr(
				"Resize with [<] or [>] in detail popups.",
				"也可在详情弹窗中按 [<] 或 [>] 调整左栏。",
			),
			Self::Split(_) => tr(
				"Resize with [<] or [>] in that tab.",
				"也可在对应页签按 [<] 或 [>] 调整左栏。",
			),
		}
	}
}

struct OptionRow {
	index: usize,
	option: AppOption,
	value_center: usize,
}

pub struct OptionsPopup {
	selection: AppOption,
	queue: Queue,
	visible: bool,
	key_config: SharedKeyConfig,
	options: SharedOptions,
	theme: SharedTheme,
	scroll: VerticalScroll,
	last_area: Cell<Rect>,
	list_area: Cell<Rect>,
	rows: std::cell::RefCell<Vec<OptionRow>>,
}

impl OptionsPopup {
	///
	pub fn new(env: &Environment) -> Self {
		Self {
			selection: AppOption::StatusShowUntracked,
			queue: env.queue.clone(),
			visible: false,
			key_config: env.key_config.clone(),
			options: env.options.clone(),
			theme: env.theme.clone(),
			scroll: VerticalScroll::new(),
			last_area: Cell::new(Rect::default()),
			list_area: Cell::new(Rect::default()),
			rows: std::cell::RefCell::default(),
		}
	}

	fn is_pi_available() -> bool {
		static PI_AVAILABLE: std::sync::OnceLock<bool> =
			std::sync::OnceLock::new();
		*PI_AVAILABLE.get_or_init(|| which::which("pi").is_ok())
	}

	fn tool_status_line(&self) -> Line<'static> {
		let pi = if Self::is_pi_available() {
			"✓ pi"
		} else {
			"✗ pi"
		};
		Line::from(vec![
			Span::styled(
				tr("Engine: ", "渲染引擎："),
				self.theme.text(false, false),
			),
			Span::styled(
				format!(
					"{}  {pi}",
					tr("✓ native diff/syntax", "✓ 原生差异/语法高亮")
				),
				self.theme.text(false, false),
			),
		])
	}

	fn get_text(
		&self,
		width: u16,
		height: usize,
	) -> Vec<Line<'static>> {
		let mut txt: Vec<Line> = Vec::with_capacity(32);

		self.rows.borrow_mut().clear();
		self.add_status(&mut txt, width, height);

		txt
	}

	#[allow(clippy::too_many_lines)]
	fn add_status(
		&self,
		txt: &mut Vec<Line>,
		width: u16,
		height: usize,
	) {
		let spaced = height >= LIST_HEIGHT + SECTION_COUNT - 1;
		let header = |txt: &mut Vec<Line>, title: &'static str| {
			if spaced && !txt.is_empty() {
				txt.push(Line::default());
			}
			let width = usize::from(width);
			let title =
				ui::truncate_display(&format!("{title} "), width);
			let rule = width - title.width();
			txt.push(Line::from(vec![
				Span::styled(title, self.theme.title(true)),
				Span::styled(
					"─".repeat(rule),
					self.theme.text(false, false),
				),
			]));
		};
		header(txt, tr("Status", "变更状态"));
		self.add_entry(
			txt,
			width,
			tr("Show untracked", "未追踪文件"),
			match self.options.borrow().status_show_untracked() {
				None => tr("Gitconfig", "跟随 Git 配置"),
				Some(ShowUntrackedFilesConfig::No) => {
					tr("No", "隐藏")
				}
				Some(ShowUntrackedFilesConfig::Normal) => {
					tr("Normal", "常规")
				}
				Some(ShowUntrackedFilesConfig::All) => {
					tr("All", "全部")
				}
			},
			AppOption::StatusShowUntracked,
		);
		let diff = self.options.borrow().diff_options();
		header(txt, tr("Diff", "差异对比"));
		self.add_entry(
			txt,
			width,
			tr("Mode", "视图模式"),
			match self.options.borrow().diff_mode() {
				DiffMode::Unified => tr("Unified", "单栏 Unified"),
				DiffMode::SideBySide => {
					tr("Side by side", "双栏并排")
				}
			},
			AppOption::DiffMode,
		);
		self.add_entry(
			txt,
			width,
			tr("Ignore whitespaces", "忽略空白变更"),
			if diff.ignore_whitespace {
				tr("On", "开启")
			} else {
				tr("Off", "关闭")
			},
			AppOption::DiffIgnoreWhitespaces,
		);
		self.add_entry(
			txt,
			width,
			tr("Context lines", "上下文行数"),
			&diff.context.to_string(),
			AppOption::DiffContextLines,
		);
		self.add_entry(
			txt,
			width,
			tr("Inter hunk lines", "合并块间距"),
			&diff.interhunk_lines.to_string(),
			AppOption::DiffInterhunkLines,
		);
		self.add_entry(
			txt,
			width,
			tr("External diff tool", "外部对比工具"),
			self.options.borrow().external_diff_tool().label(),
			AppOption::ExternalDiffTool,
		);
		header(txt, tr("Commit / AI", "提交 / AI"));
		self.add_entry(
			txt,
			width,
			tr("AI Backend", "AI 后端"),
			self.options.borrow().ai_commit_backend().label(),
			AppOption::AiCommitBackend,
		);
		header(txt, tr("Interface", "界面与交互"));
		self.add_entry(
			txt,
			width,
			tr("Theme", "界面主题"),
			self.options.borrow().theme_preset().label(),
			AppOption::ThemePreset,
		);
		self.add_entry(
			txt,
			width,
			tr("Language", "界面语言"),
			self.options.borrow().ui_language().label(),
			AppOption::UiLanguage,
		);
		self.add_entry(
			txt,
			width,
			tr("Mouse support", "鼠标支持"),
			if self.options.borrow().mouse_support() {
				tr("On", "开启")
			} else {
				tr("Off", "关闭")
			},
			AppOption::MouseSupport,
		);
		header(txt, tr("Left pane width", "左栏宽度占比"));
		for option in AppOption::ORDER {
			let AppOption::Split(slot) = option else {
				continue;
			};
			let label = match slot {
				SplitSlot::Status => tr("Changes", "变更"),
				SplitSlot::Log => tr("History", "历史"),
				SplitSlot::Refs => tr("Refs", "分支"),
				SplitSlot::Files => tr("Files", "文件"),
				SplitSlot::Stashes => tr("Stashes", "储藏"),
				SplitSlot::Lfs => "LFS",
				SplitSlot::Detail => tr("Detail popups", "详情弹窗"),
			};
			let ratio = self.options.borrow().split_ratio(slot);
			self.add_entry(
				txt,
				width,
				label,
				&format!("{ratio}%"),
				option,
			);
		}
	}

	fn footer(
		&self,
		width: u16,
		height: usize,
	) -> Vec<Line<'static>> {
		let mut lines = Vec::new();
		if height < 5 || width < 2 {
			return lines;
		}
		let width = usize::from(width);
		let muted = self.theme.text(false, false);
		lines
			.push(Line::from(Span::styled("─".repeat(width), muted)));
		let desc = self.selection.description();
		for line in
			bwrap::wrap_maybrk!(desc, width).lines().take(height - 4)
		{
			lines.push(Line::from(line.to_owned()));
		}
		if height > LIST_HEIGHT + lines.len() {
			let status = self.tool_status_line();
			if status.width() <= width {
				lines.push(status);
			}
		}
		lines
	}

	fn add_entry(
		&self,
		txt: &mut Vec<Line>,
		width: u16,
		entry: &'static str,
		value: &str,
		option: AppOption,
	) {
		let selected = self.selection == option;
		let width = usize::from(width);
		let split = width / 2;
		let prefix = if selected { "> " } else { "  " };
		let mut row = ui::truncate_display(
			&format!("{prefix}{entry}"),
			split.saturating_sub(1),
		);
		row.push_str(&" ".repeat(split - row.width()));

		// Keep room for the longest value ("Pi coding agent") before
		// reserving arrow space on both selected and unselected rows.
		let value_width = width - split;
		let (left, right) = match value_width {
			19.. => ("◀ ", " ▶"),
			17.. => ("◀", "▶"),
			_ => ("", ""),
		};
		let inset = left.width();
		if selected {
			row.push_str(left);
		} else {
			row.push_str(&" ".repeat(inset));
		}
		let value =
			ui::truncate_display(value, value_width - 2 * inset);
		self.rows.borrow_mut().push(OptionRow {
			index: txt.len(),
			option,
			value_center: split + inset + value.width() / 2,
		});
		row.push_str(&value);
		let mut style = self.theme.text(true, selected);
		if selected {
			row.push_str(right);
			row.push_str(&" ".repeat(width - row.width()));
			style = style.add_modifier(Modifier::BOLD);
		}
		txt.push(Line::from(Span::styled(row, style)));
	}

	fn click_entry(&mut self, index: usize, x: u16, width: u16) {
		let rows = self.rows.borrow();
		let Some(row) = rows.iter().find(|row| row.index == index)
		else {
			return;
		};
		self.selection = row.option;
		if x >= width / 2 {
			self.switch_option(usize::from(x) >= row.value_center);
		}
	}

	fn move_selection(&mut self, up: bool) {
		let idx = AppOption::ORDER
			.iter()
			.position(|opt| *opt == self.selection)
			.unwrap_or(0);
		let len = AppOption::ORDER.len();
		let next = if up {
			(idx + len - 1) % len
		} else {
			(idx + 1) % len
		};
		self.selection = AppOption::ORDER[next];
	}

	fn switch_option(&self, right: bool) {
		match self.selection {
			AppOption::StatusShowUntracked => {
				let untracked =
					self.options.borrow().status_show_untracked();
				let untracked = match (untracked, right) {
					(None, true)
					| (Some(ShowUntrackedFilesConfig::All), false) => {
						Some(ShowUntrackedFilesConfig::Normal)
					}
					(
						Some(ShowUntrackedFilesConfig::Normal),
						true,
					)
					| (Some(ShowUntrackedFilesConfig::No), false) => {
						Some(ShowUntrackedFilesConfig::All)
					}
					(Some(ShowUntrackedFilesConfig::All), true)
					| (None, false) => Some(ShowUntrackedFilesConfig::No),
					(Some(ShowUntrackedFilesConfig::No), true)
					| (
						Some(ShowUntrackedFilesConfig::Normal),
						false,
					) => None,
				};
				self.options
					.borrow_mut()
					.set_status_show_untracked(untracked);
			}
			AppOption::DiffMode => {
				if !self.switch_diff_mode() {
					return;
				}
			}
			AppOption::DiffIgnoreWhitespaces => {
				self.options.borrow_mut().diff_toggle_whitespace();
			}
			AppOption::DiffContextLines => {
				self.options.borrow_mut().diff_context_change(right);
			}
			AppOption::DiffInterhunkLines => {
				self.options
					.borrow_mut()
					.diff_hunk_lines_change(right);
			}
			AppOption::ExternalDiffTool => {
				let mut options = self.options.borrow_mut();
				let current = options.external_diff_tool();
				let index = ExternalDiffTool::ALL
					.iter()
					.position(|tool| *tool == current)
					.unwrap_or_default();
				let count = ExternalDiffTool::ALL.len();
				let step = if right { 1 } else { count - 1 };
				options.set_external_diff_tool(
					ExternalDiffTool::ALL[(index + step) % count],
				);
			}
			AppOption::AiCommitBackend => {
				let mut options = self.options.borrow_mut();
				let current = options.ai_commit_backend();
				let index = AiCommitBackend::ALL
					.iter()
					.position(|backend| *backend == current)
					.unwrap_or_default();
				let count = AiCommitBackend::ALL.len();
				let step = if right { 1 } else { count - 1 };
				options.set_ai_commit_backend(
					AiCommitBackend::ALL[(index + step) % count],
				);
			}
			AppOption::ThemePreset => {
				let mut options = self.options.borrow_mut();
				let next = options.theme_preset().step(right);
				options.set_theme_preset(next);
			}
			AppOption::UiLanguage => {
				self.options.borrow_mut().toggle_ui_language();
			}
			AppOption::MouseSupport => {
				self.options.borrow_mut().toggle_mouse_support();
			}
			AppOption::Split(slot) => {
				let delta = if right { 5 } else { -5 };
				self.options
					.borrow_mut()
					.adjust_split_ratio(slot, delta);
			}
		}

		self.queue
			.push(InternalEvent::OptionSwitched(self.selection));
	}

	fn switch_diff_mode(&self) -> bool {
		let next = match self.options.borrow().diff_mode() {
			DiffMode::Unified => DiffMode::SideBySide,
			DiffMode::SideBySide => DiffMode::Unified,
		};
		self.options.borrow_mut().set_diff_mode(next);
		true
	}
}

impl DrawableComponent for OptionsPopup {
	fn draw(&self, f: &mut Frame, area: Rect) -> Result<()> {
		if self.is_visible() {
			let width = POPUP_WIDTH.min(area.width.saturating_sub(2));
			let inner_width = width.saturating_sub(4);
			let inner_height =
				usize::from(area.height.saturating_sub(2));
			let footer = self.footer(inner_width, inner_height);
			let available = inner_height - footer.len();
			let lines = self.get_text(inner_width, available);
			let list_height = lines.len().min(available);
			let height =
				u16::try_from(list_height + footer.len() + 2)?;
			let popup_area =
				ui::centered_rect_absolute(width, height, area);
			self.last_area.set(popup_area);

			let mut list_area =
				popup_area.inner(ratatui::layout::Margin::new(2, 1));
			list_area.height = u16::try_from(list_height)?;
			self.list_area.set(list_area);
			let selected_line = self
				.rows
				.borrow()
				.iter()
				.find(|row| row.option == self.selection)
				.map_or(0, |row| row.index);
			let top = self.scroll.update(
				selected_line,
				lines.len(),
				list_height,
			);
			let visible_lines = lines
				.iter()
				.skip(top)
				.take(list_height)
				.chain(&footer);

			ui::clear_popup_area(f, popup_area);
			let block = Block::default()
				.borders(Borders::ALL)
				.border_type(ratatui::widgets::BorderType::Rounded)
				.padding(Padding::horizontal(1))
				.title(Span::styled(
					tr(" Global Options ", " 全局设置 "),
					self.theme.title(true),
				))
				.border_style(self.theme.block(true));
			ui::render_block_text(
				f.buffer_mut(),
				popup_area,
				block,
				visible_lines,
			);
			let mut scroll_area = popup_area;
			scroll_area.height = list_area.height + 2;
			self.scroll.draw(f, scroll_area, &self.theme);
		}

		Ok(())
	}
}

impl Component for OptionsPopup {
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
					strings::commands::scroll(&self.key_config),
					true,
					true,
				)
				.order(2),
			);
			out.push(
				CommandInfo::new(
					crate::components::CommandText::new(
						format!(
							"Change [{}{}/{}/{}]",
							self.key_config.get_hint(
								self.key_config.keys.move_left
							),
							self.key_config.get_hint(
								self.key_config.keys.move_right
							),
							self.key_config
								.get_hint(self.key_config.keys.enter),
							strings::symbol::SPACE,
						),
						"change selected option value",
						"-- General --",
					),
					true,
					true,
				)
				.order(3),
			);
		}

		visibility_blocking(self)
	}

	fn event(
		&mut self,
		event: &crossterm::event::Event,
	) -> Result<EventState> {
		if self.is_visible() {
			if let Event::Mouse(mouse) = &event {
				let pos = ratatui::layout::Position::new(
					mouse.column,
					mouse.row,
				);
				let area = self.last_area.get();
				match mouse.kind {
					MouseEventKind::Down(MouseButton::Right) => {
						self.hide();
					}
					MouseEventKind::Down(MouseButton::Left)
						if !area.contains(pos) =>
					{
						self.hide();
					}
					MouseEventKind::Down(MouseButton::Left) => {
						let inner = self.list_area.get();
						if inner.contains(pos) {
							let index = self.scroll.get_top()
								+ usize::from(pos.y - inner.y);
							self.click_entry(
								index,
								pos.x - inner.x,
								inner.width,
							);
						}
					}
					MouseEventKind::ScrollUp
						if area.contains(pos) =>
					{
						self.move_selection(true);
					}
					MouseEventKind::ScrollDown
						if area.contains(pos) =>
					{
						self.move_selection(false);
					}
					_ => return Ok(EventState::NotConsumed),
				}
				return Ok(EventState::Consumed);
			}
			if let Event::Key(key) = &event {
				if key_match(key, self.key_config.keys.exit_popup) {
					self.hide();
				} else if key_match(key, self.key_config.keys.move_up)
					|| key_match(key, self.key_config.keys.popup_up)
				{
					self.move_selection(true);
				} else if key_match(
					key,
					self.key_config.keys.move_down,
				) || key_match(
					key,
					self.key_config.keys.popup_down,
				) {
					self.move_selection(false);
				} else if key_match(
					key,
					self.key_config.keys.move_right,
				) || key_match(
					key,
					self.key_config.keys.enter,
				) || (key.code == KeyCode::Char(' ')
					&& key.modifiers.is_empty())
				{
					self.switch_option(true);
				} else if key_match(
					key,
					self.key_config.keys.move_left,
				) {
					self.switch_option(false);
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
	use crate::i18n::UiLanguage;
	use unicode_truncate::UnicodeTruncateStr;

	#[test]
	fn values_align_across_languages_and_selections() {
		let env = Environment::test_env();
		let mut popup = OptionsPopup::new(&env);
		let width = POPUP_WIDTH - 4;
		for lang in [UiLanguage::En, UiLanguage::Zh] {
			env.options.borrow_mut().set_ui_language(lang);
			for selection in AppOption::ORDER {
				popup.selection = selection;
				let lines = popup.get_text(width, 30);
				for row in popup.rows.borrow().iter() {
					let line = &lines[row.index];
					assert!(line.width() <= usize::from(width));
					let text = line.to_string();
					assert!(!text.contains('…'));
					let (label, _) =
						text.unicode_truncate(usize::from(width / 2));
					let field = &text[label.len()..];
					let prefix = if selection == row.option {
						"◀ "
					} else {
						"  "
					};
					let value = field
						.strip_prefix(prefix)
						.expect("aligned value");
					assert!(!value.starts_with(' '), "{text}");
				}
			}
		}
	}

	#[test]
	fn narrow_rows_fit_and_keep_long_values_readable() {
		let env = Environment::test_env();
		env.options.borrow_mut().set_ui_language(UiLanguage::Zh);
		let mut popup = OptionsPopup::new(&env);
		popup.selection = AppOption::ExternalDiffTool;
		for width in 2..=POPUP_WIDTH - 4 {
			let lines = popup.get_text(width, 10);
			assert!(lines
				.iter()
				.all(|line| line.width() <= usize::from(width)));
			if width >= 30 {
				assert!(lines.iter().any(|line| line
					.to_string()
					.contains("Beyond Compare")));
			}
		}
	}

	#[test]
	fn scrolled_help_is_visible_and_cannot_change_options(
	) -> Result<()> {
		let env = Environment::test_env();
		let mut popup = OptionsPopup::new(&env);
		popup.show()?;
		popup.selection = AppOption::MouseSupport;
		let mut terminal = ratatui::Terminal::new(
			ratatui::backend::TestBackend::new(80, 10),
		)?;
		let frame = terminal.draw(|f| {
			popup.draw(f, f.area()).expect("draw options");
		})?;
		let list = popup.list_area.get();
		assert!(popup.scroll.get_top() > 0);
		let y = list.bottom() + 1;
		let help: String = (list.left()..list.right())
			.map(|x| frame.buffer[(x, y)].symbol())
			.collect();
		assert_eq!(help.trim(), popup.selection.description());
		popup.event(&crate::ui::mouse_event(
			MouseEventKind::Down(MouseButton::Left),
			list.right() - 1,
			y,
		))?;
		assert_eq!(popup.selection, AppOption::MouseSupport);
		Ok(())
	}

	#[test]
	fn split_rows_follow_tab_order_and_adjust_independently() {
		let env = Environment::test_env();
		let mut popup = OptionsPopup::new(&env);
		popup.selection = AppOption::MouseSupport;
		let rows = [
			(SplitSlot::Status, "Changes", 50),
			(SplitSlot::Log, "History", 60),
			(SplitSlot::Refs, "Refs", 60),
			(SplitSlot::Files, "Files", 50),
			(SplitSlot::Stashes, "Stashes", 60),
			(SplitSlot::Lfs, "LFS", 60),
			(SplitSlot::Detail, "Detail popups", 50),
		];
		for (slot, label, width) in rows {
			popup.move_selection(false);
			assert_eq!(popup.selection, AppOption::Split(slot));
			popup.switch_option(true);
			let lines = popup.get_text(POPUP_WIDTH - 4, 30);
			let selected = lines
				.iter()
				.map(ToString::to_string)
				.find(|line| line.starts_with("> "))
				.expect("selected split row");
			assert!(selected.starts_with(&format!("> {label} ")));
			assert!(selected.contains(&format!("{}%", width + 5)));
			for (other, _, initial) in rows {
				assert_eq!(
					env.options.borrow().split_ratio(other),
					if slot == other { initial + 5 } else { initial }
				);
			}
			popup.switch_option(false);
		}
		popup.move_selection(false);
		assert_eq!(popup.selection, AppOption::StatusShowUntracked);
	}

	#[test]
	fn mouse_hits_visible_option_labels_and_both_sides_of_values(
	) -> Result<()> {
		let env = Environment::test_env();
		let mut popup = OptionsPopup::new(&env);
		popup.show()?;
		popup.selection = AppOption::Split(SplitSlot::Detail);
		let mut terminal = ratatui::Terminal::new(
			ratatui::backend::TestBackend::new(80, 10),
		)?;
		terminal.draw(|f| {
			popup.draw(f, f.area()).expect("draw options");
		})?;
		let list = popup.list_area.get();
		let row = list.bottom() - 2;
		let ratio = env.options.borrow().split_ratio(SplitSlot::Lfs);
		let click = |x| {
			crate::ui::mouse_event(
				MouseEventKind::Down(MouseButton::Left),
				x,
				row,
			)
		};
		popup.event(&click(list.x + 2))?;
		assert_eq!(popup.selection, AppOption::Split(SplitSlot::Lfs));
		assert_eq!(
			env.options.borrow().split_ratio(SplitSlot::Lfs),
			ratio
		);
		let frame = terminal.draw(|f| {
			popup.draw(f, f.area()).expect("draw options");
		})?;
		let arrow = |symbol| {
			(list.left()..list.right())
				.find(|&x| frame.buffer[(x, row)].symbol() == symbol)
				.expect("visible adjustment arrow")
		};
		popup.event(&click(arrow("▶")))?;
		assert_eq!(
			env.options.borrow().split_ratio(SplitSlot::Lfs),
			ratio + 5
		);
		popup.event(&click(arrow("◀")))?;
		assert_eq!(
			env.options.borrow().split_ratio(SplitSlot::Lfs),
			ratio
		);
		Ok(())
	}

	#[test]
	fn external_diff_tool_cycles_with_left_right_and_enter() {
		use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
		let env = Environment::test_env();
		env.options
			.borrow_mut()
			.set_external_diff_tool(ExternalDiffTool::BeyondCompare);
		let mut popup = OptionsPopup::new(&env);
		popup.show().expect("open options");
		popup.selection = AppOption::ExternalDiffTool;
		let press = |popup: &mut OptionsPopup, code| {
			popup
				.event(&Event::Key(KeyEvent::new(
					code,
					KeyModifiers::NONE,
				)))
				.expect("handle option key");
		};
		for (key, expected) in [
			(KeyCode::Enter, ExternalDiffTool::Nvim),
			(KeyCode::Char(' '), ExternalDiffTool::Vscode),
			(KeyCode::Right, ExternalDiffTool::BeyondCompare),
			(KeyCode::Left, ExternalDiffTool::Vscode),
			(KeyCode::Left, ExternalDiffTool::Nvim),
			(KeyCode::Left, ExternalDiffTool::BeyondCompare),
		] {
			press(&mut popup, key);
			assert_eq!(
				env.options.borrow().external_diff_tool(),
				expected
			);
		}
		press(&mut popup, KeyCode::Down);
		assert_eq!(popup.selection, AppOption::AiCommitBackend);
		press(&mut popup, KeyCode::Up);
		assert_eq!(popup.selection, AppOption::ExternalDiffTool);
		press(&mut popup, KeyCode::Esc);
		assert!(!popup.is_visible());
	}

	#[test]
	fn ai_commit_backend_is_under_commit_ai_section_and_cycles() {
		use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
		let env = Environment::test_env();
		env.options
			.borrow_mut()
			.set_ai_commit_backend(AiCommitBackend::Disabled);
		let mut popup = OptionsPopup::new(&env);
		popup.show().expect("open options");
		popup.selection = AppOption::AiCommitBackend;
		let press = |popup: &mut OptionsPopup, code| {
			popup
				.event(&Event::Key(KeyEvent::new(
					code,
					KeyModifiers::NONE,
				)))
				.expect("handle option key");
		};
		for (key, expected) in [
			(KeyCode::Right, AiCommitBackend::Pi),
			(KeyCode::Right, AiCommitBackend::Command),
			(KeyCode::Right, AiCommitBackend::Disabled),
			(KeyCode::Left, AiCommitBackend::Command),
			(KeyCode::Left, AiCommitBackend::Pi),
			(KeyCode::Left, AiCommitBackend::Disabled),
		] {
			press(&mut popup, key);
			assert_eq!(
				env.options.borrow().ai_commit_backend(),
				expected
			);
		}
		let text: Vec<String> = popup
			.get_text(POPUP_WIDTH - 4, 30)
			.into_iter()
			.map(|l| l.to_string())
			.collect();
		let ai_header_idx = text
			.iter()
			.position(|line| line.starts_with("Commit / AI "))
			.expect("Commit / AI header should exist");
		assert!(text[ai_header_idx + 1].contains("AI Backend"));
		press(&mut popup, KeyCode::Esc);
		assert!(!popup.is_visible());
	}

	#[test]
	fn diff_mode_is_part_of_diff_option_navigation() {
		let env = Environment::test_env();
		let mut popup = OptionsPopup::new(&env);

		popup.move_selection(false);
		assert_eq!(popup.selection, AppOption::DiffMode);
		popup.move_selection(false);
		assert_eq!(popup.selection, AppOption::DiffIgnoreWhitespaces);
		popup.move_selection(true);
		assert_eq!(popup.selection, AppOption::DiffMode);
	}

	#[test]
	fn diff_mode_option_switches_to_unified() {
		let env = Environment::test_env();
		let mut popup = OptionsPopup::new(&env);
		popup.move_selection(false);

		popup.switch_option(true);

		assert_eq!(
			env.options.borrow().diff_mode(),
			DiffMode::Unified
		);
	}

	#[test]
	fn all_option_descriptions_fit_single_line() {
		for lang in [UiLanguage::En, UiLanguage::Zh] {
			crate::i18n::set_current_language(lang);
			for option in AppOption::ORDER {
				let desc = option.description();
				assert!(
					desc.width() <= usize::from(POPUP_WIDTH - 4),
					"{option:?}: {desc}"
				);
			}
		}
	}
}
