use crate::{
	app::Environment,
	components::{
		visibility_blocking, CommandBlocking, CommandInfo, Component,
		DrawableComponent, EventState, InputType, ScrollType,
		TextInputComponent,
	},
	i18n::{current_language, tr, UiLanguage},
	keys::{key_match, SharedKeyConfig},
	queue::{AppTabs, InternalEvent, Queue},
	strings,
	ui::{self, style::SharedTheme},
};
use anyhow::Result;
use crossterm::event::{
	Event, KeyCode, KeyModifiers, MouseButton, MouseEventKind,
};
use fuzzy_matcher::{skim::SkimMatcherV2, FuzzyMatcher};
use ratatui::{
	layout::{Constraint, Direction, Layout, Margin, Position, Rect},
	text::{Line, Span},
	widgets::{Block, BorderType, Borders},
	Frame,
};
use std::cell::Cell;
use unicode_width::UnicodeWidthStr;

/// Live repository state supplied when opening the Command Palette so
/// contextually unavailable actions render dimmed with a clear reason.
#[derive(Clone, Copy, Debug, Default)]
pub struct PaletteContext {
	pub staged_count: usize,
	pub unstaged_count: usize,
	pub has_branch: bool,
	pub active_tab: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaletteAction {
	TabStatus,
	TabLog,
	TabFiles,
	TabStashes,
	NewStash,
	Commit,
	Branches,
	CreateBranch,
	Tags,
	Remotes,
	Submodules,
	Lfs,
	Options,
	CycleTheme,
	ToggleLanguage,
	ResolveConflicts,
	GotoLine,
	Help,
	ToggleDiffMode,
	ToggleDiffZoom,
	ExternalDiff,
	ContentSearch,
	FindFile,
	StageAll,
	UnstageAll,
	CopyCommitHash,
	Fetch,
	Pull,
	Push,
	SearchLog,
	InteractiveRebase,
	ToggleMouse,
	SplitWider,
	SplitNarrower,
}

struct PaletteItem {
	title_en: &'static str,
	title_zh: &'static str,
	category_en: &'static str,
	category_zh: &'static str,
	hint: String,
	haystack: String,
	action: PaletteAction,
}

impl PaletteItem {
	fn new(
		title_en: &'static str,
		title_zh: &'static str,
		category_en: &'static str,
		category_zh: &'static str,
		keywords: &'static str,
		hint: String,
		action: PaletteAction,
	) -> Self {
		let haystack = format!(
			"{category_en} {category_zh} {title_en} {title_zh} {keywords} {hint}"
		);
		Self {
			title_en,
			title_zh,
			category_en,
			category_zh,
			hint,
			haystack,
			action,
		}
	}

	fn title(&self) -> &'static str {
		match current_language() {
			UiLanguage::En => self.title_en,
			UiLanguage::Zh => self.title_zh,
		}
	}

	fn category(&self) -> &'static str {
		match current_language() {
			UiLanguage::En => self.category_en,
			UiLanguage::Zh => self.category_zh,
		}
	}

	fn disabled_reason(
		&self,
		ctx: Option<PaletteContext>,
	) -> Option<&'static str> {
		let ctx = ctx?;
		match self.action {
			PaletteAction::Commit if ctx.staged_count == 0 => {
				Some(tr("stage a file first", "请先暂存文件"))
			}
			PaletteAction::UnstageAll if ctx.staged_count == 0 => {
				Some(tr("no staged changes", "无已暂存更改"))
			}
			PaletteAction::StageAll if ctx.unstaged_count == 0 => {
				Some(tr("no unstaged changes", "无未暂存更改"))
			}
			PaletteAction::NewStash
				if ctx.staged_count + ctx.unstaged_count == 0 =>
			{
				Some(tr("working tree clean", "工作区干净"))
			}
			PaletteAction::Pull | PaletteAction::Push
				if !ctx.has_branch =>
			{
				Some(tr("detached HEAD", "当前游离 HEAD"))
			}
			_ => None,
		}
	}
}

