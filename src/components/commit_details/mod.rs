mod compare_details;
mod details;
mod style;

use super::{
	command_pump, event_pump, CommandBlocking, CommandInfo,
	Component, DrawableComponent, EventState, StatusTreeComponent,
};
use crate::{
	accessors,
	app::Environment,
	keys::{key_match, SharedKeyConfig},
	strings, AsyncAppNotification,
};
use anyhow::Result;
use asyncgit::{
	asyncjob::{AsyncJob, AsyncSingleJob, RunParams},
	sync::{
		self, commit_files::OldNew, CommitDetails, CommitTags,
		RepoPath, RepoPathRef,
	},
	AsyncCommitFiles, CommitFilesParams,
};
use compare_details::CompareDetailsComponent;
use crossterm::event::{
	Event, MouseButton, MouseEvent, MouseEventKind,
};
use details::{DetailsComponent, DetailsFocus};
use ratatui::{
	layout::{Constraint, Direction, Layout, Position, Rect},
	Frame,
};
use std::cell::Cell;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Focus {
	None,
	Info,
	Message,
	Files,
}

#[derive(Clone)]
struct ReadDetails {
	repo: RepoPath,
	params: CommitFilesParams,
	selected: Option<CommitDetails>,
	other: Option<CommitDetails>,
}

impl AsyncJob for ReadDetails {
	type Notification = AsyncAppNotification;
	type Progress = ();

	fn run(
		&mut self,
		_: RunParams<Self::Notification, ()>,
	) -> asyncgit::Result<Self::Notification> {
		self.selected =
			sync::get_commit_details(&self.repo, self.params.id).ok();
		self.other = self.params.other.and_then(|id| {
			sync::get_commit_details(&self.repo, id).ok()
		});
		Ok(AsyncAppNotification::CommitDetails)
	}
}

pub struct CommitDetailsComponent {
	repo: RepoPathRef,
	loader: AsyncSingleJob<ReadDetails>,
	details_request: Option<CommitFilesParams>,
	commit: Option<CommitFilesParams>,
	single_details: DetailsComponent,
	compare_details: CompareDetailsComponent,
	file_tree: StatusTreeComponent,
	git_commit_files: AsyncCommitFiles,
	visible: bool,
	focus: Focus,
	key_config: SharedKeyConfig,
	details_area: Cell<Rect>,
	files_area: Cell<Rect>,
}

impl CommitDetailsComponent {
	accessors!(self, [single_details, compare_details, file_tree]);

	///
	pub fn new(env: &Environment) -> Self {
		let mut file_tree = StatusTreeComponent::new(env, "", false);
		file_tree.set_empty_hint("No changed files");
		Self {
			repo: env.repo.clone(),
			loader: AsyncSingleJob::new(env.sender_app.clone()),
			details_request: None,
			single_details: DetailsComponent::new(env, false),
			compare_details: CompareDetailsComponent::new(env, false),
			git_commit_files: AsyncCommitFiles::new(
				env.repo.borrow().clone(),
				&env.sender_git,
			),
			file_tree,
			visible: false,
			focus: Focus::None,
			commit: None,
			key_config: env.key_config.clone(),
			details_area: Cell::new(Rect::default()),
			files_area: Cell::new(Rect::default()),
		}
	}

	fn get_files_title(&self) -> String {
		let files_count = self.file_tree.file_count();

		format!(
			"{} {}",
			strings::commit::details_files_title(&self.key_config),
			files_count
		)
	}

	///
	pub fn set_commits(
		&mut self,
		params: Option<CommitFilesParams>,
		tags: Option<&CommitTags>,
	) -> Result<()> {
		// Tags may arrive after the message. Never reset the viewport or
		// issue another read just because the same selection was notified.
		self.single_details.set_tags(tags);
		if self.details_request != params {
			self.details_request = params;
			self.single_details.set_data(None);
			self.compare_details.set_data(None);
			if let Some(params) = params {
				self.loader.spawn(ReadDetails {
					repo: self.repo.borrow().clone(),
					params,
					selected: None,
					other: None,
				});
			} else {
				self.loader.cancel();
			}
		}

		let unchanged = self.commit == params;
		self.commit = params;
		if let Some(id) = params {
			if unchanged
				&& (!self.file_tree.is_pending()
					|| self.git_commit_files.is_pending())
			{
				return Ok(());
			}
			self.file_tree.set_commit(Some(id.id));

			if let Some((fetched_id, res)) =
				self.git_commit_files.current_arc()?
			{
				if fetched_id == id {
					self.file_tree.update(res.as_ref())?;
					self.file_tree.set_title(self.get_files_title());

					return Ok(());
				}
			}

			self.file_tree.clear()?;
			self.git_commit_files.fetch(id)?;
		} else if !unchanged {
			self.file_tree.set_commit(None);
			self.file_tree.clear()?;
		}

		self.file_tree.set_title(self.get_files_title());

		Ok(())
	}

