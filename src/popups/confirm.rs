use crate::{
	app::Environment,
	components::{
		visibility_blocking, CommandBlocking, CommandInfo, Component,
		DrawableComponent, EventState,
	},
	i18n::tr,
	keys::{key_match, SharedKeyConfig},
	queue::{Action, InternalEvent, Queue},
	strings, ui,
};
use anyhow::Result;
use crossterm::event::{
	Event, KeyCode, KeyModifiers, MouseButton, MouseEventKind,
};
use ratatui::{
	layout::{Position, Rect},
	text::{Line, Span},
	widgets::{Block, BorderType, Borders, Padding},
	Frame,
};
#[cfg(test)]
use ratatui::text::Text;
use ui::style::SharedTheme;
use unicode_width::UnicodeWidthStr;

#[cfg(test)]
use super::render_popup;

///
pub struct ConfirmPopup {
	target: Option<Action>,
	visible: bool,
	queue: Queue,
	theme: SharedTheme,
	key_config: SharedKeyConfig,
	last_area: std::cell::Cell<Rect>,
	buttons: std::cell::Cell<(Rect, Rect)>,
}

impl ConfirmPopup {
	fn requires_shift(&self) -> bool {
		self.target.as_ref().is_some_and(Self::is_destructive)
	}

	const fn is_destructive(action: &Action) -> bool {
		matches!(
			action,
			Action::Reset(_)
				| Action::ResetAll
				| Action::ResetHunk(_, _)
				| Action::ResetLines(_, _)
				| Action::StashDrop(_)
				| Action::DeleteLocalBranch(_)
				| Action::DeleteRemoteBranch(_)
				| Action::RebaseBranch(_, _)
				| Action::DeleteTag(_)
				| Action::DeleteRemoteTag(_, _)
				| Action::DeleteRemote(_)
				| Action::ForcePush(_, true)
				| Action::AbortMerge
				| Action::AbortRebase
				| Action::AbortRevert
				| Action::UndoCommit(_)
				| Action::LfsUntrack(_)
		)
	}

	fn impact_note(&self) -> Option<&'static str> {
		let action = self.target.as_ref()?;
		if !Self::is_destructive(action) {
			return None;
		}
		Some(match action {
			Action::ResetAll => tr(
				"Impact: Untracked files are permanently deleted; staged files stay intact.",
				"影响：未追踪文件将被永久删除且无法从 reflog 恢复；已暂存更改保留。",
			),
			Action::Reset(_)
			| Action::ResetHunk(_, _)
			| Action::ResetLines(_, _) => tr(
				"Impact: Unstaged edits will be permanently discarded.",
				"影响：未暂存的修改将被永久丢弃，无法撤销。",
			),
			Action::ForcePush(_, true) => tr(
				"Impact: Overwrites remote branch history and may disrupt collaborators.",
				"影响：将强行覆盖远端分支历史，可能影响团队协作者。",
			),
			Action::DeleteRemoteBranch(_)
			| Action::DeleteRemoteTag(_, _) => tr(
				"Impact: Permanently removes this reference from the remote server.",
				"影响：将从远程仓库永久删除该引用。",
			),
			Action::UndoCommit(_) => tr(
				"HEAD moves back one commit. Changes remain staged.",
				"HEAD 将退回到父提交，改动保留在暂存区。",
			),
			Action::LfsUntrack(_) => tr(
				"Impact: Future files matching this pattern won't be tracked by Git LFS.",
				"影响：后续匹配该规则的文件将不再由 Git LFS 追踪（已追踪历史对象不受影响）。",
			),
			_ => tr(
				"Impact: This high-risk action may not be easily reversible.",
				"影响：该高危操作可能无法直接撤销，请确认后再执行。",
			),
		})
	}

	fn footer_buttons(&self, destructive: bool) -> (String, String) {
		let exit =
			self.key_config.get_hint(self.key_config.keys.exit_popup);
		if destructive {
			(
				format!(
					"[{exit} / n] {}",
					tr("Cancel (default)", "取消（默认）")
				),
				format!(
					"[⇧⏎ / ⇧Y] {}",
					tr("Confirm High-Risk", "确认高危操作")
				),
			)
		} else {
			(
				format!(
					"[{} / y] {}",
					self.key_config
						.get_hint(self.key_config.keys.enter),
					tr("Confirm", "确认")
				),
				format!("[{exit} / n] {}", tr("Cancel", "取消")),
			)
		}
	}

	fn set_buttons(
		&self,
		inner: Rect,
		rows: usize,
		labels: &(String, String),
		destructive: bool,
	) {
		let mut confirm = Rect::ZERO;
		let mut cancel = Rect::ZERO;
		if rows <= usize::from(inner.height) {
			let y = inner.y
				+ u16::try_from(rows.saturating_sub(1))
					.unwrap_or_default();
			let first =
				u16::try_from(labels.0.width()).unwrap_or_default();
			let second =
				u16::try_from(labels.1.width()).unwrap_or_default();
			// High-risk actions retain their Shift+Enter / Shift+Y requirement.
			if destructive && first <= inner.width {
				cancel = Rect::new(inner.x, y, first, 1);
			} else if !destructive
				&& first + 3 + second <= inner.width
			{
				confirm = Rect::new(inner.x, y, first, 1);
				cancel = Rect::new(inner.x + first + 3, y, second, 1);
			}
		}
		self.buttons.set((confirm, cancel));
	}
}

