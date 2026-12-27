use crate::{
	app::Environment,
	components::{
		visibility_blocking, CommandBlocking, CommandInfo,
		CommitDetailsComponent, CommitList, Component,
		DrawableComponent, EventState,
	},
	i18n::tr,
	keys::{key_match, SharedKeyConfig},
	options::SharedOptions,
	popups::{InspectCommitOpen, StashingOptions},
	queue::{Action, InternalEvent, Queue, StackablePopupOpen},
	strings,
	ui::{SplitPane, SplitSlot},
};
use anyhow::Result;
use asyncgit::{
	sync::{self, CommitId, RepoPath, RepoPathRef},
	AsyncGitNotification, CommitFilesParams,
};
use crossterm::event::{Event, MouseButton, MouseEventKind};
use ratatui::layout::Position;

pub struct StashList {
	repo: RepoPathRef,
	list: CommitList,
	commit_details: CommitDetailsComponent,
	visible: bool,
	queue: Queue,
	key_config: SharedKeyConfig,
	options: SharedOptions,
	theme: crate::ui::style::SharedTheme,
	split: SplitPane,
}

impl StashList {
	///
	pub fn new(env: &Environment) -> Self {
		let mut list = CommitList::new(
			env,
			&strings::stashlist_title(&env.key_config),
		);
		list.set_empty_hint(format!(
			"{} [{}]",
			tr(
				"No stashes · save working changes with",
				"暂无储藏 · 按以下键保存当前变更："
			),
			env.key_config.get_hint(env.key_config.keys.stashing_save),
		));
		Self {
			visible: false,
			list,
			commit_details: CommitDetailsComponent::new(env),
			queue: env.queue.clone(),
			key_config: env.key_config.clone(),
			repo: env.repo.clone(),
			options: env.options.clone(),
			theme: env.theme.clone(),
			split: SplitPane::new(SplitSlot::Log),
		}
	}

	pub fn stash_count(&self) -> usize {
		self.list.len()
	}

	pub fn refresh_locale(&mut self) {
		self.list
			.set_title(strings::stashlist_title(&self.key_config));
		self.list.set_empty_hint(format!(
			"{} [{}]",
			tr(
				"No stashes · save working changes with",
				"暂无储藏 · 按以下键保存当前变更："
			),
			self.key_config
				.get_hint(self.key_config.keys.stashing_save),
		));
	}

	///
	pub fn update(&mut self) -> Result<()> {
		if self.is_visible() {
			let stashes = sync::get_stashes(&self.repo.borrow())?;
			self.list.set_commits(stashes.into_iter().collect());

			self.update_commit_details()?;
		}

		Ok(())
	}

	fn update_commit_details(&mut self) -> Result<()> {
		if self.is_visible() && self.commit_details.is_visible() {
			let commit = self.selected_commit();
			self.commit_details.set_commits(
				commit.map(CommitFilesParams::from),
				None,
			)?;
		}
		Ok(())
	}

	///
	pub fn update_git(
		&mut self,
		ev: AsyncGitNotification,
	) -> Result<()> {
		if self.visible
			&& matches!(ev, AsyncGitNotification::CommitFiles)
		{
			self.update_commit_details()?;
		}

		Ok(())
	}

	fn selected_commit(&self) -> Option<CommitId> {
		self.list.selected_entry().map(|e| e.id)
	}

	fn apply_stash(&self) {
		if let Some(e) = self.list.selected_entry() {
			self.queue.push(InternalEvent::ConfirmAction(
				Action::StashApply(e.id),
			));
		}
	}

	fn drop_stash(&self) {
		if self.list.marked_count() > 0 {
			self.queue.push(InternalEvent::ConfirmAction(
				Action::StashDrop(self.list.marked_commits()),
			));
		} else if let Some(e) = self.list.selected_entry() {
			self.queue.push(InternalEvent::ConfirmAction(
				Action::StashDrop(vec![e.id]),
			));
		}
	}

	fn pop_stash(&self) {
		if let Some(e) = self.list.selected_entry() {
			self.queue.push(InternalEvent::ConfirmAction(
				Action::StashPop(e.id),
			));
		}
	}

	fn inspect(&self) {
		if let Some(e) = self.list.selected_entry() {
			self.queue.push(InternalEvent::OpenPopup(
				StackablePopupOpen::InspectCommit(
					InspectCommitOpen::new(e.id),
				),
			));
		}
	}

	/// Called when a pending stash action has been confirmed
	pub fn action_confirmed(
		&mut self,
		repo: &RepoPath,
		action: &Action,
	) -> Result<()> {
		match action {
			Action::StashDrop(ids) => self.drop(repo, ids)?,
			Action::StashPop(id) => self.pop(repo, *id)?,
			Action::StashApply(id) => self.apply(repo, *id)?,
			_ => (),
		}

		Ok(())
	}

	fn drop(
		&mut self,
		repo: &RepoPath,
		ids: &[CommitId],
	) -> Result<()> {
		for id in ids {
			sync::stash_drop(repo, *id)?;
		}

		self.list.clear_marked();
		self.update()?;

		Ok(())
	}

	fn pop(&mut self, repo: &RepoPath, id: CommitId) -> Result<()> {
		sync::stash_pop(repo, id)?;

		self.list.clear_marked();
		self.update()?;

		self.queue.push(InternalEvent::TabSwitchStatus);

		Ok(())
	}

	fn apply(&mut self, repo: &RepoPath, id: CommitId) -> Result<()> {
		sync::stash_apply(repo, id, false)?;

		self.update()?;

		self.queue.push(InternalEvent::TabSwitchStatus);

		Ok(())
	}
}

