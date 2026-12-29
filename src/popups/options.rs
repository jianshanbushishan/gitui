use crate::{
	app::Environment,
	components::{
		string_width_align, visibility_blocking, CommandBlocking,
		CommandInfo, Component, DiffMode, DrawableComponent,
		EventState, VerticalScroll,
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
				"Untracked files in Status: Gitconfig, No, Normal, or All.",
				"未追踪文件显示策略：Gitconfig / No / Normal / All。",
			),
			Self::DiffMode => tr(
				"Switch between Unified and native Side-by-side diff.",
				"在单栏 Unified 与原生双栏并排差异视图间切换。",
			),
			Self::DiffIgnoreWhitespaces => tr(
				"Ignore whitespace-only changes in diffs.",
				"在差异预览中忽略纯空白字符变更。",
			),
			Self::DiffContextLines => tr(
				"Unchanged context lines shown around each diff hunk.",
				"每个差异块前后展示的上下文行数。",
			),
			Self::DiffInterhunkLines => tr(
				"Merge adjacent hunks separated by at most N lines.",
				"合并间距不超过 N 行的相邻差异块。",
			),
			Self::ExternalDiffTool => tr(
				"External viewer launched by [d] for full-file comparison.",
				"按 [d] 启动的外部全文差异对比工具。",
			),
			Self::AiCommitBackend => tr(
				"Backend for [Ctrl+g] in Commit popup to draft messages.",
				"提交弹窗内按 [Ctrl+g] 生成提交说明的 AI 后端。",
			),
			Self::ThemePreset => tr(
				"Switch UI & syntax theme live without restart.",
				"实时切换界面与语法主题（深色/浅色/高对比/自定义）。",
			),
			Self::UiLanguage => tr(
				"Switch UI display language between English and Chinese.",
				"在 English 与简体中文之间即时切换界面语言。",
			),
			Self::MouseSupport => tr(
				"Enable mouse scroll & click focus (no terminal select).",
				"启用鼠标点击与滚轮聚焦（开启后终端划词需按 Shift）。",
			),
			Self::Split(SplitSlot::Detail) => tr(
				"Left pane width in detail popups. Use [<] or [>] there.",
				"详情弹窗左栏宽度，也可在弹窗中按 [<] 或 [>] 调整。",
			),
			Self::Split(_) => tr(
				"Left pane width. Use [<] or [>] in the tab to resize.",
				"也可在对应页签按 [<] 或 [>] 调整左栏宽度。",
			),
		}
	}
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
	rows: std::cell::RefCell<Vec<(usize, AppOption)>>,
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

	fn get_text(&self, width: u16) -> Vec<Line<'_>> {
		let mut txt: Vec<Line> = Vec::with_capacity(32);

		self.rows.borrow_mut().clear();
		self.add_status(&mut txt, width);

		txt
	}

	#[allow(clippy::too_many_lines)]
	fn add_status(&self, txt: &mut Vec<Line>, width: u16) {
		self.add_header(txt, tr("Status", "变更状态"));
		self.add_entry(
			txt,
			width,
			tr("Show untracked", "未追踪文件"),
			match self.options.borrow().status_show_untracked() {
				None => tr("Gitconfig", "跟随 Git 配置"),
				Some(ShowUntrackedFilesConfig::No) => tr("No", "隐藏"),
				Some(ShowUntrackedFilesConfig::Normal) => {
					tr("Normal", "常规")
				}
				Some(ShowUntrackedFilesConfig::All) => tr("All", "全部"),
			},
			AppOption::StatusShowUntracked,
		);
		txt.push(Line::default());

		let diff = self.options.borrow().diff_options();
		self.add_header(txt, tr("Diff", "差异对比"));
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
		txt.push(Line::default());

		self.add_header(txt, tr("Commit / AI", "提交 / AI"));
		self.add_entry(
			txt,
			width,
			tr("AI Backend", "AI 后端"),
			self.options.borrow().ai_commit_backend().label(),
			AppOption::AiCommitBackend,
		);
		txt.push(Line::default());

		self.add_header(txt, tr("Interface", "界面与交互"));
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
		txt.push(Line::default());
		self.add_header(txt, tr("Left pane width", "左栏宽度占比"));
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

		txt.push(Line::default());
		let desc = self.selection.description();
		let wrap_w = usize::from(width).max(10);
		for line in bwrap::wrap_maybrk!(desc, wrap_w).lines() {
			txt.push(Line::from(Span::styled(
				line.to_owned(),
				self.theme.text(false, false),
			)));
		}
		txt.push(self.tool_status_line());
	}

	fn add_header(&self, txt: &mut Vec<Line>, header: &'static str) {
		txt.push(Line::from(vec![Span::styled(
			header,
			self.theme.title(true).add_modifier(Modifier::UNDERLINED),
		)]));
	}

	fn add_entry(
		&self,
		txt: &mut Vec<Line>,
		width: u16,
		entry: &'static str,
		value: &str,
		option: AppOption,
	) {
		self.rows.borrow_mut().push((txt.len(), option));
		let selected = self.selection == option;
		let half = usize::from(width / 2);
		let right_width = usize::from(width).saturating_sub(half);
		let formatted_value = if selected {
			format!("◀ {value} ▶")
		} else {
			value.to_owned()
		};
		let label_prefix = if selected { "> " } else { "  " };
		let label = format!("{label_prefix}{entry}");
		txt.push(Line::from(vec![
			Span::styled(
				string_width_align(&label, half),
				if selected {
					self.theme
						.text(true, false)
						.add_modifier(Modifier::BOLD)
				} else {
					self.theme.text(true, false)
				},
			),
			Span::styled(
				format!("{formatted_value:^right_width$}"),
				self.theme.text(true, selected),
			),
		]));
	}

	fn click_entry(&mut self, index: usize, x: u16, width: u16) {
		let rows = self.rows.borrow();
		let Some(&(_, option)) =
			rows.iter().find(|(row, _)| *row == index)
		else {
			return;
		};
		self.selection = option;
		// Clicking the label only selects. The two halves of the
		// value column step backward and forward respectively.
		let value_start = width / 2;
		if x >= value_start {
			self.switch_option(
				x - value_start >= (width - value_start) / 2,
			);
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
			let width = 62_u16.min(area.width.saturating_sub(2));
			let inner_width = width.saturating_sub(4);
			let lines = self.get_text(inner_width);
			let height = u16::try_from(lines.len())
				.unwrap_or(u16::MAX)
				.saturating_add(2)
				.min(area.height);
			let popup_area =
				ui::centered_rect_absolute(width, height, area);
			self.last_area.set(popup_area);

			let inner_height = usize::from(height.saturating_sub(2));
			let selected_line = self
				.rows
				.borrow()
				.iter()
				.find(|(_, option)| *option == self.selection)
				.map_or(0, |(row, _)| *row);
			self.scroll.update(
				selected_line,
				lines.len(),
				inner_height,
			);
			let top = self.scroll.get_top();
			let visible_lines: Vec<Line<'_>> = lines
				.into_iter()
				.skip(top)
				.take(inner_height)
				.collect();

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
				&visible_lines,
			);
			self.scroll.draw(f, popup_area, &self.theme);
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
						let inner = area.inner(
							ratatui::layout::Margin::new(2, 1),
						);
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
				) || key_match(key, self.key_config.keys.enter)
					|| (key.code == KeyCode::Char(' ')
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
			let lines = popup.get_text(58);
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
	fn mouse_hits_visible_option_labels_and_both_sides_of_values() {
		let env = Environment::test_env();
		let mut popup = OptionsPopup::new(&env);
		popup.show().unwrap();
		popup.selection = AppOption::Split(SplitSlot::Detail);
		let mut terminal = ratatui::Terminal::new(
			ratatui::backend::TestBackend::new(80, 10),
		)
		.unwrap();
		terminal.draw(|f| popup.draw(f, f.area()).unwrap()).unwrap();
		let area = popup.last_area.get();
		let row = area.bottom() - 3;
		let ratio = env.options.borrow().split_ratio(SplitSlot::Lfs);
		let click = |x| {
			crate::ui::mouse_event(
				MouseEventKind::Down(MouseButton::Left),
				x,
				row,
			)
		};
		popup.event(&click(area.x + 4)).unwrap();
		assert_eq!(popup.selection, AppOption::Split(SplitSlot::Lfs));
		assert_eq!(
			env.options.borrow().split_ratio(SplitSlot::Lfs),
			ratio
		);
		popup.event(&click(area.right() - 5)).unwrap();
		assert_eq!(
			env.options.borrow().split_ratio(SplitSlot::Lfs),
			ratio + 5
		);
		popup.event(&click(area.x + area.width / 2 + 1)).unwrap();
		assert_eq!(
			env.options.borrow().split_ratio(SplitSlot::Lfs),
			ratio
		);
	}

	#[test]
	fn external_diff_tool_cycles_with_left_right_and_enter() {
		use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
		let env = Environment::test_env();
		env.options
			.borrow_mut()
			.set_external_diff_tool(ExternalDiffTool::BeyondCompare);
		let mut popup = OptionsPopup::new(&env);
		popup.show().unwrap();
		popup.selection = AppOption::ExternalDiffTool;
		let press = |popup: &mut OptionsPopup, code| {
			popup
				.event(&Event::Key(KeyEvent::new(
					code,
					KeyModifiers::NONE,
				)))
				.unwrap();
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
		popup.show().unwrap();
		popup.selection = AppOption::AiCommitBackend;
		let press = |popup: &mut OptionsPopup, code| {
			popup
				.event(&Event::Key(KeyEvent::new(
					code,
					KeyModifiers::NONE,
				)))
				.unwrap();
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
			.get_text(58)
			.into_iter()
			.map(|l| l.to_string())
			.collect();
		let ai_header_idx = text
			.iter()
			.position(|line| line.trim() == "Commit / AI")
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
		for option in AppOption::ORDER {
			let desc = option.description();
			let wrapped_lines =
				bwrap::wrap_maybrk!(desc, 58).lines().count();
			assert_eq!(
				wrapped_lines, 1,
				"option {option:?} description should fit on 1 line (len {}): {desc}",
				desc.len()
			);
		}
	}
}
