mod cache;
mod files;

use self::{cache::OverviewCache, files::IndexedOverview};
use crate::{
	app::Environment,
	cmdbar::PrimaryCta,
	components::{
		visibility_blocking, CommandBlocking, CommandInfo, Component,
		DrawableComponent, EventState, InputType, ScrollType,
		TextInputComponent, VerticalScroll,
	},
	i18n::{current_language, tr, UiLanguage},
	keys::{key_match, key_match_punctuation, SharedKeyConfig},
	options::SharedOptions,
	queue::{Action, InternalEvent, Queue},
	repo_operation::RepoOperation,
	strings,
	ui::{self, style::SharedTheme, SplitPane, SplitSlot},
	AsyncAppNotification, AsyncNotification,
};
use anyhow::Result;
use asyncgit::{
	asyncjob::{AsyncJob, AsyncSingleJob, RunParams},
	sync::{lfs, RepoPath, RepoPathRef},
};
use bytesize::ByteSize;
use crossterm::event::{
	Event, KeyCode, KeyEvent, MouseButton, MouseEventKind,
};
use indexmap::IndexSet;
use ratatui::{
	layout::{Constraint, Direction, Layout, Position, Rect},
	style::Modifier,
	text::{Line, Span},
	widgets::{
		Block, BorderType, Borders, Gauge, Paragraph, Tabs, Wrap,
	},
	Frame,
};
use std::{
	cell::{Cell, RefCell},
	sync::{
		atomic::{AtomicBool, Ordering},
		Arc,
	},
};
use unicode_width::UnicodeWidthStr;

