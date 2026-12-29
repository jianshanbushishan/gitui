use crate::{
	app::Environment,
	components::{
		time_to_string, visibility_blocking, CommandBlocking,
		CommandInfo, Component, DrawableComponent, EventState,
		FuzzyFinderTarget, InputType, ScrollType, TextInputComponent,
		VerticalScroll,
	},
	i18n::{current_language, tr, UiLanguage},
	keys::{key_match, key_match_punctuation, SharedKeyConfig},
	options::SharedOptions,
	popups::InspectCommitOpen,
	queue::{Action, InternalEvent, Queue, StackablePopupOpen},
	repo_operation::RepoOperation,
	strings,
	ui::{self, style::SharedTheme, SplitPane, SplitSlot},
	AsyncAppNotification, AsyncNotification,
};
use anyhow::Result;
use asyncgit::{
	asyncjob::{AsyncJob, AsyncSingleJob, RunParams},
	remote_tags::AsyncRemoteTagsJob,
	sync::{
		self,
		branch::{BranchDetails, LocalBranch, RemoteBranch},
		get_branches_info, get_remote_url, get_remotes,
		get_tags_with_metadata, BranchInfo, BranchType, CommitId,
		CommitInfo, RepoPath, RepoPathRef, TagWithMetadata,
	},
	AsyncGitNotification,
};
use crossterm::event::{
	Event, KeyCode, KeyEvent, MouseButton, MouseEventKind,
};
use ratatui::{
	layout::{Constraint, Direction, Layout, Position, Rect},
	style::Modifier,
	text::{Line, Span},
	widgets::{Block, BorderType, Borders, Paragraph, Tabs, Wrap},
	Frame,
};
use std::{
	cell::{Cell, RefCell},
	collections::HashSet,
	rc::Rc,
};
use unicode_truncate::UnicodeTruncateStr;
use unicode_width::UnicodeWidthStr;

const INSPECTOR_COMMIT_LIMIT: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefsSubTab {
	Local,
	Remote,
	Tags,
	Remotes,
}

impl RefsSubTab {
	const ALL: [Self; 4] =
		[Self::Local, Self::Remote, Self::Tags, Self::Remotes];

	const fn index(self) -> usize {
		match self {
			Self::Local => 0,
			Self::Remote => 1,
			Self::Tags => 2,
			Self::Remotes => 3,
		}
	}

	const fn next(self) -> Self {
		match self {
			Self::Local => Self::Remote,
			Self::Remote => Self::Tags,
			Self::Tags => Self::Remotes,
			Self::Remotes => Self::Local,
		}
	}

	const fn prev(self) -> Self {
		match self {
			Self::Local => Self::Remotes,
			Self::Remote => Self::Local,
			Self::Tags => Self::Remote,
			Self::Remotes => Self::Tags,
		}
	}
}

#[derive(Clone)]
struct RefsLoadJob {
	repo: RepoPath,
	generation: u64,
	has_remotes: bool,
	local: Vec<BranchInfo>,
	remote: Vec<BranchInfo>,
	tags: Vec<TagWithMetadata>,
	remotes: Vec<(String, Option<String>)>,
}

impl RefsLoadJob {
	fn load(&mut self) {
		let has_remotes =
			sync::has_remote_branches(&self.repo).unwrap_or(false);
		let mut local =
			get_branches_info(&self.repo, true).unwrap_or_default();
		let mut remote = if has_remotes {
			get_branches_info(&self.repo, false).unwrap_or_default()
		} else {
			Vec::new()
		};
		// Skip symbolic remote HEAD aliases while preserving real branches ending in /HEAD.
		remote.retain(|branch| {
			!(branch.name.ends_with("/HEAD")
				&& matches!(
					branch.details,
					BranchDetails::Remote(RemoteBranch {
						is_symbolic: true,
						..
					})
				))
		});
		let sort_fn = |a: &BranchInfo, b: &BranchInfo| {
			b.top_commit_time
				.cmp(&a.top_commit_time)
				.then_with(|| a.name.cmp(&b.name))
		};
		local.sort_unstable_by(sort_fn);
		remote.sort_unstable_by(sort_fn);

		let tags =
			get_tags_with_metadata(&self.repo).unwrap_or_default();
		let names = get_remotes(&self.repo).unwrap_or_default();
		let mut remotes = Vec::with_capacity(names.len());
		for name in names {
			let url = get_remote_url(&self.repo, &name).ok().flatten();
			remotes.push((name, url));
		}

		self.has_remotes = has_remotes || !remote.is_empty() || !remotes.is_empty();
		self.local = local;
		self.remote = remote;
		self.tags = tags;
		self.remotes = remotes;
	}
}

impl AsyncJob for RefsLoadJob {
	type Notification = AsyncAppNotification;
	type Progress = ();

	fn run(
		&mut self,
		_: RunParams<Self::Notification, ()>,
	) -> asyncgit::Result<Self::Notification> {
		self.load();
		Ok(AsyncAppNotification::RefsData)
	}
}

#[derive(Clone)]
struct RefsInspectorJob {
	repo: RepoPath,
	generation: u64,
	target: CommitId,
	commits: Vec<CommitInfo>,
}

impl AsyncJob for RefsInspectorJob {
	type Notification = AsyncAppNotification;
	type Progress = ();

	fn run(
		&mut self,
		_: RunParams<Self::Notification, ()>,
	) -> asyncgit::Result<Self::Notification> {
		if let Ok(commits) = sync::get_branch_recent_commits(
			&self.repo,
			self.target,
			INSPECTOR_COMMIT_LIMIT,
		) {
			self.commits = commits;
		}
		Ok(AsyncAppNotification::RefsInspector)
	}
}

/// Unified workspace tab for local branches, remote branches, tags, and
/// remotes with an always-visible right-pane live inspector.
#[allow(clippy::struct_excessive_bools)]
pub struct RefsTab {
	repo: RepoPathRef,
	queue: Queue,
	theme: SharedTheme,
	key_config: SharedKeyConfig,
	options: SharedOptions,
	split: SplitPane,
	visible: bool,
	sub_tab: RefsSubTab,

	can_sync: Rc<Cell<bool>>,

	// Branch state
	all_local: Vec<BranchInfo>,
	local_branches: Vec<BranchInfo>,
	all_remote: Vec<BranchInfo>,
	remote_branches: Vec<BranchInfo>,
	has_remotes: bool,
	local_sel: usize,
	remote_sel: usize,

	// Tag state
	all_tags: Vec<TagWithMetadata>,
	tags: Vec<TagWithMetadata>,
	tags_sel: usize,
	missing_remote_tags: Option<HashSet<String>>,
	async_remote_tags: AsyncSingleJob<AsyncRemoteTagsJob>,

	// Remote state
	all_remotes: Vec<(String, Option<String>)>,
	remotes: Vec<(String, Option<String>)>,
	remotes_sel: usize,

	// Shared inline filter
	filtering: bool,
	filter_input: TextInputComponent,

	// Async data loader
	load_job: AsyncSingleJob<RefsLoadJob>,
	load_gen: u64,
	remote_tags_requested: bool,

	// Async right-pane inspector
	inspector_job: AsyncSingleJob<RefsInspectorJob>,
	inspector_gen: u64,
	inspector_target: Option<CommitId>,
	inspector_commits: Vec<CommitInfo>,

	// Scroll & mouse hit areas
	scroll: VerticalScroll,
	current_height: Cell<usize>,
	subtab_area: Cell<Rect>,
	subtab_hits: RefCell<Vec<(u16, u16, RefsSubTab)>>,
	list_area: Cell<Rect>,
}