	pub fn finish_loading(&mut self) {
		let Some(job) = self.loader.take_last() else {
			return;
		};
		if self.details_request != Some(job.params)
			|| job.repo != *self.repo.borrow()
		{
			return;
		}
		match (job.selected, job.other, job.params.other) {
			(Some(new), Some(old), Some(_)) => {
				self.compare_details
					.set_data(Some(OldNew { old, new }));
			}
			(Some(selected), _, None) => {
				self.single_details.set_data(Some(selected));
			}
			// Retry a transient read failure on the next refresh.
			_ => self.details_request = None,
		}
	}

	///
	pub fn any_work_pending(&self) -> bool {
		self.loader.is_pending() || self.git_commit_files.is_pending()
	}

	///
	pub const fn files(&self) -> &StatusTreeComponent {
		&self.file_tree
	}

	pub fn select_file(&mut self, path: &str) {
		self.file_tree.select_file(path);
	}

	fn set_focus(&mut self, focus: Focus) {
		// Unfocus everything first.
		self.single_details.focus(false);
		self.compare_details.focus(false);
		self.file_tree.focus(false);

		match focus {
			Focus::None => {}
			Focus::Info => {
				if self.is_compare() {
					// Compare mode has no Info pane; fall back to
					// Message.
					self.compare_details.focus(true);
					self.focus = Focus::Message;
					return;
				}
				self.single_details.set_focus(DetailsFocus::Info);
			}
			Focus::Message => {
				if self.is_compare() {
					self.compare_details.focus(true);
				} else {
					self.single_details
						.set_focus(DetailsFocus::Message);
				}
			}
			Focus::Files => {
				self.file_tree.focus(true);
				self.file_tree.show_selection(true);
			}
		}

		self.focus = focus;
	}

	/// Unfocus both the message pane and the file tree. Used when the
	/// inline details panel is opened from the Revlog tab so that focus
	/// stays on the commit list and `y` copies the commit hash. To copy
	/// the commit message instead, open the fullscreen `InspectCommit`
	/// popup (right-arrow), which focuses the message pane.
	pub fn focus_details(&mut self) {
		self.set_focus(Focus::None);
	}

	fn is_compare(&self) -> bool {
		self.commit.is_some_and(|p| p.other.is_some())
	}

	/// The caller has already hit-tested the visible details pane.
	/// Return true only on a double-click on a file.
	pub fn handle_mouse(&mut self, mouse: MouseEvent) -> bool {
		let pos = Position::new(mouse.column, mouse.row);
		let in_files = self.files_area.get().contains(pos);
		if !self.visible
			|| (!in_files && !self.details_area.get().contains(pos))
		{
			return false;
		}
		match mouse.kind {
			MouseEventKind::Down(MouseButton::Left) => {
				if in_files {
					if self.focus != Focus::Files {
						self.set_focus(Focus::Files);
					}
					return self.file_tree.click(mouse);
				}
				if !self.is_compare() {
					self.file_tree.focus(false);
					let info = self.single_details.is_info_at(pos);
					self.focus = if info {
						Focus::Info
					} else {
						Focus::Message
					};
					self.single_details.click(if info {
						DetailsFocus::Info
					} else {
						DetailsFocus::Message
					});
				}
			}
			MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
				let down = mouse.kind == MouseEventKind::ScrollDown;
				if in_files {
					self.file_tree.scroll_mouse(down);
				} else if !self.is_compare() {
					self.single_details.scroll_mouse(pos, down);
				}
			}
			_ => {}
		}
		false
	}
}

impl DrawableComponent for CommitDetailsComponent {
	fn draw(&self, f: &mut Frame, rect: Rect) -> Result<()> {
		if !self.visible {
			return Ok(());
		}

		let constraints = if self.is_compare() {
			[Constraint::Length(10), Constraint::Min(0)]
		} else {
			let percentages = match self.focus {
				Focus::Info | Focus::Message => (60, 40),
				Focus::Files | Focus::None => (40, 60),
			};

			[
				Constraint::Percentage(percentages.0),
				Constraint::Percentage(percentages.1),
			]
		};

		let chunks = Layout::default()
			.direction(Direction::Vertical)
			.constraints(constraints)
			.split(rect);

		self.details_area.set(chunks[0]);
		self.files_area.set(chunks[1]);

		if self.is_compare() {
			self.compare_details.draw(f, chunks[0])?;
		} else {
			self.single_details.draw(f, chunks[0])?;
		}
		self.file_tree.draw(f, chunks[1])?;

		Ok(())
	}
}

