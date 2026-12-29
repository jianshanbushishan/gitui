//! Fullscreen lightweight interactive rebase plan editor (`pick` / `reword` /
//! `squash` / `fixup` / `drop` + reorder + inline message editor).

use crate::{
	app::Environment,
	components::{
		string_width_align, visibility_blocking, CommandBlocking,
		CommandInfo, CommandText, Component, DrawableComponent,
		EventState, InputType, TextInputComponent,
	},
	i18n::{current_language, tr, UiLanguage},
	keys::{key_match, SharedKeyConfig},
	queue::{InternalEvent, Queue},
	repo_operation::RepoOperation,
	strings,
	ui::{
		self, calc_scroll_top, draw_scrollbar, style::SharedTheme,
		Orientation,
	},
	AsyncAppNotification, AsyncNotification,
};
use anyhow::Result;
use asyncgit::{
	asyncjob::{AsyncJob, AsyncSingleJob, RunParams},
	sync::{
		self, CommitId, InteractiveRebasePlan, PlanValidationError,
		PreparedInteractiveRebase, RebaseAction, RebaseStep,
		RepoPath, RepoPathRef, MAX_INTERACTIVE_REBASE_COMMITS,
	},
	DiffLineType,
};
use crossterm::event::{
	Event, KeyCode, KeyModifiers, MouseButton, MouseEventKind,
};
use ratatui::{
	layout::{Constraint, Direction, Layout, Position, Rect},
	style::{Modifier, Style},
	text::{Line, Span},
	widgets::{Block, BorderType, Borders, Clear, Paragraph, Wrap},
	Frame,
};
use std::cell::Cell;

#[derive(Clone)]
struct PrepareRebaseJob {
	repo: RepoPath,
	generation: u64,
	oldest: CommitId,
	result: Option<Result<PreparedInteractiveRebase, String>>,
}

impl AsyncJob for PrepareRebaseJob {
	type Notification = AsyncAppNotification;
	type Progress = ();

	fn run(
		&mut self,
		_: RunParams<Self::Notification, ()>,
	) -> asyncgit::Result<Self::Notification> {
		self.result = Some(
			sync::prepare_interactive_rebase(
				&self.repo,
				self.oldest,
				MAX_INTERACTIVE_REBASE_COMMITS,
			)
			.map_err(|err| err.to_string()),
		);
		Ok(AsyncAppNotification::RebasePrepared)
	}
}

struct RebaseRow {
	id: CommitId,
	short_hash: String,
	author: String,
	original_summary: String,
	original_message: String,
	edited_message: Option<String>,
	action: RebaseAction,
}

impl RebaseRow {
	fn effective_message(&self) -> &str {
		self.edited_message
			.as_deref()
			.unwrap_or(self.original_message.as_str())
	}

	fn display_summary(&self) -> &str {
		self.edited_message
			.as_deref()
			.and_then(|m| m.lines().next())
			.unwrap_or(self.original_summary.as_str())
	}
}

/// Fullscreen interactive rebase planner popup.
pub struct InteractiveRebasePopup {
	repo: RepoPathRef,
	queue: Queue,
	theme: SharedTheme,
	key_config: SharedKeyConfig,
	visible: bool,
	prepare_job: AsyncSingleJob<PrepareRebaseJob>,
	generation: u64,
	preparing: bool,
	base: Option<CommitId>,
	expected_head: CommitId,
	rows: Vec<RebaseRow>,
	selection: usize,
	scroll_top: Cell<usize>,
	list_area: Cell<Rect>,
	list_height: Cell<usize>,
	editing_reword: bool,
	pre_reword_action: RebaseAction,
	reword_input: TextInputComponent,
}

impl InteractiveRebasePopup {
	pub fn new(env: &Environment) -> Self {
		let mut reword_input = TextInputComponent::new(
			env,
			"",
			tr(
				"Enter new commit message…",
				"输入新的提交说明…",
			),
			false,
		)
		.with_input_type(InputType::Multiline);
		reword_input.embed();

		Self {
			repo: env.repo.clone(),
			queue: env.queue.clone(),
			theme: env.theme.clone(),
			key_config: env.key_config.clone(),
			visible: false,
			prepare_job: AsyncSingleJob::new(env.sender_app.clone()),
			generation: 0,
			preparing: false,
			base: None,
			expected_head: CommitId::default(),
			rows: Vec::new(),
			selection: 0,
			scroll_top: Cell::new(0),
			list_area: Cell::new(Rect::default()),
			list_height: Cell::new(10),
			editing_reword: false,
			pre_reword_action: RebaseAction::Pick,
			reword_input,
		}
	}