impl RefsTab {
	pub fn new(env: &Environment) -> Self {
		let mut filter_input = TextInputComponent::new(
			env,
			"",
			tr("search refs…", "搜索分支 / 标签 / 远端…"),
			false,
		)
		.with_input_type(InputType::Singleline);
		filter_input.embed();

		Self {
			repo: env.repo.clone(),
			queue: env.queue.clone(),
			theme: env.theme.clone(),
			key_config: env.key_config.clone(),
			options: env.options.clone(),
			split: SplitPane::new(SplitSlot::Refs),
			visible: false,
			can_sync: env.can_sync.clone(),
			sub_tab: RefsSubTab::Local,
			all_local: Vec::new(),
			local_branches: Vec::new(),
			all_remote: Vec::new(),
			remote_branches: Vec::new(),
			has_remotes: false,
			local_sel: 0,
			remote_sel: 0,
			all_tags: Vec::new(),
			tags: Vec::new(),
			tags_sel: 0,
			missing_remote_tags: None,
			async_remote_tags: AsyncSingleJob::new(
				env.sender_git.clone(),
			),
			all_remotes: Vec::new(),
			remotes: Vec::new(),
			remotes_sel: 0,
			filtering: false,
			filter_input,
			load_job: AsyncSingleJob::new(env.sender_app.clone()),
			load_gen: 0,
			remote_tags_requested: false,
			inspector_job: AsyncSingleJob::new(
				env.sender_app.clone(),
			),
			inspector_gen: 0,
			inspector_target: None,
			inspector_commits: Vec::new(),
			scroll: VerticalScroll::new(),
			current_height: Cell::new(10),
			subtab_area: Cell::new(Rect::default()),
			subtab_hits: RefCell::new(Vec::new()),
			list_area: Cell::new(Rect::default()),
		}
	}

	pub fn refresh_locale(&mut self) {
		self.filter_input.set_default_msg(
			tr("search refs…", "搜索分支 / 标签 / 远端…").to_owned(),
		);
	}

	pub const fn is_tags_subtab(&self) -> bool {
		matches!(self.sub_tab, RefsSubTab::Tags)
	}

	pub fn can_push_tags(&self) -> bool {
		self.can_sync.get()
			&& self.has_remotes
			&& !self.all_tags.is_empty()
			&& self
				.missing_remote_tags
				.as_ref()
				.is_none_or(|tags| !tags.is_empty())
	}

	pub fn unpushed_tags_count(&self) -> usize {
		self.missing_remote_tags.as_ref().map_or(0, HashSet::len)
	}

	pub fn any_work_pending(&self) -> bool {
		self.load_job.is_pending()
			|| (self.is_tags_subtab() && self.async_remote_tags.is_pending())
			|| self.inspector_job.is_pending()
	}

	pub fn open_sub_tab(&mut self, sub: RefsSubTab) {
		self.sub_tab = sub;
		if self.visible {
			self.refresh_all();
		}
	}

	fn spawn_load_job(&mut self) {
		self.load_gen = self.load_gen.wrapping_add(1);
		self.load_job.spawn_io(RefsLoadJob {
			repo: self.repo.borrow().clone(),
			generation: self.load_gen,
			has_remotes: false,
			local: Vec::new(),
			remote: Vec::new(),
			tags: Vec::new(),
			remotes: Vec::new(),
		});
	}

	fn apply_loaded_data(&mut self, job: RefsLoadJob) {
		self.has_remotes = job.has_remotes;
		self.all_local = job.local;
		self.all_remote = job.remote;
		if self
			.all_tags
			.iter()
			.map(|t| &t.name)
			.ne(job.tags.iter().map(|t| &t.name))
			|| self.all_remotes != job.remotes
		{
			self.missing_remote_tags = None;
			self.remote_tags_requested = false;
		}
		self.all_tags = job.tags;
		self.all_remotes = job.remotes;
		self.apply_filter();
		self.request_inspector_for_selection();
		self.refresh_remote_tags_async();
	}

	#[cfg(test)]
	fn load_sync(&mut self) {
		let mut job = RefsLoadJob {
			repo: self.repo.borrow().clone(),
			generation: self.load_gen,
			has_remotes: false,
			local: Vec::new(),
			remote: Vec::new(),
			tags: Vec::new(),
			remotes: Vec::new(),
		};
		job.load();
		self.apply_loaded_data(job);
	}

	pub fn refresh_all(&mut self) {
		self.remote_tags_requested = false;
		self.spawn_load_job();
	}

	pub fn update(&mut self) {
		if self.visible && !self.load_job.is_pending() {
			self.spawn_load_job();
		}
	}

	pub fn update_branches(&mut self) {
		self.spawn_load_job();
	}

	pub fn update_tags(&mut self) {
		self.spawn_load_job();
	}

	pub fn update_remotes(&mut self) {
		self.spawn_load_job();
	}

	fn refresh_remote_tags_async(&mut self) {
		if !self.visible || !self.is_tags_subtab() || !self.has_remotes
			|| self.remote_tags_requested || self.all_tags.is_empty()
		{
			return;
		}
		self.remote_tags_requested = true;
		self.async_remote_tags.spawn_io(AsyncRemoteTagsJob::new(
			self.repo.borrow().clone(),
			None,
		));
	}

	pub fn update_async(&mut self, ev: AsyncNotification) {
		match ev {
			AsyncNotification::App(
				AsyncAppNotification::RefsData,
			) => {
				if let Some(job) = self.load_job.take_last() {
					if job.generation == self.load_gen {
						self.apply_loaded_data(job);
					}
				}
			}
			AsyncNotification::App(
				AsyncAppNotification::RefsInspector,
			) => {
				if let Some(job) = self.inspector_job.take_last() {
					if job.generation == self.inspector_gen {
						self.inspector_commits = job.commits;
					}
				}
			}
			AsyncNotification::Git(
				AsyncGitNotification::RemoteTags,
			) => {
				if let Some(job) = self.async_remote_tags.take_last()
				{
					if let Some(Ok(missing)) = job.result() {
						self.missing_remote_tags = Some(
							missing
								.into_iter()
								.map(|t| {
									t.strip_prefix("refs/tags/")
										.map_or_else(
											|| t.clone(),
											str::to_owned,
										)
								})
								.collect(),
						);
					}
				}
			}
			AsyncNotification::Git(
				AsyncGitNotification::PushTags,
			) => {
				self.remote_tags_requested = false;
				self.missing_remote_tags = None;
				self.refresh_remote_tags_async();
			}
			AsyncNotification::Git(AsyncGitNotification::Push)
				if self.visible =>
			{
				self.update_branches();
			}
			_ => {}
		}
	}

	pub fn branch_finder_update(&mut self, idx: usize) {
		match self.sub_tab {
			RefsSubTab::Local => {
				self.local_sel =
					idx.min(self.local_branches.len().saturating_sub(1));
			}
			RefsSubTab::Remote => {
				self.remote_sel =
					idx.min(self.remote_branches.len().saturating_sub(1));
			}
			_ => {}
		}
		self.request_inspector_for_selection();
	}

	fn apply_filter(&mut self) {
		let query = self.filter_input.get_text().trim().to_lowercase();

		let prev_local_ref = self
			.local_branches
			.get(self.local_sel)
			.map(|b| b.reference.clone());
		self.local_branches = if query.is_empty() {
			self.all_local.clone()
		} else {
			self.all_local
				.iter()
				.filter(|b| {
					b.name.to_lowercase().contains(&query)
						|| Self::remote_text(b).is_some_and(|r| {
							r.to_lowercase().contains(&query)
						})
						|| b.top_commit_message
							.to_lowercase()
							.contains(&query)
				})
				.cloned()
				.collect()
		};
		self.local_sel = prev_local_ref
			.and_then(|r| {
				self.local_branches
					.iter()
					.position(|b| b.reference == r)
			})
			.unwrap_or_else(|| {
				self.local_sel
					.min(self.local_branches.len().saturating_sub(1))
			});

		let prev_remote_ref = self
			.remote_branches
			.get(self.remote_sel)
			.map(|b| b.reference.clone());
		self.remote_branches = if query.is_empty() {
			self.all_remote.clone()
		} else {
			self.all_remote
				.iter()
				.filter(|b| {
					b.name.to_lowercase().contains(&query)
						|| Self::remote_text(b).is_some_and(|r| {
							r.to_lowercase().contains(&query)
						})
						|| b.top_commit_message
							.to_lowercase()
							.contains(&query)
				})
				.cloned()
				.collect()
		};
		self.remote_sel = prev_remote_ref
			.and_then(|r| {
				self.remote_branches
					.iter()
					.position(|b| b.reference == r)
			})
			.unwrap_or_else(|| {
				self.remote_sel
					.min(self.remote_branches.len().saturating_sub(1))
			});

		let prev_tag = self
			.tags
			.get(self.tags_sel)
			.map(|tg| tg.name.clone());
		self.tags = if query.is_empty() {
			self.all_tags.clone()
		} else {
			self.all_tags
				.iter()
				.filter(|tg| {
					tg.name.to_lowercase().contains(&query)
						|| tg.message.to_lowercase().contains(&query)
						|| tg.author.to_lowercase().contains(&query)
				})
				.cloned()
				.collect()
		};
		self.tags_sel = prev_tag
			.and_then(|n| self.tags.iter().position(|tg| tg.name == n))
			.unwrap_or_else(|| {
				self.tags_sel.min(self.tags.len().saturating_sub(1))
			});

		self.filter_remotes(&query);
	}

