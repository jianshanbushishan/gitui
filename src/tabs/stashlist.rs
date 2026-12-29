use super::log_mouse::LogMouse;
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
	AsyncAppNotification,
};
use anyhow::Result;
use asyncgit::{
	asyncjob::{AsyncJob, AsyncSingleJob, RunParams},
	sync::{self, CommitId, RepoPath, RepoPathRef},
	AsyncGitNotification, CommitFilesParams,
};
use crossterm::event::Event;
use std::{cell::Cell, rc::Rc};

#[derive(Clone)]
struct LoadStashes {
	repo: RepoPath,
	generation: u64,
	result: Result<Vec<CommitId>, String>,
}

impl AsyncJob for LoadStashes {
	type Notification = AsyncAppNotification;
	type Progress = ();

	fn run(
		&mut self,
		_: RunParams<Self::Notification, ()>,
	) -> asyncgit::Result<Self::Notification> {
		self.result = sync::get_stashes(&self.repo)
			.map_err(|err| err.to_string());
		Ok(AsyncAppNotification::StashesLoaded)
	}
}

pub struct StashList {
	loader: AsyncSingleJob<LoadStashes>,
	generation: u64,
	loaded: bool,
	repo: RepoPathRef,
	can_stash: Rc<Cell<bool>>,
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
		list.set_empty_hint(tr("No stashes", "暂无储藏"));
		Self {
			loader: AsyncSingleJob::new(env.sender_app.clone()),
			generation: 0,
			loaded: false,
			visible: false,
			list,
			commit_details: CommitDetailsComponent::new(env),
			queue: env.queue.clone(),
			key_config: env.key_config.clone(),
			repo: env.repo.clone(),
			can_stash: env.can_stash.clone(),
			options: env.options.clone(),
			theme: env.theme.clone(),
			split: SplitPane::new(SplitSlot::Stashes),
		}
	}

	pub fn refresh_locale(&mut self) {
		self.list
			.set_title(strings::stashlist_title(&self.key_config));
		self.list.set_empty_hint(tr("No stashes", "暂无储藏"));
	}

	///
	pub fn update(&self) {
		if self.visible {
			self.loader.spawn(LoadStashes {
				repo: self.repo.borrow().clone(),
				generation: self.generation,
				result: Ok(Vec::new()),
			});
		}
	}

	pub fn finish_details(&mut self) {
		self.commit_details.finish_loading();
	}

	pub fn finish_loading_rows(&mut self) {
		self.list.finish_loading_rows();
	}

	pub fn loading(&self) -> bool {
		self.visible
			&& ((!self.loaded && self.loader.is_pending())
				|| self.list.loading_rows())
	}

	pub fn finish_loading(&mut self) -> Result<()> {
		let Some(job) = self.loader.take_last() else {
			return Ok(());
		};
		if !self.visible
			|| self.generation != job.generation
			|| *self.repo.borrow() != job.repo
		{
			return Ok(());
		}
		self.loaded = true;
		match job.result {
			Ok(ids) => {
				self.list
					.set_empty_hint(tr("No stashes", "暂无储藏"));
				self.list.set_commits(ids.into_iter().collect());
				self.update_commit_details()?;
			}
			Err(error) => {
				self.list.set_commits(indexmap::IndexSet::new());
				self.list.set_empty_hint(tr(
					"Cannot read stashes",
					"无法读取储藏",
				));
				self.update_commit_details()?;
				log::warn!("Could not refresh stashes: {error}");
			}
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
		self.inspect_file(None);
	}

	fn inspect_file(&self, file: Option<String>) {
		if let Some(e) = self.list.selected_entry() {
			self.queue.push(InternalEvent::OpenPopup(
				StackablePopupOpen::InspectCommit(
					InspectCommitOpen {
						file,
						..InspectCommitOpen::new(e.id)
					},
				),
			));
		}
	}

	pub fn clear_marked(&mut self) {
		self.list.clear_marked();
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
				self.can_stash.get(),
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
				selection_valid || self.commit_details.is_visible(),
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
				match LogMouse::route(
					*mouse,
					&mut self.split,
					&self.options,
					&mut self.list,
					&mut self.commit_details,
				)? {
					LogMouse::Done(state) => return Ok(state),
					LogMouse::SelectionChanged => {
						self.update_commit_details()?;
					}
					LogMouse::Inspect(file) => {
						self.inspect_file(file);
					}
				}
				return Ok(EventState::Consumed);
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
				if key_match(k, self.key_config.keys.enter)
					&& (self.selected_commit().is_some()
						|| self.commit_details.is_visible())
				{
					self.commit_details.toggle_visible()?;
					if !self.commit_details.is_visible() {
						self.split.set_zoomed(false);
					}
					self.update_commit_details()?;
					return Ok(EventState::Consumed);
				} else if key_match(
					k,
					self.key_config.keys.stashing_save,
				) && self.can_stash.get()
				{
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
		self.generation = self.generation.wrapping_add(1);
		self.loader.cancel();
	}

	fn show(&mut self) -> Result<()> {
		self.visible = true;
		if !self.loaded {
			self.list.set_empty_hint(tr(
				"Loading stashes…",
				"正在读取储藏…",
			));
		}
		self.update();
		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn empty_stash_list_only_offers_save_when_changes_exist() {
		let env = Environment::test_env();
		let mut tab = StashList::new(&env);
		tab.visible = true;
		for dirty in [false, true, false] {
			env.can_stash.set(dirty);
			let mut commands = Vec::new();
			tab.commands(&mut commands, false);
			assert_eq!(
				commands
					.iter()
					.filter(|cmd| cmd.show_in_quickbar())
					.count(),
				usize::from(dirty)
			);
			tab.event(&Event::Key(
				(&env.key_config.keys.stashing_save).into(),
			))
			.unwrap();
			assert_eq!(
				matches!(
					env.queue.pop(),
					Some(InternalEvent::PopupStashing(_))
				),
				dirty
			);
		}
	}
}