	/// Opens the interactive rebase editor for `oldest_inclusive..=HEAD`.
	pub fn open(&mut self, oldest_inclusive: CommitId) -> Result<()> {
		self.release_buffers();
		self.show()?;
		self.generation = self.generation.wrapping_add(1);
		self.preparing = true;
		self.prepare_job.spawn_io(PrepareRebaseJob {
			repo: self.repo.borrow().clone(),
			generation: self.generation,
			oldest: oldest_inclusive,
			result: None,
		});
		Ok(())
	}

	pub const fn any_work_pending(&self) -> bool {
		self.preparing
	}

	pub fn update_async(&mut self, ev: AsyncNotification) {
		if ev
			!= AsyncNotification::App(
				AsyncAppNotification::RebasePrepared,
			) {
			return;
		}
		let Some(job) = self.prepare_job.take_last() else {
			return;
		};
		if !self.preparing || job.generation != self.generation {
			return;
		}
		if job.repo != *self.repo.borrow() {
			self.hide();
			return;
		}
		self.preparing = false;
		match job.result {
			Some(Ok(prepared)) => self.set_plan(prepared),
			Some(Err(err)) => {
				self.hide();
				self.queue.push(InternalEvent::ShowErrorMsg(
					format!(
						"{}:\n{err}",
						tr(
							"Cannot start interactive rebase",
							"无法启动交互式变基"
						)
					),
				));
			}
			None => self.hide(),
		}
	}

	fn set_plan(&mut self, prepared: PreparedInteractiveRebase) {
		self.base = prepared.base;
		self.expected_head = prepared.head;
		self.rows = prepared
			.commits
			.into_iter()
			.map(|c| RebaseRow {
				id: c.id,
				short_hash: c.short_hash,
				author: c.author,
				original_summary: c.summary,
				original_message: c.full_message,
				edited_message: None,
				action: RebaseAction::Pick,
			})
			.collect();
	}

	fn release_buffers(&mut self) {
		self.rows.clear();
		self.rows.shrink_to_fit();
		self.base = None;
		self.expected_head = CommitId::default();
		self.selection = 0;
		self.scroll_top.set(0);
		self.editing_reword = false;
		self.reword_input.clear();
		self.reword_input.hide();
	}

	fn build_plan(&self) -> InteractiveRebasePlan {
		InteractiveRebasePlan {
			base: self.base,
			expected_head: self.expected_head,
			steps: self
				.rows
				.iter()
				.map(|row| RebaseStep {
					id: row.id,
					action: row.action,
					message: row.effective_message().to_owned(),
				})
				.collect(),
		}
	}

	fn validation_error(&self) -> Option<PlanValidationError> {
		let plan = self.build_plan();
		sync::validate_interactive_rebase_plan(&plan).err()
	}

