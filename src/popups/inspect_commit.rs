use super::detail_mouse::DetailMouse;
use crate::components::{
	command_pump, event_pump, visibility_blocking, CommandBlocking,
	CommandInfo, CommitDetailsComponent, Component, DiffComponent,
	DrawableComponent, EventState, SyntaxTextComponent,
};
use crate::{
	app::Environment,
	keys::{key_match, SharedKeyConfig},
	options::SharedOptions,
	queue::{InternalEvent, Queue, StackablePopupOpen},
	strings,
	ui::{style::SharedTheme, SplitPane, SplitSlot},
	AsyncAppNotification, AsyncNotification,
};
use anyhow::Result;
use asyncgit::{
	asyncjob::{AsyncJob, AsyncSingleJob, RunParams},
	sync::{self, CommitId, CommitTags, RepoPath, RepoPathRef},
	AsyncDiff, AsyncGitNotification, DiffParams, DiffType,
	StatusItemType,
};
use crossterm::event::Event;
use ratatui::{layout::Rect, widgets::Clear, Frame};

use super::FileTreeOpen;

#[derive(Clone, Debug)]
pub struct InspectCommitOpen {
	pub commit_id: CommitId,
	/// in case we wanna compare
	pub compare_id: Option<CommitId>,
	pub tags: Option<CommitTags>,
	pub file: Option<String>,
}

impl InspectCommitOpen {
	pub const fn new(commit_id: CommitId) -> Self {
		Self {
			commit_id,
			compare_id: None,
			tags: None,
			file: None,
		}
	}

	pub const fn new_with_tags(
		commit_id: CommitId,
		tags: Option<CommitTags>,
	) -> Self {
		Self {
			commit_id,
			compare_id: None,
			tags,
			file: None,
		}
	}
}

