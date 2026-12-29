use crate::{
	components::{format_command_spans, CommandInfo, CommandText},
	i18n::tr,
	keys::SharedKeyConfig,
	strings,
	ui::style::SharedTheme,
};
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
	layout::{Position, Rect},
	text::{Line, Span},
	Frame,
};
use std::cell::Cell;
use unicode_width::UnicodeWidthStr;

/// Elevated primary call-to-action pill rendered at the left edge of the
/// bottom command bar to highlight the single highest-value next step.
#[derive(Clone, PartialEq, Eq)]
pub struct PrimaryCta {
	command: CommandText,
	label: String,
	is_danger: bool,
}

impl PrimaryCta {
	pub fn new(
		command: CommandText,
		mut label: String,
		is_danger: bool,
	) -> Self {
		if let Some(key) = command.split_label_key().1 {
			label.push(' ');
			label.push_str(key);
		}
		Self {
			command,
			label,
			is_danger,
		}
	}
}

enum DrawListEntry {
	LineBreak,
	Splitter,
	Command(CommandText),
}

/// helper to be used while drawing
pub struct CommandBar {
	draw_list: Vec<DrawListEntry>,
	rendered_lines: Vec<Line<'static>>,
	more_width: u16,
	more_line: Line<'static>,
	less_line: Line<'static>,
	cmd_infos: Vec<CommandInfo>,
	primary_cta: Option<PrimaryCta>,
	loading_hint: Option<String>,
	theme: SharedTheme,
	key_config: SharedKeyConfig,
	lines: u16,
	width: u16,
	expandable: bool,
	expanded: bool,
	more_rect: Cell<Option<Rect>>,
}

impl CommandBar {
	pub fn new(
		theme: SharedTheme,
		key_config: SharedKeyConfig,
	) -> Self {
		let mut bar = Self {
			draw_list: Vec::new(),
			rendered_lines: Vec::new(),
			more_width: 9,
			more_line: Line::default(),
			less_line: Line::default(),
			cmd_infos: Vec::new(),
			primary_cta: None,
			loading_hint: None,
			theme,
			key_config,
			lines: 0,
			width: 0,
			expandable: false,
			expanded: false,
			more_rect: Cell::new(None),
		};
		bar.refresh_locale();
		bar
	}

	pub fn refresh_locale(&mut self) {
		let hint = self
			.key_config
			.get_hint(self.key_config.keys.cmd_bar_toggle);
		let more_label = tr("more", "更多");
		let less_label = tr("less", "收起");
		let more_w = more_label.width().max(less_label.width())
			+ hint.width()
			+ 4;
		self.more_width = u16::try_from(more_w).unwrap_or(9);
		self.more_line = Line::from(format_command_spans(
			more_label,
			&hint,
			self.theme.commandbar_label(),
			self.theme.commandbar_key(),
		));
		self.less_line = Line::from(format_command_spans(
			less_label,
			&hint,
			self.theme.commandbar_label(),
			self.theme.commandbar_key(),
		));
		if self.width > 0 {
			self.refresh_list(self.width);
		} else {
			self.rebuild_rendered_lines();
		}
	}

	pub fn refresh_theme(&mut self) {
		self.refresh_locale();
	}

	fn cta_display_text(cta: &PrimaryCta) -> String {
		format!(" {} ", cta.label)
	}

	pub fn set_loading_hint(&mut self, hint: Option<String>) {
		if self.loading_hint != hint {
			self.loading_hint = hint;
			self.refresh_list(self.width);
		}
	}

	pub fn refresh_width(&mut self, width: u16) {
		if width != self.width {
			self.refresh_list(width);
			self.width = width;
		}
	}

	fn leading_cta_width(&self) -> usize {
		self.primary_cta.as_ref().map_or(0, |cta| {
			Self::cta_display_text(cta).width()
		})
	}

	fn is_multiline(&self, width: u16) -> bool {
		let splitter_w = UnicodeWidthStr::width(
			strings::cmd_splitter(&self.key_config).as_str(),
		);
		let mut line_width = self.leading_cta_width();
		for c in &self.cmd_infos {
			let entry_w =
				UnicodeWidthStr::width(c.text.name.as_str());
			let needed = if line_width > 0 {
				line_width + splitter_w + entry_w
			} else {
				entry_w
			};

			if needed > width as usize {
				return true;
			}

			line_width = needed;
		}

		false
	}

	fn refresh_list(&mut self, width: u16) {
		self.draw_list.clear();

		let more_width = self.more_width;
		let width = if self.is_multiline(width) {
			width.saturating_sub(more_width)
		} else {
			width
		};

		let splitter_w = UnicodeWidthStr::width(
			strings::cmd_splitter(&self.key_config).as_str(),
		);
		let mut line_width = self.leading_cta_width();
		let mut lines = 1_u16;

		for c in &self.cmd_infos {
			let entry_w =
				UnicodeWidthStr::width(c.text.name.as_str());
			let needed = if line_width > 0 {
				line_width + splitter_w + entry_w
			} else {
				entry_w
			};

			if needed > width as usize && line_width > 0 {
				self.draw_list.push(DrawListEntry::LineBreak);
				line_width = entry_w;
				lines += 1;
			} else {
				if line_width > 0 {
					self.draw_list.push(DrawListEntry::Splitter);
				}
				line_width = needed;
			}

			self.draw_list
				.push(DrawListEntry::Command(c.text.clone()));
		}

		self.expandable = lines > 1;
		self.lines = lines;
		self.rebuild_rendered_lines();
	}