	fn validation_message(err: PlanValidationError) -> &'static str {
		match err {
			PlanValidationError::EmptyPlan => {
				tr("Rebase plan is empty", "变基计划为空")
			}
			PlanValidationError::CannotDropAllFromRoot => tr(
				"Cannot drop every commit when rebasing from root",
				"从根提交开始变基时不能丢弃全部提交",
			),
			PlanValidationError::FirstKeptCannotSquashOrFixup => tr(
				"First kept commit cannot be squash or fixup",
				"第一个保留的提交不能设为 squash 或 fixup",
			),
			PlanValidationError::EmptyRewordMessage => tr(
				"Reword commit message cannot be empty",
				"reword 的提交说明不能为空",
			),
		}
	}

	fn set_action(&mut self, action: RebaseAction) {
		if let Some(row) = self.rows.get_mut(self.selection) {
			row.action = action;
		}
	}

	fn cycle_action(&mut self) {
		if let Some(row) = self.rows.get_mut(self.selection) {
			row.action = row.action.next();
		}
	}

	fn move_row(&mut self, up: bool) {
		if self.rows.len() < 2 {
			return;
		}
		if up {
			if self.selection > 0 {
				self.rows.swap(self.selection, self.selection - 1);
				self.selection -= 1;
			}
		} else if self.selection + 1 < self.rows.len() {
			self.rows.swap(self.selection, self.selection + 1);
			self.selection += 1;
		}
	}

	fn start_reword_edit(&mut self) -> Result<()> {
		let Some(row) = self.rows.get_mut(self.selection) else {
			return Ok(());
		};
		self.pre_reword_action = row.action;
		row.action = RebaseAction::Reword;
		let initial = row.effective_message().to_owned();
		let short = row.short_hash.clone();
		self.reword_input.show()?;
		self.reword_input.set_text(initial);
		self.reword_input.set_title(match current_language() {
			UiLanguage::En => format!(
				" Reword {short} · [{}] Save · [Esc] Cancel ",
				self.key_config.get_hint(self.key_config.keys.commit)
			),
			UiLanguage::Zh => format!(
				" 修改 {short} 提交说明 · [{}] 保存 · [Esc] 取消 ",
				self.key_config.get_hint(self.key_config.keys.commit)
			),
		});
		self.editing_reword = true;
		Ok(())
	}

	fn commit_reword_edit(&mut self) {
		let text = self.reword_input.get_text().trim().to_owned();
		if text.is_empty() {
			self.queue.push(InternalEvent::ShowWarningToast(
				Self::validation_message(
					PlanValidationError::EmptyRewordMessage,
				)
				.to_owned(),
			));
			return;
		}
		if let Some(row) = self.rows.get_mut(self.selection) {
			row.action = RebaseAction::Reword;
			row.edited_message = Some(text);
		}
		self.editing_reword = false;
		self.reword_input.hide();
	}

	fn cancel_reword_edit(&mut self) {
		if let Some(row) = self.rows.get_mut(self.selection) {
			if row.edited_message.is_none() {
				row.action = self.pre_reword_action;
			}
		}
		self.editing_reword = false;
		self.reword_input.hide();
	}

	fn execute(&mut self) {
		let plan = self.build_plan();
		if let Err(err) = sync::validate_interactive_rebase_plan(&plan)
		{
			self.queue.push(InternalEvent::ShowWarningToast(
				Self::validation_message(err).to_owned(),
			));
			return;
		}
		self.hide();
		self.queue.push(InternalEvent::RepoOperation(
			RepoOperation::InteractiveRebase(plan),
		));
	}

	fn action_style(&self, action: RebaseAction, selected: bool) -> Style {
		let base = match action {
			RebaseAction::Pick => {
				self.theme.diff_line(DiffLineType::Add, selected)
			}
			RebaseAction::Reword => self.theme.branch(selected, true),
			RebaseAction::Squash | RebaseAction::Fixup => self
				.theme
				.with(|t| t.apply_select(t.warning(), selected)),
			RebaseAction::Drop => {
				self.theme.diff_line(DiffLineType::Delete, selected)
			}
		};
		base.add_modifier(Modifier::BOLD)
	}

	fn draw_header(&self, f: &mut Frame, area: Rect) {
		let base_label = self.base.map_or_else(
			|| tr("root", "根提交").to_owned(),
			|id| id.get_short_string(),
		);
		let title = match current_language() {
			UiLanguage::En => format!(
				" Interactive Rebase · {} commits onto {} ",
				self.rows.len(),
				base_label
			),
			UiLanguage::Zh => format!(
				" 交互式变基 · 共 {} 个提交（基点 {}） ",
				self.rows.len(),
				base_label
			),
		};

		let status_span = self.validation_error().map_or_else(
			|| {
				Span::styled(
					tr(
						"✓ Ready · Oldest (applied first) ↓ Newest (HEAD)",
						"✓ 就绪 · 从旧（先应用）↓ 到新（HEAD）",
					),
					self.theme.diff_line(DiffLineType::Add, false),
				)
			},
			|err| {
				Span::styled(
					format!("⚠ {}", Self::validation_message(err)),
					self.theme
						.warning()
						.add_modifier(Modifier::BOLD),
				)
			},
		);

		let hints = Span::styled(
			tr(
				"  [p]ick [r]eword [s]quash [f]ixup [d]rop · [⇧↑/⇧↓] Move · [Enter] Run",
				"  [p]保留 [r]改说明 [s]压缩 [f]合并 [d]丢弃 · [⇧↑/⇧↓] 排序 · [Enter] 执行",
			),
			self.theme.text(false, false),
		);

		let block = Block::default()
			.title(Span::styled(title, self.theme.title(true)))
			.borders(Borders::ALL)
			.border_type(BorderType::Rounded)
			.border_style(self.theme.block(!self.editing_reword));
		f.render_widget(
			Paragraph::new(Line::from(vec![status_span, hints]))
				.block(block),
			area,
		);
	}

	fn build_row_line<'a>(
		&self,
		idx: usize,
		row: &'a RebaseRow,
		inner_w: usize,
	) -> Line<'a> {
		let selected = idx == self.selection;
		let dropped = row.action == RebaseAction::Drop;
		let row_style = self.theme.text(!dropped, selected);
		let badge_text = format!("[{:^6}]", row.action.label());
		let marker = if selected { "▌ " } else { "  " };
		let idx_str = format!("{:>2} ", idx + 1);
		let edited_mark = if row.edited_message.is_some()
			&& row.action == RebaseAction::Reword
		{
			"✎ "
		} else {
			""
		};
		let author = string_width_align(&row.author, 14);
		let summary = row.display_summary();

		let mut spans = vec![
			Span::styled(marker, row_style),
			Span::styled(
				idx_str,
				if selected {
					row_style
				} else {
					self.theme.text(false, false)
				},
			),
			Span::styled(
				badge_text,
				self.action_style(row.action, selected),
			),
			Span::styled(" ", row_style),
			Span::styled(
				row.short_hash.as_str(),
				if dropped {
					row_style
				} else {
					self.theme.commit_hash(selected)
				},
			),
			Span::styled(" ", row_style),
			Span::styled(
				author,
				if dropped {
					row_style
				} else {
					self.theme.commit_author(selected)
				},
			),
			Span::styled(" ", row_style),
			Span::styled(
				edited_mark,
				self.action_style(RebaseAction::Reword, selected),
			),
			Span::styled(
				summary,
				if dropped {
					row_style.add_modifier(Modifier::CROSSED_OUT)
				} else {
					row_style
				},
			),
		];

		if selected {
			let used: usize = spans
				.iter()
				.map(|s| {
					unicode_width::UnicodeWidthStr::width(
						s.content.as_ref(),
					)
				})
				.sum();
			let pad = inner_w.saturating_sub(used);
			if pad > 0 {
				spans.push(Span::styled(" ".repeat(pad), row_style));
			}
		}

		Line::from(spans)
	}

	fn draw_list(&self, f: &mut Frame, area: Rect) {
		self.list_area.set(area);
		let inner_h = usize::from(area.height.saturating_sub(2)).max(1);
		let inner_w = usize::from(area.width.saturating_sub(2));
		self.list_height.set(inner_h);

		let top = calc_scroll_top(
			self.scroll_top.get(),
			inner_h,
			self.selection,
		);
		self.scroll_top.set(top);

		let lines: Vec<Line<'_>> = self
			.rows
			.iter()
			.enumerate()
			.skip(top)
			.take(inner_h)
			.map(|(idx, row)| self.build_row_line(idx, row, inner_w))
			.collect();

		let list_title = tr(" Rebase Plan ", " 变基步骤列表 ");
		f.render_widget(
			Paragraph::new(lines).block(
				Block::default()
					.title(Span::styled(
						list_title,
						self.theme.title(!self.editing_reword),
					))
					.borders(Borders::ALL)
					.border_type(BorderType::Rounded)
					.border_style(
						self.theme.block(!self.editing_reword),
					),
			),
			area,
		);
		draw_scrollbar(
			f,
			area,
			&self.theme,
			self.rows.len(),
			self.selection,
			Orientation::Vertical,
		);
	}

	fn draw_preview(&self, f: &mut Frame, area: Rect) {
		let (title, body) = self.rows.get(self.selection).map_or_else(
			|| (tr(" Preview ", " 提交说明预览 ").to_owned(), String::new()),
			|row| {
				let label = match current_language() {
					UiLanguage::En => format!(
						" Message Preview · {} ({}) ",
						row.short_hash,
						row.action.label()
					),
					UiLanguage::Zh => format!(
						" 提交说明预览 · {} ({}) ",
						row.short_hash,
						row.action.label()
					),
				};
				(label, row.effective_message().to_owned())
			},
		);

		f.render_widget(
			Paragraph::new(body)
				.style(self.theme.text(true, false))
				.wrap(Wrap { trim: false })
				.block(
					Block::default()
						.title(Span::styled(
							title,
							self.theme.title(false),
						))
						.borders(Borders::ALL)
						.border_type(BorderType::Rounded)
						.border_style(self.theme.block(false)),
				),
			area,
		);
	}

	fn draw_reword_overlay(&self, f: &mut Frame, area: Rect) -> Result<()> {
		let modal = ui::responsive_popup_rect(
			68,
			46,
			ui::Size::new(42, 8),
			ui::Size::new(88, 18),
			area,
		);
		ui::clear_popup_area(f, modal);
		self.reword_input.draw(f, modal)?;
		Ok(())
	}
	fn handle_mouse_event(
		&mut self,
		mouse: crossterm::event::MouseEvent,
	) {
		let area = self.list_area.get();
		let pos = Position::new(mouse.column, mouse.row);
		match mouse.kind {
			MouseEventKind::Down(MouseButton::Left)
				if area.contains(pos) =>
			{
				let inner_top = area.y.saturating_add(1);
				let inner_bottom = area.bottom().saturating_sub(1);
				if mouse.row >= inner_top && mouse.row < inner_bottom
				{
					let target = self.scroll_top.get()
						+ usize::from(mouse.row - inner_top);
					if target < self.rows.len() {
						self.selection = target;
					}
				}
			}
			MouseEventKind::ScrollUp => {
				self.selection = self.selection.saturating_sub(1);
			}
			MouseEventKind::ScrollDown => {
				let max = self.rows.len().saturating_sub(1);
				self.selection =
					self.selection.saturating_add(1).min(max);
			}
			_ => {}
		}
	}

	fn handle_list_key(
		&mut self,
		k: &crossterm::event::KeyEvent,
	) -> Result<()> {
		let max = self.rows.len().saturating_sub(1);
		let page = self.list_height.get().max(1);

		let reorder_up = key_match(k, self.key_config.keys.shift_up)
			|| (k.code == KeyCode::Up
				&& (k.modifiers.contains(KeyModifiers::SHIFT)
					|| k.modifiers.contains(KeyModifiers::CONTROL)))
			|| (k.code == KeyCode::Char('K')
				&& (k.modifiers.is_empty()
					|| k.modifiers == KeyModifiers::SHIFT));
		let reorder_down =
			key_match(k, self.key_config.keys.shift_down)
				|| (k.code == KeyCode::Down
					&& (k.modifiers.contains(KeyModifiers::SHIFT)
						|| k.modifiers
							.contains(KeyModifiers::CONTROL)))
				|| (k.code == KeyCode::Char('J')
					&& (k.modifiers.is_empty()
						|| k.modifiers == KeyModifiers::SHIFT));

		if key_match(k, self.key_config.keys.exit_popup) {
			self.hide();
		} else if reorder_up {
			self.move_row(true);
		} else if reorder_down {
			self.move_row(false);
		} else if key_match(k, self.key_config.keys.move_up)
			|| key_match(k, self.key_config.keys.popup_up)
			|| (k.code == KeyCode::Char('k') && k.modifiers.is_empty())
		{
			self.selection = self.selection.saturating_sub(1);
		} else if key_match(k, self.key_config.keys.move_down)
			|| key_match(k, self.key_config.keys.popup_down)
			|| (k.code == KeyCode::Char('j') && k.modifiers.is_empty())
		{
			self.selection =
				self.selection.saturating_add(1).min(max);
		} else if key_match(k, self.key_config.keys.page_up) {
			self.selection = self.selection.saturating_sub(page);
		} else if key_match(k, self.key_config.keys.page_down) {
			self.selection =
				self.selection.saturating_add(page).min(max);
		} else if key_match(k, self.key_config.keys.home) {
			self.selection = 0;
		} else if key_match(k, self.key_config.keys.end) {
			self.selection = max;
		} else if k.code == KeyCode::Char('p')
			&& k.modifiers.is_empty()
		{
			self.set_action(RebaseAction::Pick);
		} else if k.code == KeyCode::Char('r')
			&& k.modifiers.is_empty()
		{
			self.start_reword_edit()?;
		} else if k.code == KeyCode::Char('s')
			&& k.modifiers.is_empty()
		{
			self.set_action(RebaseAction::Squash);
		} else if k.code == KeyCode::Char('f')
			&& k.modifiers.is_empty()
		{
			self.set_action(RebaseAction::Fixup);
		} else if k.code == KeyCode::Char('d')
			&& k.modifiers.is_empty()
		{
			self.set_action(RebaseAction::Drop);
		} else if k.code == KeyCode::Char(' ')
			&& k.modifiers.is_empty()
		{
			self.cycle_action();
		} else if key_match(k, self.key_config.keys.enter)
			|| key_match(k, self.key_config.keys.commit)
		{
			self.execute();
		}
		Ok(())
	}
}