/// Global context-aware fuzzy-searchable Command Palette (`Ctrl+P`).
pub struct CommandPalettePopup {
	visible: bool,
	input: TextInputComponent,
	items: Vec<PaletteItem>,
	filtered: Vec<usize>,
	context: Option<PaletteContext>,
	selection: usize,
	list_height: Cell<usize>,
	last_area: Cell<Rect>,
	list_area: Cell<Rect>,
	matcher: SkimMatcherV2,
	queue: Queue,
	theme: SharedTheme,
	key_config: SharedKeyConfig,
}

impl CommandPalettePopup {
	pub fn new(env: &Environment) -> Self {
		let mut input = TextInputComponent::new(
			env,
			"",
			tr(
				"Type a command (EN / 中文)…",
				"输入命令关键词（支持中英文）…",
			),
			false,
		)
		.with_input_type(InputType::Singleline);
		input.embed();

		let items = Self::build_items(&env.key_config);
		let filtered = (0..items.len()).collect();

		Self {
			visible: false,
			input,
			items,
			filtered,
			context: None,
			selection: 0,
			list_height: Cell::new(15),
			last_area: Cell::new(Rect::default()),
			list_area: Cell::new(Rect::default()),
			matcher: SkimMatcherV2::default(),
			queue: env.queue.clone(),
			theme: env.theme.clone(),
			key_config: env.key_config.clone(),
		}
	}

	pub fn refresh_locale(&mut self) {
		self.input.set_default_msg(
			tr(
				"Type a command (EN / 中文)…",
				"输入命令关键词（支持中英文）…",
			)
			.to_owned(),
		);
	}