	fn rebuild_rendered_lines(&mut self) {
		self.rendered_lines.clear();

		if self.cmd_infos.is_empty() && self.primary_cta.is_none() {
			if let Some(hint) = &self.loading_hint {
				self.rendered_lines.push(Line::from(vec![
					Span::styled(
						format!("⠋ {hint}"),
						self.theme.toast_info(),
					),
				]));
			}
			return;
		}

		let splitter = Span::styled(
			strings::cmd_splitter(&self.key_config),
			self.theme.commandbar_splitter(),
		);
		let label_style = self.theme.commandbar_label();
		let key_style = self.theme.commandbar_key();

		for (line_idx, c_arr) in self
			.draw_list
			.split(|c| matches!(c, DrawListEntry::LineBreak))
			.enumerate()
		{
			let mut spans: Vec<Span<'static>> = Vec::new();
			if line_idx == 0 {
				if let Some(cta) = &self.primary_cta {
					let cta_style = if cta.is_danger {
						self.theme.danger_header()
					} else {
						self.theme.primary_cta()
					};
					spans.push(Span::styled(
						Self::cta_display_text(cta),
						cta_style,
					));
				}
			}
			for c in c_arr {
				match c {
					DrawListEntry::Command(cmd) => {
						cmd.push_styled_spans(
							&mut spans,
							label_style,
							key_style,
						);
					}
					DrawListEntry::LineBreak => {}
					DrawListEntry::Splitter => {
						spans.push(splitter.clone());
					}
				}
			}
			self.rendered_lines.push(Line::from(spans));
		}
	}

	pub fn set_cmds(
		&mut self,
		cmds: Vec<CommandInfo>,
		cta: Option<PrimaryCta>,
	) {
		// Promote only commands enabled in the current view, even if their
		// ordinary shortcut is hidden (e.g. compare marked commits).
		let cta = cta.filter(|primary| {
			cmds.iter().any(|c| {
				c.text == primary.command && c.enabled && c.available
			})
		});
		let mut filtered = cmds
			.into_iter()
			.filter(CommandInfo::show_in_quickbar)
			.collect::<Vec<_>>();
		filtered.sort_by_key(|e| e.order);
		// deduplicate by visible label, keeping the first (lowest
		// order) occurrence so distinct components can't push the
		// same shortcut twice (e.g. two "Close [esc]").
		let mut seen: std::collections::HashSet<String> =
			std::collections::HashSet::with_capacity(filtered.len());
		filtered.retain(|e| {
			cta.as_ref().is_none_or(|p| p.command != e.text)
				&& seen.insert(e.text.name.clone())
		});

		let unchanged = self.primary_cta == cta
			&& self.cmd_infos.len() == filtered.len()
			&& self
				.cmd_infos
				.iter()
				.zip(filtered.iter())
				.all(|(a, b)| a.text.name == b.text.name);
		if unchanged {
			return;
		}
		self.primary_cta = cta;
		self.cmd_infos = filtered;
		self.refresh_list(self.width);
	}

	pub const fn height(&self) -> u16 {
		if self.expandable && self.expanded {
			self.lines
		} else {
			1_u16
		}
	}

	pub const fn toggle_more(&mut self) {
		if self.expandable {
			self.expanded = !self.expanded;
		}
	}

	pub const fn handle_mouse(&mut self, mouse: MouseEvent) -> bool {
		if !self.expandable {
			return false;
		}
		if matches!(
			mouse.kind,
			MouseEventKind::Down(MouseButton::Left)
		) {
			if let Some(rect) = self.more_rect.get() {
				if rect.contains(Position::new(mouse.column, mouse.row))
				{
					self.toggle_more();
					return true;
				}
			}
		}
		false
	}

	pub fn draw(&self, f: &mut Frame, r: Rect) {
		let more_width = self.more_width;
		if r.width < more_width {
			self.more_rect.set(None);
			return;
		}

		crate::ui::render_lines(
			f.buffer_mut(),
			r,
			&self.rendered_lines,
		);

		if self.expandable {
			let more_r = Rect::new(
				r.x.saturating_add(r.width.saturating_sub(more_width)),
				r.y + r.height.saturating_sub(1),
				more_width.min(r.width),
				1.min(r.height),
			);
			self.more_rect.set(Some(more_r));

			let line = if self.expanded {
				&self.less_line
			} else {
				&self.more_line
			};
			let line_w = u16::try_from(line.width())
				.unwrap_or(more_r.width)
				.min(more_r.width);
			let right_r = Rect::new(
				more_r.x.saturating_add(
					more_r.width.saturating_sub(line_w),
				),
				more_r.y,
				line_w,
				more_r.height,
			);
			crate::ui::render_lines(
				f.buffer_mut(),
				right_r,
				std::iter::once(line),
			);
		} else {
			self.more_rect.set(None);
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::app::Environment;

	#[test]
	fn promote_only_enabled_commands_without_duplicating_them() {
		let env = Environment::test_env();
		let mut bar =
			CommandBar::new(env.theme, env.key_config.clone());
		bar.refresh_width(100);
		let push = strings::commands::status_push(&env.key_config);
		let force =
			strings::commands::status_force_push(&env.key_config);
		for (enabled, available) in
			[(true, true), (false, true), (true, false)]
		{
			bar.set_cmds(
				vec![
					CommandInfo::new(
						push.clone(),
						enabled,
						available,
					),
					CommandInfo::new(force.clone(), true, true),
				],
				Some(PrimaryCta::new(
					push.clone(),
					"Push 3".into(),
					false,
				)),
			);
			assert_eq!(
				bar.primary_cta.is_some(),
				enabled && available
			);
			assert_eq!(bar.cmd_infos.len(), 1);
			assert!(bar.cmd_infos[0].text == force);
		}
	}
}