	fn filter_remotes(&mut self, query: &str) {
		let previous = self
			.remotes
			.get(self.remotes_sel)
			.map(|(name, _)| name.clone());
		self.remotes = self
			.all_remotes
			.iter()
			.filter(|(name, url)| {
				query.is_empty()
					|| name.to_lowercase().contains(query)
					|| url.as_ref().is_some_and(|url| {
						url.to_lowercase().contains(query)
					})
			})
			.cloned()
			.collect();
		self.remotes_sel = previous
			.and_then(|n| {
				self.remotes.iter().position(|(name, _)| *name == n)
			})
			.unwrap_or_else(|| {
				self.remotes_sel
					.min(self.remotes.len().saturating_sub(1))
			});
	}

	const fn current_list_len(&self) -> usize {
		match self.sub_tab {
			RefsSubTab::Local => self.local_branches.len(),
			RefsSubTab::Remote => self.remote_branches.len(),
			RefsSubTab::Tags => self.tags.len(),
			RefsSubTab::Remotes => self.remotes.len(),
		}
	}

	const fn current_selection(&self) -> usize {
		match self.sub_tab {
			RefsSubTab::Local => self.local_sel,
			RefsSubTab::Remote => self.remote_sel,
			RefsSubTab::Tags => self.tags_sel,
			RefsSubTab::Remotes => self.remotes_sel,
		}
	}

	fn set_current_selection(&mut self, idx: usize) {
		let max = self.current_list_len().saturating_sub(1);
		let clamped = idx.min(max);
		match self.sub_tab {
			RefsSubTab::Local => self.local_sel = clamped,
			RefsSubTab::Remote => self.remote_sel = clamped,
			RefsSubTab::Tags => self.tags_sel = clamped,
			RefsSubTab::Remotes => self.remotes_sel = clamped,
		}
		self.request_inspector_for_selection();
	}

	fn move_selection(&mut self, scroll: ScrollType) {
		let len = self.current_list_len();
		if len == 0 {
			return;
		}
		let cur = self.current_selection();
		let page = self.current_height.get().max(1);
		let next = match scroll {
			ScrollType::Up => cur.saturating_sub(1),
			ScrollType::Down => cur.saturating_add(1).min(len - 1),
			ScrollType::PageUp => cur.saturating_sub(page),
			ScrollType::PageDown => {
				cur.saturating_add(page).min(len - 1)
			}
			ScrollType::Home => 0,
			ScrollType::End => len - 1,
		};
		self.set_current_selection(next);
	}

	fn selected_branch(&self) -> Option<&BranchInfo> {
		match self.sub_tab {
			RefsSubTab::Local => {
				self.local_branches.get(self.local_sel)
			}
			RefsSubTab::Remote => {
				self.remote_branches.get(self.remote_sel)
			}
			_ => None,
		}
	}

	fn selected_tag(&self) -> Option<&TagWithMetadata> {
		if matches!(self.sub_tab, RefsSubTab::Tags) {
			self.tags.get(self.tags_sel)
		} else {
			None
		}
	}

	fn selected_remote(&self) -> Option<&(String, Option<String>)> {
		if matches!(self.sub_tab, RefsSubTab::Remotes) {
			self.remotes.get(self.remotes_sel)
		} else {
			None
		}
	}

	fn selected_commit(&self) -> Option<CommitId> {
		match self.sub_tab {
			RefsSubTab::Local | RefsSubTab::Remote => {
				self.selected_branch().map(|b| b.top_commit)
			}
			RefsSubTab::Tags => {
				self.selected_tag().map(|tg| tg.commit_id)
			}
			RefsSubTab::Remotes => None,
		}
	}

	fn request_inspector_for_selection(&mut self) {
		let target = self.selected_commit();
		if target == self.inspector_target {
			return;
		}
		self.inspector_target = target;
		self.inspector_commits.clear();
		self.inspector_gen = self.inspector_gen.wrapping_add(1);
		if let Some(target_id) = target {
			self.inspector_job.spawn_io(RefsInspectorJob {
				repo: self.repo.borrow().clone(),
				generation: self.inspector_gen,
				target: target_id,
				commits: Vec::new(),
			});
		}
	}

	fn remote_text(branch: &BranchInfo) -> Option<&str> {
		match &branch.details {
			BranchDetails::Remote(d) => d.remote_url.as_deref(),
			BranchDetails::Local(d) => {
				d.remote_branch_name.as_deref()
			}
		}
	}

	fn branch_status_text(branch: &BranchInfo) -> String {
		match &branch.details {
			BranchDetails::Local(LocalBranch {
				ahead_behind: Some((ahead, behind)),
				..
			}) if *ahead > 0 || *behind > 0 => {
				match (*ahead > 0, *behind > 0) {
					(true, true) => format!("↑{ahead}↓{behind}"),
					(true, false) => format!("↑{ahead}"),
					(false, true) => format!("↓{behind}"),
					(false, false) => String::new(),
				}
			}
			BranchDetails::Local(LocalBranch {
				has_upstream: true,
				..
			}) => "↑".to_owned(),
			BranchDetails::Remote(RemoteBranch {
				has_tracking: true,
				..
			}) => "↓".to_owned(),
			_ => String::new(),
		}
	}

	fn truncate_text(text: &str, width: usize) -> String {
		const ELLIPSIS: &str = "...";
		if text.width() <= width {
			return text.to_owned();
		}
		format!(
			"{}{}",
			text.unicode_truncate(
				width.saturating_sub(ELLIPSIS.len())
			)
			.0,
			ELLIPSIS.unicode_truncate(width).0,
		)
	}

	fn switch_sub_tab(&mut self, next: RefsSubTab) {
		if self.sub_tab != next {
			self.sub_tab = next;
			self.refresh_remote_tags_async();
			self.scroll.reset();
			self.request_inspector_for_selection();
		}
	}

	fn handle_filter_key(
		&mut self,
		ev: &Event,
		e: &KeyEvent,
	) -> Result<EventState> {
		if key_match(e, self.key_config.keys.exit_popup) {
			if !self.filter_input.get_text().is_empty() {
				self.filter_input.clear();
				self.apply_filter();
			}
			self.filtering = false;
			self.filter_input.hide();
			self.request_inspector_for_selection();
			return Ok(EventState::Consumed);
		}
		if key_match(e, self.key_config.keys.enter) {
			self.filtering = false;
			self.filter_input.hide();
			return Ok(EventState::Consumed);
		}
		if key_match(e, self.key_config.keys.popup_down)
			|| (e.code == KeyCode::Down && e.modifiers.is_empty())
		{
			self.move_selection(ScrollType::Down);
			return Ok(EventState::Consumed);
		}
		if key_match(e, self.key_config.keys.popup_up)
			|| (e.code == KeyCode::Up && e.modifiers.is_empty())
		{
			self.move_selection(ScrollType::Up);
			return Ok(EventState::Consumed);
		}
		if self.filter_input.event(ev)?.is_consumed() {
			self.apply_filter();
			self.request_inspector_for_selection();
		}
		Ok(EventState::Consumed)
	}

