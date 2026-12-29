use crate::{
	app::Environment,
	components::{
		visibility_blocking, CommandBlocking, CommandInfo,
		CommandText, Component, DrawableComponent, EventState,
	},
	conflict::{
		has_unresolved_markers, parse_conflicts,
		resolve_all_conflicts, resolve_conflict_block,
		write_file_atomic, ConflictBlock, ConflictChoice,
	},
	i18n::{current_language, tr, UiLanguage},
	keys::{key_match, SharedKeyConfig},
	queue::{InternalEvent, NeedsUpdate, Queue},
	string_utils::tabs_to_spaces,
	strings,
	ui::{self, style::SharedTheme},
};
use anyhow::Result;
use asyncgit::{
	sync::{self, utils::repo_work_dir, RepoPathRef},
	DiffLineType,
};
use crossterm::event::{
	Event, KeyCode, KeyModifiers, MouseEventKind,
};
use ratatui::{
	layout::{Constraint, Direction, Layout, Rect},
	style::{Modifier, Style},
	text::{Line, Span},
	widgets::{Block, BorderType, Borders, Clear, Paragraph},
	Frame,
};
use std::{
	cell::Cell,
	collections::VecDeque,
	path::{Path, PathBuf},
};

const MAX_CONFLICT_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_UNDO_HISTORY: usize = 32;
const MAX_UNDO_BYTES: usize = 16 * 1024 * 1024;
const CONTEXT_LINES: usize = 3;

/// Fullscreen interactive merge/rebase conflict resolver overlay.
pub struct ConflictResolverPopup {
	repo: RepoPathRef,
	queue: Queue,
	theme: SharedTheme,
	key_config: SharedKeyConfig,
	visible: bool,
	file_path: String,
	abs_path: PathBuf,
	content: String,
	lines_cache: Vec<String>,
	blocks: Vec<ConflictBlock>,
	has_raw_markers: bool,
	active_idx: usize,
	undo_stack: VecDeque<String>,
	undo_bytes: usize,
	scroll_y: Cell<usize>,
	viewport_height: Cell<usize>,
	body: Cell<Rect>,
}

impl ConflictResolverPopup {
	pub fn new(env: &Environment) -> Self {
		Self {
			repo: env.repo.clone(),
			queue: env.queue.clone(),
			theme: env.theme.clone(),
			key_config: env.key_config.clone(),
			visible: false,
			file_path: String::new(),
			abs_path: PathBuf::new(),
			content: String::new(),
			lines_cache: Vec::new(),
			blocks: Vec::new(),
			has_raw_markers: false,
			active_idx: 0,
			undo_stack: VecDeque::new(),
			undo_bytes: 0,
			scroll_y: Cell::new(0),
			viewport_height: Cell::new(10),
			body: Cell::default(),
		}
	}

	fn release_buffers(&mut self) {
		self.content.clear();
		self.content.shrink_to_fit();
		self.lines_cache.clear();
		self.lines_cache.shrink_to_fit();
		self.blocks.clear();
		self.blocks.shrink_to_fit();
		self.has_raw_markers = false;
		self.undo_stack.clear();
		self.undo_stack.shrink_to_fit();
		self.undo_bytes = 0;
		self.active_idx = 0;
		self.scroll_y.set(0);
	}

	pub fn open(&mut self, relative_path: String) -> Result<()> {
		let workdir = repo_work_dir(&self.repo.borrow())?;
		let abs = Path::new(&workdir).join(&relative_path);
		let meta = std::fs::metadata(&abs)?;
		if meta.len() > MAX_CONFLICT_FILE_BYTES {
			self.queue.push(InternalEvent::ShowWarningToast(
				tr(
					"File too large for inline conflict resolver; open in external editor [e].",
					"文件过大，无法在内置冲突助手中打开；请按 [e] 使用外部编辑器解决。",
				)
				.to_owned(),
			));
			return Ok(());
		}
		let bytes = std::fs::read(&abs)?;
		if bytes.iter().take(8_000).any(|&b| b == 0) {
			self.queue.push(InternalEvent::ShowWarningToast(
				tr(
					"Binary conflict cannot be edited as text.",
					"二进制文件冲突无法以文本方式解决。",
				)
				.to_owned(),
			));
			return Ok(());
		}
		let Ok(content) = String::from_utf8(bytes) else {
			self.queue.push(InternalEvent::ShowWarningToast(
				tr(
					"Non-UTF-8 file cannot be safely edited inline; open in external editor [e].",
					"非 UTF-8 编码文件无法在内置冲突助手中安全编辑；请按 [e] 使用外部编辑器解决。",
				)
				.to_owned(),
			));
			return Ok(());
		};
		self.file_path = relative_path;
		self.abs_path = abs;
		self.undo_stack.clear();
		self.undo_bytes = 0;
		self.set_content(content);
		self.active_idx = 0;
		self.scroll_y.set(0);
		self.visible = true;
		Ok(())
	}