	#[allow(clippy::too_many_lines)]
	fn build_items(kc: &SharedKeyConfig) -> Vec<PaletteItem> {
		vec![
			PaletteItem::new(
				"Commit staged changes",
				"提交已暂存更改",
				"Git",
				"提交",
				"commit ai message",
				format!("[{}]", kc.get_hint(kc.keys.open_commit)),
				PaletteAction::Commit,
			),
			PaletteItem::new(
				"Save new stash",
				"新建储藏",
				"Git",
				"储藏",
				"stash save untracked index",
				format!("[{}]", kc.get_hint(kc.keys.stashing_save)),
				PaletteAction::NewStash,
			),
			PaletteItem::new(
				"Branches (switch / create / view history)",
				"分支管理（切换 / 新建 / 查历史）",
				"Git",
				"分支",
				"branch checkout switch",
				format!("[{}]", kc.get_hint(kc.keys.select_branch)),
				PaletteAction::Branches,
			),
			PaletteItem::new(
				"Stage all working tree changes",
				"暂存全部工作区变更",
				"Changes",
				"变更",
				"stage add all",
				format!("[{}]", kc.get_hint(kc.keys.status_stage_all)),
				PaletteAction::StageAll,
			),
			PaletteItem::new(
				"Unstage all staged changes",
				"取消暂存全部更改",
				"Changes",
				"变更",
				"unstage reset index",
				format!("[{}]", kc.get_hint(kc.keys.status_stage_all)),
				PaletteAction::UnstageAll,
			),
			PaletteItem::new(
				"Pull current branch",
				"拉取当前分支",
				"Remote",
				"远端",
				"pull merge sync",
				format!("[{}]", kc.get_hint(kc.keys.pull)),
				PaletteAction::Pull,
			),
			PaletteItem::new(
				"Push current branch",
				"推送当前分支",
				"Remote",
				"远端",
				"push upload remote",
				format!("[{}]", kc.get_hint(kc.keys.push)),
				PaletteAction::Push,
			),
			PaletteItem::new(
				"Fetch remotes",
				"抓取远端更新",
				"Remote",
				"远端",
				"fetch remote sync",
				format!("[{}]", kc.get_hint(kc.keys.fetch)),
				PaletteAction::Fetch,
			),
			PaletteItem::new(
				"Switch to Changes workspace",
				"切换到「变更」工作区",
				"Tab",
				"导航",
				"status changes worktree",
				format!("[{}]", kc.get_hint(kc.keys.tab_status)),
				PaletteAction::TabStatus,
			),
			PaletteItem::new(
				"Switch to History workspace",
				"切换到「历史」工作区",
				"Tab",
				"导航",
				"log history commits",
				format!("[{}]", kc.get_hint(kc.keys.tab_log)),
				PaletteAction::TabLog,
			),
			PaletteItem::new(
				"Switch to Files workspace",
				"切换到「文件」工作区",
				"Tab",
				"导航",
				"files tree browser",
				format!("[{}]", kc.get_hint(kc.keys.tab_files)),
				PaletteAction::TabFiles,
			),
			PaletteItem::new(
				"Switch to Stashes workspace",
				"切换到「储藏」工作区",
				"Tab",
				"导航",
				"stashes list stashing",
				format!("[{}]", kc.get_hint(kc.keys.tab_stashing)),
				PaletteAction::TabStashes,
			),
			PaletteItem::new(
				"Switch theme preset (Auto / Dark / Light / High Contrast / Custom)",
				"切换界面主题（自动 / 深色 / 浅色 / 高对比度 / 自定义）",
				"Options",
				"设置",
				"theme dark light high contrast auto custom palette 主题 深色 浅色",
				format!("[{}]", kc.get_hint(kc.keys.open_options)),
				PaletteAction::CycleTheme,
			),
			PaletteItem::new(
				"Toggle UI language (EN / 中文)",
				"切换界面语言（English / 简体中文）",
				"Options",
				"设置",
				"language locale i18n chinese english 双语 中文 英文",
				format!("[{}]", kc.get_hint(kc.keys.open_options)),
				PaletteAction::ToggleLanguage,
			),
			PaletteItem::new(
				"Create new branch",
				"新建分支",
				"Git",
				"分支",
				"create branch new",
				format!("[{}]", kc.get_hint(kc.keys.create_branch)),
				PaletteAction::CreateBranch,
			),
			PaletteItem::new(
				"Tags list",
				"标签列表",
				"Git",
				"标签",
				"tag release",
				format!("[{}]", kc.get_hint(kc.keys.tags)),
				PaletteAction::Tags,
			),
			PaletteItem::new(
				"Remotes",
				"远程仓库管理",
				"Git",
				"远端",
				"remote origin upstream",
				format!("[{}]", kc.get_hint(kc.keys.view_remotes)),
				PaletteAction::Remotes,
			),
			PaletteItem::new(
				"Submodules",
				"子模块列表",
				"Git",
				"子模块",
				"submodule",
				format!("[{}]", kc.get_hint(kc.keys.view_submodules)),
				PaletteAction::Submodules,
			),
			PaletteItem::new(
				"Git LFS menu",
				"Git LFS 大文件菜单",
				"Git",
				"大文件",
				"lfs pointer download",
				format!("[{}]", kc.get_hint(kc.keys.open_lfs)),
				PaletteAction::Lfs,
			),
			PaletteItem::new(
				"Search commit log",
				"搜索提交历史",
				"History",
				"历史",
				"search log commit filter",
				format!("[{}]", kc.get_hint(kc.keys.log_find)),
				PaletteAction::SearchLog,
			),
			PaletteItem::new(
				"Interactive rebase (pick / reword / squash / fixup / drop)",
				"轻量交互式变基（保留/改说明/压缩/合并/丢弃）",
				"History",
				"历史",
				"rebase interactive squash fixup reword drop reorder 变基 交互 压缩 重排",
				format!(
					"[{}]",
					kc.get_hint(kc.keys.log_interactive_rebase)
				),
				PaletteAction::InteractiveRebase,
			),
			PaletteItem::new(
				"Copy selected commit hash",
				"复制选中提交 Hash",
				"History",
				"历史",
				"copy hash sha commit",
				format!("[{}]", kc.get_hint(kc.keys.copy)),
				PaletteAction::CopyCommitHash,
			),
			PaletteItem::new(
				"Open external diff tool",
				"使用外部工具对比差异",
				"Diff",
				"差异",
				"external diff beyond vscode nvim",
				format!("[{}]", kc.get_hint(kc.keys.external_diff)),
				PaletteAction::ExternalDiff,
			),
			PaletteItem::new(
				"Search within current diff / file",
				"在当前差异或文件内搜索",
				"Search",
				"搜索",
				"search grep content",
				"[/]".to_owned(),
				PaletteAction::ContentSearch,
			),
			PaletteItem::new(
				"Find file in repository",
				"模糊查找仓库文件",
				"Search",
				"搜索",
				"find file fuzzy",
				format!("[{}]", kc.get_hint(kc.keys.file_find)),
				PaletteAction::FindFile,
			),
			PaletteItem::new(
				"Toggle diff zoom (split / fullscreen)",
				"切换 Diff 全屏缩放",
				"View",
				"视图",
				"缩放 全屏 分栏 zoom fullscreen diff",
				"[z]".to_owned(),
				PaletteAction::ToggleDiffZoom,
			),
			PaletteItem::new(
				"Resolve merge/rebase conflicts",
				"打开冲突解决助手",
				"Git",
				"冲突",
				"conflict merge rebase ours theirs resolve 冲突 合并 变基",
				"[R]".to_owned(),
				PaletteAction::ResolveConflicts,
			),
			PaletteItem::new(
				"Go to line number",
				"跳转到指定行号",
				"Search",
				"跳转",
				"goto line jump number 行号 跳转",
				format!("[{}]", kc.get_hint(kc.keys.goto_line)),
				PaletteAction::GotoLine,
			),
			PaletteItem::new(
				"Toggle diff mode (native side-by-side / unified)",
				"切换差异模式（原生双栏并排 / 单栏）",
				"View",
				"视图",
				"差异模式 双栏 单栏 diff mode side by side unified",
				format!("[{}]", kc.get_hint(kc.keys.diff_mode_toggle)),
				PaletteAction::ToggleDiffMode,
			),
			PaletteItem::new(
				"Widen left pane (+5%)",
				"加宽左侧分栏 (+5%)",
				"Layout",
				"布局",
				"widen split layout",
				"[>]".to_owned(),
				PaletteAction::SplitWider,
			),
			PaletteItem::new(
				"Narrow left pane (-5%)",
				"缩窄左侧分栏 (-5%)",
				"Layout",
				"布局",
				"narrow split layout",
				"[<]".to_owned(),
				PaletteAction::SplitNarrower,
			),
			PaletteItem::new(
				"Toggle mouse support",
				"切换鼠标支持",
				"Options",
				"设置",
				"mouse toggle click scroll",
				format!("[{}]", kc.get_hint(kc.keys.open_options)),
				PaletteAction::ToggleMouse,
			),
			PaletteItem::new(
				"Global Options",
				"全局设置",
				"Options",
				"设置",
				"options settings preferences",
				format!("[{}]", kc.get_hint(kc.keys.open_options)),
				PaletteAction::Options,
			),
			PaletteItem::new(
				"Help & Keybindings",
				"帮助与全部快捷键",
				"Help",
				"帮助",
				"help keys shortcuts",
				format!("[{}]", kc.get_hint(kc.keys.open_help)),
				PaletteAction::Help,
			),
		]
	}