impl DrawableComponent for InteractiveRebasePopup {
	fn draw(&self, f: &mut Frame, rect: Rect) -> Result<()> {
		if !self.visible {
			return Ok(());
		}

		f.render_widget(Clear, rect);
		if self.preparing {
			f.render_widget(
				Paragraph::new(tr(
					"Preparing interactive rebase…",
					"正在准备交互式变基…",
				))
				.style(self.theme.text(true, false))
				.block(Block::default().borders(Borders::ALL)),
				rect,
			);
			return Ok(());
		}
		let chunks = Layout::default()
			.direction(Direction::Vertical)
			.constraints([
				Constraint::Length(3),
				Constraint::Min(5),
				Constraint::Length(5),
			])
			.split(rect);

		self.draw_header(f, chunks[0]);
		self.draw_list(f, chunks[1]);
		self.draw_preview(f, chunks[2]);

		if self.editing_reword {
			self.draw_reword_overlay(f, rect)?;
		}

		Ok(())
	}
}

impl Component for InteractiveRebasePopup {
	fn commands(
		&self,
		out: &mut Vec<CommandInfo>,
		force_all: bool,
	) -> CommandBlocking {
		if self.visible || force_all {
			let group = tr("-- Interactive Rebase --", "-- 交互式变基 --");
			if self.editing_reword {
				out.push(
					CommandInfo::new(
						CommandText::with_key(
							tr("Save", "保存"),
							&self
								.key_config
								.get_hint(self.key_config.keys.commit),
							tr(
								"save reworded commit message",
								"保存修改后的提交说明",
							),
							group,
						),
						true,
						true,
					)
					.order(1),
				);
			} else if !self.preparing {
				out.push(
					CommandInfo::new(
						CommandText::with_key(
							tr("Run", "执行变基"),
							&self
								.key_config
								.get_hint(self.key_config.keys.enter),
							tr(
								"execute interactive rebase plan",
								"执行交互式变基计划",
							),
							group,
						),
						self.validation_error().is_none(),
						true,
					)
					.order(1),
				);
				out.push(
					CommandInfo::new(
						CommandText::new(
							tr(
								"Actions [p/r/s/f/d]",
								"动作 [p/r/s/f/d]",
							)
							.to_owned(),
							tr(
								"set pick / reword / squash / fixup / drop",
								"设置 保留/改说明/压缩/合并/丢弃",
							),
							group,
						),
						!self.rows.is_empty(),
						true,
					)
					.order(2),
				);
				out.push(
					CommandInfo::new(
						CommandText::new(
							tr("Reorder [⇧↑/⇧↓]", "排序 [⇧↑/⇧↓]")
								.to_owned(),
							tr(
								"move commit earlier or later in rebase order",
								"上移或下移提交的执行顺序",
							),
							group,
						),
						self.rows.len() > 1,
						true,
					)
					.order(3),
				);
			}
			out.push(
				CommandInfo::new(
					strings::commands::close_popup(&self.key_config),
					true,
					true,
				)
				.order(if self.editing_reword {
					2
				} else {
					4
				}),
			);
		}
		visibility_blocking(self)
	}