const fn uses_full_file_preview(status: StatusItemType) -> bool {
	matches!(status, StatusItemType::New)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RightPane {
	Diff,
	File,
}

#[derive(Clone)]
struct CommitPreview {
	repo: RepoPath,
	key: (CommitId, String),
	result: Result<(Vec<u8>, u64), String>,
}

impl AsyncJob for CommitPreview {
	type Notification = AsyncAppNotification;
	type Progress = ();

	fn run(
		&mut self,
		_: RunParams<Self::Notification, ()>,
	) -> asyncgit::Result<Self::Notification> {
		self.result = sync::commit_file_bytes(
			&self.repo,
			self.key.0,
			std::path::Path::new(&self.key.1),
		)
		.map(|bytes| {
			let hash = asyncgit::hash(&bytes);
			(bytes, hash)
		})
		.map_err(|error| format!("error loading file: {error}"));
		Ok(AsyncAppNotification::CommitPreview)
	}
}

pub struct InspectCommitPopup {
	repo: RepoPathRef,
	preview_loader: AsyncSingleJob<CommitPreview>,
	queue: Queue,
	open_request: Option<InspectCommitOpen>,
	diff: DiffComponent,
	file_preview: SyntaxTextComponent,
	right_pane: RightPane,
	preview_key: Option<(CommitId, String)>,
	details: CommitDetailsComponent,
	git_diff: AsyncDiff,
	visible: bool,
	key_config: SharedKeyConfig,
	options: SharedOptions,
	theme: SharedTheme,
	split: SplitPane,
}

impl DrawableComponent for InspectCommitPopup {
	fn draw(&self, f: &mut Frame, rect: Rect) -> Result<()> {
		if self.is_visible() {
			let right_zoomed = self.right_focused();
			let (left_rect, right_rect) = self.split.split(
				rect,
				&self.options,
				true,
				right_zoomed,
			);

			f.render_widget(Clear, rect);

			if !right_zoomed {
				self.details.draw(f, left_rect)?;
			}
			if self.right_pane == RightPane::File {
				self.file_preview.draw(f, right_rect)?;
			} else {
				self.diff.draw(f, right_rect)?;
			}
			self.split.draw_handle(
				f.buffer_mut(),
				&self.options,
				&self.theme,
				!right_zoomed,
			);
			self.details.files().draw_popup(f)?;
		}

		Ok(())
	}
}

impl Component for InspectCommitPopup {
	fn commands(
		&self,
		out: &mut Vec<CommandInfo>,
		force_all: bool,
	) -> CommandBlocking {
		if self.is_visible() || force_all {
			command_pump(
				out,
				force_all,
				self.components().as_slice(),
			);

			out.push(
				CommandInfo::new(
					strings::commands::close_popup(&self.key_config),
					true,
					true,
				)
				.order(1),
			);

			let show_diff_actions = self.can_show_diff_actions();
			out.push(CommandInfo::new(
				strings::commands::diff_focus_right(&self.key_config),
				show_diff_actions,
				!self.right_focused() || force_all,
			));

			out.push(CommandInfo::new(
				strings::commands::external_diff(&self.key_config),
				show_diff_actions && self.details.files().focused(),
				!self.right_focused() || force_all,
			));

			out.push(CommandInfo::new(
				strings::commands::diff_focus_left(&self.key_config),
				true,
				self.right_focused() || force_all,
			));

			if self.right_pane == RightPane::File {
				out.push(CommandInfo::new(
					strings::commands::edit_item(&self.key_config),
					self.preview_key.is_some(),
					self.right_focused() || force_all,
				));
			}

			out.push(CommandInfo::new(
				strings::commands::inspect_file_tree(
					&self.key_config,
				),
				true,
				true,
			));

			out.push(
				CommandInfo::new(
					strings::commands::diff_toggle_mode(
						&self.key_config,
					),
					true,
					true,
				)
				.hidden(),
			);
		}

		visibility_blocking(self)
	}

	#[allow(clippy::too_many_lines)]
	fn event(&mut self, ev: &Event) -> Result<EventState> {
		if self.is_visible() {
			if let Event::Mouse(mouse) = ev {
				if self.details.files().has_popup() {
					return self.details.event(ev);
				}
				let zoomed = self.right_focused();
				let action = DetailMouse::route(
					&mut self.split,
					&self.options,
					*mouse,
					zoomed,
				);
				match action {
					DetailMouse::Done(state) => return Ok(state),
					DetailMouse::Back => self.back(),
					DetailMouse::ScrollPreview(down) => {
						if self.right_pane == RightPane::File {
							self.file_preview.scroll_mouse(down);
						} else {
							self.diff.scroll_mouse(down);
						}
					}
					DetailMouse::Left => {
						if self.details.handle_mouse(*mouse) {
							self.focus_preview();
						}
					}
					DetailMouse::Preview => {
						if self.can_focus_right() {
							if self.right_pane == RightPane::Diff {
								self.diff.click(
									self.split.right_area(),
									*mouse,
								);
							}
							self.focus_preview();
						}
					}
				}
				return Ok(EventState::Consumed);
			}

			if event_pump(ev, self.components_mut().as_mut_slice())?
				.is_consumed()
			{
				if !self.details.is_visible() {
					self.hide_stacked(true);
				}

				return Ok(EventState::Consumed);
			}

			if let Event::Key(e) = ev {
				if key_match(e, self.key_config.keys.exit_popup) {
					self.back();
				} else if key_match(
					e,
					self.key_config.keys.move_right,
				) && self.can_focus_right()
				{
					self.focus_preview();
				} else if key_match(e, self.key_config.keys.move_left)
				{
					self.back();
				} else if self.details.files().focused()
					&& self.can_show_diff_actions()
					&& key_match(
						e,
						self.key_config.keys.external_diff,
					) {
					if let (Some(request), Some(file)) = (
						self.open_request.as_ref(),
						self.details.files().selection_file(),
					) {
						self.queue.push(
							InternalEvent::OpenExternalDiff(
								file.path,
								DiffType::Commit(request.commit_id),
							),
						);
					}
				} else if self.right_pane == RightPane::File
					&& self.right_focused()
					&& key_match(e, self.key_config.keys.edit_file)
				{
					if let Some((_, path)) = &self.preview_key {
						self.queue.push(
							InternalEvent::OpenExternalEditor(
								Some(path.clone()),
								None,
							),
						);
					}
				} else if key_match(
					e,
					self.key_config.keys.diff_mode_toggle,
				) {
					self.diff.toggle_diff_mode();
				} else if key_match(
					e,
					self.key_config.keys.open_file_tree,
				) {
					if let Some(commit_id) = self
						.open_request
						.as_ref()
						.map(|open_commit| open_commit.commit_id)
					{
						self.hide_stacked(true);
						self.queue.push(InternalEvent::OpenPopup(
							StackablePopupOpen::FileTree(
								FileTreeOpen::new(commit_id),
							),
						));
						return Ok(EventState::Consumed);
					}
					return Ok(EventState::NotConsumed);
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
		let _ = self.git_diff.cancel();
		self.diff.clear(false);
		self.clear_preview();
		self.split.reset_interaction();
	}
	fn show(&mut self) -> Result<()> {
		self.visible = true;
		self.details.show()?;
		self.details.focus(true);
		self.set_right_focus(false);
		self.update()?;
		Ok(())
	}
}

impl InspectCommitPopup {
	fn components(&self) -> Vec<&dyn Component> {
		let right: &dyn Component =
			if self.right_pane == RightPane::File {
				&self.file_preview
			} else {
				&self.diff
			};
		vec![right, &self.details]
	}

	fn components_mut(&mut self) -> Vec<&mut dyn Component> {
		let right: &mut dyn Component =
			if self.right_pane == RightPane::File {
				&mut self.file_preview
			} else {
				&mut self.diff
			};
		vec![right, &mut self.details]
	}

	///
	pub fn new(env: &Environment) -> Self {
		Self {
			queue: env.queue.clone(),
			details: CommitDetailsComponent::new(env),
			diff: DiffComponent::new(env, true),
			file_preview: SyntaxTextComponent::new(env),
			repo: env.repo.clone(),
			preview_loader: AsyncSingleJob::new(env.sender_app.clone()),
			right_pane: RightPane::Diff,
			preview_key: None,
			open_request: None,
			git_diff: AsyncDiff::new(
				env.repo.borrow().clone(),
				&env.sender_git,
			),
			visible: false,
			key_config: env.key_config.clone(),
			options: env.options.clone(),
			theme: env.theme.clone(),
			split: SplitPane::new(SplitSlot::Detail),
		}
	}

	///
	pub fn open(&mut self, open: InspectCommitOpen) -> Result<()> {
		self.open_request = Some(open);
		self.show()?;

		Ok(())
	}

	pub fn finish_details(&mut self) {
		self.details.finish_loading();
	}

	///
	pub fn any_work_pending(&self) -> bool {
		self.visible
			&& (self.git_diff.is_pending()
				|| self.details.any_work_pending()
				|| self.preview_loader.is_pending()
				|| self.file_preview.any_work_pending())
	}

	fn clear_preview(&mut self) {
		self.preview_key = None;
		self.preview_loader.cancel();
		self.file_preview.clear();
	}

	pub fn update_async(&mut self, ev: AsyncNotification) {
		self.file_preview.update(ev);
		if ev
			!= AsyncNotification::App(
				AsyncAppNotification::CommitPreview,
			) {
			return;
		}
		let Some(job) = self.preview_loader.take_last() else {
			return;
		};
		if self.preview_key.as_ref() != Some(&job.key)
			|| job.repo != *self.repo.borrow()
		{
			return;
		}
		match job.result {
			Ok((bytes, hash)) => self
				.file_preview
				.load_hashed_bytes(job.key.1, &bytes, hash),
			Err(error) => {
				self.file_preview.load_error(job.key.1, error);
			}
		}
	}

	///
	pub fn update_git(
		&mut self,
		ev: AsyncGitNotification,
	) -> Result<()> {
		if self.is_visible() {
			if ev == AsyncGitNotification::CommitFiles {
				self.update()?;
			} else if ev == AsyncGitNotification::Diff {
				self.update_diff()?;
			}
		}

		Ok(())
	}

	/// called when any tree component changed selection
	pub fn update_diff(&mut self) -> Result<()> {
		if self.is_visible() {
			if let Some(commit_id) = self
				.open_request
				.as_ref()
				.map(|request| request.commit_id)
			{
				if let Some(f) = self.details.files().selection_file()
				{
					if uses_full_file_preview(f.status) {
						self.git_diff.cancel()?;
						self.diff.clear(false);
						let preview_key = (commit_id, f.path.clone());
						self.set_right_pane(RightPane::File);
						if self.preview_key.as_ref()
							!= Some(&preview_key)
						{
							self.file_preview.load_error(
								f.path,
								crate::i18n::tr(
									"Loading…",
									"正在加载…",
								)
								.to_owned(),
							);
							self.preview_loader.spawn(
								CommitPreview {
									repo: self.repo.borrow().clone(),
									key: preview_key.clone(),
									result: Ok((Vec::new(), 0)),
								},
							);
							self.preview_key = Some(preview_key);
						}
						return Ok(());
					}

					self.set_right_pane(RightPane::Diff);
					self.clear_preview();
					self.diff.set_allow_external_diff(
						DiffComponent::supports_diff_actions(
							f.status,
						),
					);
					let diff_params = DiffParams {
						path: f.path.clone(),
						diff_type: DiffType::Commit(commit_id),
						options: self.options.borrow().diff_options(),
					};

					if let Some((params, last)) =
						self.git_diff.last_arc()?
					{
						if params == diff_params {
							self.diff.update(
								f.path,
								false,
								last,
								diff_params.diff_type,
							);
							return Ok(());
						}
					}

					let diff_type = diff_params.diff_type.clone();
					if let Some(diff) =
						self.git_diff.request_arc(diff_params)?
					{
						self.diff.update(
							f.path, false, diff, diff_type,
						);
					} else {
						self.diff.clear(true);
					}
					return Ok(());
				}
			}

			self.set_right_pane(RightPane::Diff);
			self.clear_preview();
			self.git_diff.cancel()?;
			self.diff.clear(false);
		}

		Ok(())
	}

	/// Apply a diff mode changed through the options popup.
	pub fn sync_diff_mode(&mut self) {
		self.diff.sync_diff_mode();
	}

	pub fn content_search_selected(
		&mut self,
		query: &str,
		line: usize,
		matching_lines: &[usize],
	) {
		match self.right_pane {
			RightPane::Diff => self.diff.content_search_selected(
				query,
				line,
				matching_lines,
			),
			RightPane::File => self
				.file_preview
				.set_search_result(query, line, matching_lines),
		}
	}

	pub fn goto_line(&mut self, line: usize) {
		match self.right_pane {
			RightPane::Diff => {
				self.diff.goto_line(u32::try_from(line).unwrap_or(u32::MAX));
			}
			RightPane::File => self.file_preview.goto_line(line),
		}
	}

	pub fn refresh_theme(&mut self) {
		self.diff.rebuild_model();
		self.file_preview.refresh_theme();
	}

	fn update(&mut self) -> Result<()> {
		if let Some(request) = &mut self.open_request {
			self.details.set_commits(
				Some(request.commit_id.into()),
				request.tags.as_ref(),
			)?;
			if !self.details.files().is_pending() {
				if let Some(path) = request.file.take() {
					self.details.select_file(&path);
				}
			}
			self.update_diff()?;
		}

		Ok(())
	}

	fn can_focus_right(&self) -> bool {
		self.details.files().selection_file().is_some()
	}

	fn can_show_diff_actions(&self) -> bool {
		self.details.files().selection_file_ref().is_some_and(
			|file| DiffComponent::supports_diff_actions(file.status),
		)
	}

	fn right_focused(&self) -> bool {
		match self.right_pane {
			RightPane::Diff => self.diff.focused(),
			RightPane::File => self.file_preview.focused(),
		}
	}

	fn set_right_focus(&mut self, focused: bool) {
		self.diff
			.focus(focused && self.right_pane == RightPane::Diff);
		self.file_preview
			.focus(focused && self.right_pane == RightPane::File);
	}

	fn set_right_pane(&mut self, pane: RightPane) {
		let focused = self.right_focused();
		self.right_pane = pane;
		self.set_right_focus(focused);
	}

	fn focus_preview(&mut self) {
		if !self.right_focused() {
			self.details.focus(false);
			self.set_right_focus(true);
		}
	}

	fn back(&mut self) {
		if self.right_focused() {
			self.details.focus(true);
			self.set_right_focus(false);
		} else {
			self.hide_stacked(false);
		}
	}

	fn hide_stacked(&mut self, stack: bool) {
		self.hide();

		if stack {
			if let Some(open_request) = self.open_request.take() {
				self.queue.push(InternalEvent::PopupStackPush(
					StackablePopupOpen::InspectCommit(open_request),
				));
			}
		} else {
			self.queue.push(InternalEvent::PopupStackPop);
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::ui::mouse_event;
	use crossterm::event::{MouseButton, MouseEventKind};
	use ratatui::{backend::TestBackend, Terminal};

	#[test]
	fn mouse_selects_folded_commit_file_and_returns_from_preview() {
		let (dir, repo) = git2_testing::repo_init();
		let path = "app/views/main.txt";
		std::fs::create_dir_all(dir.path().join("app/views"))
			.unwrap();
		std::fs::write(dir.path().join(path), "new file").unwrap();
		let mut index = repo.index().unwrap();
		index.add_path(std::path::Path::new(path)).unwrap();
		let tree =
			repo.find_tree(index.write_tree().unwrap()).unwrap();
		let parent = repo.head().unwrap().peel_to_commit().unwrap();
		let sig = repo.signature().unwrap();
		let id = repo
			.commit(
				Some("HEAD"),
				&sig,
				&sig,
				"test",
				&tree,
				&[&parent],
			)
			.unwrap();
		let mut env = Environment::test_env();
		*env.repo.get_mut() = dir.path().to_path_buf().into();
		let (sender, receiver) = crossbeam_channel::unbounded();
		env.sender_git = sender;
		let (tx, app_rx) = crossbeam_channel::unbounded();
		env.sender_app = tx;
		let mut popup = InspectCommitPopup::new(&env);
		popup.open(InspectCommitOpen::new(id.into())).unwrap();
		let event = receiver
			.recv_timeout(std::time::Duration::from_secs(5))
			.unwrap();
		popup.update_git(event).unwrap();
		let mut terminal =
			Terminal::new(TestBackend::new(120, 50)).unwrap();
		terminal.draw(|f| popup.draw(f, f.area()).unwrap()).unwrap();
		assert!(terminal.backend().to_string().contains("app/views"));
		assert!(!popup.can_focus_right());
		let left = MouseEventKind::Down(MouseButton::Left);
		let back = MouseEventKind::Down(MouseButton::Right);
		let preview = popup.split.right_area().x + 5;
		popup.event(&mouse_event(left, preview, 8)).unwrap();
		assert!(!popup.right_focused());
		// The files pane begins at 40% of the rendered height.
		popup.event(&mouse_event(left, 8, 22)).unwrap();
		assert_eq!(
			popup.details.files().selection_file().unwrap().path,
			path
		);
		assert!(
			matches!(env.queue.pop(), Some(InternalEvent::Update(flags)) if flags.contains(crate::queue::NeedsUpdate::DIFF))
		);
		popup.update_diff().unwrap();
		assert_eq!(popup.preview_key.as_ref().unwrap().1, path);
		let wait_for_preview = |popup: &mut InspectCommitPopup| loop {
			let note = app_rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
			if note == AsyncAppNotification::CommitDetails {
				popup.finish_details();
			}
			popup.update_async(AsyncNotification::App(note));
			if note == AsyncAppNotification::CommitPreview {
				break;
			}
		};
		wait_for_preview(&mut popup);
		terminal.draw(|f| popup.draw(f, f.area()).unwrap()).unwrap();
		assert!(terminal.backend().to_string().contains("new file"));
		popup.event(&mouse_event(left, preview, 8)).unwrap();
		assert!(popup.file_preview.focused());
		terminal.draw(|f| popup.draw(f, f.area()).unwrap()).unwrap();
		popup
			.event(&mouse_event(MouseEventKind::ScrollUp, 8, 22))
			.unwrap();
		assert!(popup.can_focus_right());
		popup.event(&mouse_event(back, 8, 22)).unwrap();
		assert!(
			popup.is_visible() && popup.details.files().focused()
		);
		terminal.draw(|f| popup.draw(f, f.area()).unwrap()).unwrap();
		popup
			.event(&mouse_event(MouseEventKind::ScrollUp, 8, 22))
			.unwrap();
		assert!(!popup.can_focus_right());
		popup.event(&mouse_event(back, 8, 22)).unwrap();
		assert!(!popup.is_visible());
	}

	#[test]
	fn only_added_commit_files_use_full_file_preview() {
		assert!(uses_full_file_preview(StatusItemType::New));
		assert!(!uses_full_file_preview(StatusItemType::Modified));
		assert!(!uses_full_file_preview(StatusItemType::Deleted));
		assert!(!uses_full_file_preview(StatusItemType::Renamed));
		assert!(!uses_full_file_preview(StatusItemType::Typechange));
		assert!(!uses_full_file_preview(StatusItemType::Conflicted));
	}

	#[test]
	fn diff_actions_hidden_for_added_and_deleted_commit_files() {
		use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
		use std::time::Duration;

		let (dir, repo) = git2_testing::repo_init();
		let sig = repo.signature().unwrap();

		std::fs::write(dir.path().join("keep.txt"), "v1\n").unwrap();
		std::fs::write(dir.path().join("gone.txt"), "old\n").unwrap();
		let mut index = repo.index().unwrap();
		index
			.add_path(std::path::Path::new("keep.txt"))
			.unwrap();
		index
			.add_path(std::path::Path::new("gone.txt"))
			.unwrap();
		let base_tree =
			repo.find_tree(index.write_tree().unwrap()).unwrap();
		let head = repo.head().unwrap().peel_to_commit().unwrap();
		let base_id = repo
			.commit(
				Some("HEAD"),
				&sig,
				&sig,
				"base",
				&base_tree,
				&[&head],
			)
			.unwrap();
		let base_commit = repo.find_commit(base_id).unwrap();

		std::fs::write(dir.path().join("keep.txt"), "v2\n").unwrap();
		std::fs::write(dir.path().join("added.txt"), "new\n").unwrap();
		std::fs::remove_file(dir.path().join("gone.txt")).unwrap();
		let mut index = repo.index().unwrap();
		index
			.add_path(std::path::Path::new("keep.txt"))
			.unwrap();
		index
			.add_path(std::path::Path::new("added.txt"))
			.unwrap();
		index
			.remove_path(std::path::Path::new("gone.txt"))
			.unwrap();
		let next_tree =
			repo.find_tree(index.write_tree().unwrap()).unwrap();
		let commit_id: CommitId = repo
			.commit(
				Some("HEAD"),
				&sig,
				&sig,
				"change",
				&next_tree,
				&[&base_commit],
			)
			.unwrap()
			.into();

		let mut env = Environment::test_env();
		*env.repo.get_mut() = dir.path().to_path_buf().into();
		let (git_tx, git_rx) = crossbeam_channel::unbounded();
		env.sender_git = git_tx;
		let (app_tx, _app_rx) = crossbeam_channel::unbounded();
		env.sender_app = app_tx;

		let mut popup = InspectCommitPopup::new(&env);
		popup.open(InspectCommitOpen::new(commit_id)).unwrap();
		let note = git_rx.recv_timeout(Duration::from_secs(5)).unwrap();
		popup.update_git(note).unwrap();

		let diff_right =
			strings::commands::diff_focus_right(&env.key_config);
		let ext_diff =
			strings::commands::external_diff(&env.key_config);
		let d_event = Event::Key(KeyEvent::new(
			KeyCode::Char('d'),
			KeyModifiers::NONE,
		));

		for (path, expect_actions) in [
			("added.txt", false),
			("gone.txt", false),
			("keep.txt", true),
		] {
			popup.details.focus(true);
			popup.set_right_focus(false);
			popup.details.select_file(path);
			popup.update_diff().unwrap();

			assert!(popup.can_focus_right());
			let mut commands = Vec::new();
			popup.commands(&mut commands, false);
			assert_eq!(
				commands.iter().any(|c| c.text == diff_right
					&& c.show_in_quickbar()),
				expect_actions,
				"{path} diff_right"
			);
			assert_eq!(
				commands.iter().any(|c| c.text == ext_diff
					&& c.show_in_quickbar()),
				expect_actions,
				"{path} ext_diff"
			);

			env.queue.clear();
			let _ = popup.event(&d_event).unwrap();
			assert_eq!(
				matches!(
					env.queue.pop(),
					Some(InternalEvent::OpenExternalDiff(p, DiffType::Commit(id)))
						if p == path && id == commit_id
				),
				expect_actions,
				"{path} press d"
			);

			if path != "added.txt" {
				while let Ok(ev) =
					git_rx.recv_timeout(Duration::from_millis(50))
				{
					popup.update_git(ev).unwrap();
				}
				popup.diff.update(
					path.into(),
					false,
					std::sync::Arc::new(asyncgit::FileDiff::default()),
					DiffType::Commit(commit_id),
				);
				popup.focus_preview();

				let mut focused_cmds = Vec::new();
				popup.commands(&mut focused_cmds, false);
				assert_eq!(
					focused_cmds.iter().any(|c| c.text == ext_diff
						&& c.show_in_quickbar()),
					expect_actions,
					"{path} focused diff ext_diff"
				);

				env.queue.clear();
				let _ = popup.event(&d_event).unwrap();
				assert_eq!(
					matches!(
						env.queue.pop(),
						Some(InternalEvent::OpenExternalDiff(p, DiffType::Commit(id)))
							if p == path && id == commit_id
					),
					expect_actions,
					"{path} focused diff press d"
				);
			}
		}
	}
}
