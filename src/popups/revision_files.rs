use crate::components::{
	visibility_blocking, CommandBlocking, CommandInfo, Component,
	DrawableComponent, EventState, RevisionFilesComponent,
};
use crate::{
	app::Environment,
	keys::{key_match, SharedKeyConfig},
	queue::{InternalEvent, Queue, StackablePopupOpen},
	strings::{self},
	AsyncNotification,
};
use anyhow::Result;
use asyncgit::sync::CommitId;
use crossterm::event::{Event, MouseButton, MouseEventKind};
use ratatui::{layout::Rect, widgets::Clear, Frame};
use std::path::Path;

#[derive(Clone, Debug)]
pub struct FileTreeOpen {
	pub commit_id: CommitId,
}

impl FileTreeOpen {
	pub const fn new(commit_id: CommitId) -> Self {
		Self { commit_id }
	}
}

pub struct RevisionFilesPopup {
	open_request: Option<FileTreeOpen>,
	visible: bool,
	key_config: SharedKeyConfig,
	files: RevisionFilesComponent,
	queue: Queue,
}

impl RevisionFilesPopup {
	///
	pub fn new(env: &Environment) -> Self {
		Self {
			files: RevisionFilesComponent::new(env, None),
			visible: false,
			key_config: env.key_config.clone(),
			open_request: None,
			queue: env.queue.clone(),
		}
	}

	///
	pub fn open(&mut self, request: FileTreeOpen) -> Result<()> {
		self.files.set_commit(request.commit_id)?;
		self.open_request = Some(request);
		self.show()?;

		Ok(())
	}

	///
	pub fn update(&mut self, ev: AsyncNotification) {
		self.files.update(ev);
	}

	///
	pub fn any_work_pending(&self) -> bool {
		self.files.any_work_pending()
	}

	pub fn file_finder_update(&mut self, file: &Path) {
		self.files.find_file(file);
	}

	/// Forward a content-search selection (query + line) to the preview.
	pub fn content_search_selected(
		&mut self,
		query: &str,
		line: usize,
		matching_lines: &[usize],
	) {
		self.files.content_search_selected(
			query,
			line,
			matching_lines,
		);
	}

	pub fn goto_line(&self, line: usize) {
		self.files.goto_line(line);
	}

	pub fn refresh_theme(&mut self) {
		self.files.refresh_theme();
	}

	fn hide_stacked(&mut self, stack: bool) {
		self.hide();

		if stack {
			if let Some(revision) = self.files.revision() {
				self.queue.push(InternalEvent::PopupStackPush(
					StackablePopupOpen::FileTree(FileTreeOpen {
						commit_id: revision.id,
					}),
				));
			}
		} else {
			self.queue.push(InternalEvent::PopupStackPop);
		}
	}
}

impl DrawableComponent for RevisionFilesPopup {
	fn draw(&self, f: &mut Frame, area: Rect) -> Result<()> {
		if self.is_visible() {
			f.render_widget(Clear, area);

			self.files.draw(f, area)?;
		}

		Ok(())
	}
}

impl Component for RevisionFilesPopup {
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

			self.files.commands(out, force_all);
		}

		visibility_blocking(self)
	}

	fn event(
		&mut self,
		event: &crossterm::event::Event,
	) -> Result<EventState> {
		if self.is_visible() {
			if self.files.has_popup() {
				return self.files.event(event);
			}
			let close = match event {
				Event::Key(key) => {
					key_match(key, self.key_config.keys.exit_popup)
				}
				Event::Mouse(mouse) => {
					mouse.kind
						== MouseEventKind::Down(MouseButton::Right)
				}
				_ => false,
			};
			if close {
				self.hide_stacked(false);
				return Ok(EventState::Consumed);
			}

			let res = self.files.event(event)?;
			//Note: if this made the files hide we need to stack the popup
			if res == EventState::Consumed && !self.files.is_visible()
			{
				self.hide_stacked(true);
			}
			return Ok(res);
		}

		Ok(EventState::NotConsumed)
	}

	fn is_visible(&self) -> bool {
		self.visible
	}

	fn hide(&mut self) {
		self.visible = false;
		self.files.hide();
	}

	fn show(&mut self) -> Result<()> {
		self.visible = true;
		self.files.show()
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crossterm::event::{KeyModifiers, MouseEvent};

	#[test]
	fn right_click_returns_to_previous_popup() {
		let env = Environment::test_env();
		let mut popup = RevisionFilesPopup::new(&env);
		popup.show().unwrap();
		let back = Event::Mouse(MouseEvent {
			kind: MouseEventKind::Down(MouseButton::Right),
			column: 10,
			row: 5,
			modifiers: KeyModifiers::NONE,
		});
		assert!(popup.event(&back).unwrap().is_consumed());
		assert!(!popup.is_visible());
		assert!(matches!(
			env.queue.pop(),
			Some(InternalEvent::PopupStackPop)
		));
		assert!(!popup.event(&back).unwrap().is_consumed());
	}
}