	fn event(&mut self, ev: &Event) -> Result<EventState> {
		if !self.visible {
			return Ok(EventState::NotConsumed);
		}

		if self.preparing {
			if matches!(ev, Event::Key(k) if key_match(k, self.key_config.keys.exit_popup))
			{
				self.hide();
			}
			return Ok(EventState::Consumed);
		}

		if self.editing_reword {
			match ev {
				Event::Key(k) => {
					if key_match(k, self.key_config.keys.commit) {
						self.commit_reword_edit();
					} else if key_match(
						k,
						self.key_config.keys.exit_popup,
					) {
						self.cancel_reword_edit();
					} else {
						self.reword_input.event(ev)?;
					}
				}
				Event::Paste(_) => {
					self.reword_input.event(ev)?;
				}
				_ => {}
			}
			return Ok(EventState::Consumed);
		}

		match ev {
			Event::Mouse(mouse) => self.handle_mouse_event(*mouse),
			Event::Key(k) => self.handle_list_key(k)?,
			_ => {}
		}

		Ok(EventState::Consumed)
	}

	fn is_visible(&self) -> bool {
		self.visible
	}

	fn is_input_mode(&self) -> bool {
		self.visible && self.editing_reword
	}

	fn hide(&mut self) {
		self.visible = false;
		self.preparing = false;
		self.prepare_job.cancel();
		self.release_buffers();
	}

