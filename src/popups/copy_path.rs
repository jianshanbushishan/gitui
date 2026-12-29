mod content;

use super::choice::{ChoiceEvent, ChoiceLayout};
use crate::components::{
	visibility_blocking, CommandBlocking, CommandInfo, Component,
	DrawableComponent, EventState,
};
use crate::{
	app::Environment,
	keys::{key_match, SharedKeyConfig},
	queue::{InternalEvent, Queue},
	strings,
	ui::{self, style::SharedTheme},
	AsyncAppNotification,
};
use anyhow::Result;
pub use content::{CopyFileContent, CopySource};
use crossbeam_channel::Sender;
use crossterm::event::{Event, MouseEventKind};
use ratatui::{
	layout::Rect,
	text::{Line, Span},
	widgets::{Block, Borders},
	Frame,
};
use std::{cell::Cell, path::Path};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CopyPathType {
	Relative,
	Absolute,
	Filename,
	Basename,
	Extension,
	Content,
}

impl CopyPathType {
	const LABEL: &'static str = "  Relative:   ";
	const ABSOLUTE_LABEL: &'static str = "  Absolute:   ";
	const FILENAME_LABEL: &'static str = "  Filename:   ";
	const BASENAME_LABEL: &'static str = "  Basename:   ";
	const EXTENSION_LABEL: &'static str = "  Extension:  ";
	const CONTENT_LABEL: &'static str = "  Content:    ";

	pub const fn label(self) -> &'static str {
		match self {
			Self::Relative => Self::LABEL,
			Self::Absolute => Self::ABSOLUTE_LABEL,
			Self::Filename => Self::FILENAME_LABEL,
			Self::Basename => Self::BASENAME_LABEL,
			Self::Extension => Self::EXTENSION_LABEL,
			Self::Content => Self::CONTENT_LABEL,
		}
	}
}

const TYPES: [CopyPathType; 6] = [
	CopyPathType::Relative,
	CopyPathType::Absolute,
	CopyPathType::Filename,
	CopyPathType::Basename,
	CopyPathType::Extension,
	CopyPathType::Content,
];

pub struct CopyPathPopup {
	visible: bool,
	kind: CopyPathType,
	layout: Cell<Option<ChoiceLayout>>,
	relative_path: String,
	absolute_path: String,
	filename: String,
	basename: String,
	extension: String,
	content: Option<CopySource>,
	sender: Sender<AsyncAppNotification>,
	queue: Queue,
	theme: SharedTheme,
	key_config: SharedKeyConfig,
}

impl CopyPathPopup {
	pub fn new(env: &Environment) -> Self {
		Self {
			visible: false,
			kind: CopyPathType::Relative,
			layout: Cell::new(None),
			relative_path: String::new(),
			absolute_path: String::new(),
			filename: String::new(),
			basename: String::new(),
			extension: String::new(),
			content: None,
			sender: env.sender_app.clone(),
			queue: env.queue.clone(),
			theme: env.theme.clone(),
			key_config: env.key_config.clone(),
		}
	}

	pub fn open(
		&mut self,
		relative_path: String,
		absolute_path: String,
		content: Option<CopySource>,
	) -> Result<()> {
		self.relative_path = relative_path;
		self.absolute_path = absolute_path;
		self.content = content;

		let p = Path::new(&self.relative_path);
		self.filename = p
			.file_name()
			.map(|f| f.to_string_lossy().into_owned())
			.unwrap_or_default();
		self.basename = p
			.file_stem()
			.map(|f| f.to_string_lossy().into_owned())
			.unwrap_or_default();
		self.extension = p
			.extension()
			.map(|f| f.to_string_lossy().into_owned())
			.unwrap_or_default();

		self.kind = CopyPathType::Relative;
		self.layout.set(None);
		self.show()
	}

	fn value(&self, kind: CopyPathType) -> &str {
		match kind {
			CopyPathType::Relative => &self.relative_path,
			CopyPathType::Absolute => &self.absolute_path,
			CopyPathType::Filename => &self.filename,
			CopyPathType::Basename => &self.basename,
			CopyPathType::Extension => &self.extension,
			CopyPathType::Content => {
				crate::i18n::tr("(read on copy)", "（复制时读取）")
			}
		}
	}

	fn available_types(&self) -> &'static [CopyPathType] {
		if self.content.is_some() {
			&TYPES
		} else {
			&TYPES[..TYPES.len() - 1]
		}
	}

	fn selected(&self) -> usize {
		self.available_types()
			.iter()
			.position(|kind| *kind == self.kind)
			.unwrap_or_default()
	}

	fn next_kind(&mut self) {
		let types = self.available_types();
		self.kind = types[(self.selected() + 1) % types.len()];
	}

	fn previous_kind(&mut self) {
		let types = self.available_types();
		self.kind =
			types[(self.selected() + types.len() - 1) % types.len()];
	}

	fn copy_selected(&mut self) {
		if self.kind == CopyPathType::Content {
			if let Some(source) = self.content.take() {
				self.queue.push(InternalEvent::CopyFileContent(
					CopyFileContent::new(
						source,
						self.filename.clone(),
						self.sender.clone(),
					),
				));
			}
			self.hide();
			return;
		}
		let copy_res =
			crate::clipboard::copy_string(self.value(self.kind));
		if copy_res.is_err() {
			self.queue.push(InternalEvent::ShowErrorMsg(
				strings::popup_fail_copy().to_string(),
			));
		} else {
			self.queue.push(InternalEvent::ShowInfoLabeledMsg(
				strings::popup_success_copy().to_string(),
				strings::copy_success(self.value(self.kind)),
			));
		}
		self.hide();
	}

	fn get_text(&self) -> Vec<Line<'_>> {
		let types = self.available_types();
		let mut lines = Vec::with_capacity(types.len());

		for &kind in types {
			let selected = self.kind == kind;
			let style = if selected {
				self.theme.text(true, true)
			} else {
				self.theme.text(true, false)
			};
			let prefix = if selected { "> " } else { "  " };

			lines.push(Line::from(vec![
				Span::styled(prefix, style),
				Span::styled(kind.label(), style),
				Span::styled(self.value(kind), style),
			]));
		}

		lines
	}
}