	#[allow(clippy::too_many_lines)]
	fn handle_branch_key(&self, k: &KeyEvent) -> EventState {
		let is_local = matches!(self.sub_tab, RefsSubTab::Local);
		let is_head = self
			.selected_branch()
			.and_then(BranchInfo::local_details)
			.is_some_and(|d| d.is_head);
		let branch_type = if is_local {
			BranchType::Local
		} else {
			BranchType::Remote
		};

		if key_match(k, self.key_config.keys.enter) && !is_head {
			if let Some(branch) = self.selected_branch().cloned() {
				self.queue.push(InternalEvent::RepoOperation(
					RepoOperation::CheckoutBranch {
						branch,
						check_changes: true,
						discard: false,
					},
				));
				return EventState::Consumed;
			}
		} else if key_match(k, self.key_config.keys.branch_view_log) {
			if let Some(branch) = self.selected_branch() {
				self.queue.push(InternalEvent::ViewBranchLog {
					reference: branch.reference.clone(),
					name: branch.name.clone(),
				});
				return EventState::Consumed;
			}
		} else if key_match(k, self.key_config.keys.create_branch)
			&& is_local
		{
			self.queue.push(InternalEvent::CreateBranch);
			return EventState::Consumed;
		} else if key_match(k, self.key_config.keys.rename_branch)
			&& is_local
		{
			if let Some(branch) = self.selected_branch() {
				self.queue.push(InternalEvent::RenameBranch(
					branch.reference.clone(),
					branch.name.clone(),
				));
				return EventState::Consumed;
			}
		} else if key_match(k, self.key_config.keys.delete_branch)
			&& !is_head
		{
			if let Some(branch) = self.selected_branch() {
				let reference = branch.reference.clone();
				self.queue.push(InternalEvent::ConfirmAction(
					if is_local {
						Action::DeleteLocalBranch(reference)
					} else {
						Action::DeleteRemoteBranch(reference)
					},
				));
				return EventState::Consumed;
			}
		} else if key_match(k, self.key_config.keys.merge_branch)
			&& !is_head
		{
			if let Some(branch) = self.selected_branch() {
				self.queue.push(InternalEvent::ConfirmAction(
					Action::MergeBranch(
						branch.name.clone(),
						branch_type,
					),
				));
				return EventState::Consumed;
			}
		} else if key_match(k, self.key_config.keys.rebase_branch)
			&& !is_head
		{
			if let Some(branch) = self.selected_branch() {
				self.queue.push(InternalEvent::ConfirmAction(
					Action::RebaseBranch(
						branch.name.clone(),
						branch_type,
					),
				));
				return EventState::Consumed;
			}
		} else if key_match(k, self.key_config.keys.compare_commits) {
			if let Some(commit_id) = self.selected_commit() {
				self.queue.push(InternalEvent::OpenPopup(
					StackablePopupOpen::CompareCommits(
						InspectCommitOpen::new(commit_id),
					),
				));
				return EventState::Consumed;
			}
		} else if key_match(k, self.key_config.keys.move_right) {
			if let Some(commit_id) = self.selected_commit() {
				self.queue.push(InternalEvent::OpenPopup(
					StackablePopupOpen::InspectCommit(
						InspectCommitOpen::new(commit_id),
					),
				));
				return EventState::Consumed;
			}
		} else if key_match(k, self.key_config.keys.reset_branch) {
			if let Some(commit_id) = self.selected_commit() {
				self.queue
					.push(InternalEvent::OpenResetPopup(commit_id));
				return EventState::Consumed;
			}
		} else if key_match(k, self.key_config.keys.fetch)
			&& self.can_sync.get()
			&& self.has_remotes
		{
			self.queue.push(InternalEvent::FetchRemotes);
			return EventState::Consumed;
		} else if key_match(k, self.key_config.keys.branch_find) {
			let list = if is_local {
				&self.local_branches
			} else {
				&self.remote_branches
			};
			let names = list.iter().map(|b| b.name.clone()).collect();
			self.queue.push(InternalEvent::OpenFuzzyFinder(
				names,
				FuzzyFinderTarget::Branches,
			));
			return EventState::Consumed;
		}
		EventState::NotConsumed
	}

	fn handle_tag_key(&self, k: &KeyEvent) -> EventState {
		if key_match(k, self.key_config.keys.enter)
			|| key_match(k, self.key_config.keys.select_tag)
		{
			if let Some(tag) = self.selected_tag() {
				self.queue.push(
					InternalEvent::SelectCommitInRevlog(
						tag.commit_id,
					),
				);
				return EventState::Consumed;
			}
		} else if key_match(k, self.key_config.keys.delete_tag) {
			if let Some(tag) = self.selected_tag() {
				self.queue.push(InternalEvent::ConfirmAction(
					Action::DeleteTag(tag.name.clone()),
				));
				return EventState::Consumed;
			}
		} else if key_match(k, self.key_config.keys.push)
			&& self.can_push_tags()
		{
			self.queue
				.push(InternalEvent::ConfirmAction(Action::PushTags));
			return EventState::Consumed;
		} else if key_match(
			k,
			self.key_config.keys.log_checkout_commit,
		) {
			if let Some(tag) = self.selected_tag() {
				self.queue.push(InternalEvent::RepoOperation(
					RepoOperation::CheckoutCommit(tag.commit_id),
				));
				return EventState::Consumed;
			}
		} else if key_match(k, self.key_config.keys.move_right) {
			if let Some(tag) = self.selected_tag() {
				self.queue.push(InternalEvent::OpenPopup(
					StackablePopupOpen::InspectCommit(
						InspectCommitOpen::new(tag.commit_id),
					),
				));
				return EventState::Consumed;
			}
		}
		EventState::NotConsumed
	}

	fn handle_remote_key(&self, k: &KeyEvent) -> EventState {
		if key_match(k, self.key_config.keys.fetch)
			&& self.can_sync.get()
			&& !self.remotes.is_empty()
		{
			self.queue.push(InternalEvent::FetchRemotes);
			return EventState::Consumed;
		} else if key_match(k, self.key_config.keys.add_remote) {
			self.queue.push(InternalEvent::CreateRemote);
			return EventState::Consumed;
		} else if key_match(k, self.key_config.keys.update_remote_name)
		{
			if let Some((name, _)) = self.selected_remote() {
				self.queue
					.push(InternalEvent::RenameRemote(name.clone()));
				return EventState::Consumed;
			}
		} else if key_match(k, self.key_config.keys.update_remote_url)
		{
			if let Some((name, url)) = self.selected_remote() {
				self.queue.push(InternalEvent::UpdateRemoteUrl(
					name.clone(),
					url.clone().unwrap_or_default(),
				));
				return EventState::Consumed;
			}
		} else if key_match(k, self.key_config.keys.delete_remote)
			|| key_match(k, self.key_config.keys.delete_branch)
		{
			if let Some((name, _)) = self.selected_remote() {
				self.queue.push(InternalEvent::ConfirmAction(
					Action::DeleteRemote(name.clone()),
				));
				return EventState::Consumed;
			}
		}
		EventState::NotConsumed
	}