	fn set_content(&mut self, content: String) {
		self.blocks = parse_conflicts(&content);
		self.has_raw_markers = has_unresolved_markers(&content);
		self.lines_cache = content
			.lines()
			.map(|l| tabs_to_spaces(l.strip_suffix('\r').unwrap_or(l).to_owned()))
			.collect();
		self.content = content;
		if self.blocks.is_empty() {
			self.active_idx = 0;
		} else if self.active_idx >= self.blocks.len() {
			self.active_idx = self.blocks.len() - 1;
		}
	}

	fn push_undo(&mut self) {
		let entry = self.content.clone();
		let entry_len = entry.len();
		while self.undo_stack.len() >= MAX_UNDO_HISTORY
			|| (!self.undo_stack.is_empty()
				&& self.undo_bytes.saturating_add(entry_len)
					> MAX_UNDO_BYTES)
		{
			if let Some(evicted) = self.undo_stack.pop_front() {
				self.undo_bytes =
					self.undo_bytes.saturating_sub(evicted.len());
			}
		}
		self.undo_bytes = self.undo_bytes.saturating_add(entry_len);
		self.undo_stack.push_back(entry);
	}

	fn apply_choice(&mut self, choice: ConflictChoice) {
		let Some(block) = self.blocks.get(self.active_idx) else {
			return;
		};
		let Some(resolved) =
			resolve_conflict_block(&self.content, block, choice)
		else {
			return;
		};
		if let Err(err) = write_file_atomic(&self.abs_path, &resolved) {
			self.queue.push(InternalEvent::ShowErrorMsg(format!(
				"{}: {err}",
				tr("Failed to save conflict resolution", "保存冲突解决结果失败")
			)));
			return;
		}
		self.push_undo();
		self.set_content(resolved);
		self.scroll_y.set(0);
		let choice_label = match choice {
			ConflictChoice::Ours => tr("Accepted Ours", "已采用 Ours（当前）"),
			ConflictChoice::Theirs => {
				tr("Accepted Theirs", "已采用 Theirs（传入）")
			}
			ConflictChoice::Both => tr("Accepted Both", "已保留双方更改"),
		};
		if self.blocks.is_empty() {
			self.queue.push(InternalEvent::ShowToast(format!(
				"{choice_label} · {}",
				tr(
					"All conflicts resolved — press [s] to stage",
					"所有冲突已解决 — 按 [s] 标记解决并暂存"
				)
			)));
		} else {
			let remaining = self.blocks.len();
			let msg = match current_language() {
				UiLanguage::En => {
					format!("{choice_label} ({remaining} remaining)")
				}
				UiLanguage::Zh => {
					format!("{choice_label}（剩余 {remaining} 处）")
				}
			};
			self.queue.push(InternalEvent::ShowInfoToast(msg));
		}
		self.queue.push(InternalEvent::Update(NeedsUpdate::ALL));
	}

	fn apply_all(&mut self, choice: ConflictChoice) {
		if self.blocks.is_empty() {
			return;
		}
		let resolved = resolve_all_conflicts(&self.content, choice);
		if let Err(err) = write_file_atomic(&self.abs_path, &resolved) {
			self.queue.push(InternalEvent::ShowErrorMsg(format!(
				"{}: {err}",
				tr("Failed to save conflict resolution", "保存冲突解决结果失败")
			)));
			return;
		}
		self.push_undo();
		self.set_content(resolved);
		self.scroll_y.set(0);
		self.queue.push(InternalEvent::ShowToast(
			match choice {
				ConflictChoice::Ours => tr(
					"Accepted All Ours — press [s] to stage",
					"已全部采用 Ours — 按 [s] 标记解决并暂存",
				),
				ConflictChoice::Theirs => tr(
					"Accepted All Theirs — press [s] to stage",
					"已全部采用 Theirs — 按 [s] 标记解决并暂存",
				),
				ConflictChoice::Both => tr(
					"Accepted All Both — press [s] to stage",
					"已全部保留双方更改 — 按 [s] 标记解决并暂存",
				),
			}
			.to_owned(),
		));
		self.queue.push(InternalEvent::Update(NeedsUpdate::ALL));
	}