impl DrawableComponent for CopyPathPopup {
	fn draw(&self, f: &mut Frame, _area: Rect) -> Result<()> {
		if self.is_visible() {
			let area = ui::responsive_popup_rect(
				70,
				30,
				ui::Size::new(40, 8),
				ui::Size::new(84, 8),
				f.area(),
			);

			ui::clear_popup_area(f, area);
			let block = Block::default()
				.borders(Borders::ALL)
				.border_type(ratatui::widgets::BorderType::Rounded)
				.title(Span::styled(
					strings::popup_title_copy_path(),
					self.theme.title(true),
				))
				.border_style(self.theme.block(true));
			self.layout.set(Some(ChoiceLayout::draw(
				f,
				area,
				block,
				&self.get_text(),
				0,
				self.selected(),
				None,
			)));
		}

		Ok(())
	}
}

impl Component for CopyPathPopup {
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
					strings::commands::copy_path_confirm(
						&self.key_config,
					),
					true,
					true,
				)
				.order(1),
			);
			out.push(
				CommandInfo::new(
					strings::commands::copy_path_type(
						&self.key_config,
					),
					true,
					true,
				)
				.order(1),
			);
		}

		visibility_blocking(self)
	}

	fn event(&mut self, event: &Event) -> Result<EventState> {
		if self.is_visible() {
			if matches!(event, Event::Resize(..)) {
				self.layout.set(None);
			}
			if let Event::Mouse(mouse) = event {
				match self.layout.get().and_then(|layout| {
					layout.hit(*mouse, self.selected())
				}) {
					Some(ChoiceEvent::Select(index)) => {
						self.kind = self.available_types()[index];
						if matches!(
							mouse.kind,
							MouseEventKind::Down(_)
						) {
							self.copy_selected();
						}
					}
					Some(ChoiceEvent::Cancel) => self.hide(),
					_ => {}
				}
			}
			if let Event::Key(key) = &event {
				if key_match(key, self.key_config.keys.exit_popup) {
					self.hide();
				} else if key_match(
					key,
					self.key_config.keys.move_down,
				) || key_match(
					key,
					self.key_config.keys.popup_down,
				) {
					self.next_kind();
				} else if key_match(key, self.key_config.keys.move_up)
					|| key_match(key, self.key_config.keys.popup_up)
				{
					self.previous_kind();
				} else if key_match(key, self.key_config.keys.enter) {
					self.copy_selected();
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
		self.content = None;
	}

	fn show(&mut self) -> Result<()> {
		self.visible = true;
		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{app::Environment, ui::mouse_event as mouse};
	use crossterm::event::MouseButton;
	use ratatui::{backend::TestBackend, Terminal};

	#[test]
	fn only_confirming_content_schedules_a_file_read() {
		let mut env = Environment::test_env();
		let (sender, events) = crossbeam_channel::unbounded();
		env.sender_app = sender;
		let mut popup = CopyPathPopup::new(&env);
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("missing.txt");
		popup
			.open(
				"missing.txt".into(),
				path.to_string_lossy().into_owned(),
				Some(CopySource::Worktree(path)),
			)
			.unwrap();
		popup.previous_kind();
		assert!(popup.kind == CopyPathType::Content);
		assert!(env.queue.pop().is_none());
		assert!(events.is_empty());
		popup.copy_selected();
		assert!(!popup.is_visible());
		let Some(InternalEvent::CopyFileContent(request)) =
			env.queue.pop()
		else {
			panic!("expected a deferred content read");
		};
		assert!(!request.finish(&env.queue));
		request.start();
		assert_eq!(
			events
				.recv_timeout(std::time::Duration::from_secs(10))
				.unwrap(),
			AsyncAppNotification::CopyFileContent,
		);
		assert!(request.finish(&env.queue));
		assert!(!request.finish(&env.queue));
		assert!(
			matches!(env.queue.pop(), Some(InternalEvent::ShowErrorMsg(message)) if message.contains("missing.txt"))
		);
	}

	#[test]
	fn only_available_copy_rows_are_interactive() {
		let env = Environment::test_env();
		let mut popup = CopyPathPopup::new(&env);
		popup
			.open("file.rs".into(), "/test/file.rs".into(), None)
			.unwrap();
		let mut terminal =
			Terminal::new(TestBackend::new(80, 10)).unwrap();
		terminal.draw(|f| popup.draw(f, f.area()).unwrap()).unwrap();
		let click = MouseEventKind::Down(MouseButton::Left);
		popup.event(&mouse(click, 15, 7)).unwrap();
		assert!(popup.is_visible());
		popup
			.event(&mouse(MouseEventKind::ScrollDown, 15, 2))
			.unwrap();
		assert!(popup.kind == CopyPathType::Absolute);
		// Check the mapping without writing the machine's clipboard.
		let layout = popup.layout.get().unwrap();
		let Event::Mouse(press) = mouse(click, 15, 4) else {
			unreachable!()
		};
		assert!(matches!(
			layout.hit(press, 1),
			Some(ChoiceEvent::Select(2))
		));
		popup.event(&mouse(click, 0, 0)).unwrap();
		assert!(!popup.is_visible());
		assert!(env.queue.pop().is_none());
	}
}