	fn draw_subtabs(&self, f: &mut Frame, area: Rect) {
		self.subtab_area.set(area);
		let unpushed = self.unpushed_tags_count();
		let mut labels = [
			format!(
				"{} ({})",
				tr("Local", "本地分支"),
				self.local_branches.len()
			),
			format!(
				"{} ({})",
				tr("Remote", "远程分支"),
				self.remote_branches.len()
			),
			if unpushed > 0 {
				format!(
					"{} ({} ↑{})",
					tr("Tags", "标签"),
					self.tags.len(),
					unpushed
				)
			} else {
				format!("{} ({})", tr("Tags", "标签"), self.tags.len())
			},
			format!(
				"{} ({})",
				tr("Remotes", "远程仓库"),
				self.remotes.len()
			),
		];
		let divider = strings::tab_divider(&self.key_config);
		let divider_w_usize = divider.width();
		let full_w: usize = labels
			.iter()
			.map(|l| l.width() + 2)
			.sum::<usize>()
			+ divider_w_usize * 3;
		if full_w > usize::from(area.width) {
			labels = match current_language() {
				UiLanguage::En => [
					format!("Loc({})", self.local_branches.len()),
					format!("Rem({})", self.remote_branches.len()),
					format!("Tag({})", self.tags.len()),
					format!("Url({})", self.remotes.len()),
				],
				UiLanguage::Zh => [
					format!("本地({})", self.local_branches.len()),
					format!("远程({})", self.remote_branches.len()),
					format!("标签({})", self.tags.len()),
					format!("远端({})", self.remotes.len()),
				],
			};
		}
		let divider_w = u16::try_from(divider_w_usize).unwrap_or(3);
		let mut hits = self.subtab_hits.borrow_mut();
		hits.clear();
		let mut cx = area.x;
		for (i, label) in labels.iter().enumerate() {
			if i > 0 {
				cx = cx.saturating_add(divider_w);
			}
			let w = u16::try_from(label.width() + 2).unwrap_or(0);
			hits.push((cx, cx.saturating_add(w), RefsSubTab::ALL[i]));
			cx = cx.saturating_add(w);
		}
		drop(hits);

		let tabs: Vec<Line<'_>> =
			labels.iter().map(|l| Line::from(l.as_str())).collect();
		f.render_widget(
			Tabs::new(tabs)
				.block(
					Block::default()
						.borders(Borders::BOTTOM)
						.border_style(self.theme.block(false)),
				)
				.style(self.theme.tab(false))
				.highlight_style(self.theme.tab(true))
				.divider(divider)
				.select(self.sub_tab.index()),
			area,
		);
	}

	fn draw_filter_bar(&self, f: &mut Frame, area: Rect) -> Result<()> {
		let h = Layout::default()
			.direction(Direction::Horizontal)
			.constraints([
				Constraint::Length(8),
				Constraint::Min(1),
			])
			.split(area);
		f.render_widget(
			Paragraph::new(Span::styled(
				tr("Search: ", "搜索："),
				self.theme.title(true),
			)),
			h[0],
		);
		if self.filtering {
			self.filter_input.draw(f, h[1])?;
		} else {
			f.render_widget(
				Paragraph::new(Span::styled(
					self.filter_input.get_text(),
					self.theme.text(false, false),
				)),
				h[1],
			);
		}
		Ok(())
	}

	#[allow(clippy::too_many_lines)]
	fn build_list_lines(
		&self,
		width: usize,
		height: usize,
	) -> Vec<Line<'_>> {
		let top = self.scroll.get_top();
		let sel = self.current_selection();
		match self.sub_tab {
			RefsSubTab::Local | RefsSubTab::Remote => {
				let list = if matches!(self.sub_tab, RefsSubTab::Local)
				{
					&self.local_branches
				} else {
					&self.remote_branches
				};
				if list.is_empty() {
					return vec![Line::from(Span::styled(
						tr("No branches", "暂无分支"),
						self.theme.text(false, false),
					))];
				}
				list.iter()
					.enumerate()
					.skip(top)
					.take(height)
					.map(|(i, b)| {
						let selected = i == sel;
						let is_head = b
							.local_details()
							.is_some_and(|d| d.is_head);
						let marker = if is_head { "* " } else { "  " };
						let status = Self::branch_status_text(b);
						let status_w = if status.is_empty() {
							0
						} else {
							status.width() + 1
						};
						let name_max = width
							.saturating_sub(2 + status_w)
							.max(4);
						let name =
							Self::truncate_text(&b.name, name_max);
						let pad = width.saturating_sub(
							2 + name.width() + status_w,
						);
						let mut spans = vec![
							Span::styled(
								marker,
								self.theme.commit_author(selected),
							),
							Span::styled(
								name,
								self.theme.branch(selected, is_head),
							),
							Span::styled(
								" ".repeat(pad),
								self.theme.text(true, selected),
							),
						];
						if !status.is_empty() {
							spans.push(Span::styled(
								format!(" {status}"),
								self.theme.commit_author(selected),
							));
						}
						Line::from(spans)
					})
					.collect()
			}
			RefsSubTab::Tags => {
				if self.tags.is_empty() {
					return vec![Line::from(Span::styled(
						tr("No tags", "暂无标签"),
						self.theme.text(false, false),
					))];
				}
				self.tags
					.iter()
					.enumerate()
					.skip(top)
					.take(height)
					.map(|(i, tg)| {
						let selected = i == sel;
						let unpushed = self
							.missing_remote_tags
							.as_ref()
							.is_some_and(|m| m.contains(&tg.name));
						let prefix = if unpushed { "↑ " } else { "  " };
						let ann =
							if tg.annotation.is_some() { " @" } else { "" };
						let date = time_to_string(tg.time, true);
						let right_w = date.width() + 1;
						let name_max = width
							.saturating_sub(2 + ann.width() + right_w)
							.max(4);
						let name =
							Self::truncate_text(&tg.name, name_max);
						let pad = width.saturating_sub(
							2 + name.width() + ann.width() + right_w,
						);
						Line::from(vec![
							Span::styled(
								prefix,
								if selected {
									self.theme.text(true, true)
								} else {
									self.theme.warning()
								},
							),
							Span::styled(
								name,
								self.theme.tags(selected),
							),
							Span::styled(
								ann,
								self.theme.text(false, selected),
							),
							Span::styled(
								" ".repeat(pad),
								self.theme.text(true, selected),
							),
							Span::styled(
								format!(" {date}"),
								self.theme.commit_time(selected),
							),
						])
					})
					.collect()
			}
			RefsSubTab::Remotes => {
				if self.remotes.is_empty() {
					return vec![Line::from(Span::styled(
						if self.all_remotes.is_empty() {
							tr(
								"No remotes configured",
								"尚未配置远程仓库",
							)
						} else {
							tr(
								"No matching remotes",
								"没有匹配的远程仓库",
							)
						},
						self.theme.text(false, false),
					))];
				}
				self.remotes
					.iter()
					.enumerate()
					.skip(top)
					.take(height)
					.map(|(i, (name, _url))| {
						let selected = i == sel;
						let count = self
							.all_remote
							.iter()
							.filter(|b| {
								b.name.starts_with(&format!("{name}/"))
							})
							.count();
						let suffix = format!(
							" ({count} {})",
							tr("br", "分支")
						);
						let name_max = width
							.saturating_sub(suffix.width() + 1)
							.max(4);
						let disp_name =
							Self::truncate_text(name, name_max);
						let pad = width.saturating_sub(
							disp_name.width() + suffix.width(),
						);
						Line::from(vec![
							Span::styled(
								disp_name,
								self.theme
									.branch(selected, false)
									.add_modifier(Modifier::BOLD),
							),
							Span::styled(
								" ".repeat(pad),
								self.theme.text(true, selected),
							),
							Span::styled(
								suffix,
								self.theme.text(false, selected),
							),
						])
					})
					.collect()
			}
		}
	}

	#[allow(clippy::too_many_lines)]
	fn draw_inspector(&self, f: &mut Frame, area: Rect) {
		let block = Block::default()
			.borders(Borders::ALL)
			.border_type(BorderType::Rounded)
			.border_style(self.theme.block(false))
			.title(Span::styled(
				tr(" Details ", " 实时详情 "),
				self.theme.title(false),
			));
		let inner = block.inner(area);
		f.render_widget(block, area);
		if inner.is_empty() {
			return;
		}

		let mut lines: Vec<Line<'_>> = Vec::new();
		match self.sub_tab {
			RefsSubTab::Local | RefsSubTab::Remote => {
				if let Some(b) = self.selected_branch() {
					let is_head = b
						.local_details()
						.is_some_and(|d| d.is_head);
					let mut header = vec![Span::styled(
						b.name.as_str(),
						self.theme.branch(false, is_head),
					)];
					if is_head {
						header.push(Span::styled(
							"  [HEAD]",
							self.theme.diff_line(
								asyncgit::DiffLineType::Add,
								false,
							),
						));
					}
					lines.push(Line::from(header));
					if let Some(remote) = Self::remote_text(b) {
						lines.push(Line::from(vec![
							Span::styled(
								tr("Upstream: ", "上游/远端："),
								self.theme.text(false, false),
							),
							Span::styled(
								remote,
								self.theme.text(true, false),
							),
						]));
					}
					let status = Self::branch_status_text(b);
					if !status.is_empty() {
						lines.push(Line::from(vec![
							Span::styled(
								tr("Sync: ", "同步状态："),
								self.theme.text(false, false),
							),
							Span::styled(
								status,
								self.theme.commit_author(false),
							),
						]));
					}
					lines.push(Line::from(vec![
						Span::styled(
							tr("Tip: ", "最新提交："),
							self.theme.text(false, false),
						),
						Span::styled(
							b.top_commit.get_short_string(),
							self.theme.commit_hash(false),
						),
						Span::styled(
							format!(
								"  {}",
								time_to_string(
									b.top_commit_time,
									false
								)
							),
							self.theme.commit_time(false),
						),
					]));
					lines.push(Line::from(Span::styled(
						b.top_commit_message.as_str(),
						self.theme.text(true, false),
					)));
					self.push_recent_commits_lines(&mut lines);
				} else {
					lines.push(Line::from(Span::styled(
						tr("No branch selected", "未选中分支"),
						self.theme.text(false, false),
					)));
				}
			}
			RefsSubTab::Tags => {
				if let Some(tg) = self.selected_tag() {
					let unpushed = self
						.missing_remote_tags
						.as_ref()
						.is_some_and(|m| m.contains(&tg.name));
					let sync_span = if unpushed {
						Span::styled(
							tr("  [↑ local only]", "  [↑ 未推送远端]"),
							self.theme.warning(),
						)
					} else {
						Span::styled(
							tr("  [✓ synced]", "  [✓ 已同步]"),
							self.theme.diff_line(
								asyncgit::DiffLineType::Add,
								false,
							),
						)
					};
					lines.push(Line::from(vec![
						Span::styled(
							tg.name.as_str(),
							self.theme.tags(false),
						),
						sync_span,
					]));
					lines.push(Line::from(vec![
						Span::styled(
							tr("Commit: ", "目标提交："),
							self.theme.text(false, false),
						),
						Span::styled(
							tg.commit_id.get_short_string(),
							self.theme.commit_hash(false),
						),
						Span::styled(
							format!(
								"  {}  {}",
								time_to_string(tg.time, false),
								tg.author
							),
							self.theme.commit_time(false),
						),
					]));
					lines.push(Line::default());
					lines.push(Line::from(Span::styled(
						tr("Annotation:", "标签附注："),
						self.theme.title(false),
					)));
					if let Some(ann) = &tg.annotation {
						for l in ann.lines() {
							lines.push(Line::from(Span::styled(
								l.to_owned(),
								self.theme.text(true, false),
							)));
						}
					} else {
						lines.push(Line::from(Span::styled(
							tr(
								"(lightweight tag, no annotation)",
								"（轻量标签，无附注信息）",
							),
							self.theme.text(false, false),
						)));
					}
					self.push_recent_commits_lines(&mut lines);
				} else {
					lines.push(Line::from(Span::styled(
						tr("No tag selected", "未选中标签"),
						self.theme.text(false, false),
					)));
				}
			}
			RefsSubTab::Remotes => {
				if let Some((name, url)) = self.selected_remote() {
					lines.push(Line::from(Span::styled(
						name.as_str(),
						self.theme
							.branch(false, true)
							.add_modifier(Modifier::BOLD),
					)));
					lines.push(Line::from(vec![
						Span::styled(
							"URL: ",
							self.theme.text(false, false),
						),
						Span::styled(
							url.as_deref().unwrap_or("(none)"),
							self.theme.text(true, false),
						),
					]));
					let prefix = format!("{name}/");
					let owned: Vec<&BranchInfo> = self
						.all_remote
						.iter()
						.filter(|b| b.name.starts_with(&prefix))
						.collect();
					lines.push(Line::default());
					lines.push(Line::from(Span::styled(
						match current_language() {
							UiLanguage::En => format!(
								"Remote branches ({}):",
								owned.len()
							),
							UiLanguage::Zh => format!(
								"关联远程分支（{}）：",
								owned.len()
							),
						},
						self.theme.title(false),
					)));
					for b in owned.iter().take(12) {
						lines.push(Line::from(vec![
							Span::styled(
								b.top_commit.get_short_string(),
								self.theme.commit_hash(false),
							),
							Span::styled(
								format!("  {}", b.name),
								self.theme.branch(false, false),
							),
						]));
					}
				} else {
					lines.push(Line::from(Span::styled(
						tr("No remote selected", "未选中远程仓库"),
						self.theme.text(false, false),
					)));
				}
			}
		}

		f.render_widget(
			Paragraph::new(lines).wrap(Wrap { trim: false }),
			inner,
		);
	}

	fn push_recent_commits_lines(&self, lines: &mut Vec<Line<'_>>) {
		lines.push(Line::default());
		lines.push(Line::from(Span::styled(
			tr("Recent commits:", "最近提交："),
			self.theme.title(false),
		)));
		if self.inspector_commits.is_empty() {
			let msg = if self.inspector_job.is_pending() {
				tr("Loading…", "加载中…")
			} else {
				tr("None", "暂无")
			};
			lines.push(Line::from(Span::styled(
				msg,
				self.theme.text(false, false),
			)));
			return;
		}
		for c in &self.inspector_commits {
			lines.push(Line::from(vec![
				Span::styled(
					c.id.get_short_string(),
					self.theme.commit_hash(false),
				),
				Span::styled(
					format!(" {}", time_to_string(c.time, false)),
					self.theme.commit_time(false),
				),
				Span::styled(
					format!(" {}", c.message),
					self.theme.text(true, false),
				),
			]));
		}
	}
}