impl DrawableComponent for ConfirmPopup {
	fn draw(&self, f: &mut Frame, _rect: Rect) -> Result<()> {
		if self.visible {
			let (raw_title, msg) = self.get_text();
			let destructive = self.requires_shift();
			let title = if destructive {
				format!(" ⚠ {raw_title} ")
			} else {
				format!(" {raw_title} ")
			};

			let viewport = f.area();
			let labels = self.footer_buttons(destructive);
			let footer = format!("{}   {}", labels.0, labels.1);
			let impact = self.impact_note();
			let max_popup_width =
				viewport.width.saturating_sub(4).clamp(24, 72);
			let desired_width = msg
				.lines()
				.map(UnicodeWidthStr::width)
				.max()
				.unwrap_or(0)
				.max(impact.map_or(0, UnicodeWidthStr::width))
				.max(footer.width())
				.max(title.width() + 2)
				.saturating_add(4);
			let width = u16::try_from(desired_width)
				.unwrap_or(max_popup_width)
				.clamp(34.min(max_popup_width), max_popup_width);
			let inner_width = usize::from(width.saturating_sub(4));
			let wrapped_msg = if inner_width > 0 {
				bwrap::wrap_maybrk!(&msg, inner_width)
			} else {
				msg
			};

			// Keep confirmation body in high-contrast primary text (WCAG AA);
			// reserve danger accent for border, title badge, and impact hint.
			let body_style = self.theme.text(true, false);
			let title_style = if destructive {
				self.theme.danger_header()
			} else {
				self.theme.title(true)
			};
			let border_style = if destructive {
				self.theme.text_danger()
			} else {
				self.theme.block(true)
			};

			let mut lines: Vec<Line<'_>> = wrapped_msg
				.lines()
				.map(|l| Line::from(Span::styled(l.to_owned(), body_style)))
				.collect();
			if let Some(note) = impact {
				lines.push(Line::default());
				let wrapped_note = if inner_width > 0 {
					bwrap::wrap_maybrk!(note, inner_width)
				} else {
					note.to_owned()
				};
				for l in wrapped_note.lines() {
					lines.push(Line::from(Span::styled(
						l.to_owned(),
						self.theme.warning(),
					)));
				}
			}
			lines.push(Line::default());
			lines.push(Line::from(Span::styled(
				footer,
				if destructive {
					self.theme.commandbar_key()
				} else {
					self.theme.text(false, false)
				},
			)));

			let height = u16::try_from(lines.len())
				.unwrap_or(u16::MAX)
				.saturating_add(2)
				.min(viewport.height);
			let area =
				ui::centered_rect_absolute(width, height, viewport);
			self.last_area.set(area);

			ui::clear_popup_area(f, area);
			let block = Block::default()
				.title(Span::styled(title, title_style))
				.borders(Borders::ALL)
				.border_type(BorderType::Rounded)
				.border_style(border_style)
				.padding(Padding::horizontal(1));
			self.set_buttons(
				block.inner(area),
				lines.len(),
				&labels,
				destructive,
			);
			ui::render_block_text(
				f.buffer_mut(),
				area,
				block,
				&lines,
			);
		}

		Ok(())
	}
}