	pub fn open_with_context(
		&mut self,
		ctx: PaletteContext,
	) -> Result<()> {
		self.context = Some(ctx);
		self.open_inner()
	}

	#[cfg(test)]
	pub fn open(&mut self) -> Result<()> {
		self.context = None;
		self.open_inner()
	}

	fn open_inner(&mut self) -> Result<()> {
		self.show()?;
		self.input.show()?;
		self.input.set_text(String::new());
		self.selection = 0;
		self.refilter();
		Ok(())
	}

	fn refilter(&mut self) {
		let query = self.input.get_text().trim();
		if query.is_empty() {
			let mut indices: Vec<usize> =
				(0..self.items.len()).collect();
			// Float enabled, non-redundant actions ahead of disabled ones.
			indices.sort_by_key(|&idx| {
				let item = &self.items[idx];
				let disabled =
					item.disabled_reason(self.context).is_some();
				let is_current_tab = self.context.is_some_and(|ctx| {
					matches!(
						(item.action, ctx.active_tab),
						(PaletteAction::TabStatus, 0)
							| (PaletteAction::TabLog, 1)
							| (PaletteAction::TabFiles, 2)
							| (PaletteAction::TabStashes, 3)
					)
				});
				(usize::from(disabled), usize::from(is_current_tab))
			});
			self.filtered = indices;
			self.selection = 0;
			return;
		}
		let mut scored: Vec<(bool, i64, usize)> = self
			.items
			.iter()
			.enumerate()
			.filter_map(|(idx, item)| {
				self.matcher
					.fuzzy_match(&item.haystack, query)
					.map(|score| {
						let disabled =
							item.disabled_reason(self.context).is_some();
						(disabled, score, idx)
					})
			})
			.collect();
		scored.sort_unstable_by(|a, b| {
			a.0.cmp(&b.0)
				.then_with(|| b.1.cmp(&a.1))
				.then_with(|| a.2.cmp(&b.2))
		});
		self.filtered =
			scored.into_iter().map(|(_, _, idx)| idx).collect();
		self.selection = 0;
	}