	fn undo(&mut self) {
		let Some(previous) = self.undo_stack.pop_back() else {
			self.queue.push(InternalEvent::ShowInfoToast(
				tr("Nothing to undo", "无可撤销操作").to_owned(),
			));
			return;
		};
		self.undo_bytes =
			self.undo_bytes.saturating_sub(previous.len());
		if let Err(err) = write_file_atomic(&self.abs_path, &previous) {
			self.undo_bytes =
				self.undo_bytes.saturating_add(previous.len());
			self.undo_stack.push_back(previous);
			self.queue.push(InternalEvent::ShowErrorMsg(format!(
				"{}: {err}",
				tr("Failed to undo resolution", "撤销冲突解决失败")
			)));
			return;
		}
		self.set_content(previous);
		self.scroll_y.set(0);
		self.queue.push(InternalEvent::ShowInfoToast(
			tr("Undid last conflict resolution", "已撤销上一次冲突选择")
				.to_owned(),
		));
		self.queue.push(InternalEvent::Update(NeedsUpdate::ALL));
	}

	const fn is_fully_resolved(&self) -> bool {
		self.blocks.is_empty() && !self.has_raw_markers
	}

	fn max_scroll_y(&self) -> usize {
		let total = self.blocks.get(self.active_idx).map_or(
			self.lines_cache.len(),
			|block| {
				block.ours_lines.len().max(block.theirs_lines.len())
			},
		);
		total.saturating_sub(self.viewport_height.get().max(1))
	}

	fn scroll_by(&self, delta: isize) {
		let cur = self.scroll_y.get();
		let next = if delta >= 0 {
			cur.saturating_add(delta.unsigned_abs())
		} else {
			cur.saturating_sub(delta.unsigned_abs())
		};
		self.scroll_y.set(next.min(self.max_scroll_y()));
	}

	fn mark_resolved_and_stage(&mut self) {
		if !self.is_fully_resolved() {
			let msg = if self.blocks.is_empty() {
				tr(
					"Unparsed/nested conflict markers remain — press [e] to resolve in external editor",
					"文件中仍残留未闭合或嵌套的冲突标记 — 请按 [e] 在外部编辑器中处理",
				)
				.to_owned()
			} else {
				let count = self.blocks.len();
				match current_language() {
					UiLanguage::En => format!(
						"{count} conflict(s) still unresolved in {}",
						self.file_path
					),
					UiLanguage::Zh => format!(
						"{} 中仍有 {count} 处冲突未解决",
						self.file_path
					),
				}
			};
			self.queue.push(InternalEvent::ShowWarningToast(msg));
			return;
		}
		let stage_res = {
			let repo = self.repo.borrow();
			sync::stage_add_file(&repo, Path::new(&self.file_path))
		};
		match stage_res {
			Ok(()) => {
				let msg = match current_language() {
					UiLanguage::En => {
						format!("Marked resolved & staged: {}", self.file_path)
					}
					UiLanguage::Zh => {
						format!("已标记解决并暂存：{}", self.file_path)
					}
				};
				self.hide();
				self.queue.push(InternalEvent::ShowToast(msg));
				self.queue
					.push(InternalEvent::Update(NeedsUpdate::ALL));
			}
			Err(err) => {
				self.queue.push(InternalEvent::ShowErrorMsg(format!(
					"{}: {err}",
					tr("Failed to stage resolved file", "暂存已解决文件失败")
				)));
			}
		}
	}