impl DrawableComponent for RefsTab {
	fn draw(&self, f: &mut Frame, area: Rect) -> Result<()> {
		let zoomed = self.split.is_zoomed();
		let (left_rect, right_rect) =
			self.split.split(area, &self.options, true, zoomed);

		if zoomed {
			self.draw_inspector(f, right_rect);
			return Ok(());
		}

		let left_block = Block::default()
			.borders(Borders::ALL)
			.border_type(BorderType::Rounded)
			.border_style(self.theme.block(true));
		let left_inner = left_block.inner(left_rect);
		f.render_widget(left_block, left_rect);

		if !left_inner.is_empty() {
			let show_filter = self.filtering
				|| !self.filter_input.get_text().is_empty();
			let chunks = if show_filter {
				Layout::default()
					.direction(Direction::Vertical)
					.constraints([
						Constraint::Length(2),
						Constraint::Length(1),
						Constraint::Min(1),
					])
					.split(left_inner)
			} else {
				Layout::default()
					.direction(Direction::Vertical)
					.constraints([
						Constraint::Length(2),
						Constraint::Min(1),
					])
					.split(left_inner)
			};

			self.draw_subtabs(f, chunks[0]);
			let list_rect = if show_filter {
				self.draw_filter_bar(f, chunks[1])?;
				chunks[2]
			} else {
				chunks[1]
			};
			self.list_area.set(list_rect);
			let list_h = usize::from(list_rect.height).max(1);
			self.current_height.set(list_h);
			self.scroll.update(
				self.current_selection(),
				self.current_list_len(),
				list_h,
			);
			let lines = self.build_list_lines(
				usize::from(list_rect.width),
				list_h,
			);
			ui::render_lines(f.buffer_mut(), list_rect, &lines);
			self.scroll.draw(f, left_rect, &self.theme);
		}

		self.draw_inspector(f, right_rect);
		self.split
			.draw_handle(f.buffer_mut(), &self.options, &self.theme, true);
		Ok(())
	}
}

