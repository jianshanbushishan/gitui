use crate::{
	app::Environment,
	components::{
		visibility_blocking, CommandBlocking, CommandInfo, Component,
		DrawableComponent, EventState,
	},
	i18n::{current_language, tr, UiLanguage},
	keys::{key_match, SharedKeyConfig},
	queue::{InternalEvent, Queue},
	strings,
	ui::{self, style::SharedTheme},
};
use anyhow::Result;
use crossterm::event::{Event, KeyCode};
use ratatui::{
	layout::Rect,
	text::Span,
	widgets::{Block, BorderType, Borders, Paragraph},
	Frame,
};

pub struct GotoLinePopup {
	visible: bool,
	input: String,
	line_number: usize,
	key_config: SharedKeyConfig,
	queue: Queue,
	theme: SharedTheme,
	invalid_input: bool,
	max_line: usize,
}

impl GotoLinePopup {
	pub fn new(env: &Environment) -> Self {
		Self {
			visible: false,
			input: String::new(),
			key_config: env.key_config.clone(),
			queue: env.queue.clone(),
			theme: env.theme.clone(),
			invalid_input: false,
			max_line: 0,
			line_number: 1,
		}
	}

	pub fn open(&mut self, max_line: usize) {
		self.visible = true;
		self.max_line = max_line.max(1);
		self.input.clear();
		self.invalid_input = false;
		self.line_number = 1;
	}

	/// Parse a 1-based line expression:
	/// - `1..=max_line` maps directly to that 1-based line
	/// - `-1..=-max_line` counts backward from the end (`-1` = `max_line`)
	/// - `0` or out-of-range values return `None`
	fn resolve_input(input: &str, max_line: usize) -> Option<usize> {
		let parsed = input.parse::<isize>().ok()?;
		if parsed == 0 {
			return None;
		}
		let abs = parsed.unsigned_abs();
		if abs > max_line {
			return None;
		}
		if parsed > 0 {
			Some(abs)
		} else {
			Some(max_line + 1 - abs)
		}
	}

	fn validate_input(&mut self) {
		if self.input.is_empty() {
			self.invalid_input = false;
			return;
		}
		match Self::resolve_input(&self.input, self.max_line) {
			Some(line) => {
				self.invalid_input = false;
				self.line_number = line;
			}
			None => {
				self.invalid_input = true;
			}
		}
	}
}

impl Component for GotoLinePopup {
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
					strings::commands::goto_line(&self.key_config),
					!self.invalid_input && !self.input.is_empty(),
					true,
				)
				.order(1),
			);
		}

		visibility_blocking(self)
	}

	fn is_visible(&self) -> bool {
		self.visible
	}

	fn is_input_mode(&self) -> bool {
		self.is_visible()
	}

	fn event(&mut self, event: &Event) -> Result<EventState> {
		if self.is_visible() {
			if let Event::Key(key) = event {
				if key_match(key, self.key_config.keys.exit_popup) {
					self.visible = false;
					self.input.clear();
					self.invalid_input = false;
					return Ok(EventState::Consumed);
				} else if let KeyCode::Char(c) = key.code {
					if c.is_ascii_digit()
						|| (c == '-' && self.input.is_empty())
					{
						self.input.push(c);
					}
				} else if key.code == KeyCode::Backspace {
					self.input.pop();
				} else if key_match(key, self.key_config.keys.enter) {
					self.validate_input();
					self.visible = false;
					if self.invalid_input {
						let max = self.max_line;
						let msg = match current_language() {
							UiLanguage::En => format!(
								"Invalid line number: enter 1..={max} or -1..=-{max} (-1 is the last line)."
							),
							UiLanguage::Zh => format!(
								"无效行号：请输入 1..={max} 或 -1..=-{max}（-1 表示最后一行）。"
							),
						};
						self.queue
							.push(InternalEvent::ShowErrorMsg(msg));
					} else if !self.input.is_empty() {
						self.queue.push(InternalEvent::GotoLine(
							self.line_number,
						));
					}
					self.input.clear();
					self.invalid_input = false;
					return Ok(EventState::Consumed);
				}
			} else if let Event::Paste(pasted) = event {
				for ch in pasted.chars() {
					if ch.is_ascii_digit()
						|| (ch == '-' && self.input.is_empty())
					{
						self.input.push(ch);
					}
				}
			}
			self.validate_input();
			return Ok(EventState::Consumed);
		}
		Ok(EventState::NotConsumed)
	}
}

impl DrawableComponent for GotoLinePopup {
	fn draw(&self, f: &mut Frame, area: Rect) -> Result<()> {
		if self.is_visible() {
			let style = if self.invalid_input {
				self.theme.text_danger()
			} else {
				self.theme.text(true, false)
			};
			let title = format!(
				" {} (1..={}) ",
				tr("Go to line", "跳转到行"),
				self.max_line
			);
			let display = if self.input.is_empty() {
				Span::styled(
					tr("e.g. 42 or -1", "如 42 或 -1"),
					self.theme.text(false, false),
				)
			} else {
				Span::styled(self.input.as_str(), style)
			};
			let input = Paragraph::new(display).block(
				Block::default()
					.borders(Borders::ALL)
					.border_type(BorderType::Rounded)
					.border_style(if self.invalid_input {
						self.theme.text_danger()
					} else {
						self.theme.block(true)
					})
					.title(Span::styled(title, self.theme.title(true))),
			);

			let width = 34_u16.min(area.width.saturating_sub(2));
			let input_area =
				ui::centered_rect_absolute(width, 3, area);
			ui::clear_popup_area(f, input_area);
			f.render_widget(input, input_area);
		}

		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crossterm::event::{KeyEvent, KeyModifiers};

	#[test]
	fn input_mode_follows_popup_visibility() {
		let env = Environment::test_env();
		let mut popup = GotoLinePopup::new(&env);

		assert!(!popup.is_input_mode());
		popup.open(10);
		assert!(popup.is_input_mode());

		popup.visible = false;
		assert!(!popup.is_input_mode());
	}

	#[test]
	fn resolves_positive_and_negative_1based_lines() {
		assert_eq!(GotoLinePopup::resolve_input("1", 10), Some(1));
		assert_eq!(GotoLinePopup::resolve_input("10", 10), Some(10));
		assert_eq!(GotoLinePopup::resolve_input("-1", 10), Some(10));
		assert_eq!(GotoLinePopup::resolve_input("-10", 10), Some(1));
		assert_eq!(GotoLinePopup::resolve_input("0", 10), None);
		assert_eq!(GotoLinePopup::resolve_input("11", 10), None);
		assert_eq!(GotoLinePopup::resolve_input("-11", 10), None);
		assert_eq!(GotoLinePopup::resolve_input("-", 10), None);
	}

	#[test]
	fn enter_emits_goto_line_event() {
		let env = Environment::test_env();
		let mut popup = GotoLinePopup::new(&env);
		popup.open(50);

		for c in ['-', '1'] {
			popup
				.event(&Event::Key(KeyEvent::new(
					KeyCode::Char(c),
					KeyModifiers::NONE,
				)))
				.unwrap();
		}
		popup
			.event(&Event::Key(KeyEvent::new(
				KeyCode::Enter,
				KeyModifiers::NONE,
			)))
			.unwrap();

		assert!(!popup.is_visible());
		assert!(matches!(
			env.queue.pop(),
			Some(InternalEvent::GotoLine(50))
		));
	}
}