	fn move_selection(&mut self, scroll: ScrollType) {
		let max = self.filtered.len().saturating_sub(1);
		let page = self.list_height.get().max(1);
		self.selection = match scroll {
			ScrollType::Up => self.selection.saturating_sub(1),
			ScrollType::Down => {
				self.selection.saturating_add(1).min(max)
			}
			ScrollType::PageUp => self.selection.saturating_sub(page),
			ScrollType::PageDown => {
				self.selection.saturating_add(page).min(max)
			}
			ScrollType::Home => 0,
			ScrollType::End => max,
		};
	}

	fn execute_selected(&mut self) {
		let Some(&item_idx) = self.filtered.get(self.selection) else {
			self.hide();
			return;
		};
		let item = &self.items[item_idx];
		if let Some(reason) = item.disabled_reason(self.context) {
			self.queue.push(InternalEvent::ShowWarningToast(format!(
				"{}: {reason}",
				tr("Unavailable", "当前不可用")
			)));
			return;
		}
		let action = item.action;
		self.hide();
		match action {
			PaletteAction::TabStatus => {
				self.queue
					.push(InternalEvent::TabSwitch(AppTabs::Status));
			}
			PaletteAction::TabLog => {
				self.queue
					.push(InternalEvent::TabSwitch(AppTabs::Log));
			}
			PaletteAction::TabFiles => {
				self.queue
					.push(InternalEvent::TabSwitch(AppTabs::Files));
			}
			PaletteAction::TabStashes => {
				self.queue.push(InternalEvent::TabSwitch(
					AppTabs::Stashlist,
				));
			}
			_ => {
				self.queue.push(InternalEvent::PaletteAction(action));
			}
		}
	}
}