impl Component for RefsTab {
	#[allow(clippy::too_many_lines)]
	fn commands(
		&self,
		out: &mut Vec<CommandInfo>,
		force_all: bool,
	) -> CommandBlocking {
		if !self.visible && !force_all {
			return visibility_blocking(self);
		}
		out.push(CommandInfo::new(
			strings::commands::refs_switch_subtab(),
			true,
			true,
		));
		out.push(CommandInfo::new(
			strings::commands::inline_search(&self.key_config),
			true,
			true,
		));
		match self.sub_tab {
			RefsSubTab::Local | RefsSubTab::Remote => {
				let is_local =
					matches!(self.sub_tab, RefsSubTab::Local);
				let has_sel = self.selected_branch().is_some();
				let is_head = self
					.selected_branch()
					.and_then(BranchInfo::local_details)
					.is_some_and(|d| d.is_head);
				out.push(CommandInfo::new(
					strings::commands::select_branch_popup(
						&self.key_config,
					),
					has_sel && !is_head,
					true,
				));
				out.push(CommandInfo::new(
					strings::commands::branch_view_log(
						&self.key_config,
					),
					has_sel,
					true,
				));
				out.push(CommandInfo::new(
					strings::commands::open_branch_create_popup(
						&self.key_config,
					),
					true,
					is_local,
				));
				out.push(CommandInfo::new(
					strings::commands::merge_branch_popup(
						&self.key_config,
					),
					has_sel && !is_head,
					true,
				));
				out.push(CommandInfo::new(
					strings::commands::branch_popup_rebase(
						&self.key_config,
					),
					has_sel && !is_head,
					true,
				));
				out.push(
					CommandInfo::new(
						strings::commands::rename_branch_popup(
							&self.key_config,
						),
						has_sel && is_local,
						is_local,
					)
					.hidden(),
				);
				out.push(
					CommandInfo::new(
						strings::commands::delete_branch_popup(
							&self.key_config,
						),
						has_sel && !is_head,
						true,
					)
					.hidden(),
				);
				out.push(
					CommandInfo::new(
						strings::commands::fetch_remotes(
							&self.key_config,
						),
						self.can_sync.get() && self.has_remotes,
						true,
					)
					.hidden(),
				);
				out.push(
					CommandInfo::new(
						strings::commands::find_branch(
							&self.key_config,
						),
						true,
						true,
					)
					.hidden(),
				);
			}
			RefsSubTab::Tags => {
				let has_sel = self.selected_tag().is_some();
				out.push(CommandInfo::new(
					strings::commands::select_tag(&self.key_config),
					has_sel,
					true,
				));
				out.push(CommandInfo::new(
					strings::commands::push_tags(&self.key_config),
					self.can_push_tags(),
					true,
				));
				out.push(CommandInfo::new(
					strings::commands::delete_tag_popup(
						&self.key_config,
					),
					has_sel,
					true,
				));
			}
			RefsSubTab::Remotes => {
				let has_sel = self.selected_remote().is_some();
				out.push(CommandInfo::new(
					strings::commands::fetch_remotes(
						&self.key_config,
					),
					self.can_sync.get() && has_sel,
					true,
				));
				out.push(CommandInfo::new(
					strings::commands::create_remote(
						&self.key_config,
					),
					true,
					true,
				));
				out.push(CommandInfo::new(
					strings::commands::update_remote_url(
						&self.key_config,
					),
					has_sel,
					true,
				));
				out.push(CommandInfo::new(
					strings::commands::update_remote_name(
						&self.key_config,
					),
					has_sel,
					true,
				));
				out.push(CommandInfo::new(
					strings::commands::delete_remote_popup(
						&self.key_config,
					),
					has_sel,
					true,
				));
			}
		}
		CommandBlocking::PassingOn
	}

	#[allow(clippy::too_many_lines)]
	fn event(&mut self, ev: &Event) -> Result<EventState> {
		if !self.visible {
			return Ok(EventState::NotConsumed);
		}
		if let Event::Mouse(mouse) = ev {
			if self
				.split
				.handle_mouse(*mouse, &self.options, !self.split.is_zoomed())
				.is_consumed()
			{
				return Ok(EventState::Consumed);
			}
			let pos = Position::new(mouse.column, mouse.row);
			match mouse.kind {
				MouseEventKind::Down(MouseButton::Left) => {
					if self.subtab_area.get().contains(pos) {
						let clicked = self
							.subtab_hits
							.borrow()
							.iter()
							.find(|(s, e, _)| {
								mouse.column >= *s && mouse.column < *e
							})
							.map(|(_, _, tab)| *tab);
						if let Some(tab) = clicked {
							self.switch_sub_tab(tab);
							return Ok(EventState::Consumed);
						}
					}
					let list_area = self.list_area.get();
					if list_area.contains(pos) {
						let idx = self.scroll.get_top()
							+ usize::from(mouse.row - list_area.y);
						if idx < self.current_list_len() {
							self.set_current_selection(idx);
							return Ok(EventState::Consumed);
						}
					}
				}
				MouseEventKind::ScrollDown => {
					self.move_selection(ScrollType::Down);
					return Ok(EventState::Consumed);
				}
				MouseEventKind::ScrollUp => {
					self.move_selection(ScrollType::Up);
					return Ok(EventState::Consumed);
				}
				_ => {}
			}
			return Ok(EventState::NotConsumed);
		}

		if let Event::Key(k) = ev {
			if self.filtering {
				return self.handle_filter_key(ev, k);
			}
			if key_match_punctuation(
				k,
				self.key_config.keys.inline_filter,
			) {
				self.filtering = true;
				self.filter_input.show()?;
				return Ok(EventState::Consumed);
			}
			if k.code == KeyCode::Char(']') && k.modifiers.is_empty()
			{
				self.switch_sub_tab(self.sub_tab.next());
				return Ok(EventState::Consumed);
			}
			if k.code == KeyCode::Char('[') && k.modifiers.is_empty()
			{
				self.switch_sub_tab(self.sub_tab.prev());
				return Ok(EventState::Consumed);
			}
			if key_match(k, self.key_config.keys.pane_zoom) {
				self.split.toggle_zoom();
				return Ok(EventState::Consumed);
			}
			if key_match(k, self.key_config.keys.exit_popup)
				&& !self.filter_input.get_text().is_empty()
			{
				self.filter_input.clear();
				self.apply_filter();
				self.request_inspector_for_selection();
				return Ok(EventState::Consumed);
			}
			if key_match(k, self.key_config.keys.move_down)
				|| key_match(k, self.key_config.keys.popup_down)
			{
				self.move_selection(ScrollType::Down);
				return Ok(EventState::Consumed);
			}
			if key_match(k, self.key_config.keys.move_up)
				|| key_match(k, self.key_config.keys.popup_up)
			{
				self.move_selection(ScrollType::Up);
				return Ok(EventState::Consumed);
			}
			if key_match(k, self.key_config.keys.page_down) {
				self.move_selection(ScrollType::PageDown);
				return Ok(EventState::Consumed);
			}
			if key_match(k, self.key_config.keys.page_up) {
				self.move_selection(ScrollType::PageUp);
				return Ok(EventState::Consumed);
			}
			if key_match(k, self.key_config.keys.home) {
				self.move_selection(ScrollType::Home);
				return Ok(EventState::Consumed);
			}
			if key_match(k, self.key_config.keys.end) {
				self.move_selection(ScrollType::End);
				return Ok(EventState::Consumed);
			}
			let state = match self.sub_tab {
				RefsSubTab::Local | RefsSubTab::Remote => {
					self.handle_branch_key(k)
				}
				RefsSubTab::Tags => self.handle_tag_key(k),
				RefsSubTab::Remotes => self.handle_remote_key(k),
			};
			return Ok(state);
		}
		Ok(EventState::NotConsumed)
	}

	fn is_visible(&self) -> bool {
		self.visible
	}

	fn is_input_mode(&self) -> bool {
		self.visible && self.filtering
	}

	fn hide(&mut self) {
		self.visible = false;
		self.filtering = false;
		self.filter_input.hide();
	}