impl Component for CommitDetailsComponent {
	fn commands(
		&self,
		out: &mut Vec<CommandInfo>,
		force_all: bool,
	) -> CommandBlocking {
		if self.visible || force_all {
			command_pump(
				out,
				force_all,
				self.components().as_slice(),
			);
		}

		CommandBlocking::PassingOn
	}

	fn event(&mut self, ev: &Event) -> Result<EventState> {
		if event_pump(ev, self.components_mut().as_mut_slice())?
			.is_consumed()
		{
			if !self.file_tree.is_visible() {
				self.hide();
			}

			return Ok(EventState::Consumed);
		}

		if self.focused() && !self.is_compare() {
			if let Event::Key(e) = ev {
				let down =
					key_match(e, self.key_config.keys.move_down)
						|| key_match(
							e,
							self.key_config.keys.popup_down,
						);
				let up = key_match(e, self.key_config.keys.move_up)
					|| key_match(e, self.key_config.keys.popup_up);

				if down {
					let next = match self.focus {
						Focus::Info => Some(Focus::Message),
						Focus::Message => Some(Focus::Files),
						Focus::Files | Focus::None => None,
					};
					if let Some(next) = next {
						self.set_focus(next);
						return Ok(EventState::Consumed);
					}
				} else if up {
					let prev = match self.focus {
						Focus::Files => Some(Focus::Message),
						Focus::Message => Some(Focus::Info),
						Focus::Info | Focus::None => None,
					};
					if let Some(prev) = prev {
						self.set_focus(prev);
						return Ok(EventState::Consumed);
					}
				}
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
		self.file_tree.show()?;
		Ok(())
	}

	fn focused(&self) -> bool {
		self.focus != Focus::None
	}

	fn focus(&mut self, focus: bool) {
		if focus {
			self.set_focus(Focus::Files);
		} else {
			self.set_focus(Focus::None);
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn selection_change_rejects_completed_metadata_for_an_old_commit()
	{
		let (dir, repo) = git2_testing::repo_init();
		let mut env = Environment::test_env();
		*env.repo.get_mut() = dir.path().to_path_buf().into();
		let (tx, rx) = crossbeam_channel::unbounded();
		env.sender_app = tx;
		let mut details = CommitDetailsComponent::new(&env);
		let id: sync::CommitId =
			repo.head().unwrap().target().unwrap().into();
		let current = CommitFilesParams::from(id);
		details.set_commits(Some(current), None).unwrap();
		let wait = || {
			assert_eq!(
				rx.recv_timeout(std::time::Duration::from_secs(5))
					.unwrap(),
				AsyncAppNotification::CommitDetails
			);
		};
		wait();
		details.set_commits(None, None).unwrap();
		details.finish_loading();
		assert!(details.details_request.is_none());
		assert!(details.single_details.loaded_hash().is_none());

		details.set_commits(Some(current), None).unwrap();
		wait();
		details.finish_loading();
		assert_eq!(
			details.single_details.loaded_hash(),
			Some(id.to_string().as_str())
		);
		details.set_commits(Some(current), None).unwrap();
		assert!(!details.loader.is_pending());
	}

	#[test]
	fn mouse_distinguishes_info_and_message_after_layout_changes() {
		let mut details =
			CommitDetailsComponent::new(&Environment::test_env());
		details.show().unwrap();
		details.focus(true);
		let mut terminal = ratatui::Terminal::new(
			ratatui::backend::TestBackend::new(100, 60),
		)
		.unwrap();
		let click = |details: &mut CommitDetailsComponent, row| {
			details.handle_mouse(MouseEvent {
				kind: MouseEventKind::Down(MouseButton::Left),
				column: 10,
				row,
				modifiers: crossterm::event::KeyModifiers::NONE,
			});
		};
		terminal
			.draw(|f| details.draw(f, f.area()).unwrap())
			.unwrap();
		click(&mut details, 2);
		assert!(details.single_details.is_info_focused());
		terminal
			.draw(|f| details.draw(f, f.area()).unwrap())
			.unwrap();
		click(&mut details, 10);
		assert!(details.single_details.is_info_focused());
		click(&mut details, 15);
		assert!(details.single_details.is_message_focused());
		click(&mut details, 40);
		assert!(details.files().focused());
	}
}