impl DrawableComponent for CommandPalettePopup {
	#[allow(clippy::too_many_lines)]
	fn draw(&self, f: &mut Frame, area: Rect) -> Result<()> {
		if !self.is_visible() {
			return Ok(());
		}

		let popup_area = ui::responsive_popup_rect(
			72,
			72,
			ui::Size::new(48, 12),
			ui::Size::new(84, 26),
			area,
		);
		self.last_area.set(popup_area);

		ui::clear_popup_area(f, popup_area);
		f.render_widget(
			Block::default()
				.borders(Borders::ALL)
				.border_type(BorderType::Rounded)
				.border_style(self.theme.block(true))
				.title(Span::styled(
					tr(" Command Palette ", " 命令面板 "),
					self.theme.title(true),
				)),
			popup_area,
		);

		let chunks = Layout::default()
			.direction(Direction::Vertical)
			.constraints([
				Constraint::Length(1),
				Constraint::Min(1),
			])
			.split(popup_area.inner(Margin {
				horizontal: 1,
				vertical: 1,
			}));

		self.input.draw(f, chunks[0])?;

		let list_area = chunks[1];
		self.list_area.set(list_area);
		let list_height =
			usize::from(list_area.height.saturating_sub(1)).max(1);
		self.list_height.set(list_height);
		let inner_width = usize::from(list_area.width);
		let scroll_skip =
			self.selection.saturating_sub(list_height.saturating_sub(1));

		let query = self.input.get_text().trim();
		let rows: Vec<Line<'_>> = if self.filtered.is_empty() {
			vec![Line::from(Span::styled(
				tr(
					"  No matching commands · press [Esc] to close",
					"  无匹配命令 · 按 [Esc] 关闭",
				),
				self.theme.text(false, false),
			))]
		} else {
			self.filtered
				.iter()
				.enumerate()
				.skip(scroll_skip)
				.take(list_height)
				.map(|(visible_idx, &item_idx)| {
					let item = &self.items[item_idx];
					let selected = visible_idx == self.selection;
					let disabled =
						item.disabled_reason(self.context);
					let enabled = disabled.is_none();
					let row_style =
						self.theme.text(enabled, selected);
					let match_style =
						self.theme.search_match(selected);
					let prefix = if selected { "▌ " } else { "  " };
					let cat = format!("[{}] ", item.category());
					let title = item.title();
					let reason_suffix = disabled
						.map(|r| format!(" ({r})"))
						.unwrap_or_default();
					let hint_w = item.hint.width();
					let left_w = prefix.width()
						+ cat.width()
						+ title.width()
						+ reason_suffix.width();
					let pad = inner_width
						.saturating_sub(left_w)
						.saturating_sub(hint_w);
					let title_indices = if query.is_empty() {
						Vec::new()
					} else {
						self.matcher
							.fuzzy_indices(title, query)
							.map(|(_, idx)| idx)
							.unwrap_or_default()
					};
					let mut spans = Vec::with_capacity(9);
					spans.push(Span::styled(prefix, row_style));
					spans.push(Span::styled(
						cat,
						if selected {
							row_style
						} else {
							self.theme.text(false, false)
						},
					));
					super::content_search::push_highlighted_graphemes(
						&mut spans,
						title,
						0,
						&title_indices,
						row_style,
						match_style,
					);
					if !reason_suffix.is_empty() {
						spans.push(Span::styled(
							reason_suffix,
							if selected {
								row_style
							} else {
								self.theme.warning()
							},
						));
					}
					spans.push(Span::styled(
						" ".repeat(pad),
						row_style,
					));
					spans.push(Span::styled(
						item.hint.as_str(),
						if selected || !enabled {
							row_style
						} else {
							self.theme.commandbar_key()
						},
					));
					Line::from(spans)
				})
				.collect()
		};

		let list_title = match current_language() {
			UiLanguage::En => {
				format!(" {} commands ", self.filtered.len())
			}
			UiLanguage::Zh => {
				format!(" 共 {} 条命令 ", self.filtered.len())
			}
		};
		let list_block = Block::default()
			.borders(Borders::TOP)
			.border_style(self.theme.block(false))
			.title(Span::styled(
				list_title,
				self.theme.text(false, false),
			));
		ui::render_block_text(
			f.buffer_mut(),
			list_area,
			list_block,
			&rows,
		);

		if self.filtered.len() > list_height {
			ui::draw_scrollbar(
				f,
				list_area,
				&self.theme,
				self.filtered.len().saturating_sub(1),
				self.selection,
				ui::Orientation::Vertical,
			);
		}

		Ok(())
	}
}