	fn show(&mut self) -> Result<()> {
		self.visible = true;
		self.refresh_all();
		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crossterm::event::KeyModifiers;
	use ratatui::{backend::TestBackend, Terminal};

	#[test]
	fn refs_sync_keys_follow_the_shared_status() {
		let env = Environment::test_env();
		let mut tab = RefsTab::new(&env);
		tab.visible = true;
		tab.has_remotes = true;
		tab.remotes.push(("origin".into(), None));
		env.can_sync.set(true);
		assert!(!tab.can_push_tags());
		tab.all_tags.push(TagWithMetadata {
			name: "v1".into(),
			author: String::new(),
			time: 0,
			message: String::new(),
			commit_id: CommitId::default(),
			annotation: None,
		});
		tab.missing_remote_tags = Some(HashSet::new());
		assert!(!tab.can_push_tags());
		tab.missing_remote_tags = None;
		let keys = &env.key_config.keys;
		for clean in [false, true, false] {
			env.can_sync.set(clean);
			for (subtab, key) in [
				(RefsSubTab::Local, &keys.fetch),
				(RefsSubTab::Remote, &keys.fetch),
				(RefsSubTab::Remotes, &keys.fetch),
				(RefsSubTab::Tags, &keys.push),
			] {
				tab.sub_tab = subtab;
				tab.event(&Event::Key(KeyEvent::from(key))).unwrap();
				assert_eq!(
					env.queue.pop().is_some(),
					clean,
					"{subtab:?}"
				);
			}
		}
	}

	#[test]
	fn recent_commits_show_full_timestamp() {
		let mut tab = RefsTab::new(&Environment::test_env());
		let time = 1_700_000_001;
		tab.inspector_commits.push(CommitInfo {
			id: CommitId::default(),
			time,
			author: "Alice".into(),
			message: "initial".into(),
		});

		let mut lines = Vec::new();
		tab.push_recent_commits_lines(&mut lines);
		let row = lines.last().unwrap().to_string();
		assert!(row.contains(&time_to_string(time, false)));
	}

	#[test]
	fn refs_subtab_cycling_and_tag_live_annotation_render() {
		let env = Environment::test_env();
		let mut tab = RefsTab::new(&env);
		tab.visible = true;
		tab.all_tags = vec![TagWithMetadata {
			name: "v1.5.0-rc2".into(),
			author: "Lin Mei".into(),
			time: 0,
			message: "release candidate".into(),
			commit_id: CommitId::from_str_unchecked(&"a".repeat(40))
				.unwrap(),
			annotation: Some("修复水系蓄力动画".into()),
		}];
		tab.tags = tab.all_tags.clone();

		assert_eq!(tab.sub_tab, RefsSubTab::Local);
		tab.event(&Event::Key(KeyEvent::new(
			KeyCode::Char(']'),
			KeyModifiers::NONE,
		)))
		.unwrap();
		assert_eq!(tab.sub_tab, RefsSubTab::Remote);
		tab.event(&Event::Key(KeyEvent::new(
			KeyCode::Char(']'),
			KeyModifiers::NONE,
		)))
		.unwrap();
		assert_eq!(tab.sub_tab, RefsSubTab::Tags);

		let mut terminal =
			Terminal::new(TestBackend::new(100, 20)).unwrap();
		terminal
			.draw(|f| tab.draw(f, f.area()).unwrap())
			.unwrap();
		let rendered = terminal.backend().to_string();
		assert!(rendered.contains("v1.5.0-rc2"));
		assert!(rendered.contains("修复水系蓄力动画"));
	}

	#[test]
	fn refs_search_and_fuzzy_keys_are_distinct() -> Result<()> {
		let env = Environment::test_env();
		let mut tab = RefsTab::new(&env);
		tab.visible = true;
		tab.sub_tab = RefsSubTab::Local;
		let key = |ch, mods| {
			Event::Key(KeyEvent::new(KeyCode::Char(ch), mods))
		};
		tab.event(&key('f', KeyModifiers::ALT))?;
		assert!(matches!(
			env.queue.pop(),
			Some(InternalEvent::OpenFuzzyFinder(
				_,
				FuzzyFinderTarget::Branches
			))
		));
		tab.event(&key('f', KeyModifiers::NONE))?;
		assert!(tab.is_input_mode());
		Ok(())
	}

	#[test]
	fn remote_search_preserves_selection() -> Result<()> {
		let mut tab = RefsTab::new(&Environment::test_env());
		tab.visible = true;
		tab.sub_tab = RefsSubTab::Remotes;
		tab.all_remotes = vec![
			("origin".into(), None),
			("upstream".into(), Some("example.org/fork".into())),
		];
		tab.apply_filter();
		for ch in "f/f".chars() {
			tab.event(&Event::Key(KeyEvent::new(
				KeyCode::Char(ch),
				KeyModifiers::NONE,
			)))?;
		}
		assert_eq!(tab.current_list_len(), 1);
		assert_eq!(tab.remotes[0].0, "upstream");
		tab.event(&Event::Key(KeyEvent::new(
			KeyCode::Esc,
			KeyModifiers::NONE,
		)))?;
		assert_eq!(tab.current_list_len(), 2);
		assert_eq!(tab.current_selection(), 1);
		tab.filter_remotes("ori");
		assert_eq!(tab.current_list_len(), 1);
		assert_eq!(tab.remotes[0].0, "origin");
		Ok(())
	}

	#[test]
	fn refs_filter_matches_and_clears_on_esc() {
		let env = Environment::test_env();
		let mut tab = RefsTab::new(&env);
		tab.visible = true;
		tab.sub_tab = RefsSubTab::Tags;
		let sample = vec![
			TagWithMetadata {
				name: "v1.0.0".into(),
				author: "Alice".into(),
				time: 0,
				message: "stable".into(),
				commit_id: CommitId::default(),
				annotation: None,
			},
			TagWithMetadata {
				name: "v2.0.0-rc1".into(),
				author: "Bob".into(),
				time: 1,
				message: "rc".into(),
				commit_id: CommitId::default(),
				annotation: None,
			},
		];
		tab.all_tags = sample.clone();
		tab.tags = sample;

		tab.event(&Event::Key(KeyEvent::new(
			KeyCode::Char('/'),
			KeyModifiers::NONE,
		)))
		.expect("handle slash");
		assert!(!tab.is_input_mode());
		tab.event(&Event::Key(KeyEvent::new(
			KeyCode::Char('f'),
			KeyModifiers::NONE,
		)))
		.expect("start search");
		assert!(tab.is_input_mode());
		for ch in "rc1".chars() {
			tab.event(&Event::Key(KeyEvent::new(
				KeyCode::Char(ch),
				KeyModifiers::NONE,
			)))
			.unwrap();
		}
		assert_eq!(tab.tags.len(), 1);
		assert_eq!(tab.tags[0].name, "v2.0.0-rc1");

		tab.event(&Event::Key(KeyEvent::new(
			KeyCode::Esc,
			KeyModifiers::NONE,
		)))
		.unwrap();
		assert!(!tab.is_input_mode());
		assert_eq!(tab.tags.len(), 2);
	}

	#[test]
	fn branch_view_history_and_enter_jump_tag_commit() {
		let (dir, repo) = git2_testing::repo_init();
		let head = repo.head().unwrap();
		let commit = head.peel_to_commit().unwrap();
		repo.branch("feature", &commit, false).unwrap();
		let env = Environment::test_env();
		*env.repo.borrow_mut() =
			asyncgit::sync::RepoPath::Path(dir.path().into());
		let mut tab = RefsTab::new(&env);
		tab.visible = true;
		tab.load_sync();
		let idx = tab
			.local_branches
			.iter()
			.position(|b| b.name == "feature")
			.unwrap();
		tab.set_current_selection(idx);
		tab.event(&Event::Key(KeyEvent::new(
			KeyCode::Char('v'),
			KeyModifiers::NONE,
		)))
		.unwrap();
		assert!(matches!(
			env.queue.pop(),
			Some(InternalEvent::ViewBranchLog { ref name, .. }) if name == "feature"
		));
	}

	#[test]
	fn refs_tab_does_not_swallow_global_keys() {
		let env = Environment::test_env();
		let mut tab = RefsTab::new(&env);
		tab.visible = true;
		for key in [
			KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE),
			KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
			KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL),
			KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE),
		] {
			assert!(
				!tab.event(&Event::Key(key)).unwrap().is_consumed(),
				"key {key:?} should bubble to App"
			);
		}
	}
}