impl Component for ConfirmPopup {
	fn commands(
		&self,
		out: &mut Vec<CommandInfo>,
		_force_all: bool,
	) -> CommandBlocking {
		out.push(CommandInfo::new(
			strings::commands::confirm_action(&self.key_config),
			true,
			self.visible,
		));
		out.push(CommandInfo::new(
			strings::commands::close_popup(&self.key_config),
			true,
			self.visible,
		));

		visibility_blocking(self)
	}

	fn event(&mut self, ev: &Event) -> Result<EventState> {
		if self.visible {
			if matches!(ev, Event::Resize(..)) {
				self.buttons.set((Rect::ZERO, Rect::ZERO));
			}
			if let Event::Mouse(mouse) = ev {
				let pos = Position::new(mouse.column, mouse.row);
				let (confirm, cancel) = self.buttons.get();
				match mouse.kind {
					MouseEventKind::Down(MouseButton::Right) => {
						self.hide();
					}
					MouseEventKind::Down(MouseButton::Left) => {
						if cancel.contains(pos)
							|| !self.last_area.get().contains(pos)
						{
							self.hide();
						} else if confirm.contains(pos) {
							self.confirm();
						}
					}
					_ => return Ok(EventState::NotConsumed),
				}
				return Ok(EventState::Consumed);
			}
			if let Event::Key(e) = ev {
				let destructive = self.requires_shift();
				let is_plain_yes = e.modifiers.is_empty()
					&& e.code == KeyCode::Char('y');
				let is_shift_yes = e.code == KeyCode::Char('Y')
					&& (e.modifiers.contains(KeyModifiers::SHIFT)
						|| e.modifiers.is_empty());
				let is_shift_enter = e.code == KeyCode::Enter
					&& e.modifiers.contains(KeyModifiers::SHIFT);
				let is_no = (e.modifiers.is_empty()
					&& matches!(e.code, KeyCode::Char('n' | 'N')))
					|| (e.modifiers == KeyModifiers::SHIFT
						&& e.code == KeyCode::Char('N'));

				if key_match(e, self.key_config.keys.exit_popup)
					|| is_no
				{
					self.hide();
				} else if destructive {
					if is_shift_enter || is_shift_yes {
						self.confirm();
					} else if key_match(e, self.key_config.keys.enter)
						|| is_plain_yes
					{
						self.queue.push(
							InternalEvent::ShowWarningToast(
								tr(
									"High-risk action: press [Shift+Enter] or [Shift+Y] to confirm",
									"高危操作防呆：请按 [Shift+Enter] 或 [Shift+Y] 确认",
								)
								.to_owned(),
							),
						);
					}
				} else if key_match(e, self.key_config.keys.enter)
					|| is_plain_yes
					|| is_shift_yes
					|| is_shift_enter
				{
					self.confirm();
				}

				return Ok(EventState::Consumed);
			}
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

impl ConfirmPopup {
	///
	pub fn new(env: &Environment) -> Self {
		Self {
			target: None,
			visible: false,
			queue: env.queue.clone(),
			theme: env.theme.clone(),
			key_config: env.key_config.clone(),
			last_area: std::cell::Cell::new(Rect::default()),
			buttons: std::cell::Cell::default(),
		}
	}
	///
	pub fn open(&mut self, a: Action) -> Result<()> {
		self.buttons.set((Rect::ZERO, Rect::ZERO));
		self.target = Some(a);
		self.show()?;

		Ok(())
	}
	///
	pub fn confirm(&mut self) {
		if let Some(a) = self.target.take() {
			self.queue.push(InternalEvent::ConfirmedAction(a));
		}

		self.hide();
	}

	#[allow(clippy::too_many_lines)]
	fn get_text(&self) -> (String, String) {
		if let Some(ref a) = self.target {
			return match a {
				Action::Reset(_) => (
					strings::confirm_title_reset(),
					strings::confirm_msg_reset(),
				),
				Action::ResetAll => (
					strings::confirm_title_reset_all(),
					strings::confirm_msg_reset_all(),
				),
				Action::StashDrop(ids) => (
					strings::confirm_title_stashdrop(
						&self.key_config,
						ids.len() > 1,
					),
					strings::confirm_msg_stashdrop(
						&self.key_config,
						ids,
					),
				),
				Action::StashPop(_) => (
					strings::confirm_title_stashpop(&self.key_config),
					strings::confirm_msg_stashpop(&self.key_config),
				),
				Action::StashApply(_) => (
					strings::confirm_title_stashapply(
						&self.key_config,
					),
					strings::confirm_msg_stashapply(&self.key_config),
				),
				Action::ResetHunk(_, _) => (
					strings::confirm_title_reset(),
					strings::confirm_msg_resethunk(&self.key_config),
				),
				Action::ResetLines(_, edit) => (
					strings::confirm_title_reset(),
					strings::confirm_msg_reset_lines(
						edit.rows.iter().filter(|row| row.1).count(),
					),
				),
				Action::DeleteLocalBranch(branch_ref) => (
					strings::confirm_title_delete_branch(
						&self.key_config,
					),
					strings::confirm_msg_delete_branch(
						&self.key_config,
						branch_ref,
					),
				),
				Action::DeleteRemoteBranch(branch_ref) => (
					strings::confirm_title_delete_remote_branch(
						&self.key_config,
					),
					strings::confirm_msg_delete_remote_branch(
						&self.key_config,
						branch_ref,
					),
				),
				Action::MergeBranch(branch, _) => (
					"Merge Branch".to_owned(),
					format!(
						"Merge branch '{branch}' into the current branch?"
					),
				),
				Action::RebaseBranch(branch, _) => (
					"Rebase Branch".to_owned(),
					format!(
						"Rebase the current branch onto '{branch}'? This rewrites local commit history."
					),
				),
				Action::DeleteRemote(remote_name) => (
					strings::confirm_title_delete_remote(
						&self.key_config,
					),
					strings::confirm_msg_delete_remote(
						&self.key_config,
						remote_name,
					),
				),
				Action::DeleteTag(tag_name) => (
					strings::confirm_title_delete_tag(
						&self.key_config,
					),
					strings::confirm_msg_delete_tag(
						&self.key_config,
						tag_name,
					),
				),
				Action::DeleteRemoteTag(_tag_name, remote) => (
					strings::confirm_title_delete_tag_remote(),
					strings::confirm_msg_delete_tag_remote(remote),
				),
				Action::ForcePush(branch, force) => {
					let branch_name = branch.strip_prefix("refs/heads/").unwrap_or(branch);
					if *force {
						(
							strings::confirm_title_force_push(
								&self.key_config,
							),
							strings::confirm_msg_force_push(
								&self.key_config,
								branch_name,
							),
						)
					} else {
						(
							strings::confirm_title_push(),
							strings::confirm_msg_push(branch_name),
						)
					}
				}
				Action::PullMerge { incoming, rebase } => (
					strings::confirm_title_merge(
						&self.key_config,
						*rebase,
					),
					strings::confirm_msg_merge(
						&self.key_config,
						*incoming,
						*rebase,
					),
				),
				Action::AbortMerge => (
					strings::confirm_title_abortmerge(),
					strings::confirm_msg_revertchanges(),
				),
				Action::AbortRebase => (
					strings::confirm_title_abortrebase(),
					strings::confirm_msg_abortrebase(),
				),
				Action::AbortRevert => (
					strings::confirm_title_abortrevert(),
					strings::confirm_msg_revertchanges(),
				),
				Action::UndoCommit(id) => (
					strings::confirm_title_undo_commit(),
					strings::confirm_msg_undo_commit(id),
				),
				Action::PushTags => (
					strings::confirm_title_push_tags(),
					strings::confirm_msg_push_tags(),
				),
				Action::LfsUntrack(pattern) => (
					tr("Remove LFS Rule", "移除 LFS 追踪规则")
						.to_owned(),
					match crate::i18n::current_language() {
						crate::i18n::UiLanguage::En => format!(
							"Stop tracking '{pattern}' with Git LFS in .gitattributes?"
						),
						crate::i18n::UiLanguage::Zh => format!(
							"确定从 .gitattributes 中移除追踪规则 '{pattern}'？"
						),
					},
				),
				Action::LfsPrune => (
					tr("Prune LFS Cache", "清理 LFS 过期缓存")
						.to_owned(),
					tr(
						"Remove old unreferenced Git LFS objects from local cache? Remote copies stay intact.",
						"确定清理本地缓存中已过期且未被引用的 Git LFS 对象？远端对象不会受到影响。",
					)
					.to_owned(),
				),
			};
		}

		(String::new(), String::new())
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::ui::style::Theme;
	use ratatui::{
		buffer::Buffer,
		widgets::{Clear, Widget},
	};

	#[test]
	fn mouse_can_confirm_normal_actions_but_not_high_risk_actions() {
		let env = Environment::test_env();
		let mut popup = ConfirmPopup::new(&env);
		let mut terminal = ratatui::Terminal::new(
			ratatui::backend::TestBackend::new(100, 24),
		)
		.unwrap();
		let click = |x, y| {
			crate::ui::mouse_event(
				MouseEventKind::Down(MouseButton::Left),
				x,
				y,
			)
		};
		popup.open(Action::ForcePush("main".into(), false)).unwrap();
		terminal.draw(|f| popup.draw(f, f.area()).unwrap()).unwrap();
		let (ok, _) = popup.buttons.get();
		popup.event(&click(ok.x + 1, ok.y)).unwrap();
		assert!(matches!(
			env.queue.pop(),
			Some(InternalEvent::ConfirmedAction(Action::ForcePush(
				_,
				false
			)))
		));
		popup.open(Action::ResetAll).unwrap();
		terminal.draw(|f| popup.draw(f, f.area()).unwrap()).unwrap();
		let (ok, cancel) = popup.buttons.get();
		assert!(ok.is_empty());
		popup.event(&click(cancel.right() + 5, cancel.y)).unwrap();
		assert!(popup.is_visible());
		popup.event(&click(cancel.x, cancel.y)).unwrap();
		assert!(!popup.is_visible());
		assert!(env.queue.pop().is_none());
	}

	#[test]
	fn confirm_distinguishes_severity_and_accepts_y_n() {
		let env = Environment::test_env();
		let mut popup = ConfirmPopup::new(&env);

		// Normal push is non-destructive; 'n' cancels cleanly.
		popup
			.open(Action::ForcePush("refs/heads/main".into(), false))
			.unwrap();
		assert!(!ConfirmPopup::is_destructive(
			popup.target.as_ref().unwrap()
		));
		popup
			.event(&Event::Key(crossterm::event::KeyEvent::new(
				KeyCode::Char('n'),
				KeyModifiers::NONE,
			)))
			.unwrap();
		assert!(!popup.is_visible());
		assert!(env.queue.pop().is_none());

		// Force push is Tier-2 destructive: plain 'y' and plain Enter must NOT
		// confirm; Shift+Y or Shift+Enter confirms intentionally.
		popup
			.open(Action::ForcePush("refs/heads/main".into(), true))
			.unwrap();
		assert!(ConfirmPopup::is_destructive(
			popup.target.as_ref().unwrap()
		));
		popup
			.event(&Event::Key(crossterm::event::KeyEvent::new(
				KeyCode::Char('y'),
				KeyModifiers::NONE,
			)))
			.unwrap();
		assert!(popup.is_visible());
		assert!(matches!(
			env.queue.pop(),
			Some(InternalEvent::ShowWarningToast(_))
		));

		popup
			.event(&Event::Key(crossterm::event::KeyEvent::new(
				KeyCode::Char('Y'),
				KeyModifiers::SHIFT,
			)))
			.unwrap();
		assert!(!popup.is_visible());
		assert!(matches!(
			env.queue.pop(),
			Some(InternalEvent::ConfirmedAction(Action::ForcePush(
				_,
				true
			)))
		));
	}

	#[test]
	fn copy_key_does_not_confirm_destructive_action() {
		let mut env = Environment::test_env();
		let mut custom_keys = (*env.key_config).clone();
		custom_keys.keys.copy = crate::keys::GituiKeyEvent::new(
			KeyCode::Char('c'),
			KeyModifiers::empty(),
		);
		env.key_config = std::rc::Rc::new(custom_keys);
		let mut popup = ConfirmPopup::new(&env);
		popup.open(Action::ResetAll).unwrap();
		popup
			.event(&Event::Key((&env.key_config.keys.copy).into()))
			.unwrap();
		assert!(popup.is_visible());
		assert!(env.queue.pop().is_none());
	}

	#[test]
	fn reset_all_can_be_cancelled_or_confirmed() {
		let env = Environment::test_env();
		let mut popup = ConfirmPopup::new(&env);
		popup.open(Action::ResetAll).unwrap();
		let (title, message) = popup.get_text();
		assert_eq!(title, "Reset All");
		assert!(message.contains("untracked files"));
		assert!(message.contains("Staged changes stay"));
		let mut terminal = ratatui::Terminal::new(
			ratatui::backend::TestBackend::new(80, 24),
		)
		.unwrap();
		terminal
			.draw(|frame| popup.draw(frame, frame.area()).unwrap())
			.unwrap();
		let rendered: String = terminal
			.backend()
			.buffer()
			.content
			.iter()
			.flat_map(|cell| cell.symbol().chars())
			.filter(|ch| ch.is_ascii() && !ch.is_whitespace())
			.collect();
		let message: String = message
			.chars()
			.filter(|ch| !ch.is_whitespace())
			.collect();
		assert!(rendered.contains(&message), "{rendered}");
		popup
			.event(&Event::Key(
				(&env.key_config.keys.exit_popup).into(),
			))
			.unwrap();
		assert!(!popup.is_visible());
		assert!(env.queue.pop().is_none());

		// Plain Enter on ResetAll (Tier-2) must stay open and warn instead of destroying.
		popup.open(Action::ResetAll).unwrap();
		popup
			.event(&Event::Key((&env.key_config.keys.enter).into()))
			.unwrap();
		assert!(popup.is_visible());
		assert!(matches!(
			env.queue.pop(),
			Some(InternalEvent::ShowWarningToast(_))
		));

		// Shift+Enter confirms intentionally.
		popup
			.event(&Event::Key(crossterm::event::KeyEvent::new(
				KeyCode::Enter,
				KeyModifiers::SHIFT,
			)))
			.unwrap();
		assert!(!popup.is_visible());
		assert!(matches!(
			env.queue.pop(),
			Some(InternalEvent::ConfirmedAction(Action::ResetAll))
		));
	}

	/// Simulate the real failure mode: a wide (CJK) grapheme sits just
	/// outside the popup area (in the diff background). Without clearing a
	/// 1-cell margin, that grapheme visually overflows into the popup's
	/// left border cell. With the margin clear, the border is preserved.
	#[test]
	fn popup_left_border_survives_adjacent_wide_char() {
		let theme = Theme::default();
		let mut buf = Buffer::empty(Rect::new(0, 0, 30, 7));

		// Fill the row y=3 (popup's middle row) with CJK chars, including
		// the cell immediately left of the popup area.
		for x in 0..30 {
			buf[(x, 3)].set_symbol("中");
		}

		// Popup area: x=10..20, y=2..5 (width 10, height 3)
		let area = Rect::new(10, 2, 10, 3);

		// Clear a 1-cell margin around the popup (mirrors draw()).
		let clear_area = Rect::new(
			area.x.saturating_sub(1),
			area.y.saturating_sub(1),
			area.width.saturating_add(2),
			area.height.saturating_add(2),
		);
		Clear.render(clear_area, &mut buf);

		// Render the popup block + text.
		let txt =
			Text::styled("confirm reset hunk?", theme.text_danger());
		super::render_popup(
			&mut buf, area, "Reset", txt, &theme, true, true,
		);

		// The left border cell at (10, 3) must be a vertical border
		// glyph, not a CJK char that overflowed from (9, 3).
		assert_eq!(
			buf[(10, 3)].symbol(),
			"│",
			"left border must not be stomped by adjacent CJK"
		);
		// Also check the cell just outside (9, 3) was cleared so the
		// CJK char there cannot visually extend into the border.
		assert_eq!(
			buf[(9, 3)].symbol(),
			" ",
			"cell adjacent to popup must be cleared"
		);
	}
}