	fn render_header(&self, f: &mut Frame, area: Rect) {
		let resolved = self.is_fully_resolved();
		let status_span = if resolved {
			Span::styled(
				format!(
					"✓ {}",
					tr("All conflicts resolved", "所有冲突已解决")
				),
				self.theme
					.diff_line(DiffLineType::Add, false)
					.add_modifier(Modifier::BOLD),
			)
		} else if self.blocks.is_empty() {
			Span::styled(
				tr(
					"⚠ Complex / unclosed conflict markers remain",
					"⚠ 存在未闭合或嵌套冲突标记",
				),
				self.theme.danger_header(),
			)
		} else {
			let cur = self.active_idx + 1;
			let total = self.blocks.len();
			let start = self.blocks[self.active_idx].start_line;
			let label = match current_language() {
				UiLanguage::En => {
					format!("Conflict {cur}/{total} (line {start})")
				}
				UiLanguage::Zh => {
					format!("冲突 {cur}/{total}（第 {start} 行）")
				}
			};
			Span::styled(label, self.theme.danger_header())
		};

		let hints = if resolved {
			tr(
				"  [s] Mark resolved & stage · [u] Undo · [e] Editor · [Esc] Close",
				"  [s] 标记解决并暂存 · [u] 撤销 · [e] 外部编辑器 · [Esc] 关闭",
			)
		} else if self.blocks.is_empty() {
			tr(
				"  [e] Open in external editor · [u] Undo · [Esc] Close",
				"  [e] 打开外部编辑器处理 · [u] 撤销 · [Esc] 关闭",
			)
		} else {
			tr(
				"  [1/o] Ours · [2/t] Theirs · [3/b] Both · [n/p] Next/Prev · [u] Undo · [e] Editor",
				"  [1/o] 采用当前 · [2/t] 采用传入 · [3/b] 保留双方 · [n/p] 切换冲突 · [u] 撤销 · [e] 编辑器",
			)
		};

		let line = Line::from(vec![
			status_span,
			Span::styled(hints, self.theme.commandbar_key()),
		]);
		let title = format!(
			" {} — {} ",
			tr("Conflict Resolver", "冲突解决助手"),
			self.file_path
		);
		let block = Block::default()
			.borders(Borders::ALL)
			.border_type(BorderType::Rounded)
			.border_style(if resolved {
				self.theme.diff_line(DiffLineType::Add, false)
			} else {
				self.theme.warning()
			})
			.title(Span::styled(title, self.theme.title(true)));
		f.render_widget(Paragraph::new(line).block(block), area);
	}

	fn render_context_strip(
		&self,
		f: &mut Frame,
		area: Rect,
		title: &str,
		start_zero: usize,
		end_zero: usize,
	) {
		let lines: Vec<Line<'_>> = (start_zero..end_zero)
			.filter_map(|idx| {
				self.lines_cache.get(idx).map(|text| {
					Line::from(vec![
						Span::styled(
							format!("{:>4} │ ", idx + 1),
							self.theme.text(false, false),
						),
						Span::styled(
							text.as_str(),
							self.theme.text(false, false),
						),
					])
				})
			})
			.collect();
		let block = Block::default()
			.borders(Borders::ALL)
			.border_type(BorderType::Rounded)
			.border_style(self.theme.block(false))
			.title(Span::styled(title, self.theme.text(false, false)));
		let inner = block.inner(area);
		f.render_widget(block, area);
		ui::render_lines(f.buffer_mut(), inner, &lines);
	}