impl DrawableComponent for StashList {
	fn draw(
		&self,
		f: &mut ratatui::Frame,
		rect: ratatui::layout::Rect,
	) -> Result<()> {
		let details_visible = self.commit_details.is_visible();
		let zoomed = details_visible && self.split.is_zoomed();
		let (list_rect, details_rect) = self.split.split(
			rect,
			&self.options,
			details_visible,
			zoomed,
		);
		if details_visible {
			if zoomed {
				self.commit_details.draw(f, details_rect)?;
			} else {
				self.list.draw(f, list_rect)?;
				self.commit_details.draw(f, details_rect)?;
				self.split.draw_handle(
					f.buffer_mut(),
					&self.options,
					&self.theme,
					true,
				);
			}
			self.commit_details.files().draw_popup(f)?;
		} else {
			self.list.draw(f, list_rect)?;
		}

		Ok(())
	}
}

impl Component for StashList {
	fn commands(
		&self,
		out: &mut Vec<CommandInfo>,
		force_all: bool,
	) -> CommandBlocking {
		if self.visible || force_all {
			self.list.commands(out, force_all);

			let selection_valid =
				self.list.selected_entry().is_some();
			out.push(CommandInfo::new(
				strings::commands::stashing_save(&self.key_config),
				true,
				true,
			));
			out.push(CommandInfo::new(
				strings::commands::stashlist_pop(&self.key_config),
				selection_valid,
				true,
			));
			out.push(CommandInfo::new(
				strings::commands::stashlist_apply(&self.key_config),
				selection_valid,
				true,
			));
			out.push(CommandInfo::new(
				strings::commands::stashlist_drop(
					&self.key_config,
					self.list.marked_count(),
				),
				selection_valid,
				true,
			));
			out.push(CommandInfo::new(
				strings::commands::stashlist_details_toggle(
					&self.key_config,
				),
				selection_valid,
				true,
			));
			out.push(CommandInfo::new(
				strings::commands::stashlist_inspect(
					&self.key_config,
				),
				selection_valid,
				self.commit_details.is_visible(),
			));
		}

		visibility_blocking(self)
	}

	#[allow(clippy::too_many_lines)]
	fn event(
		&mut self,
		ev: &crossterm::event::Event,
	) -> Result<EventState> {
		if self.is_visible() {
			if let Event::Mouse(mouse) = ev {
				let pos = Position::new(mouse.column, mouse.row);
				let list_area = self.split.left_area();
				let details_area = self.split.right_area();
				let split_visible = self.commit_details.is_visible()
					&& !self.split.is_zoomed();
				if self
					.split
					.handle_mouse(*mouse, &self.options, split_visible)
					.is_consumed()
				{
					return Ok(EventState::Consumed);
				}
				match mouse.kind {
					MouseEventKind::Down(MouseButton::Left) => {
						if self.commit_details.is_visible()
							&& details_area.contains(pos)
							&& self.commit_details.handle_mouse(*mouse)
						{
							return Ok(EventState::Consumed);
						}
						if list_area.contains(pos) {
							if self.commit_details.is_visible() {
								self.commit_details.focus_details();
							}
							if self.list.select_at_row(mouse.row) {
								self.update_commit_details()?;
							}
							return Ok(EventState::Consumed);
						}
					}
					MouseEventKind::ScrollDown
					| MouseEventKind::ScrollUp => {
						if self.commit_details.is_visible()
							&& details_area.contains(pos)
							&& self.commit_details.handle_mouse(*mouse)
						{
							return Ok(EventState::Consumed);
						}
						let down = matches!(
							mouse.kind,
							MouseEventKind::ScrollDown
						);
						if self.list.scroll_mouse(down)? {
							self.update_commit_details()?;
						}
						return Ok(EventState::Consumed);
					}
					_ => {}
				}
			}

			if self.list.event(ev)?.is_consumed() {
				self.update_commit_details()?;
				return Ok(EventState::Consumed);
			}

			if let Event::Key(k) = ev {
				if key_match(k, self.key_config.keys.pane_zoom)
					&& self.commit_details.is_visible()
				{
					if self.split.toggle_zoom() {
						self.commit_details.focus_details();
					}
					return Ok(EventState::Consumed);
				}
				if key_match(k, self.key_config.keys.enter) {
					self.commit_details.toggle_visible()?;
					if !self.commit_details.is_visible() {
						self.split.set_zoomed(false);
					}
					self.update_commit_details()?;
					return Ok(EventState::Consumed);
				} else if key_match(
					k,
					self.key_config.keys.stashing_save,
				) {
					self.queue.push(InternalEvent::PopupStashing(
						StashingOptions {
							stash_untracked: true,
							keep_index: false,
						},
					));
					return Ok(EventState::Consumed);
				} else if key_match(k, self.key_config.keys.stash_pop)
				{
					self.pop_stash();
					return Ok(EventState::Consumed);
				} else if key_match(
					k,
					self.key_config.keys.stash_apply,
				) {
					self.apply_stash();
					return Ok(EventState::Consumed);
				} else if key_match(
					k,
					self.key_config.keys.stash_drop,
				) {
					self.drop_stash();
					return Ok(EventState::Consumed);
				} else if key_match(
					k,
					self.key_config.keys.move_right,
				) && self.commit_details.is_visible()
				{
					self.inspect();
					return Ok(EventState::Consumed);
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
		self.update()?;
		Ok(())
	}
}
