use super::detail_mouse::DetailMouse;
use crate::components::{
	command_pump, event_pump, visibility_blocking, CommandBlocking,
	CommandInfo, CommitDetailsComponent, Component, DiffComponent,
	DrawableComponent, EventState,
};
use crate::{
	accessors,
	app::Environment,
	keys::{key_match, SharedKeyConfig},
	options::SharedOptions,
	popups::InspectCommitOpen,
	queue::{InternalEvent, Queue, StackablePopupOpen},
	strings,
	ui::{style::SharedTheme, SplitPane, SplitSlot},
};
use anyhow::Result;
use asyncgit::{
	sync::{self, commit_files::OldNew, CommitId, RepoPathRef},
	AsyncDiff, AsyncGitNotification, CommitFilesParams, DiffParams,
	DiffType,
};
use crossterm::event::Event;
use ratatui::{layout::Rect, widgets::Clear, Frame};

pub struct CompareCommitsPopup {
	repo: RepoPathRef,
	open_request: Option<InspectCommitOpen>,
	diff: DiffComponent,
	details: CommitDetailsComponent,
	git_diff: AsyncDiff,
	visible: bool,
	key_config: SharedKeyConfig,
	queue: Queue,
	options: SharedOptions,
	theme: SharedTheme,
	split: SplitPane,
}