	fn render_side_pane(
		&self,
		f: &mut Frame,
		area: Rect,
		title: &str,
		lines: &[String],
		first_line_1based: usize,
		is_ours: bool,
	) {
		let (border_style, tint_bg) = if is_ours {
			(
				self.theme.diff_line(DiffLineType::Add, false),
				self.theme.diff_add_bg(),
			)
		} else {
			(
				self.theme.diff_line(DiffLineType::Delete, false),
				self.theme.diff_delete_bg(),
			)
		};
		let block = Block::default()
			.borders(Borders::ALL)
			.border_type(BorderType::Rounded)
			.border_style(border_style)
			.title(Span::styled(
				title,
				border_style.add_modifier(Modifier::BOLD),
			));
		let inner = block.inner(area);
		f.render_widget(block, area);
		if inner.width == 0 || inner.height == 0 {
			return;
		}
		self.viewport_height.set(usize::from(inner.height));
		let scroll = self.scroll_y.get().min(self.max_scroll_y());
		self.scroll_y.set(scroll);
		let rendered: Vec<Line<'static>> = if lines.is_empty() {
			vec![Line::from(Span::styled(
				tr("<deleted / empty>", "<已删除 / 空>"),
				self.theme.text(false, false),
			))]
		} else {
			lines
				.iter()
				.enumerate()
				.skip(scroll)
				.take(usize::from(inner.height))
				.map(|(idx, raw)| {
					let text = tabs_to_spaces(raw.clone());
					let row_style = Style::default().bg(tint_bg);
					Line::from(vec![
						Span::styled(
							format!("{:>4} │ ", first_line_1based + idx),
							self.theme.text(false, false).bg(tint_bg),
						),
						Span::styled(text, row_style),
					])
					.style(row_style)
				})
				.collect()
		};
		ui::render_lines(f.buffer_mut(), inner, &rendered);
	}

	fn render_resolved_preview(&self, f: &mut Frame, area: Rect) {
		let title = format!(
			" {} ({}) ",
			tr("Resolved Preview", "解决后预览"),
			self.file_path
		);
		let block = Block::default()
			.borders(Borders::ALL)
			.border_type(BorderType::Rounded)
			.border_style(self.theme.block(true))
			.title(Span::styled(title, self.theme.title(true)));
		let inner = block.inner(area);
		f.render_widget(block, area);
		if inner.width == 0 || inner.height == 0 {
			return;
		}
		self.viewport_height.set(usize::from(inner.height));
		let scroll = self.scroll_y.get().min(self.max_scroll_y());
		self.scroll_y.set(scroll);
		let rendered: Vec<Line<'_>> = self
			.lines_cache
			.iter()
			.enumerate()
			.skip(scroll)
			.take(usize::from(inner.height))
			.map(|(idx, text)| {
				Line::from(vec![
					Span::styled(
						format!("{:>4} │ ", idx + 1),
						self.theme.text(false, false),
					),
					Span::styled(
						text.as_str(),
						self.theme.text(true, false),
					),
				])
			})
			.collect();
		ui::render_lines(f.buffer_mut(), inner, &rendered);
	}
	fn render_active_conflict(
		&self,
		f: &mut Frame,
		body: Rect,
		block: &ConflictBlock,
	) {
		let before_end = block.start_line.saturating_sub(1);
		let before_start = before_end.saturating_sub(CONTEXT_LINES);
		let after_start = block.end_line;
		let after_end =
			(after_start + CONTEXT_LINES).min(self.lines_cache.len());

		let (ctx_before, main_area, ctx_after) = if body.height >= 16 {
			let chunks = Layout::default()
				.direction(Direction::Vertical)
				.constraints([
					Constraint::Length(
						u16::try_from(
							before_end.saturating_sub(before_start),
						)
						.unwrap_or(0)
						.saturating_add(2),
					),
					Constraint::Min(6),
					Constraint::Length(
						u16::try_from(
							after_end.saturating_sub(after_start),
						)
						.unwrap_or(0)
						.saturating_add(2),
					),
				])
				.split(body);
			(Some(chunks[0]), chunks[1], Some(chunks[2]))
		} else {
			(None, body, None)
		};

		if let Some(r) = ctx_before {
			self.render_context_strip(
				f,
				r,
				tr(" Context Before ", " 上文 "),
				before_start,
				before_end,
			);
		}

		let ours_title = if block.ours_label.is_empty() {
			tr(" [1/o] Ours (Current) ", " [1/o] Ours（当前） ")
				.to_owned()
		} else {
			format!(" [1/o] Ours ({}) ", block.ours_label)
		};
		let theirs_title = if block.theirs_label.is_empty() {
			tr(" [2/t] Theirs (Incoming) ", " [2/t] Theirs（传入） ")
				.to_owned()
		} else {
			format!(" [2/t] Theirs ({}) ", block.theirs_label)
		};

		let panes = Layout::default()
			.direction(if main_area.width >= 70 {
				Direction::Horizontal
			} else {
				Direction::Vertical
			})
			.constraints([
				Constraint::Percentage(50),
				Constraint::Percentage(50),
			])
			.split(main_area);

		self.render_side_pane(
			f,
			panes[0],
			&ours_title,
			&block.ours_lines,
			block.start_line + 1,
			true,
		);
		self.render_side_pane(
			f,
			panes[1],
			&theirs_title,
			&block.theirs_lines,
			block.sep_line + 1,
			false,
		);

		if let Some(r) = ctx_after {
			self.render_context_strip(
				f,
				r,
				tr(" Context After ", " 下文 "),
				after_start,
				after_end,
			);
		}
	}
}

impl DrawableComponent for ConflictResolverPopup {
	fn draw(&self, f: &mut Frame, area: Rect) -> Result<()> {
		if !self.is_visible() {
			return Ok(());
		}
		f.render_widget(Clear, area);

		let top_layout = Layout::default()
			.direction(Direction::Vertical)
			.constraints([Constraint::Length(3), Constraint::Min(1)])
			.split(area);
		self.render_header(f, top_layout[0]);

		let body = top_layout[1];
		self.body.set(body);
		if let Some(block) = self.blocks.get(self.active_idx) {
			self.render_active_conflict(f, body, block);
		} else {
			self.render_resolved_preview(f, body);
		}

		Ok(())
	}
}