	fn show(&mut self) -> Result<()> {
		self.visible = true;
		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crossterm::event::KeyEvent;
	use std::{path::Path, time::Duration};

	fn write_and_commit(
		repo: &git2::Repository,
		file: &str,
		content: &str,
		msg: &str,
	) -> CommitId {
		let root = repo.workdir().unwrap();
		std::fs::write(root.join(file), content).unwrap();
		let repo_path = root.to_path_buf().into();
		sync::stage_add_file(&repo_path, Path::new(file)).unwrap();
		sync::commit(&repo_path, msg).unwrap()
	}

	fn key(code: KeyCode, modifiers: KeyModifiers) -> Event {
		Event::Key(KeyEvent::new(code, modifiers))
	}

	fn open_planner(
		env: &mut Environment,
		oldest: CommitId,
	) -> InteractiveRebasePopup {
		let (sender, receiver) = crossbeam_channel::unbounded();
		env.sender_app = sender;
		let mut popup = InteractiveRebasePopup::new(env);
		popup.open(oldest).unwrap();
		assert!(popup.any_work_pending());
		assert!(popup.rows.is_empty());
		let event =
			receiver.recv_timeout(Duration::from_secs(10)).unwrap();
		popup.update_async(AsyncNotification::App(event));
		assert!(!popup.any_work_pending());
		popup
	}

	#[test]
	fn closing_while_preparing_discards_a_late_result() {
		let (dir, repo) = git2_testing::repo_init();
		let c1 = write_and_commit(&repo, "a.txt", "1\n", "first");
		let mut env = Environment::test_env();
		*env.repo.get_mut() = dir.path().to_path_buf().into();
		let (sender, receiver) = crossbeam_channel::unbounded();
		env.sender_app = sender;
		let mut popup = InteractiveRebasePopup::new(&env);
		popup.open(c1).unwrap();
		let event =
			receiver.recv_timeout(Duration::from_secs(10)).unwrap();
		popup
			.event(&key(KeyCode::Enter, KeyModifiers::NONE))
			.unwrap();
		assert!(popup.any_work_pending());
		popup.event(&key(KeyCode::Esc, KeyModifiers::NONE)).unwrap();
		popup.update_async(AsyncNotification::App(event));
		assert!(!popup.is_visible());
		assert!(!popup.any_work_pending());
		assert!(popup.rows.is_empty());
		assert!(env.queue.pop().is_none());
	}

	#[test]
	fn preparation_reports_a_dirty_worktree() {
		let (dir, repo) = git2_testing::repo_init();
		let c1 = write_and_commit(&repo, "a.txt", "1\n", "first");
		std::fs::write(dir.path().join("a.txt"), "dirty\n").unwrap();
		let mut env = Environment::test_env();
		*env.repo.get_mut() = dir.path().to_path_buf().into();
		let popup = open_planner(&mut env, c1);
		assert!(!popup.is_visible());
		assert!(matches!(
			env.queue.pop(),
			Some(InternalEvent::ShowErrorMsg(_))
		));
	}

	#[test]
	fn selected_squash_and_fixup_use_selection_colors() {
		let env = Environment::test_env();
		let theme = crate::ui::style::Theme::default_light();
		env.theme.replace(theme.clone());
		let popup = InteractiveRebasePopup::new(&env);
		for action in [RebaseAction::Squash, RebaseAction::Fixup] {
			let style = popup.action_style(action, true);
			assert_eq!(style.fg, theme.selection_fg());
			assert_eq!(style.bg, Some(theme.selection_bg()));
			assert_eq!(
				popup.action_style(action, false).fg,
				theme.warning().fg
			);
		}
	}

	#[test]
	fn interactive_rebase_popup_reword_squash_drop_reorder_and_execute(
	) {
		let (dir, repo) = git2_testing::repo_init();
		let _base = write_and_commit(&repo, "base.txt", "0\n", "base");
		let c1 = write_and_commit(&repo, "a.txt", "1\n", "first");
		let c2 = write_and_commit(&repo, "b.txt", "2\n", "second");
		let c3 = write_and_commit(&repo, "drop.txt", "x\n", "drop me");

		let mut env = Environment::test_env();
		*env.repo.get_mut() = dir.path().to_path_buf().into();
		let mut popup = open_planner(&mut env, c1);
		assert!(popup.is_visible());
		assert_eq!(popup.rows.len(), 3);
		assert_eq!(popup.rows[0].id, c1);
		assert_eq!(popup.rows[1].id, c2);
		assert_eq!(popup.rows[2].id, c3);

		// Press 'r' on c1 -> enters inline reword input mode
		popup
			.event(&key(KeyCode::Char('r'), KeyModifiers::NONE))
			.unwrap();
		assert!(popup.is_input_mode());
		popup.reword_input.set_text("feat: reworded".to_owned());
		// Save with Ctrl+D
		popup
			.event(&key(KeyCode::Char('d'), KeyModifiers::CONTROL))
			.unwrap();
		assert!(!popup.is_input_mode());
		assert_eq!(popup.rows[0].action, RebaseAction::Reword);
		assert_eq!(
			popup.rows[0].edited_message.as_deref(),
			Some("feat: reworded")
		);

		// Move to c2 and mark Squash
		popup
			.event(&key(KeyCode::Down, KeyModifiers::NONE))
			.unwrap();
		popup
			.event(&key(KeyCode::Char('s'), KeyModifiers::NONE))
			.unwrap();
		assert_eq!(popup.rows[1].action, RebaseAction::Squash);

		// Move to c3 and mark Drop
		popup
			.event(&key(KeyCode::Down, KeyModifiers::NONE))
			.unwrap();
		popup
			.event(&key(KeyCode::Char('d'), KeyModifiers::NONE))
			.unwrap();
		assert_eq!(popup.rows[2].action, RebaseAction::Drop);

		// Execute plan via Enter -> queues RepoOperation::InteractiveRebase
		popup
			.event(&key(KeyCode::Enter, KeyModifiers::NONE))
			.unwrap();
		assert!(!popup.is_visible());
		let ev = env.queue.pop().expect("operation queued");
		let InternalEvent::RepoOperation(
			RepoOperation::InteractiveRebase(plan),
		) = ev
		else {
			panic!("expected InteractiveRebase operation");
		};

		let new_head =
			sync::execute_interactive_rebase(&env.repo.borrow(), &plan)
				.unwrap();
		let head_commit =
			repo.find_commit(new_head.into()).unwrap();
		assert_eq!(
			head_commit.message().unwrap(),
			"feat: reworded\n\nsecond"
		);
		assert!(!dir.path().join("drop.txt").exists());
	}

	#[test]
	fn interactive_rebase_popup_blocks_invalid_first_squash() {
		let (dir, repo) = git2_testing::repo_init();
		let c1 = write_and_commit(&repo, "a.txt", "1\n", "first");
		let _c2 = write_and_commit(&repo, "b.txt", "2\n", "second");

		let mut env = Environment::test_env();
		*env.repo.get_mut() = dir.path().to_path_buf().into();
		let mut popup = open_planner(&mut env, c1);

		popup
			.event(&key(KeyCode::Char('s'), KeyModifiers::NONE))
			.unwrap();
		assert_eq!(
			popup.validation_error(),
			Some(PlanValidationError::FirstKeptCannotSquashOrFixup)
		);

		popup
			.event(&key(KeyCode::Enter, KeyModifiers::NONE))
			.unwrap();
		assert!(popup.is_visible());
		assert!(matches!(
			env.queue.pop(),
			Some(InternalEvent::ShowWarningToast(_))
		));
	}

	#[test]
	fn interactive_rebase_popup_reword_escape_restores_action() {
		let (dir, repo) = git2_testing::repo_init();
		let c1 = write_and_commit(&repo, "a.txt", "1\n", "first");

		let mut env = Environment::test_env();
		*env.repo.get_mut() = dir.path().to_path_buf().into();
		let mut popup = open_planner(&mut env, c1);

		popup
			.event(&key(KeyCode::Char('r'), KeyModifiers::NONE))
			.unwrap();
		assert!(popup.is_input_mode());
		popup
			.event(&key(KeyCode::Esc, KeyModifiers::NONE))
			.unwrap();
		assert!(!popup.is_input_mode());
		assert_eq!(popup.rows[0].action, RebaseAction::Pick);
	}
}