/// Format single-file LFS metadata shared between the Status right-pane preview
/// and the LFS tab inspector.
pub fn file_details(
	info: &lfs::LfsFileInfo,
	source: lfs::LfsSource,
) -> Vec<String> {
	let mut lines = Vec::with_capacity(5);
	if let Some(pointer) = &info.pointer {
		let location = match (source, info.worktree) {
			(lfs::LfsSource::Worktree, lfs::LfsWorktree::Pointer) => {
				"Working tree pointer"
			}
			(lfs::LfsSource::Commit(_), _) => "Commit pointer",
			_ => "Index pointer",
		};
		lines.push(location.into());
		lines.push(format!("Size: {} bytes", pointer.size));
		lines.push(format!("OID: sha256:{}", pointer.oid));
	} else {
		lines.push("LFS path · pointer unavailable".into());
	}
	lines.push(format!(
		"Local object: {}",
		match info.local_object {
			Some(true) => "available",
			Some(false) => "missing",
			None => "unknown",
		},
	));
	lines.push(format!(
		"Working tree: {}",
		match info.worktree {
			lfs::LfsWorktree::Content => "file content",
			lfs::LfsWorktree::Pointer => "pointer",
			lfs::LfsWorktree::Missing => "missing",
			lfs::LfsWorktree::Unknown => "unknown",
		},
	));
	lines
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LfsSubTab {
	Files,
	Rules,
	EnvCache,
}

impl LfsSubTab {
	const ALL: [Self; 3] = [Self::Files, Self::Rules, Self::EnvCache];

	const fn index(self) -> usize {
		match self {
			Self::Files => 0,
			Self::Rules => 1,
			Self::EnvCache => 2,
		}
	}

	const fn next(self) -> Self {
		match self {
			Self::Files => Self::Rules,
			Self::Rules => Self::EnvCache,
			Self::EnvCache => Self::Files,
		}
	}

	const fn prev(self) -> Self {
		match self {
			Self::Files => Self::EnvCache,
			Self::Rules => Self::Files,
			Self::EnvCache => Self::Rules,
		}
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LfsFileFilter {
	All,
	Pointer,
	Cached,
	Ready,
}

impl LfsFileFilter {
	const fn next(self) -> Self {
		match self {
			Self::All => Self::Pointer,
			Self::Pointer => Self::Cached,
			Self::Cached => Self::Ready,
			Self::Ready => Self::All,
		}
	}

	fn label(self) -> &'static str {
		match self {
			Self::All => tr("All", "全部"),
			Self::Pointer => tr("Pointer", "待下载"),
			Self::Cached => tr("Cached", "可还原"),
			Self::Ready => tr("Ready", "已就绪"),
		}
	}
}

#[derive(Clone)]
struct LfsOverviewJob {
	repo: RepoPath,
	cancelled: Arc<AtomicBool>,
	cache: Option<Arc<OverviewCache>>,
	result: Option<IndexedOverview>,
	error: Option<String>,
}

impl AsyncJob for LfsOverviewJob {
	type Notification = AsyncAppNotification;
	type Progress = ();

	fn run(
		&mut self,
		_: RunParams<Self::Notification, ()>,
	) -> asyncgit::Result<Self::Notification> {
		let repo = &self.repo;
		let mut watch = None;
		let result = lfs::overview_cancellable(
			repo,
			&self.cancelled,
			|media| {
				match OverviewCache::watch(repo, media) {
				Ok(cache) => watch = Some(cache),
				Err(err) => log::warn!("LFS cache unavailable, will rescan on entry: {err}"),
			}
			},
		);
		match result {
			Ok(overview) => {
				if !self.cancelled.load(Ordering::Relaxed) {
					if let Some(cache) = watch {
						cache.finish(&overview);
						self.cache = Some(Arc::new(cache));
					}
					self.result = Some(overview.into());
				}
			}
			Err(err) => self.error = Some(err.to_string()),
		}
		Ok(AsyncAppNotification::LfsOverview)
	}
}

#[derive(Clone)]
struct LfsPruneDryRunJob {
	repo: RepoPath,
	cancelled: Arc<AtomicBool>,
	preview: Option<lfs::LfsPrunePreview>,
	error: Option<String>,
}

impl AsyncJob for LfsPruneDryRunJob {
	type Notification = AsyncAppNotification;
	type Progress = ();

	fn run(
		&mut self,
		_: RunParams<Self::Notification, ()>,
	) -> asyncgit::Result<Self::Notification> {
		match lfs::prune_dry_run_cancellable(
			&self.repo,
			&self.cancelled,
		) {
			Ok(p) => self.preview = Some(p),
			Err(err) => self.error = Some(err.to_string()),
		}
		Ok(AsyncAppNotification::LfsPruneDryRun)
	}
}

/// Dedicated workspace tab for full Git LFS management: tracked files &
/// pointers, `.gitattributes` tracking rules, environment diagnostics, and
/// local cache pruning.
#[allow(clippy::struct_excessive_bools)]
pub struct LfsTab {
	repo: RepoPathRef,
	queue: Queue,
	theme: SharedTheme,
	key_config: SharedKeyConfig,
	options: SharedOptions,
	split: SplitPane,
	visible: bool,

	sub_tab: LfsSubTab,
	file_filter: LfsFileFilter,
	overview: Option<IndexedOverview>,
	overview_cache: Option<Arc<OverviewCache>>,
	last_error: Option<String>,
	overview_job: AsyncSingleJob<LfsOverviewJob>,
	overview_cancelled: Arc<AtomicBool>,

	prune_job: AsyncSingleJob<LfsPruneDryRunJob>,
	prune_cancelled: Arc<AtomicBool>,
	prune_preview: Option<lfs::LfsPrunePreview>,
	prune_error: Option<String>,

	selected_file: usize,
	selected_rule: usize,
	marked_paths: IndexSet<String>,
	pending_select_path: Option<String>,

	filtering: bool,
	filter_input: TextInputComponent,
	adding_rule: bool,
	rule_input: TextInputComponent,

	scroll: VerticalScroll,
	current_height: Cell<usize>,
	subtab_area: Cell<Rect>,
	subtab_hits: RefCell<Vec<(u16, u16, LfsSubTab)>>,
	list_area: Cell<Rect>,
}

impl LfsTab {
	pub fn new(env: &Environment) -> Self {
		let mut filter_input = TextInputComponent::new(
			env,
			"",
			tr("search LFS files…", "搜索 LFS 文件路径…"),
			false,
		)
		.with_input_type(InputType::Singleline);
		filter_input.embed();

		let mut rule_input = TextInputComponent::new(
			env,
			"",
			tr(
				"e.g. *.fbx or assets/*.png",
				"例如 *.fbx 或 assets/*.png",
			),
			false,
		)
		.with_input_type(InputType::Singleline);
		rule_input.embed();

		Self {
			repo: env.repo.clone(),
			queue: env.queue.clone(),
			theme: env.theme.clone(),
			key_config: env.key_config.clone(),
			options: env.options.clone(),
			split: SplitPane::new(SplitSlot::Lfs),
			visible: false,
			sub_tab: LfsSubTab::Files,
			file_filter: LfsFileFilter::All,
			overview: None,
			overview_cache: None,
			last_error: None,
			overview_job: AsyncSingleJob::new(env.sender_app.clone()),
			overview_cancelled: Arc::default(),
			prune_job: AsyncSingleJob::new(env.sender_app.clone()),
			prune_cancelled: Arc::default(),
			prune_preview: None,
			prune_error: None,
			selected_file: 0,
			selected_rule: 0,
			marked_paths: IndexSet::new(),
			pending_select_path: None,
			filtering: false,
			filter_input,
			adding_rule: false,
			rule_input,
			scroll: VerticalScroll::new(),
			current_height: Cell::new(10),
			subtab_area: Cell::new(Rect::default()),
			subtab_hits: RefCell::new(Vec::new()),
			list_area: Cell::new(Rect::default()),
		}
	}

	pub fn refresh_locale(&mut self) {
		self.filter_input.set_default_msg(
			tr("search LFS files…", "搜索 LFS 文件路径…").to_owned(),
		);
		self.rule_input.set_default_msg(
			tr(
				"e.g. *.fbx or assets/*.png",
				"例如 *.fbx 或 assets/*.png",
			)
			.to_owned(),
		);
	}

	pub fn any_work_pending(&self) -> bool {
		self.overview_job.is_pending() || self.prune_job.is_pending()
	}

	pub fn has_lfs_repo(&self) -> bool {
		self.overview.as_ref().is_some_and(|o| o.data.is_lfs_repo)
	}

	fn set_overview(&mut self, overview: Option<IndexedOverview>) {
		if let Some(ov) = &overview {
			self.marked_paths.retain(|p| ov.find_path(p).is_some());
			self.selected_rule = self
				.selected_rule
				.min(ov.data.rules.len().saturating_sub(1));
		}
		self.overview = overview;
		self.update_filter();
	}

	/// Returns `(pending_pointer_count, needs_repair)` for the top-bar badge.
	pub const fn badge_info(&self) -> (usize, bool) {
		let Some(ov) = &self.overview else {
			return (0, false);
		};
		if !ov.data.is_lfs_repo {
			return (0, false);
		}
		let needs_repair = ov.data.env.version.is_none()
			|| !ov.data.env.filters_ready
			|| !ov.data.env.pre_push_hook;
		(ov.pending_count, needs_repair)
	}

	pub fn primary_cta(&self) -> Option<PrimaryCta> {
		if !self.has_lfs_repo() {
			return None;
		}
		let (pending, needs_repair) = self.badge_info();
		if needs_repair {
			return Some(PrimaryCta::new(
				strings::commands::lfs_init(),
				format!(
					"⚠ {}",
					tr("Repair LFS Setup", "修复 LFS 配置")
				),
				true,
			));
		}
		if matches!(self.sub_tab, LfsSubTab::Files) {
			if !self.marked_paths.is_empty() {
				let n = self.marked_paths.len();
				return Some(PrimaryCta::new(
					strings::commands::lfs_download_selected(),
					match current_language() {
						UiLanguage::En => {
							format!("↓ Download {n} selected")
						}
						UiLanguage::Zh => {
							format!("↓ 下载已选 {n} 个")
						}
					},
					false,
				));
			}
			if pending > 0 {
				return Some(PrimaryCta::new(
					strings::commands::lfs_download_all(),
					match current_language() {
						UiLanguage::En => {
							format!("↓ Download {pending} pending")
						}
						UiLanguage::Zh => {
							format!("↓ 下载待拉取 {pending} 个")
						}
					},
					false,
				));
			}
		}
		None
	}

	pub fn select_path(&mut self, path: Option<String>) {
		if let Some(p) = path {
			self.sub_tab = LfsSubTab::Files;
			self.file_filter = LfsFileFilter::All;
			self.update_filter();
			self.pending_select_path = Some(p);
			if self.visible {
				self.apply_pending_select();
			}
		}
	}

	fn apply_pending_select(&mut self) {
		let (Some(target), Some(ov)) =
			(&self.pending_select_path, &self.overview)
		else {
			return;
		};
		if let Some(pos) = ov
			.find_path(target)
			.and_then(|index| ov.rows.binary_search(&index).ok())
		{
			self.selected_file = pos;
			self.pending_select_path = None;
		} else if !self.overview_job.is_pending() {
			self.pending_select_path = None;
		}
	}

	pub fn refresh_if_visible(&mut self) {
		// A forced refresh supersedes even a previously valid snapshot.
		self.cancel_prune_preview();
		self.overview_cache = None;
		self.prune_preview = None;
		self.prune_error = None;
		if !self.visible {
			// An operation finished elsewhere. Invalidate the old badge
			// and defer both scans until the tab is opened again.
			self.set_overview(None);
			return;
		}
		self.overview_cancelled.store(true, Ordering::Relaxed);
		self.overview_cancelled = Arc::default();
		self.last_error = None;
		self.overview_job.spawn_io(LfsOverviewJob {
			repo: self.repo.borrow().clone(),
			cancelled: self.overview_cancelled.clone(),
			cache: None,
			result: None,
			error: None,
		});
		if matches!(self.sub_tab, LfsSubTab::EnvCache) {
			self.request_prune_dry_run();
		}
	}

	fn cancel_prune_preview(&self) {
		self.prune_cancelled.store(true, Ordering::Relaxed);
		self.prune_job.cancel();
	}

	fn request_prune_dry_run(&mut self) {
		if !self.visible {
			return;
		}
		self.cancel_prune_preview();
		self.prune_cancelled = Arc::default();
		self.prune_error = None;
		self.prune_job.spawn_io(LfsPruneDryRunJob {
			repo: self.repo.borrow().clone(),
			cancelled: self.prune_cancelled.clone(),
			preview: None,
			error: None,
		});
	}

	/// Returns `true` when the repository is detected to use Git LFS.
	pub fn update_async(&mut self, ev: AsyncNotification) -> bool {
		match ev {
			AsyncNotification::App(
				AsyncAppNotification::LfsOverview,
			) => {
				if let Some(job) = self.overview_job.take_last() {
					if !job.cancelled.load(Ordering::Relaxed) {
						self.overview_cache = job.cache;
						self.set_overview(job.result);
						let discovered_lfs = self.has_lfs_repo();
						self.last_error = job.error;
						self.apply_pending_select();
						if discovered_lfs
							&& matches!(
								self.sub_tab,
								LfsSubTab::EnvCache
							)
							&& self.prune_preview.is_none()
							&& !self.prune_job.is_pending()
						{
							self.request_prune_dry_run();
						}
						return discovered_lfs;
					}
				}
			}
			AsyncNotification::App(
				AsyncAppNotification::LfsPruneDryRun,
			) => {
				if let Some(job) = self.prune_job.take_last() {
					if !job.cancelled.load(Ordering::Relaxed) {
						self.prune_preview = job.preview;
						self.prune_error = job.error;
					}
				}
			}
			_ => {}
		}
		false
	}

	fn selected_file(&self) -> Option<&lfs::LfsTrackedFile> {
		self.overview.as_ref()?.file(self.selected_file)
	}

	fn rules(&self) -> &[lfs::LfsTrackRule] {
		self.overview
			.as_ref()
			.map_or(&[], |ov| ov.data.rules.as_slice())
	}

	fn update_filter(&mut self) {
		if let Some(ov) = &mut self.overview {
			ov.filter(self.file_filter, self.filter_input.get_text());
			self.selected_file = self
				.selected_file
				.min(ov.rows.len().saturating_sub(1));
		}
	}

	fn current_len(&self) -> usize {
		match self.sub_tab {
			LfsSubTab::Files => {
				self.overview.as_ref().map_or(0, |ov| ov.rows.len())
			}
			LfsSubTab::Rules => self.rules().len(),
			LfsSubTab::EnvCache => 0,
		}
	}

	const fn current_sel(&self) -> usize {
		match self.sub_tab {
			LfsSubTab::Files => self.selected_file,
			LfsSubTab::Rules => self.selected_rule,
			LfsSubTab::EnvCache => 0,
		}
	}

	fn set_sel(&mut self, idx: usize) {
		let max = self.current_len().saturating_sub(1);
		let v = idx.min(max);
		match self.sub_tab {
			LfsSubTab::Files => self.selected_file = v,
			LfsSubTab::Rules => self.selected_rule = v,
			LfsSubTab::EnvCache => {}
		}
	}

	fn move_selection(&mut self, scroll: ScrollType) {
		let len = self.current_len();
		if len == 0 {
			return;
		}
		let cur = self.current_sel();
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
		self.set_sel(next);
	}

	fn switch_sub_tab(&mut self, next: LfsSubTab) {
		if self.sub_tab != next {
			self.sub_tab = next;
			self.scroll.reset();
			if matches!(next, LfsSubTab::EnvCache)
				&& self.has_lfs_repo()
				&& self.prune_preview.is_none()
				&& !self.prune_job.is_pending()
			{
				self.request_prune_dry_run();
			}
		}
	}

	fn toggle_mark_current(&mut self) {
		let Some(file) = self
			.overview
			.as_ref()
			.and_then(|ov| ov.file(self.selected_file))
		else {
			return;
		};
		if !self.marked_paths.shift_remove(&file.path) {
			self.marked_paths.insert(file.path.clone());
		}
	}

	fn trigger_selected(
		&self,
		operation: fn(Vec<String>) -> RepoOperation,
	) {
		let paths = if !self.marked_paths.is_empty() {
			self.marked_paths.iter().cloned().collect()
		} else if let Some(file) = self.selected_file() {
			vec![file.path.clone()]
		} else {
			// An empty list means the entire repository to the backend.
			return;
		};
		self.queue
			.push(InternalEvent::RepoOperation(operation(paths)));
	}

	fn handle_text_input(
		&mut self,
		ev: &Event,
		k: &KeyEvent,
	) -> Result<EventState> {
		if self.adding_rule {
			if key_match(k, self.key_config.keys.exit_popup) {
				self.adding_rule = false;
				self.rule_input.clear();
				self.rule_input.hide();
				return Ok(EventState::Consumed);
			}
			if key_match(k, self.key_config.keys.enter) {
				let pattern =
					self.rule_input.get_text().trim().to_owned();
				self.adding_rule = false;
				self.rule_input.clear();
				self.rule_input.hide();
				if !pattern.is_empty() {
					self.queue.push(InternalEvent::RepoOperation(
						RepoOperation::TrackLfsPattern(pattern),
					));
				}
				return Ok(EventState::Consumed);
			}
			self.rule_input.event(ev)?;
			return Ok(EventState::Consumed);
		}
		if self.filtering {
			if key_match(k, self.key_config.keys.exit_popup) {
				if !self.filter_input.get_text().is_empty() {
					self.filter_input.clear();
					self.update_filter();
				}
				self.filtering = false;
				self.filter_input.hide();
				return Ok(EventState::Consumed);
			}
			if key_match(k, self.key_config.keys.enter) {
				self.filtering = false;
				self.filter_input.hide();
				return Ok(EventState::Consumed);
			}
			if self.filter_input.event(ev)?.is_consumed() {
				self.update_filter();
			}
			return Ok(EventState::Consumed);
		}
		Ok(EventState::NotConsumed)
	}

	#[allow(clippy::too_many_lines)]
	fn draw_health_strip(&self, f: &mut Frame, area: Rect) {
		let block = Block::default()
			.borders(Borders::ALL)
			.border_type(BorderType::Rounded)
			.border_style(self.theme.block(false))
			.title(Span::styled(" Git LFS ", self.theme.title(true)));
		let inner = block.inner(area);
		f.render_widget(block, area);
		if inner.is_empty() {
			return;
		}
		let Some(ov) = &self.overview else {
			let msg = self.last_error.as_ref().map_or_else(
				|| {
					tr(
						"Scanning Git LFS status…",
						"正在扫描 Git LFS 状态…",
					)
					.to_owned()
				},
				|err| format!("Error: {err}"),
			);
			f.render_widget(
				Paragraph::new(Span::styled(
					msg,
					self.theme.text(false, false),
				)),
				inner,
			);
			return;
		};

		let version = ov.data.env.version.as_deref().map_or_else(
			|| tr("git-lfs unavailable", "未检测到 git-lfs").into(),
			|s| s.split_whitespace().next().unwrap_or(s).to_owned(),
		);
		let pending_count = ov.pending_count;
		let pending_bytes = ov.pending_bytes;
		let sep =
			Span::styled("  ·  ", self.theme.commandbar_splitter());
		let ok_style =
			self.theme.diff_line(asyncgit::DiffLineType::Add, false);
		let bad_style = self.theme.text_danger();

		let spans = vec![
			Span::styled(version, self.theme.branch(false, true)),
			sep.clone(),
			Span::styled(
				if ov.data.env.filters_ready {
					tr("✓ Filters ready", "✓ 过滤器就绪")
				} else {
					tr("✕ Filters missing", "✕ 过滤器未配置")
				},
				if ov.data.env.filters_ready {
					ok_style
				} else {
					bad_style
				},
			),
			sep.clone(),
			Span::styled(
				if ov.data.env.pre_push_hook {
					tr("✓ pre-push hook", "✓ pre-push 钩子")
				} else {
					tr("⚠ hook missing [⇧I]", "⚠ 钩子缺失 [⇧I]")
				},
				if ov.data.env.pre_push_hook {
					ok_style
				} else {
					bad_style
				},
			),
			sep.clone(),
			Span::styled(
				format!(
					"{} {}",
					tr("Cache:", "缓存:"),
					ByteSize::b(ov.data.cache.total_bytes)
				),
				self.theme.text(true, false),
			),
			sep,
			Span::styled(
				if pending_count > 0 {
					format!(
						"{} {pending_count} ({})",
						tr("Pending:", "待下载:"),
						ByteSize::b(pending_bytes)
					)
				} else {
					tr("✓ All downloaded", "✓ 全部已下载").into()
				},
				if pending_count > 0 {
					self.theme.warning()
				} else {
					ok_style
				},
			),
		];
		f.render_widget(
			Paragraph::new(Line::from(spans))
				.wrap(Wrap { trim: true }),
			inner,
		);
	}

	fn draw_onboarding(&self, f: &mut Frame, area: Rect) {
		let block = Block::default()
			.borders(Borders::ALL)
			.border_type(BorderType::Rounded)
			.border_style(self.theme.block(true))
			.title(Span::styled(" Git LFS ", self.theme.title(true)));
		let inner = block.inner(area);
		f.render_widget(block, area);
		if inner.is_empty() {
			return;
		}
		let mut lines = vec![
			Line::from(Span::styled(
				tr(
					"This repository does not use Git LFS yet.",
					"当前仓库尚未启用 Git LFS 大文件管理。",
				),
				self.theme.text(true, false),
			)),
			Line::default(),
			Line::from(Span::styled(
				tr(
					"Press [⇧I] to initialize Git LFS filters and pre-push hook.",
					"按 [⇧I] 初始化 Git LFS 过滤器与本地 pre-push 钩子。",
				),
				self.theme.commandbar_key(),
			)),
			Line::from(Span::styled(
				tr(
					"Press [a] to add your first .gitattributes tracking rule (e.g. *.fbx).",
					"按 [a] 添加第一条 .gitattributes 追踪规则（例如 *.fbx）。",
				),
				self.theme.text(true, false),
			)),
		];
		if let Some(ov) = &self.overview {
			lines.push(Line::default());
			lines.push(Line::from(Span::styled(
				format!(
					"Client: {} · Filters: {} · Hook: {}",
					ov.data
						.env
						.version
						.as_deref()
						.unwrap_or("unavailable"),
					if ov.data.env.filters_ready {
						"ready"
					} else {
						"unconfigured"
					},
					if ov.data.env.pre_push_hook {
						"present"
					} else {
						"missing"
					},
				),
				self.theme.text(false, false),
			)));
		}
		let para_area = if self.adding_rule {
			let chunks = Layout::default()
				.direction(Direction::Vertical)
				.constraints([
					Constraint::Length(1),
					Constraint::Min(1),
				])
				.split(inner);
			let _ = self.rule_input.draw(f, chunks[0]);
			chunks[1]
		} else {
			inner
		};
		f.render_widget(
			Paragraph::new(lines).wrap(Wrap { trim: false }),
			para_area,
		);
	}

	fn draw_subtabs(&self, f: &mut Frame, area: Rect) {
		self.subtab_area.set(area);
		let file_count =
			self.overview.as_ref().map_or(0, |o| o.data.files.len());
		let rule_count = self.rules().len();
		let labels = [
			format!("{} ({file_count})", tr("Files", "LFS 文件")),
			format!("{} ({rule_count})", tr("Rules", "追踪规则")),
			tr("Env & Cache", "环境与缓存").to_owned(),
		];
		let divider = strings::tab_divider(&self.key_config);
		let divider_w = u16::try_from(divider.width()).unwrap_or(3);
		let mut hits = self.subtab_hits.borrow_mut();
		hits.clear();
		let mut cx = area.x;
		for (i, label) in labels.iter().enumerate() {
			if i > 0 {
				cx = cx.saturating_add(divider_w);
			}
			let w = u16::try_from(label.width() + 2).unwrap_or(0);
			hits.push((cx, cx.saturating_add(w), LfsSubTab::ALL[i]));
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

	fn draw_files_list(
		&self,
		f: &mut Frame,
		area: Rect,
		outer: Rect,
	) {
		let len = self.current_len();
		let h = usize::from(area.height).max(1);
		let w = usize::from(area.width);
		self.current_height.set(h);
		self.scroll.update(self.selected_file, len, h);

		let lines: Vec<Line<'_>> = if len == 0 {
			vec![Line::from(Span::styled(
				tr("No matching LFS files", "无匹配的 LFS 文件"),
				self.theme.text(false, false),
			))]
		} else {
			(self.scroll.get_top()..len)
				.take(h)
				.filter_map(|i| {
					self.overview.as_ref()?.file(i).map(|fl| (i, fl))
				})
				.map(|(i, fl)| {
					let selected = i == self.selected_file;
					let marked = self.marked_paths.contains(&fl.path);
					let check = if marked { "☑ " } else { "☐ " };
					let (icon, icon_style, status_label) = match fl
						.status
					{
						lfs::LfsWorktreeStatus::Pointer => (
							"↓ ",
							self.theme.text_danger(),
							tr("ptr", "仅指针"),
						),
						lfs::LfsWorktreeStatus::CachedPointer => (
							"↻ ",
							self.theme.warning(),
							tr("cache", "有缓存"),
						),
						lfs::LfsWorktreeStatus::Ready => (
							"● ",
							self.theme.diff_line(
								asyncgit::DiffLineType::Add,
								selected,
							),
							tr("ok", "已就绪"),
						),
						lfs::LfsWorktreeStatus::Missing => (
							"✕ ",
							self.theme.text_danger(),
							tr("miss", "缺失"),
						),
						lfs::LfsWorktreeStatus::Unknown => (
							"? ",
							self.theme.text(false, selected),
							"?",
						),
					};
					let size_s = ByteSize::b(fl.size).to_string();
					let right = format!(" {size_s} {status_label}");
					let path_max =
						w.saturating_sub(4 + right.width()).max(6);
					let path_disp =
						ui::truncate_display(&fl.path, path_max);
					let pad = w.saturating_sub(
						4 + path_disp.width() + right.width(),
					);
					Line::from(vec![
						Span::styled(
							check,
							self.theme.text(true, selected),
						),
						Span::styled(
							icon,
							if selected {
								self.theme.text(true, true)
							} else {
								icon_style
							},
						),
						Span::styled(
							path_disp,
							self.theme.text(true, selected),
						),
						Span::styled(
							" ".repeat(pad),
							self.theme.text(true, selected),
						),
						Span::styled(
							right,
							self.theme.text(false, selected),
						),
					])
				})
				.collect()
		};
		ui::render_lines(f.buffer_mut(), area, &lines);
		self.scroll.draw(f, outer, &self.theme);
	}

	fn draw_rules_list(
		&self,
		f: &mut Frame,
		area: Rect,
		outer: Rect,
	) {
		let rules = self.rules();
		let h = usize::from(area.height).max(1);
		let w = usize::from(area.width);
		self.current_height.set(h);
		self.scroll.update(self.selected_rule, rules.len(), h);

		let lines: Vec<Line<'_>> = if rules.is_empty() {
			vec![Line::from(Span::styled(
				tr(
					"No LFS rules yet · press [a] to add",
					"暂无追踪规则 · 按 [a] 添加",
				),
				self.theme.text(false, false),
			))]
		} else {
			rules
				.iter()
				.enumerate()
				.skip(self.scroll.get_top())
				.take(h)
				.map(|(i, rule)| {
					let selected = i == self.selected_rule;
					let right = format!(
						" {} {} · {}",
						rule.file_count,
						tr("files", "文件"),
						ByteSize::b(rule.total_bytes)
					);
					let pat_max =
						w.saturating_sub(right.width() + 2).max(4);
					let pat =
						ui::truncate_display(&rule.pattern, pat_max);
					let pad =
						w.saturating_sub(pat.width() + right.width());
					Line::from(vec![
						Span::styled(
							pat,
							self.theme.branch(selected, false),
						),
						Span::styled(
							" ".repeat(pad),
							self.theme.text(true, selected),
						),
						Span::styled(
							right,
							self.theme.text(false, selected),
						),
					])
				})
				.collect()
		};
		ui::render_lines(f.buffer_mut(), area, &lines);
		self.scroll.draw(f, outer, &self.theme);
	}

	#[allow(clippy::too_many_lines)]
	fn draw_env_list(&self, f: &mut Frame, area: Rect) {
		let Some(ov) = &self.overview else {
			return;
		};
		let lines = vec![
			Line::from(vec![
				Span::styled(
					tr("Version: ", "客户端版本："),
					self.theme.text(false, false),
				),
				Span::styled(
					ov.data
						.env
						.version
						.as_deref()
						.unwrap_or("unavailable"),
					self.theme.text(true, false),
				),
			]),
			Line::from(vec![
				Span::styled(
					tr("Filters: ", "过滤器配置："),
					self.theme.text(false, false),
				),
				Span::styled(
					if ov.data.env.filters_ready {
						"ready"
					} else {
						"unconfigured"
					},
					if ov.data.env.filters_ready {
						self.theme.diff_line(
							asyncgit::DiffLineType::Add,
							false,
						)
					} else {
						self.theme.text_danger()
					},
				),
			]),
			Line::from(vec![
				Span::styled(
					tr("pre-push hook: ", "pre-push 钩子："),
					self.theme.text(false, false),
				),
				Span::styled(
					if ov.data.env.pre_push_hook {
						"present"
					} else {
						"missing"
					},
					if ov.data.env.pre_push_hook {
						self.theme.diff_line(
							asyncgit::DiffLineType::Add,
							false,
						)
					} else {
						self.theme.text_danger()
					},
				),
			]),
			Line::default(),
			Line::from(vec![
				Span::styled(
					"Endpoint: ",
					self.theme.text(false, false),
				),
				Span::styled(
					ov.data
						.cache
						.endpoint
						.as_deref()
						.unwrap_or("(default)"),
					self.theme.text(true, false),
				),
			]),
			Line::from(vec![
				Span::styled(
					"LocalMediaDir: ",
					self.theme.text(false, false),
				),
				Span::styled(
					ov.data
						.cache
						.local_media_dir
						.as_deref()
						.unwrap_or("(unknown)"),
					self.theme.text(true, false),
				),
			]),
			Line::from(vec![
				Span::styled(
					"FetchInclude: ",
					self.theme.text(false, false),
				),
				Span::styled(
					ov.data
						.cache
						.fetch_include
						.as_deref()
						.unwrap_or("(all)"),
					self.theme.text(true, false),
				),
			]),
			Line::from(vec![
				Span::styled(
					"FetchExclude: ",
					self.theme.text(false, false),
				),
				Span::styled(
					ov.data
						.cache
						.fetch_exclude
						.as_deref()
						.unwrap_or("(none)"),
					self.theme.text(true, false),
				),
			]),
		];
		f.render_widget(
			Paragraph::new(lines).wrap(Wrap { trim: false }),
			area,
		);
	}

	#[allow(clippy::too_many_lines)]
	fn draw_inspector(&self, f: &mut Frame, area: Rect) {
		let block = Block::default()
			.borders(Borders::ALL)
			.border_type(BorderType::Rounded)
			.border_style(self.theme.block(false))
			.title(Span::styled(
				tr(" Inspector ", " 详情面板 "),
				self.theme.title(false),
			));
		let inner = block.inner(area);
		f.render_widget(block, area);
		if inner.is_empty() {
			return;
		}

		match self.sub_tab {
			LfsSubTab::Files => {
				let Some(fl) = self.selected_file() else {
					f.render_widget(
						Paragraph::new(tr(
							"Select an LFS file to inspect details.",
							"选择一个 LFS 文件以查看详情。",
						))
						.style(self.theme.text(false, false)),
						inner,
					);
					return;
				};
				let ok = self
					.theme
					.diff_line(asyncgit::DiffLineType::Add, false);
				let bad = self.theme.text_danger();
				let warn = self.theme.warning();
				let wt_text = match fl.status {
					lfs::LfsWorktreeStatus::Ready => {
						tr("Content ✓", "实体内容 ✓")
					}
					lfs::LfsWorktreeStatus::CachedPointer
					| lfs::LfsWorktreeStatus::Pointer => tr("Pointer", "指针占位"),
					lfs::LfsWorktreeStatus::Missing => {
						tr("Missing", "缺失")
					}
					lfs::LfsWorktreeStatus::Unknown => "Unknown",
				};
				let lines = vec![
					Line::from(Span::styled(
						fl.path.as_str(),
						self.theme
							.text(true, false)
							.add_modifier(Modifier::BOLD),
					)),
					Line::default(),
					Line::from(vec![
						Span::styled(
							tr("Rule: ", "匹配规则："),
							self.theme.text(false, false),
						),
						Span::styled(
							fl.matched_rule
								.as_deref()
								.unwrap_or("(pointer only)"),
							self.theme.branch(false, false),
						),
					]),
					Line::from(vec![
						Span::styled(
							tr("Size: ", "文件大小："),
							self.theme.text(false, false),
						),
						Span::styled(
							format!(
								"{} ({} bytes)",
								ByteSize::b(fl.size),
								fl.size
							),
							self.theme.text(true, false),
						),
					]),
					Line::from(vec![
						Span::styled(
							"OID: ",
							self.theme.text(false, false),
						),
						Span::styled(
							fl.oid
								.as_deref()
								.map_or_else(
									|| "(unavailable)".into(),
									|o| format!("sha256:{o}"),
								),
							self.theme.commit_hash(false),
						),
					]),
					Line::default(),
					Line::from(Span::styled(
						tr("Object Pipeline:", "对象链路状态："),
						self.theme.title(false),
					)),
					Line::from(vec![
						Span::styled(
							tr("Remote ✓", "远端 ✓"),
							ok,
						),
						Span::raw("  →  "),
						Span::styled(
							if fl.local_object {
								tr("Cache ✓", "本地缓存 ✓")
							} else {
								tr("Cache ✕", "本地缓存 ✕")
							},
							if fl.local_object { ok } else { bad },
						),
						Span::raw("  →  "),
						Span::styled(
							wt_text,
							if fl.status
								== lfs::LfsWorktreeStatus::Ready
							{
								ok
							} else {
								warn
							},
						),
					]),
					Line::default(),
					Line::from(Span::styled(
						match fl.status {
							lfs::LfsWorktreeStatus::Pointer => tr(
								"Tip: Press [d] to download this file, or [⇧D] for all pending.",
								"提示：按 [d] 下载该文件，或按 [⇧D] 下载全部待拉取对象。",
							),
							lfs::LfsWorktreeStatus::CachedPointer => tr(
								"Tip: Local object is already cached. Press [r] to restore offline.",
								"提示：本地缓存已有该对象，按 [r] 可离线快速还原。",
							),
							_ => tr(
								"This file is ready in your working tree.",
								"该文件在工作区已就绪。",
							),
						},
						self.theme.text(false, false),
					)),
				];
				f.render_widget(
					Paragraph::new(lines).wrap(Wrap { trim: false }),
					inner,
				);
			}
			LfsSubTab::Rules => {
				let Some(rule) = self.rules().get(self.selected_rule)
				else {
					return;
				};
				let mut lines = vec![
					Line::from(Span::styled(
						rule.pattern.as_str(),
						self.theme
							.branch(false, true)
							.add_modifier(Modifier::BOLD),
					)),
					Line::from(vec![
						Span::styled(
							tr("Source: ", "来源文件："),
							self.theme.text(false, false),
						),
						Span::styled(
							rule.source_file.as_str(),
							self.theme.text(true, false),
						),
					]),
					Line::from(vec![
						Span::styled(
							tr("Matched: ", "匹配统计："),
							self.theme.text(false, false),
						),
						Span::styled(
							format!(
								"{} {} · {}",
								rule.file_count,
								tr("files", "文件"),
								ByteSize::b(rule.total_bytes)
							),
							self.theme.text(true, false),
						),
					]),
					Line::default(),
					Line::from(Span::styled(
						tr("Sample files:", "匹配文件预览："),
						self.theme.title(false),
					)),
				];
				if let Some(ov) = &self.overview {
					for fl in ov.rule_samples(&rule.pattern) {
						lines.push(Line::from(Span::styled(
							format!(
								"{}  ({})",
								fl.path,
								ByteSize::b(fl.size)
							),
							self.theme.text(true, false),
						)));
					}
				}
				f.render_widget(
					Paragraph::new(lines).wrap(Wrap { trim: false }),
					inner,
				);
			}
			LfsSubTab::EnvCache => {
				let Some(ov) = &self.overview else {
					return;
				};
				let total = ov.data.cache.total_bytes.max(1);
				let ref_bytes = ov
					.data
					.cache
					.referenced_bytes
					.min(ov.data.cache.total_bytes);
				let pct = u16::try_from(
					(u128::from(ref_bytes) * 100) / u128::from(total),
				)
				.unwrap_or(0)
				.min(100);
				let chunks = Layout::default()
					.direction(Direction::Vertical)
					.constraints([
						Constraint::Length(1),
						Constraint::Length(1),
						Constraint::Length(1),
						Constraint::Min(1),
					])
					.split(inner);
				f.render_widget(
					Paragraph::new(format!(
						"{} {} ({} objects)",
						tr("Local Cache:", "本地缓存:"),
						ByteSize::b(ov.data.cache.total_bytes),
						ov.data.cache.total_objects
					))
					.style(self.theme.title(false)),
					chunks[0],
				);
				f.render_widget(
					Gauge::default()
						.gauge_style(self.theme.push_gauge())
						.percent(pct)
						.label(format!("{pct}% referenced")),
					chunks[1],
				);
				f.render_widget(
					Paragraph::new(format!(
						"HEAD: {}  ·  Other/Old: {}",
						ByteSize::b(ref_bytes),
						ByteSize::b(
							ov.data
								.cache
								.total_bytes
								.saturating_sub(ref_bytes)
						)
					))
					.style(self.theme.text(false, false)),
					chunks[2],
				);
				let prune_text =
					self.prune_preview.as_ref().map_or_else(
						|| {
							self.prune_error.as_ref().map_or_else(
								|| {
									if self.prune_job.is_pending() {
										format!(
											"\n{}",
											tr(
												"Calculating prunable objects…",
												"正在扫描可清理的过期对象…"
											)
										)
									} else {
										String::new()
									}
								},
								|err| {
									format!(
										"\nPrune preview error: {err}"
									)
								},
							)
						},
						|p| {
							format!(
								"\n{}\n{}",
								tr(
									"Prune preview (dry-run):",
									"过期清理预览 (dry-run)："
								),
								p.raw_summary
							)
						},
					);
				f.render_widget(
					Paragraph::new(prune_text)
						.style(self.theme.text(true, false))
						.wrap(Wrap { trim: false }),
					chunks[3],
				);
			}
		}
	}
}

impl DrawableComponent for LfsTab {
	#[allow(clippy::too_many_lines)]
	fn draw(&self, f: &mut Frame, area: Rect) -> Result<()> {
		if area.height < 6 {
			return Ok(());
		}
		if self.overview.as_ref().is_some_and(|o| !o.data.is_lfs_repo)
		{
			self.draw_onboarding(f, area);
			return Ok(());
		}

		let main_chunks = Layout::default()
			.direction(Direction::Vertical)
			.constraints([Constraint::Length(3), Constraint::Min(3)])
			.split(area);
		self.draw_health_strip(f, main_chunks[0]);

		let zoomed = self.split.is_zoomed();
		let (left_rect, right_rect) = self.split.split(
			main_chunks[1],
			&self.options,
			true,
			zoomed,
		);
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
			let extra_row = self.filtering
				|| self.adding_rule
				|| !self.filter_input.get_text().is_empty()
				|| (matches!(self.sub_tab, LfsSubTab::Files)
					&& self.file_filter != LfsFileFilter::All);
			let chunks = if extra_row {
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
			let list_rect = if extra_row {
				if self.adding_rule {
					let _ = self.rule_input.draw(f, chunks[1]);
				} else if self.filtering {
					let _ = self.filter_input.draw(f, chunks[1]);
				} else {
					let info = format!(
						"{}: {}{}",
						tr("Filter", "筛选"),
						self.file_filter.label(),
						if self.filter_input.get_text().is_empty() {
							String::new()
						} else {
							format!(
								" · '{}'",
								self.filter_input.get_text()
							)
						}
					);
					f.render_widget(
						Paragraph::new(Span::styled(
							info,
							self.theme.warning(),
						)),
						chunks[1],
					);
				}
				chunks[2]
			} else {
				chunks[1]
			};
			self.list_area.set(list_rect);
			match self.sub_tab {
				LfsSubTab::Files => {
					self.draw_files_list(f, list_rect, left_rect);
				}
				LfsSubTab::Rules => {
					self.draw_rules_list(f, list_rect, left_rect);
				}
				LfsSubTab::EnvCache => {
					self.draw_env_list(f, list_rect);
				}
			}
		}

		self.draw_inspector(f, right_rect);
		self.split.draw_handle(
			f.buffer_mut(),
			&self.options,
			&self.theme,
			true,
		);
		Ok(())
	}
}

impl Component for LfsTab {
	fn commands(
		&self,
		out: &mut Vec<CommandInfo>,
		force_all: bool,
	) -> CommandBlocking {
		if !self.visible && !force_all {
			return visibility_blocking(self);
		}
		if self.overview.as_ref().is_some_and(|o| !o.data.is_lfs_repo)
		{
			for command in [
				strings::commands::lfs_init(),
				strings::commands::lfs_add_rule(),
				strings::commands::lfs_refresh(),
			] {
				out.push(CommandInfo::new(command, true, true));
			}
			return CommandBlocking::PassingOn;
		}
		out.push(CommandInfo::new(
			strings::commands::refs_switch_subtab(),
			true,
			true,
		));
		match self.sub_tab {
			LfsSubTab::Files => {
				let has_file = self.current_len() != 0;
				out.push(CommandInfo::new(
					strings::commands::inline_search(
						&self.key_config,
					),
					true,
					true,
				));
				out.push(CommandInfo::new(
					strings::commands::lfs_mark(),
					has_file,
					true,
				));
				out.push(CommandInfo::new(
					strings::commands::lfs_filter_status(),
					true,
					true,
				));
				out.push(CommandInfo::new(
					strings::commands::lfs_download_selected(),
					has_file || !self.marked_paths.is_empty(),
					true,
				));
				out.push(CommandInfo::new(
					strings::commands::lfs_download_all(),
					self.badge_info().0 > 0,
					true,
				));
				out.push(CommandInfo::new(
					strings::commands::lfs_restore(),
					has_file || !self.marked_paths.is_empty(),
					true,
				));
				out.push(CommandInfo::new(
					strings::commands::lfs_restore_all(),
					self.has_lfs_repo(),
					true,
				));
				out.push(
					CommandInfo::new(
						strings::commands::lfs_init(),
						true,
						true,
					)
					.hidden(),
				);
			}
			LfsSubTab::Rules => {
				let has_rule = !self.rules().is_empty();
				out.push(CommandInfo::new(
					strings::commands::lfs_add_rule(),
					true,
					true,
				));
				out.push(CommandInfo::new(
					strings::commands::lfs_remove_rule(),
					has_rule,
					true,
				));
			}
			LfsSubTab::EnvCache => {
				out.push(CommandInfo::new(
					strings::commands::lfs_prune(),
					self.has_lfs_repo(),
					true,
				));
				out.push(CommandInfo::new(
					strings::commands::lfs_init(),
					true,
					true,
				));
			}
		}
		out.push(CommandInfo::new(
			strings::commands::lfs_refresh(),
			true,
			true,
		));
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
				.handle_mouse(
					*mouse,
					&self.options,
					!self.split.is_zoomed(),
				)
				.is_consumed()
			{
				return Ok(EventState::Consumed);
			}
			let pos = Position::new(mouse.column, mouse.row);
			match mouse.kind {
				MouseEventKind::Down(MouseButton::Left) => {
					if self.subtab_area.get().contains(pos) {
						let hit = self
							.subtab_hits
							.borrow()
							.iter()
							.find(|(s, e, _)| {
								mouse.column >= *s
									&& mouse.column < *e
							})
							.map(|(_, _, st)| *st);
						if let Some(st) = hit {
							self.switch_sub_tab(st);
							return Ok(EventState::Consumed);
						}
					}
					let list_area = self.list_area.get();
					if list_area.contains(pos) {
						let idx = self.scroll.get_top()
							+ usize::from(mouse.row - list_area.y);
						if idx < self.current_len() {
							self.set_sel(idx);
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
			if self.adding_rule || self.filtering {
				return self.handle_text_input(ev, k);
			}
			let is_shift_or_plain =
				|mods: crossterm::event::KeyModifiers| {
					mods == crossterm::event::KeyModifiers::SHIFT
						|| mods.is_empty()
				};
			if key_match(k, self.key_config.keys.exit_popup)
				&& (!self.filter_input.get_text().is_empty()
					|| self.file_filter != LfsFileFilter::All)
			{
				self.filter_input.clear();
				self.file_filter = LfsFileFilter::All;
				self.update_filter();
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
			if k.code == KeyCode::Char('R')
				&& is_shift_or_plain(k.modifiers)
			{
				self.refresh_if_visible();
				return Ok(EventState::Consumed);
			}
			if k.code == KeyCode::Char('I')
				&& is_shift_or_plain(k.modifiers)
			{
				self.queue.push(InternalEvent::RepoOperation(
					RepoOperation::InitializeLfs,
				));
				return Ok(EventState::Consumed);
			}

			// Onboarding state: only allow adding first rule beyond [⇧I]/[R].
			if self
				.overview
				.as_ref()
				.is_some_and(|o| !o.data.is_lfs_repo)
			{
				if k.code == KeyCode::Char('a')
					&& k.modifiers.is_empty()
				{
					self.adding_rule = true;
					self.rule_input.show()?;
					return Ok(EventState::Consumed);
				}
				return Ok(EventState::NotConsumed);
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

			match self.sub_tab {
				LfsSubTab::Files => {
					if key_match_punctuation(
						k,
						self.key_config.keys.inline_filter,
					) {
						self.filtering = true;
						self.filter_input.show()?;
						return Ok(EventState::Consumed);
					} else if k.code == KeyCode::Char(' ')
						&& k.modifiers.is_empty()
					{
						self.toggle_mark_current();
						return Ok(EventState::Consumed);
					} else if k.code == KeyCode::Char('u')
						&& k.modifiers.is_empty()
					{
						self.file_filter = self.file_filter.next();
						self.update_filter();
						return Ok(EventState::Consumed);
					} else if k.code == KeyCode::Char('d')
						&& k.modifiers.is_empty()
					{
						self.trigger_selected(
							RepoOperation::DownloadLfs,
						);
						return Ok(EventState::Consumed);
					} else if k.code == KeyCode::Char('D')
						&& is_shift_or_plain(k.modifiers)
					{
						self.queue.push(
							InternalEvent::RepoOperation(
								RepoOperation::DownloadLfs(Vec::new()),
							),
						);
						return Ok(EventState::Consumed);
					} else if k.code == KeyCode::Char('r')
						&& k.modifiers.is_empty()
					{
						self.trigger_selected(
							RepoOperation::RestoreLfs,
						);
						return Ok(EventState::Consumed);
					} else if k.code == KeyCode::Char('r')
						&& k.modifiers
							== crossterm::event::KeyModifiers::ALT
						&& self.has_lfs_repo()
					{
						self.queue.push(
							InternalEvent::RepoOperation(
								RepoOperation::RestoreLfs(Vec::new()),
							),
						);
						return Ok(EventState::Consumed);
					}
				}
				LfsSubTab::Rules => {
					if k.code == KeyCode::Char('a')
						&& k.modifiers.is_empty()
					{
						self.adding_rule = true;
						self.rule_input.show()?;
						return Ok(EventState::Consumed);
					} else if k.code == KeyCode::Char('D')
						&& is_shift_or_plain(k.modifiers)
					{
						if let Some(rule) =
							self.rules().get(self.selected_rule)
						{
							self.queue.push(
								InternalEvent::ConfirmAction(
									Action::LfsUntrack(
										rule.pattern.clone(),
									),
								),
							);
						}
						return Ok(EventState::Consumed);
					}
				}
				LfsSubTab::EnvCache => {
					if k.code == KeyCode::Char('P')
						&& is_shift_or_plain(k.modifiers)
					{
						self.queue.push(
							InternalEvent::ConfirmAction(
								Action::LfsPrune,
							),
						);
						return Ok(EventState::Consumed);
					}
				}
			}
			return Ok(EventState::NotConsumed);
		}
		Ok(EventState::NotConsumed)
	}

	fn is_visible(&self) -> bool {
		self.visible
	}

	fn is_input_mode(&self) -> bool {
		self.visible && (self.filtering || self.adding_rule)
	}

	fn hide(&mut self) {
		if !self.visible {
			return;
		}
		self.visible = false;
		self.overview_cancelled.store(true, Ordering::Relaxed);
		self.overview_job.cancel();
		self.cancel_prune_preview();
		self.filtering = false;
		self.adding_rule = false;
		self.filter_input.hide();
		self.rule_input.hide();
	}

	fn show(&mut self) -> Result<()> {
		if !self.visible {
			self.visible = true;
			if self
				.overview_cache
				.as_ref()
				.is_some_and(|cache| cache.valid(&self.repo.borrow()))
			{
				self.apply_pending_select();
				if matches!(self.sub_tab, LfsSubTab::EnvCache)
					&& self.prune_preview.is_none()
				{
					self.request_prune_dry_run();
				}
			} else {
				self.refresh_if_visible();
			}
		}
		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crossterm::event::KeyModifiers;
	use ratatui::{backend::TestBackend, Terminal};

	pub(super) fn sample_overview() -> lfs::LfsOverview {
		lfs::LfsOverview {
			is_lfs_repo: true,
			env: lfs::LfsEnvironment {
				version: Some("git-lfs/3.8.1".into()),
				filters_ready: true,
				pre_push_hook: true,
			},
			files: vec![
				lfs::LfsTrackedFile {
					path: "assets/vfx/water_rain.fbx".into(),
					oid: Some("a".repeat(64)),
					size: 1024 * 1024 * 10,
					local_object: false,
					status: lfs::LfsWorktreeStatus::Pointer,
					matched_rule: Some("*.fbx".into()),
				},
				lfs::LfsTrackedFile {
					path: "assets/audio/rain.wav".into(),
					oid: Some("b".repeat(64)),
					size: 1024 * 1024 * 2,
					local_object: true,
					status: lfs::LfsWorktreeStatus::Ready,
					matched_rule: Some("*.wav".into()),
				},
			],
			rules: vec![lfs::LfsTrackRule {
				pattern: "*.fbx".into(),
				source_file: ".gitattributes".into(),
				file_count: 1,
				total_bytes: 1024 * 1024 * 10,
			}],
			cache: lfs::LfsCacheSummary {
				total_objects: 2,
				total_bytes: 1024 * 1024 * 12,
				referenced_bytes: 1024 * 1024 * 2,
				..Default::default()
			},
		}
	}

	#[test]
	fn filters_and_marks_survive_overview_replacement() {
		let mut tab = LfsTab::new(&Environment::test_env());
		tab.visible = true;
		let mut overview = sample_overview();
		overview.files[1].path = "音效/Été.wav".into();
		tab.set_overview(Some(overview.into()));
		tab.toggle_mark_current();
		tab.move_selection(ScrollType::End);
		tab.toggle_mark_current();

		let key = |code| {
			Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
		};
		tab.event(&key(KeyCode::Char('/'))).expect("handle slash");
		assert!(!tab.is_input_mode());
		tab.event(&key(KeyCode::Char('f'))).expect("start search");
		assert!(tab.is_input_mode());
		for ch in " ÉTé ".chars() {
			tab.event(&key(KeyCode::Char(ch))).unwrap();
		}
		assert_eq!(tab.current_len(), 1);
		assert_eq!(tab.selected_file().unwrap().path, "音效/Été.wav");
		tab.event(&key(KeyCode::Char('x'))).unwrap();
		assert_eq!(tab.current_len(), 0);
		tab.event(&key(KeyCode::Backspace)).unwrap();
		assert_eq!(tab.current_len(), 1);
		tab.event(&key(KeyCode::Enter)).unwrap();
		tab.event(&key(KeyCode::Char('u'))).unwrap();
		assert_eq!(tab.current_len(), 0);
		assert_eq!(tab.marked_paths.len(), 2);

		let mut replacement = sample_overview();
		replacement.files[0].path = "ÉTÉ.fbx".into();
		replacement.files[1].path = "音效/Été.wav".into();
		tab.set_overview(Some(replacement.into()));
		assert_eq!(tab.current_len(), 1);
		assert_eq!(tab.selected_file().unwrap().path, "ÉTÉ.fbx");
		assert_eq!(tab.marked_paths.len(), 1);
		assert!(tab.marked_paths.contains("音效/Été.wav"));
		tab.select_path(Some("音效/Été.wav".into()));
		assert_eq!(tab.selected_file, 1);
		assert_eq!(tab.selected_file().unwrap().path, "音效/Été.wav");
		tab.event(&key(KeyCode::Esc)).unwrap();
		assert_eq!(tab.current_len(), 2);
	}

	#[test]
	fn deep_filtered_viewport_maps_mouse_and_download_to_source_file()
	{
		use crossterm::event::MouseEvent;
		let env = Environment::test_env();
		let mut tab = LfsTab::new(&env);
		let mut overview = sample_overview();
		let template = overview.files.remove(0);
		overview.files = (0..68_000)
			.map(|i| lfs::LfsTrackedFile {
				path: format!("assets/{i:05}.fbx"),
				..template.clone()
			})
			.collect();
		tab.visible = true;
		tab.filter_input.set_text("9.FBX".into());
		tab.set_overview(Some(overview.into()));
		assert_eq!(tab.current_len(), 6800);
		tab.select_path(Some("assets/67999.fbx".into()));
		assert_eq!(tab.selected_file, 6799);
		let mut terminal =
			Terminal::new(TestBackend::new(120, 24)).unwrap();
		terminal.draw(|f| tab.draw(f, f.area()).unwrap()).unwrap();
		let area = tab.list_area.get();
		assert!(tab.scroll.get_top() > 6700);
		let click = Event::Mouse(MouseEvent {
			kind: MouseEventKind::Down(MouseButton::Left),
			column: area.x + 1,
			row: area.bottom() - 2,
			modifiers: KeyModifiers::NONE,
		});
		assert!(tab.event(&click).unwrap().is_consumed());
		assert_eq!(
			tab.selected_file().unwrap().path,
			"assets/67989.fbx"
		);
		tab.toggle_mark_current();
		tab.move_selection(ScrollType::Home);
		tab.trigger_selected(RepoOperation::DownloadLfs);
		assert!(matches!(
			env.queue.pop(),
			Some(InternalEvent::RepoOperation(RepoOperation::DownloadLfs(paths)))
				if paths == vec!["assets/67989.fbx"]
		));
	}

	#[test]
	fn cached_overview_reuses_results_and_respects_manual_refresh() {
		let (dir, _repo) = git2_testing::repo_init();
		let mut env = Environment::test_env();
		*env.repo.get_mut() = dir.path().to_path_buf().into();
		let mut tab = LfsTab::new(&env);
		let watch =
			OverviewCache::watch(&tab.repo.borrow(), None).unwrap();
		let overview = sample_overview();
		watch.finish(&overview);
		tab.overview_cache = Some(Arc::new(watch));
		tab.set_overview(Some(overview.into()));
		let initial = tab.overview_cancelled.clone();
		tab.select_path(Some("assets/audio/rain.wav".into()));
		tab.show().unwrap();
		assert_eq!(tab.selected_file, 1);
		tab.sub_tab = LfsSubTab::EnvCache;
		tab.prune_preview = Some(lfs::LfsPrunePreview::default());
		tab.hide();
		tab.show().unwrap();
		assert!(Arc::ptr_eq(&initial, &tab.overview_cancelled));
		assert!(!tab.any_work_pending());
		assert!(tab.prune_preview.is_some());

		tab.sub_tab = LfsSubTab::Files;
		tab.event(&Event::Key(KeyEvent::new(
			KeyCode::Char('R'),
			KeyModifiers::SHIFT,
		)))
		.unwrap();
		assert!(!Arc::ptr_eq(&initial, &tab.overview_cancelled));
		assert!(tab.overview_cache.is_none());
		assert!(tab.prune_preview.is_none());
		tab.hide();
	}

	#[test]
	fn changed_rules_expire_the_cache_without_hidden_work() {
		let (dir, _repo) = git2_testing::repo_init();
		let mut env = Environment::test_env();
		*env.repo.get_mut() = dir.path().to_path_buf().into();
		let (sender, receiver) = crossbeam_channel::unbounded();
		env.sender_app = sender;
		let mut tab = LfsTab::new(&env);
		let attrs = dir.path().join(".gitattributes");
		std::fs::write(&attrs, "*.fbx filter=lfs\n").unwrap();
		tab.show().unwrap();
		let note = receiver
			.recv_timeout(std::time::Duration::from_secs(10))
			.unwrap();
		tab.update_async(AsyncNotification::App(note));
		tab.hide();
		let initial = tab.overview_cancelled.clone();
		let cache = tab.overview_cache.as_ref().unwrap();
		assert!(cache.valid(&tab.repo.borrow()));
		std::fs::write(&attrs, "*.wav filter=lfs\n").unwrap();
		let deadline = std::time::Instant::now()
			+ std::time::Duration::from_secs(5);
		while cache.valid(&tab.repo.borrow())
			&& std::time::Instant::now() < deadline
		{
			std::thread::sleep(std::time::Duration::from_millis(10));
		}
		assert!(!cache.valid(&tab.repo.borrow()));
		assert!(!tab.any_work_pending());
		tab.show().unwrap();
		assert!(!Arc::ptr_eq(&initial, &tab.overview_cancelled));
		let note = receiver
			.recv_timeout(std::time::Duration::from_secs(10))
			.unwrap();
		tab.update_async(AsyncNotification::App(note));
		assert_eq!(tab.rules()[0].pattern, "*.wav");
	}

	#[test]
	fn hidden_lfs_refresh_invalidates_badge_without_starting_jobs() {
		let mut tab = LfsTab::new(&Environment::test_env());
		tab.sub_tab = LfsSubTab::EnvCache;
		tab.set_overview(Some(sample_overview().into()));
		tab.prune_preview = Some(lfs::LfsPrunePreview::default());
		let initial = tab.overview_cancelled.clone();
		assert_eq!(tab.badge_info(), (1, false));

		tab.refresh_if_visible();

		assert!(Arc::ptr_eq(&initial, &tab.overview_cancelled));
		assert!(tab.prune_cancelled.load(Ordering::Relaxed));
		assert!(!tab.any_work_pending());
		assert!(tab.prune_preview.is_none());
		assert_eq!(tab.badge_info(), (0, false));
	}

	#[test]
	fn leaving_lfs_cancels_the_current_prune_preview() {
		let dir = tempfile::tempdir().unwrap();
		let mut env = Environment::test_env();
		*env.repo.get_mut() = dir.path().join("missing-repo").into();
		let (sender, receiver) = crossbeam_channel::unbounded();
		env.sender_app = sender;
		let mut tab = LfsTab::new(&env);
		tab.visible = true;
		tab.request_prune_dry_run();
		let first = tab.prune_cancelled.clone();
		let note = receiver
			.recv_timeout(std::time::Duration::from_secs(5))
			.unwrap();
		assert_eq!(note, AsyncAppNotification::LfsPruneDryRun);
		assert!(!first.load(Ordering::Relaxed));
		tab.hide();
		assert!(first.load(Ordering::Relaxed));
		tab.update_async(AsyncNotification::App(note));
		assert!(tab.prune_error.is_none());
	}

	#[test]
	fn leaving_lfs_discards_late_results_and_reopening_scans_again() {
		let dir = tempfile::tempdir().unwrap();
		let mut env = Environment::test_env();
		*env.repo.get_mut() = dir.path().join("missing-repo").into();
		let (sender, receiver) = crossbeam_channel::unbounded();
		env.sender_app = sender;
		let mut tab = LfsTab::new(&env);
		let timeout = std::time::Duration::from_secs(5);

		tab.show().unwrap();
		let first = tab.overview_cancelled.clone();
		let stale = receiver.recv_timeout(timeout).unwrap();
		assert_eq!(stale, AsyncAppNotification::LfsOverview);
		tab.hide();
		assert!(first.load(Ordering::Relaxed));
		tab.update_async(AsyncNotification::App(stale));
		assert!(tab.last_error.is_none());

		tab.show().unwrap();
		assert!(!tab.overview_cancelled.load(Ordering::Relaxed));
		let fresh = receiver.recv_timeout(timeout).unwrap();
		assert_eq!(fresh, AsyncAppNotification::LfsOverview);
		tab.update_async(AsyncNotification::App(fresh));
		assert!(tab.last_error.is_some());
	}

	#[test]
	fn lfs_tab_renders_onboarding_for_non_lfs_repo() {
		let env = Environment::test_env();
		let mut tab = LfsTab::new(&env);
		tab.visible = true;
		tab.set_overview(Some(
			lfs::LfsOverview {
				is_lfs_repo: false,
				env: lfs::LfsEnvironment {
					version: Some("git-lfs/3.8.1".into()),
					filters_ready: true,
					pre_push_hook: false,
				},
				files: Vec::new(),
				rules: Vec::new(),
				cache: lfs::LfsCacheSummary::default(),
			}
			.into(),
		));
		let mut terminal =
			Terminal::new(TestBackend::new(90, 16)).unwrap();
		terminal.draw(|f| tab.draw(f, f.area()).unwrap()).unwrap();
		let rendered = terminal.backend().to_string();
		assert!(rendered.contains("does not use Git LFS"));
		assert!(rendered.contains("[⇧I]"));
	}

	#[test]
	fn restore_requires_a_selection_or_explicit_restore_all() {
		let env = Environment::test_env();
		let mut tab = LfsTab::new(&env);
		tab.visible = true;
		tab.set_overview(Some(sample_overview().into()));
		let restore = |mods| {
			Event::Key(KeyEvent::new(KeyCode::Char('r'), mods))
		};
		tab.move_selection(ScrollType::End);
		tab.event(&restore(KeyModifiers::NONE)).unwrap();
		assert!(matches!(
			env.queue.pop(),
			Some(InternalEvent::RepoOperation(RepoOperation::RestoreLfs(paths)))
				if paths == ["assets/audio/rain.wav"]
		));
		tab.toggle_mark_current();
		tab.move_selection(ScrollType::Home);
		tab.event(&restore(KeyModifiers::NONE)).unwrap();
		assert!(matches!(
			env.queue.pop(),
			Some(InternalEvent::RepoOperation(RepoOperation::RestoreLfs(paths)))
				if paths == ["assets/audio/rain.wav"]
		));
		tab.marked_paths.clear();
		tab.file_filter = LfsFileFilter::Cached;
		tab.update_filter();
		tab.event(&restore(KeyModifiers::NONE)).unwrap();
		assert!(env.queue.pop().is_none());
		tab.event(&restore(KeyModifiers::ALT)).unwrap();
		assert!(matches!(
			env.queue.pop(),
			Some(InternalEvent::RepoOperation(RepoOperation::RestoreLfs(paths)))
				if paths.is_empty()
		));
	}

	#[test]
	fn lfs_tab_multi_select_download_and_rule_input_mode() {
		let env = Environment::test_env();
		let mut tab = LfsTab::new(&env);
		tab.visible = true;
		tab.set_overview(Some(sample_overview().into()));
		assert_eq!(tab.badge_info(), (1, false));

		// Space marks first file, 'd' downloads marked path.
		tab.event(&Event::Key(KeyEvent::new(
			KeyCode::Char(' '),
			KeyModifiers::NONE,
		)))
		.unwrap();
		assert_eq!(tab.marked_paths.len(), 1);
		tab.event(&Event::Key(KeyEvent::new(
			KeyCode::Char('d'),
			KeyModifiers::NONE,
		)))
		.unwrap();
		assert!(matches!(
			env.queue.pop(),
			Some(InternalEvent::RepoOperation(
				RepoOperation::DownloadLfs(paths)
			)) if paths == vec!["assets/vfx/water_rain.fbx"]
		));

		// Switch to Rules sub-tab and press 'a' to enter input mode.
		tab.event(&Event::Key(KeyEvent::new(
			KeyCode::Char(']'),
			KeyModifiers::NONE,
		)))
		.unwrap();
		assert_eq!(tab.sub_tab, LfsSubTab::Rules);
		tab.event(&Event::Key(KeyEvent::new(
			KeyCode::Char('a'),
			KeyModifiers::NONE,
		)))
		.unwrap();
		assert!(tab.is_input_mode());
	}

	#[test]
	fn lfs_tab_does_not_swallow_global_keys() {
		let env = Environment::test_env();
		let mut tab = LfsTab::new(&env);
		tab.visible = true;
		tab.set_overview(Some(sample_overview().into()));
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