impl Component for CommandPalettePopup {
	fn commands(
		&self,
		out: &mut Vec<CommandInfo>,
		force_all: bool,
	) -> CommandBlocking {
		if self.is_visible() || force_all {
			out.push(CommandInfo::new(
				strings::commands::confirm_action(&self.key_config),
				!self.filtered.is_empty(),
				true,
			));
			out.push(CommandInfo::new(
				strings::commands::scroll_popup(&self.key_config),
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
		if !self.is_visible() {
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
					let list_area = self.list_area.get();
					let rows_area = Rect::new(
						list_area.x,
						list_area.y.saturating_add(1),
						list_area.width,
						list_area.height.saturating_sub(1),
					);
					if rows_area.contains(pos) {
						let list_height = self.list_height.get().max(1);
						let scroll_skip = self
							.selection
							.saturating_sub(list_height.saturating_sub(1));
						let target = scroll_skip
							+ usize::from(mouse.row - rows_area.y);
						if target < self.filtered.len() {
							if self.selection == target {
								self.execute_selected();
							} else {
								self.selection = target;
							}
						}
					}
				}
				MouseEventKind::ScrollUp => {
					self.move_selection(ScrollType::Up);
				}
				MouseEventKind::ScrollDown => {
					self.move_selection(ScrollType::Down);
				}
				_ => {}
			}
			return Ok(EventState::Consumed);
		}

		if let Event::Key(key) = event {
			let non_text = crate::keys::is_non_text_key(key);
			if key_match(key, self.key_config.keys.exit_popup) {
				self.hide();
				return Ok(EventState::Consumed);
			} else if key_match(key, self.key_config.keys.enter) {
				self.execute_selected();
				return Ok(EventState::Consumed);
			} else if (non_text
				&& (key_match(key, self.key_config.keys.move_down)
					|| key_match(
						key,
						self.key_config.keys.popup_down,
					)))
				|| (key.code == KeyCode::Char('n')
					&& key.modifiers == KeyModifiers::CONTROL)
			{
				self.move_selection(ScrollType::Down);
				return Ok(EventState::Consumed);
			} else if (non_text
				&& (key_match(key, self.key_config.keys.move_up)
					|| key_match(key, self.key_config.keys.popup_up)))
				|| (key.code == KeyCode::Char('p')
					&& key.modifiers == KeyModifiers::CONTROL)
			{
				self.move_selection(ScrollType::Up);
				return Ok(EventState::Consumed);
			} else if non_text
				&& key_match(key, self.key_config.keys.page_down)
			{
				self.move_selection(ScrollType::PageDown);
				return Ok(EventState::Consumed);
			} else if non_text
				&& key_match(key, self.key_config.keys.page_up)
			{
				self.move_selection(ScrollType::PageUp);
				return Ok(EventState::Consumed);
			} else if non_text
				&& key_match(key, self.key_config.keys.home)
			{
				self.move_selection(ScrollType::Home);
				return Ok(EventState::Consumed);
			} else if non_text
				&& key_match(key, self.key_config.keys.end)
			{
				self.move_selection(ScrollType::End);
				return Ok(EventState::Consumed);
			}
		}

		if self.input.event(event)?.is_consumed() {
			self.refilter();
		}

		Ok(EventState::Consumed)
	}

	fn is_visible(&self) -> bool {
		self.visible
	}

	fn is_input_mode(&self) -> bool {
		self.visible && self.input.is_input_mode()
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
	fn palette_filters_and_dispatches_action() {
		let env = Environment::test_env();
		let mut palette = CommandPalettePopup::new(&env);
		palette.open().unwrap();
		assert!(!palette.filtered.is_empty());

		palette.input.set_text("mouse".to_owned());
		palette.refilter();
		assert!(!palette.filtered.is_empty());

		palette.execute_selected();
		assert!(!palette.is_visible());
		assert!(matches!(
			env.queue.pop(),
			Some(InternalEvent::PaletteAction(
				PaletteAction::ToggleMouse
			))
		));
	}

	#[test]
	fn palette_matches_chinese_keywords() {
		let env = Environment::test_env();
		let mut palette = CommandPalettePopup::new(&env);
		palette.open().unwrap();
		palette.input.set_text("缩放".to_owned());
		palette.refilter();
		assert!(!palette.filtered.is_empty());
		palette.execute_selected();
		assert!(matches!(
			env.queue.pop(),
			Some(InternalEvent::PaletteAction(
				PaletteAction::ToggleDiffZoom
			))
		));
	}

	#[test]
	fn palette_blocks_contextually_disabled_commit_with_warning() {
		let env = Environment::test_env();
		let mut palette = CommandPalettePopup::new(&env);
		palette
			.open_with_context(PaletteContext {
				staged_count: 0,
				unstaged_count: 2,
				has_branch: true,
				active_tab: 0,
			})
			.unwrap();
		palette.input.set_text("commit staged".to_owned());
		palette.refilter();
		palette.execute_selected();
		assert!(palette.is_visible());
		assert!(matches!(
			env.queue.pop(),
			Some(InternalEvent::ShowWarningToast(_))
		));
	}
}