impl Component for ConflictResolverPopup {
	fn commands(
		&self,
		out: &mut Vec<CommandInfo>,
		force_all: bool,
	) -> CommandBlocking {
		if self.is_visible() || force_all {
			let has_conflicts = !self.blocks.is_empty();
			out.push(
				CommandInfo::new(
					strings::commands::close_popup(&self.key_config),
					true,
					true,
				)
				.order(1),
			);
			out.push(CommandInfo::new(
				CommandText::with_key(
					tr("Accept Ours", "采用当前"),
					"1/o",
					"",
					"",
				),
				has_conflicts,
				has_conflicts || force_all,
			));
			out.push(CommandInfo::new(
				CommandText::with_key(
					tr("Accept Theirs", "采用传入"),
					"2/t",
					"",
					"",
				),
				has_conflicts,
				has_conflicts || force_all,
			));
			out.push(CommandInfo::new(
				CommandText::with_key(
					tr("Accept Both", "保留双方"),
					"3/b",
					"",
					"",
				),
				has_conflicts,
				has_conflicts || force_all,
			));
			out.push(CommandInfo::new(
				CommandText::with_key(
					tr("Mark Resolved & Stage", "标记解决并暂存"),
					"s",
					"",
					"",
				),
				self.is_fully_resolved(),
				true,
			));
			out.push(CommandInfo::new(
				CommandText::with_key(tr("Undo", "撤销"), "u", "", ""),
				!self.undo_stack.is_empty(),
				!self.undo_stack.is_empty() || force_all,
			));
			out.push(CommandInfo::new(
				strings::commands::edit_item(&self.key_config),
				!self.file_path.is_empty(),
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
			if self
				.body
				.get()
				.contains((mouse.column, mouse.row).into())
			{
				match mouse.kind {
					MouseEventKind::ScrollUp => self.scroll_by(-3),
					MouseEventKind::ScrollDown => self.scroll_by(3),
					_ => return Ok(EventState::NotConsumed),
				}
				return Ok(EventState::Consumed);
			}
		}

		if let Event::Key(key) = event {
			if key_match(key, self.key_config.keys.exit_popup)
				|| (key.code == KeyCode::Char('q')
					&& key.modifiers.is_empty())
			{
				self.hide();
				self.queue
					.push(InternalEvent::Update(NeedsUpdate::ALL));
				return Ok(EventState::Consumed);
			}
			if key_match(key, self.key_config.keys.edit_file) {
				let line = self
					.blocks
					.get(self.active_idx)
					.and_then(|b| u32::try_from(b.start_line).ok());
				let path = self.file_path.clone();
				self.hide();
				self.queue.push(InternalEvent::OpenExternalEditor(
					Some(path),
					line,
				));
				return Ok(EventState::Consumed);
			}
			match (key.code, key.modifiers) {
				(KeyCode::Char('1' | 'o'), KeyModifiers::NONE) => {
					self.apply_choice(ConflictChoice::Ours);
				}
				(KeyCode::Char('2' | 't'), KeyModifiers::NONE) => {
					self.apply_choice(ConflictChoice::Theirs);
				}
				(KeyCode::Char('3' | 'b'), KeyModifiers::NONE) => {
					self.apply_choice(ConflictChoice::Both);
				}
				(KeyCode::Char('O'), _) => {
					self.apply_all(ConflictChoice::Ours);
				}
				(KeyCode::Char('T'), _) => {
					self.apply_all(ConflictChoice::Theirs);
				}
				(KeyCode::Char('u'), KeyModifiers::NONE) => {
					self.undo();
				}
				(
					KeyCode::Char('s' | ' '),
					KeyModifiers::NONE,
				) => {
					self.mark_resolved_and_stage();
				}
				(KeyCode::Char('n') | KeyCode::Tab, _)
					if !self.blocks.is_empty() =>
				{
					self.active_idx =
						(self.active_idx + 1) % self.blocks.len();
					self.scroll_y.set(0);
				}
				(KeyCode::Char('p') | KeyCode::BackTab, _)
					if !self.blocks.is_empty() =>
				{
					self.active_idx = (self.active_idx
						+ self.blocks.len()
						- 1) % self.blocks.len();
					self.scroll_y.set(0);
				}
				(KeyCode::Down | KeyCode::Char('j'), _) => {
					self.scroll_by(1);
				}
				(KeyCode::Up | KeyCode::Char('k'), _) => {
					self.scroll_by(-1);
				}
				(KeyCode::PageDown, _) => {
					self.scroll_by(10);
				}
				(KeyCode::PageUp, _) => {
					self.scroll_by(-10);
				}
				_ => {}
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
	use ratatui::{backend::TestBackend, Terminal};

	#[test]
	fn resolve_undo_and_stage_conflict_file_end_to_end() {
		let (dir, _repo) = git2_testing::repo_init();
		let file_path = dir.path().join("conflict.txt");
		let original = "\
line 1
<<<<<<< HEAD
ours version
=======
theirs version
>>>>>>> topic
line 2
";
		std::fs::write(&file_path, original).unwrap();

		let env = Environment::test_env();
		*env.repo.borrow_mut() =
			asyncgit::sync::RepoPath::Path(dir.path().to_path_buf());
		let mut popup = ConflictResolverPopup::new(&env);
		popup.open("conflict.txt".into()).unwrap();
		assert!(popup.is_visible());
		assert_eq!(popup.blocks.len(), 1);

		// Render smoke test (side-by-side)
		let mut terminal =
			Terminal::new(TestBackend::new(100, 24)).unwrap();
		terminal
			.draw(|f| popup.draw(f, f.area()).unwrap())
			.unwrap();

		// Press '1' (Accept Ours)
		popup
			.event(&Event::Key(KeyEvent::new(
				KeyCode::Char('1'),
				KeyModifiers::NONE,
			)))
			.unwrap();
		assert!(popup.blocks.is_empty());
		assert_eq!(
			std::fs::read_to_string(&file_path).unwrap(),
			"line 1\nours version\nline 2\n"
		);

		// Press 'u' (Undo)
		popup
			.event(&Event::Key(KeyEvent::new(
				KeyCode::Char('u'),
				KeyModifiers::NONE,
			)))
			.unwrap();
		assert_eq!(popup.blocks.len(), 1);
		assert_eq!(
			std::fs::read_to_string(&file_path).unwrap(),
			original
		);

		// Press '3' (Accept Both) then 's' (Stage)
		popup
			.event(&Event::Key(KeyEvent::new(
				KeyCode::Char('3'),
				KeyModifiers::NONE,
			)))
			.unwrap();
		assert!(popup.blocks.is_empty());
		assert_eq!(
			std::fs::read_to_string(&file_path).unwrap(),
			"line 1\nours version\ntheirs version\nline 2\n"
		);

		popup
			.event(&Event::Key(KeyEvent::new(
				KeyCode::Char('s'),
				KeyModifiers::NONE,
			)))
			.unwrap();
		assert!(!popup.is_visible());
	}

	#[test]
	fn refuses_non_utf8_and_unclosed_marker_files_safely() {
		let (dir, _repo) = git2_testing::repo_init();
		let gbk_path = dir.path().join("gbk.txt");
		let raw_gbk = b"<<<<<<< HEAD\n\xc4\xe3\xba\xc3\n=======\nhello\n>>>>>>> topic\n";
		std::fs::write(&gbk_path, raw_gbk).unwrap();

		let env = Environment::test_env();
		*env.repo.borrow_mut() =
			asyncgit::sync::RepoPath::Path(dir.path().to_path_buf());
		let mut popup = ConflictResolverPopup::new(&env);
		popup.open("gbk.txt".into()).unwrap();
		assert!(!popup.is_visible());
		assert_eq!(std::fs::read(&gbk_path).unwrap(), raw_gbk);

		let unclosed_path = dir.path().join("broken.txt");
		std::fs::write(&unclosed_path, "<<<<<<< HEAD\nno end marker\n")
			.unwrap();
		popup.open("broken.txt".into()).unwrap();
		assert!(popup.is_visible());
		assert!(!popup.is_fully_resolved());
		// Pressing 's' must refuse to stage when raw markers remain.
		popup
			.event(&Event::Key(KeyEvent::new(
				KeyCode::Char('s'),
				KeyModifiers::NONE,
			)))
			.unwrap();
		assert!(popup.is_visible());
	}
}