impl DrawableComponent for CompareCommitsPopup {
	fn draw(&self, f: &mut Frame, rect: Rect) -> Result<()> {
		if self.is_visible() {
			let right_zoomed = self.diff.focused();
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
			self.diff.draw(f, right_rect)?;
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

impl Component for CompareCommitsPopup {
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
				!self.diff.focused() || force_all,
			));

			out.push(CommandInfo::new(
				strings::commands::external_diff(&self.key_config),
				show_diff_actions && self.details.files().focused(),
				!self.diff.focused() || force_all,
			));

			out.push(CommandInfo::new(
				strings::commands::diff_focus_left(&self.key_config),
				true,
				self.diff.focused() || force_all,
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

	fn event(&mut self, ev: &Event) -> Result<EventState> {
		if self.is_visible() {
			if let Event::Mouse(mouse) = ev {
				if self.details.files().has_popup() {
					return self.details.event(ev);
				}
				let zoomed = self.diff.focused();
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
						self.diff.scroll_mouse(down);
					}
					DetailMouse::Left => {
						if self.details.handle_mouse(*mouse) {
							self.focus_preview();
						}
					}
					DetailMouse::Preview => {
						if self.can_focus_diff() {
							self.diff.click(
								self.split.right_area(),
								*mouse,
							);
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
				) && self.can_focus_diff()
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
					if let (Some(ids), Some(file)) = (
						self.get_ids(),
						self.details.files().selection_file(),
					) {
						self.queue.push(
							InternalEvent::OpenExternalDiff(
								file.path,
								DiffType::Commits(ids),
							),
						);
					}
				} else if key_match(
					e,
					self.key_config.keys.diff_mode_toggle,
				) {
					self.diff.toggle_diff_mode();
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
		self.split.reset_interaction();
	}
	fn show(&mut self) -> Result<()> {
		self.visible = true;
		self.details.show()?;
		self.details.focus(true);
		self.diff.focus(false);
		self.update()?;
		Ok(())
	}
}

impl CompareCommitsPopup {
	accessors!(self, [diff, details]);

	///
	pub fn new(env: &Environment) -> Self {
		Self {
			repo: env.repo.clone(),
			details: CommitDetailsComponent::new(env),
			diff: DiffComponent::new(env, true),
			open_request: None,
			git_diff: AsyncDiff::new(
				env.repo.borrow().clone(),
				&env.sender_git,
			),
			visible: false,
			key_config: env.key_config.clone(),
			queue: env.queue.clone(),
			options: env.options.clone(),
			theme: env.theme.clone(),
			split: SplitPane::new(SplitSlot::Detail),
		}
	}

	///
	pub fn open(&mut self, open: InspectCommitOpen) -> Result<()> {
		let compare_id = if let Some(compare_id) = open.compare_id {
			compare_id
		} else {
			sync::get_head(&self.repo.borrow())?
		};
		self.open_request = Some(InspectCommitOpen {
			compare_id: Some(compare_id),
			..open
		});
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
				|| self.details.any_work_pending())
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

	fn get_ids(&self) -> Option<OldNew<CommitId>> {
		let other = self
			.open_request
			.as_ref()
			.and_then(|open| open.compare_id);

		let this =
			self.open_request.as_ref().map(|open| open.commit_id);

		Some(OldNew {
			old: other?,
			new: this?,
		})
	}

	/// called when any tree component changed selection
	pub fn update_diff(&mut self) -> Result<()> {
		if self.is_visible() {
			if let Some(ids) = self.get_ids() {
				if let Some(f) = self.details.files().selection_file()
				{
					self.diff.set_allow_external_diff(
						DiffComponent::supports_diff_actions(
							f.status,
						),
					);
					let diff_params = DiffParams {
						path: f.path.clone(),
						diff_type: DiffType::Commits(ids),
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
						self.diff
							.update(f.path, false, diff, diff_type);
					} else {
						self.diff.clear(true);
					}
					return Ok(());
				}
			}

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
		self.diff.content_search_selected(
			query,
			line,
			matching_lines,
		);
	}

	pub fn goto_line(&mut self, line: usize) {
		self.diff.goto_line(u32::try_from(line).unwrap_or(u32::MAX));
	}

	pub fn refresh_theme(&self) {
		self.diff.rebuild_model();
	}

	fn update(&mut self) -> Result<()> {
		self.details.set_commits(
			self.get_ids().map(CommitFilesParams::from),
			None,
		)?;
		self.update_diff()?;

		Ok(())
	}

	fn can_focus_diff(&self) -> bool {
		self.details.files().selection_file().is_some()
	}

	fn can_show_diff_actions(&self) -> bool {
		self.details.files().selection_file_ref().is_some_and(
			|file| DiffComponent::supports_diff_actions(file.status),
		)
	}

	fn focus_preview(&mut self) {
		if !self.diff.focused() {
			self.details.focus(false);
			self.diff.focus(true);
		}
	}

	fn back(&mut self) {
		if self.diff.focused() {
			self.details.focus(true);
			self.diff.focus(false);
		} else {
			self.hide_stacked(false);
		}
	}

	fn hide_stacked(&mut self, stack: bool) {
		self.hide();
		if stack {
			if let Some(request) = self.open_request.clone() {
				self.queue.push(InternalEvent::PopupStackPush(
					StackablePopupOpen::CompareCommits(request),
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
	use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
	use std::time::Duration;

	#[test]
	fn diff_actions_hidden_for_added_and_deleted_compared_files() {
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
		let base_id: CommitId = repo
			.commit(
				Some("HEAD"),
				&sig,
				&sig,
				"base",
				&base_tree,
				&[&head],
			)
			.unwrap()
			.into();
		let base_commit = repo.find_commit(base_id.into()).unwrap();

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
		let next_id: CommitId = repo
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

		let mut popup = CompareCommitsPopup::new(&env);
		popup
			.open(InspectCommitOpen {
				commit_id: next_id,
				compare_id: Some(base_id),
				tags: None,
				file: None,
			})
			.unwrap();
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
		let expected_ids = OldNew {
			old: base_id,
			new: next_id,
		};

		for (path, expect_actions) in [
			("added.txt", false),
			("gone.txt", false),
			("keep.txt", true),
		] {
			popup.details.focus(true);
			popup.diff.focus(false);
			popup.details.select_file(path);
			popup.update_diff().unwrap();

			assert!(popup.can_focus_diff());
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
					Some(InternalEvent::OpenExternalDiff(p, DiffType::Commits(ids)))
						if p == path && ids == expected_ids
				),
				expect_actions,
				"{path} press d"
			);

			while let Ok(ev) =
				git_rx.recv_timeout(Duration::from_millis(50))
			{
				popup.update_git(ev).unwrap();
			}
			popup.diff.update(
				path.into(),
				false,
				std::sync::Arc::new(asyncgit::FileDiff::default()),
				DiffType::Commits(expected_ids),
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
					Some(InternalEvent::OpenExternalDiff(p, DiffType::Commits(ids)))
						if p == path && ids == expected_ids
				),
				expect_actions,
				"{path} focused diff press d"
			);
		}
	}
}
