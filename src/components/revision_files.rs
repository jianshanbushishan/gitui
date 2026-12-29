mod loader;

use self::loader::{LoadJob, LoadedTree, Request, Response};
use super::{
	utils::scroll_vertical::VerticalScroll, CommandBlocking,
	CommandInfo, Component, DrawableComponent, EventState,
	FuzzyFinderTarget, SyntaxTextComponent,
};
use crate::{
	app::Environment,
	keys::{key_match, SharedKeyConfig},
	options::SharedOptions,
	popups::{BlameFileOpen, CopyPathPopup, CopySource, FileRevOpen},
	queue::{InternalEvent, Queue, StackablePopupOpen},
	strings::{self, order, symbol},
	ui::{self, common_nav, style::SharedTheme},
	AsyncNotification,
};
use anyhow::Result;
use asyncgit::{
	asyncjob::AsyncSingleJob,
	sync::{
		get_commit_info, utils::repo_work_dir, CommitId, CommitInfo,
		RepoPathRef, TreeFile,
	},
	AsyncGitNotification,
};
use crossterm::event::{
	Event, MouseButton, MouseEvent, MouseEventKind,
};
use filetreelist::{FileTree, FileTreeItem, MoveSelection};
use ratatui::{
	layout::{Margin, Position, Rect},
	text::Span,
	widgets::{Block, BorderType, Borders},
	Frame,
};
use std::{
	borrow::Cow,
	cell::Cell,
	fmt::Write,
	path::{Path, PathBuf},
	sync::Arc,
};
use unicode_truncate::UnicodeTruncateStr;
use unicode_width::UnicodeWidthStr;

enum Focus {
	Tree,
	File,
}

#[derive(Debug, PartialEq, Eq)]
enum TreeLoadState {
	Loading,
	Ready,
	Failed(String),
	NoCommits,
}

#[derive(Default)]
struct PendingPreview {
	open_search: bool,
	search_result: Option<(String, usize, Vec<usize>)>,
}

#[allow(clippy::struct_excessive_bools)]
pub struct RevisionFilesComponent {
	repo: RepoPathRef,
	queue: Queue,
	theme: SharedTheme,
	//TODO: store TreeFiles in `tree`
	files: Option<Arc<Vec<TreeFile>>>,
	file_index: std::collections::HashMap<PathBuf, usize>,
	load_state: TreeLoadState,
	loader: AsyncSingleJob<LoadJob>,
	load_generation: u64,
	pending_preview: Option<PendingPreview>,
	pending_line: Cell<Option<usize>>,
	current_file: SyntaxTextComponent,
	tree: FileTree,
	scroll: VerticalScroll,
	visible: bool,
	revision: Option<CommitInfo>,
	requested_commit: Option<CommitId>,
	focus: Focus,
	key_config: SharedKeyConfig,
	select_file: Option<PathBuf>,
	options: SharedOptions,
	copy_path_popup: CopyPathPopup,
	split: crate::ui::SplitPane,
	double_click: ui::DoubleClick,
}

impl RevisionFilesComponent {
	///
	pub fn new(
		env: &Environment,
		select_file: Option<PathBuf>,
	) -> Self {
		Self::with_split(env, select_file, ui::SplitSlot::Detail)
	}

	pub fn with_split(
		env: &Environment,
		select_file: Option<PathBuf>,
		slot: ui::SplitSlot,
	) -> Self {
		Self {
			queue: env.queue.clone(),
			tree: FileTree::default(),
			scroll: VerticalScroll::new(),
			current_file: SyntaxTextComponent::new(env),
			theme: env.theme.clone(),
			files: None,
			file_index: std::collections::HashMap::new(),
			load_state: TreeLoadState::Loading,
			loader: AsyncSingleJob::new(env.sender_git.clone()),
			load_generation: 0,
			pending_preview: None,
			pending_line: Cell::new(None),
			revision: None,
			requested_commit: None,
			focus: Focus::Tree,
			key_config: env.key_config.clone(),
			repo: env.repo.clone(),
			select_file,
			visible: false,
			options: env.options.clone(),
			copy_path_popup: CopyPathPopup::new(env),
			split: ui::SplitPane::new(slot),
			double_click: ui::DoubleClick::default(),
		}
	}

	///
	pub fn set_commit(&mut self, commit: CommitId) -> Result<()> {
		self.show()?;

		let same_id =
			self.revision.as_ref().is_some_and(|c| c.id == commit);

		if !same_id {
			self.double_click.reset();
			self.files = None;
			self.file_index.clear();
			self.tree = FileTree::default();
			self.clear_preview();
			self.revision = None;
			self.requested_commit = Some(commit);
			let revision =
				match get_commit_info(&self.repo.borrow(), &commit) {
					Ok(revision) => revision,
					Err(error) => {
						self.load_state = TreeLoadState::Failed(
							format!("Unable to read commit: {error}"),
						);
						return Ok(());
					}
				};
			self.load_state = TreeLoadState::Loading;
			self.revision = Some(revision);

			self.request_files(commit);
		}

		Ok(())
	}

	/// Show an empty repository without leaving the file tree loading.
	pub fn set_no_commits(&mut self) {
		self.revision = None;
		self.requested_commit = None;
		self.files = None;
		self.file_index.clear();
		self.tree = FileTree::default();
		self.clear_preview();
		self.load_state = TreeLoadState::NoCommits;
	}

	/// Show a HEAD lookup error in the file tree.
	pub fn set_head_error(&mut self, error: &str) {
		self.revision = None;
		self.requested_commit = None;
		self.files = None;
		self.file_index.clear();
		self.tree = FileTree::default();
		self.clear_preview();
		self.load_state = TreeLoadState::Failed(format!(
			"Unable to read HEAD: {error}"
		));
	}

	/// Whether Enter should retry a failed or unavailable tree.
	pub const fn can_retry(&self) -> bool {
		matches!(
			self.load_state,
			TreeLoadState::Failed(_) | TreeLoadState::NoCommits
		)
	}

	pub fn has_popup(&self) -> bool {
		self.copy_path_popup.is_visible()
	}

	const fn tree_inner(&self) -> Rect {
		self.split.left_area().inner(Margin::new(1, 1))
	}

	/// Both the HEAD tab and historical revisions show a one-row retry hint.
	pub fn retry_requested(&self, event: &Event) -> bool {
		if !self.can_retry() || self.has_popup() {
			return false;
		}
		match event {
			Event::Key(key) => {
				key_match(key, self.key_config.keys.enter)
			}
			Event::Mouse(mouse)
				if mouse.kind
					== MouseEventKind::Down(MouseButton::Left) =>
			{
				let inner = self.tree_inner();
				mouse.row == inner.y
					&& inner.contains(Position::new(
						mouse.column,
						mouse.row,
					))
			}
			_ => false,
		}
	}

	/// Retry loading the selected revision, if one exists.
	pub fn retry_files(&mut self) -> Result<()> {
		if let Some(revision) = &self.revision {
			self.load_state = TreeLoadState::Loading;
			self.request_files(revision.id);
		} else if let Some(commit) = self.requested_commit {
			self.set_commit(commit)?;
		}
		Ok(())
	}

	///
	pub const fn revision(&self) -> Option<&CommitInfo> {
		self.revision.as_ref()
	}

	///
	pub fn update(&mut self, ev: AsyncNotification) {
		self.current_file.update(ev);

		if matches!(
			ev,
			AsyncNotification::Git(AsyncGitNotification::TreeFiles)
		) {
			self.refresh_files();
		}
	}

	fn refresh_files(&mut self) {
		let Some(job) = self.loader.take_last() else {
			return;
		};
		// A running job may finish after navigation, a retry, or a theme
		// change. The latest request is already in the queue in that case.
		if job.generation != self.load_generation {
			return;
		}
		match job.result() {
			Some(Response::Tree(result)) => {
				self.apply_tree_result(result);
				return;
			}
			Some(Response::File(Ok((bytes, hash)))) => {
				self.current_file
					.load_hashed_bytes(job.path, &bytes, hash);
			}
			Some(Response::File(Err(error))) => {
				self.current_file.load_error(
					job.path,
					format!("error loading file: {error}"),
				);
			}
			Some(Response::Directory(text)) => {
				self.current_file.load_text(job.path, text);
			}
			None => return,
		}
		if let Some(pending) = self.pending_preview.take() {
			if let Some((query, line, matches)) =
				pending.search_result
			{
				self.current_file
					.set_search_result(&query, line, &matches);
			}
			if pending.open_search
				&& self.visible
				&& matches!(self.focus, Focus::File)
			{
				self.current_file.start_search();
			}
		}
	}

	fn apply_tree_result(&mut self, result: Result<LoadedTree>) {
		match result {
			Ok(loaded) => {
				self.file_index = loaded.index;
				self.tree = loaded.tree;
				self.files = Some(loaded.files);
				self.load_state = TreeLoadState::Ready;
				if let Some(file) = self.select_file.take() {
					self.find_file(file.as_path());
				}
			}
			Err(error) => {
				self.files = None;
				self.file_index.clear();
				self.tree = FileTree::default();
				self.clear_preview();
				self.load_state = TreeLoadState::Failed(format!(
					"Unable to load files: {error}"
				));
			}
		}
	}

	///
	pub fn any_work_pending(&self) -> bool {
		self.current_file.any_work_pending()
			|| self.loader.is_pending()
	}

	fn tree_item_to_span<'a>(
		item: &'a FileTreeItem,
		theme: &SharedTheme,
		width: usize,
		selected: bool,
	) -> Span<'a> {
		let path = item.info().path_str();
		let indent = item.info().indent();

		let indent_str = if indent == 0 {
			String::new()
		} else {
			format!("{:w$}", " ", w = (indent as usize) * 2)
		};

		let is_path = item.kind().is_path();
		let path_arrow = if is_path {
			if item.kind().is_path_collapsed() {
				symbol::FOLDER_ICON_COLLAPSED
			} else {
				symbol::FOLDER_ICON_EXPANDED
			}
		} else {
			symbol::EMPTY_STR
		};

		let available_width =
			width.saturating_sub(indent_str.len() + path_arrow.len());

		let path = format!(
			"{indent_str}{path_arrow}{path:available_width$}"
		);

		Span::styled(path, theme.file_tree_item(is_path, selected))
	}

	fn blame(&self) -> bool {
		self.selected_file_path().is_some_and(|path| {
			self.queue.push(InternalEvent::OpenPopup(
				StackablePopupOpen::BlameFile(BlameFileOpen {
					file_path: path,
					commit_id: self.revision.as_ref().map(|c| c.id),
					selection: None,
				}),
			));

			true
		})
	}

	fn file_history(&self) -> bool {
		self.selected_item_path().is_some_and(|path| {
			let is_directory = self.tree.selected_file().is_none();
			self.queue.push(InternalEvent::OpenPopup(
				StackablePopupOpen::FileRevlog(if is_directory {
					FileRevOpen::new_directory(path)
				} else {
					FileRevOpen::new(path)
				}),
			));

			true
		})
	}

	fn open_finder(&self) {
		if let Some(files) = self.files.as_ref() {
			self.queue.push(InternalEvent::OpenFuzzyFinder(
				finder_paths(
					&self.tree,
					files.iter().map(|file| file.path.as_path()),
				),
				FuzzyFinderTarget::Files,
			));
		}
	}

	/// Forward a content-search selection to the preview pane.
	pub fn content_search_selected(
		&mut self,
		query: &str,
		line: usize,
		matching_lines: &[usize],
	) {
		if let Some(pending) = &mut self.pending_preview {
			pending.search_result = Some((
				query.to_owned(),
				line,
				matching_lines.to_vec(),
			));
			self.pending_line.set(
				matching_lines
					.iter()
					.find(|&&m| m >= line)
					.or_else(|| matching_lines.first())
					.map(|m| m.saturating_add(1)),
			);
			return;
		}
		self.current_file.set_search_result(
			query,
			line,
			matching_lines,
		);
	}

	pub fn goto_line(&self, line: usize) {
		if self.pending_preview.is_some() {
			self.pending_line.set(Some(line));
		} else {
			self.current_file.goto_line(line);
		}
	}

	pub fn refresh_theme(&mut self) {
		if self.tree.selected_file().is_none()
			&& self.tree.selected_item().is_some()
		{
			self.load_directory_listing();
		} else {
			self.current_file.refresh_theme();
		}
	}

	pub fn find_file(&mut self, file: &Path) {
		self.tree.collapse_but_root();
		let path =
			file.to_str().and_then(|path| path.strip_suffix('/'));
		let file = path.map_or(file, Path::new);
		if self.tree.select_file(file) {
			self.selection_changed();
		}
	}

	fn selected_file_path_with_prefix(&self) -> Option<String> {
		self.tree
			.selected_file()
			.map(|file| file.full_path_str().to_string())
	}

	pub fn selected_file_path(&self) -> Option<String> {
		self.tree.selected_file().map(|file| {
			file.full_path_str()
				.strip_prefix("./")
				.unwrap_or_default()
				.to_string()
		})
	}

	fn selected_item_path(&self) -> Option<String> {
		self.tree.selected_item().map(|item| {
			item.full_path_str()
				.strip_prefix("./")
				.unwrap_or_default()
				.to_string()
		})
	}

	fn open_copy_path_popup(&mut self) {
		if let Some(relative_path) = self.selected_item_path() {
			let absolute_path = repo_work_dir(&self.repo.borrow())
				.map_or_else(
					|_| relative_path.clone(),
					|work_dir| {
						Path::new(&work_dir)
							.join(&relative_path)
							.to_string_lossy()
							.into_owned()
					},
				);

			let content =
				self.tree.selected_file().and_then(|item| {
					let file =
						self.lookup_tree_file(item.full_path())?;
					Some(CopySource::Revision(
						self.repo.borrow().clone(),
						file.clone(),
					))
				});

			if self
				.copy_path_popup
				.open(relative_path, absolute_path, content)
				.is_err()
			{
				self.queue.push(InternalEvent::ShowErrorMsg(
					strings::popup_fail_copy().to_string(),
				));
			}
		}
	}

	fn lookup_tree_file(&self, path: &Path) -> Option<&TreeFile> {
		let files = self.files.as_ref()?;
		files.get(*self.file_index.get(path)?)
	}

	fn clear_preview(&mut self) {
		self.load_generation = self.load_generation.wrapping_add(1);
		self.loader.cancel();
		self.pending_preview = None;
		self.pending_line.set(None);
		self.current_file.clear();
	}

	fn request_preview(&mut self, path: String, request: Request) {
		self.load_generation = self.load_generation.wrapping_add(1);
		self.current_file.clear();
		self.pending_preview.get_or_insert_default();
		self.loader.spawn(LoadJob::new(
			self.load_generation,
			path,
			request,
		));
	}

	fn selection_changed(&mut self) {
		self.pending_preview = None;
		self.pending_line.set(None);
		if let Some(file) = self.selected_file_path_with_prefix() {
			if self.files.is_some() {
				let path = Path::new(&file);
				if let Some(item) =
					self.lookup_tree_file(path).cloned()
				{
					if let Ok(path) = path.strip_prefix("./") {
						let repo = self.repo.borrow().clone();
						return self.request_preview(
							path.to_string_lossy().to_string(),
							Request::File(repo, item),
						);
					}
				}
				self.clear_preview();
			}
		} else if self.tree.selected_item().is_some() {
			// No selected file but a selected item => the focus is on a
			// directory. Show a directory listing instead of leaving the
			// previous file's content on screen.
			self.load_directory_listing();
		} else {
			self.clear_preview();
		}
	}

	/// Show an in-memory directory tree listing directly from the revision's
	/// loaded `TreeFile` list (no external `eza`/`ls` subprocesses).
	fn load_directory_listing(&mut self) {
		let Some(dir) = self.selected_item_path() else {
			self.clear_preview();
			return;
		};
		let Some(files) = self.files.as_ref() else {
			self.clear_preview();
			return;
		};

		let request = Request::Directory(
			Arc::clone(files),
			self.options.borrow().preview_tree_depth(),
			self.theme.with(Clone::clone),
		);
		self.request_preview(dir, request);
	}

	fn draw_tree(&self, f: &mut Frame, area: Rect) -> Result<()> {
		let tree_height = usize::from(area.height.saturating_sub(2));
		let tree_width = usize::from(area.width);

		self.tree.window_height.set(Some(tree_height));

		self.tree.visual_selection().map_or_else(
			|| {
				self.scroll.reset();
			},
			|selection| {
				self.scroll.update(
					selection.index,
					selection.count,
					tree_height,
				);
			},
		);

		let items = self
			.tree
			.iterate(self.scroll.get_top(), tree_height)
			.map(|(item, selected)| {
				Self::tree_item_to_span(
					item,
					&self.theme,
					tree_width,
					selected,
				)
			});

		let is_tree_focused = matches!(self.focus, Focus::Tree);

		let title = self.title_within(tree_width)?;
		let block = Block::default()
			.title(Span::styled(
				title,
				self.theme.title(is_tree_focused),
			))
			.borders(Borders::ALL)
			.border_type(BorderType::Rounded)
			.border_style(self.theme.block(is_tree_focused));

		if self.files.as_ref().is_some_and(|files| !files.is_empty())
		{
			ui::draw_list_block(f, area, block, items);
		} else {
			let retry_hint =
				self.key_config.get_hint(self.key_config.keys.enter);
			let message = match &self.load_state {
				TreeLoadState::Loading => {
					strings::loading_text(&self.key_config)
				}
				TreeLoadState::Ready => {
					"This commit has no files.".into()
				}
				TreeLoadState::NoCommits => {
					format!("No commits yet. Press {retry_hint} to retry.")
				}
				TreeLoadState::Failed(error) => {
					format!("{error}. Press {retry_hint} to retry.")
				}
			};
			ui::draw_list_block(
				f,
				area,
				block,
				vec![Span::styled(
					Cow::from(message),
					self.theme.text(false, false),
				)]
				.into_iter(),
			);
		}

		if is_tree_focused {
			self.scroll.draw(f, area, &self.theme);
		}

		Ok(())
	}

	fn title_within(&self, tree_width: usize) -> Result<String> {
		let mut title = String::from("Files at");
		let message = self.revision.as_ref().and_then(|c| {
			let _ignore =
				write!(title, " {{{}}}", c.id.get_short_string());

			c.message.lines().next()
		});

		if let Some(message) = message {
			const ELLIPSIS: char = '\u{2026}'; // …

			let available = tree_width
				.saturating_sub(title.width())
				.saturating_sub(
					2 /* frame end corners */ + 1 /* space */ + 2, /* square brackets */
				);

			if message.width() <= available {
				write!(title, " [{message}]")?;
			} else if available > 1 {
				write!(
					title,
					" [{}{}]",
					message.unicode_truncate(available - 1).0,
					ELLIPSIS
				)?;
			} else {
				title.push(ELLIPSIS);
			}
		}

		Ok(title)
	}

	fn request_files(&mut self, commit: CommitId) {
		self.load_generation = self.load_generation.wrapping_add(1);
		self.loader.spawn(LoadJob::new(
			self.load_generation,
			String::new(),
			Request::Tree(self.repo.borrow().clone(), commit),
		));
	}

	fn set_focus(&mut self, focus: Focus) {
		self.current_file.focus(matches!(focus, Focus::File));
		self.focus = focus;
	}

	fn click_tree(&mut self, mouse: MouseEvent) {
		let inner = self.tree_inner();
		if !inner.contains(Position::new(mouse.column, mouse.row)) {
			self.double_click.reset();
			return;
		}
		let index =
			self.scroll.get_top() + usize::from(mouse.row - inner.y);
		let Some((item, _)) = self.tree.iterate(index, 1).next()
		else {
			self.double_click.reset();
			return;
		};
		let is_directory = item.kind().is_path();
		let collapsed = item.kind().is_path_collapsed();
		let arrow = mouse.column - inner.x
			== u16::from(item.info().indent()) * 2;
		let double = self.double_click.click(mouse);
		let changed = self.tree.select_visual_index(index);
		// Toggle the arrow on the first click and the label on the second.
		let toggle = is_directory && arrow != double;
		if toggle {
			self.tree.move_selection(if collapsed {
				MoveSelection::Right
			} else {
				MoveSelection::Left
			});
		} else if !is_directory && double {
			self.set_focus(Focus::File);
		}
		if changed || toggle {
			self.selection_changed();
		}
	}

	fn handle_mouse(&mut self, mouse: MouseEvent) -> EventState {
		let pos = Position::new(mouse.column, mouse.row);
		let tree = self.split.left_area().contains(pos);
		let preview = self.split.right_area().contains(pos);
		let split_visible = !(self.split.is_zoomed()
			&& matches!(self.focus, Focus::File));
		if self
			.split
			.handle_mouse(mouse, &self.options, split_visible)
			.is_consumed()
		{
			if matches!(mouse.kind, MouseEventKind::Down(_)) {
				self.double_click.reset();
			}
			return EventState::Consumed;
		}
		match mouse.kind {
			MouseEventKind::Down(MouseButton::Left) if tree => {
				self.set_focus(Focus::Tree);
				self.click_tree(mouse);
			}
			MouseEventKind::Down(MouseButton::Left) if preview => {
				self.set_focus(Focus::File);
				if self.double_click.click(mouse) {
					self.split.toggle_zoom();
				}
			}
			MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
				self.double_click.reset();
				let down = mouse.kind == MouseEventKind::ScrollDown;
				if preview {
					self.current_file.scroll_mouse(down);
				} else if tree {
					if self.tree.move_selection(if down {
						MoveSelection::Down
					} else {
						MoveSelection::Up
					}) {
						self.selection_changed();
					}
				} else {
					return EventState::NotConsumed;
				}
			}
			_ => return EventState::NotConsumed,
		}
		EventState::Consumed
	}
}

impl DrawableComponent for RevisionFilesComponent {
	fn draw(&self, f: &mut Frame, area: Rect) -> Result<()> {
		if self.is_visible() {
			let zoomed = self.split.is_zoomed()
				&& matches!(self.focus, Focus::File);
			let (tree_rect, preview_rect) =
				self.split.split(area, &self.options, true, zoomed);
			if !zoomed {
				self.draw_tree(f, tree_rect)?;
			}
			self.current_file.draw(f, preview_rect)?;
			// The paragraph only knows the new file's scroll bounds
			// after its first layout.
			if let Some(line) = self
				.pending_line
				.get()
				.filter(|_| self.pending_preview.is_none())
			{
				self.pending_line.set(None);
				self.current_file.goto_line(line);
				f.render_widget(
					ratatui::widgets::Clear,
					preview_rect,
				);
				self.current_file.draw(f, preview_rect)?;
			}
			if !zoomed {
				self.split.draw_handle(
					f.buffer_mut(),
					&self.options,
					&self.theme,
					true,
				);
			}
		}

		self.copy_path_popup.draw(f, area)?;
		Ok(())
	}
}

impl Component for RevisionFilesComponent {
	fn commands(
		&self,
		out: &mut Vec<CommandInfo>,
		force_all: bool,
	) -> CommandBlocking {
		if !self.is_visible() && !force_all {
			return CommandBlocking::PassingOn;
		}

		if self.copy_path_popup.is_visible() {
			return self.copy_path_popup.commands(out, force_all);
		}
		let is_tree_focused = matches!(self.focus, Focus::Tree);
		if is_tree_focused {
			out.push(CommandInfo::new(
				strings::commands::find_file(&self.key_config),
				!self.tree.is_empty(),
				true,
			));
		} else {
			out.push(CommandInfo::new(
				strings::commands::search_content(&self.key_config),
				self.tree.selected_file().is_some(),
				true,
			));
		}

		if self.can_retry() {
			out.push(CommandInfo::new(
				strings::commands::retry_file_tree(&self.key_config),
				true,
				true,
			));
		}

		if is_tree_focused || force_all {
			out.push(
				CommandInfo::new(
					strings::commands::blame_file(&self.key_config),
					self.tree.selected_file().is_some(),
					true,
				)
				.order(order::NAV),
			);
			out.push(CommandInfo::new(
				strings::commands::edit_item(&self.key_config),
				self.tree.selected_file().is_some(),
				true,
			));
			out.push(
				CommandInfo::new(
					strings::commands::open_file_history(
						&self.key_config,
					),
					self.tree.selected_item().is_some(),
					true,
				)
				.order(order::RARE_ACTION),
			);
			out.push(
				CommandInfo::new(
					strings::commands::copy_path(&self.key_config),
					self.tree.selected_file().is_some(),
					true,
				)
				.order(order::RARE_ACTION),
			);
			tree_nav_cmds(&self.tree, &self.key_config, out);
		} else {
			// preview pane focused
			out.push(
				CommandInfo::new(
					strings::commands::preview_return(
						&self.key_config,
					),
					true,
					true,
				)
				.order(order::NAV),
			);
			if self.current_file.has_search() {
				out.push(
					CommandInfo::new(
						strings::commands::search_prev(
							&self.key_config,
						),
						true,
						true,
					)
					.order(order::NAV),
				);
				out.push(
					CommandInfo::new(
						strings::commands::search_next(
							&self.key_config,
						),
						true,
						true,
					)
					.order(order::NAV),
				);
			}
		}

		CommandBlocking::PassingOn
	}

	#[allow(clippy::too_many_lines)]
	fn event(
		&mut self,
		event: &crossterm::event::Event,
	) -> Result<EventState> {
		if self.copy_path_popup.is_visible() {
			return self.copy_path_popup.event(event);
		}

		if !self.is_visible() {
			return Ok(EventState::NotConsumed);
		}

		if self.retry_requested(event) {
			self.double_click.reset();
			self.retry_files()?;
			return Ok(EventState::Consumed);
		}
		if let Event::Mouse(mouse) = event {
			return Ok(self.handle_mouse(*mouse));
		}

		self.double_click.reset();
		if let Event::Key(key) = event {
			let is_tree_focused = matches!(self.focus, Focus::Tree);
			if key_match(key, self.key_config.keys.pane_zoom) {
				if is_tree_focused {
					if self.tree.selected_file().is_some() {
						self.set_focus(Focus::File);
						self.split.set_zoomed(true);
						return Ok(EventState::Consumed);
					}
				} else {
					self.split.toggle_zoom();
					return Ok(EventState::Consumed);
				}
			}
			if is_tree_focused
				&& tree_nav(&mut self.tree, &self.key_config, key)
			{
				self.selection_changed();
				return Ok(EventState::Consumed);
			} else if key_match(key, self.key_config.keys.blame) {
				if self.blame() {
					self.hide();
					return Ok(EventState::Consumed);
				}
			} else if key_match(
				key,
				self.key_config.keys.file_history,
			) {
				if self.file_history() {
					self.hide();
					return Ok(EventState::Consumed);
				}
			} else if key_match(key, self.key_config.keys.move_right)
			{
				if is_tree_focused {
					self.set_focus(Focus::File);
					return Ok(EventState::Consumed);
				}
			} else if key_match(key, self.key_config.keys.move_left) {
				if !is_tree_focused {
					self.split.set_zoomed(false);
					self.set_focus(Focus::Tree);
					return Ok(EventState::Consumed);
				}
			} else if key_match(key, self.key_config.keys.file_find) {
				if is_tree_focused {
					self.open_finder();
				} else if let Some(pending) =
					&mut self.pending_preview
				{
					pending.open_search = true;
				} else {
					// preview pane focused: open in-content search
					self.current_file.start_search();
				}
				return Ok(EventState::Consumed);
			} else if key_match(key, self.key_config.keys.edit_file) {
				if let Some(file) =
					self.selected_file_path_with_prefix()
				{
					self.queue.push(
						InternalEvent::OpenExternalEditor(
							Some(file),
							None,
						),
					);
					return Ok(EventState::Consumed);
				}
			} else if key_match(key, self.key_config.keys.copy)
				|| key_match(key, self.key_config.keys.copy_path)
			{
				self.open_copy_path_popup();
				return Ok(EventState::Consumed);
			} else if !is_tree_focused {
				return self.current_file.event(event);
			}
		}

		Ok(EventState::NotConsumed)
	}

	fn hide(&mut self) {
		self.visible = false;
		if let Some(pending) = &mut self.pending_preview {
			pending.open_search = false;
		}
		self.split.reset_interaction();
		self.double_click.reset();
	}

	fn is_visible(&self) -> bool {
		self.visible
	}

	fn show(&mut self) -> Result<()> {
		self.visible = true;
		self.refresh_files();
		Ok(())
	}
}

//TODO: reuse for other tree usages
fn tree_nav_cmds(
	tree: &FileTree,
	key_config: &SharedKeyConfig,
	out: &mut Vec<CommandInfo>,
) {
	out.push(
		CommandInfo::new(
			strings::commands::navigate_tree(key_config),
			!tree.is_empty(),
			true,
		)
		.order(order::NAV),
	);
}

fn finder_paths<'a>(
	tree: &FileTree,
	files: impl Iterator<Item = &'a Path>,
) -> Vec<String> {
	let mut paths: Vec<String> = tree
		.directory_paths()
		.filter_map(Path::to_str)
		.map(|path| format!("{path}/"))
		.collect();
	paths.extend(
		files.map(|path| {
			path.to_str().unwrap_or_default().to_string()
		}),
	);
	paths
}

//TODO: reuse for other tree usages
fn tree_nav(
	tree: &mut FileTree,
	key_config: &SharedKeyConfig,
	key: &crossterm::event::KeyEvent,
) -> bool {
	if let Some(common_nav) = common_nav(key, key_config) {
		tree.move_selection(common_nav)
	} else if key_match(key, key_config.keys.tree_collapse_recursive)
	{
		tree.collapse_recursive();
		true
	} else if key_match(key, key_config.keys.tree_expand_recursive) {
		tree.expand_recursive();
		true
	} else {
		false
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::keys::GituiKeyEvent;
	use std::{collections::BTreeSet, path::Path};

	fn mouse(kind: MouseEventKind, column: u16, row: u16) -> Event {
		Event::Mouse(MouseEvent {
			kind,
			column,
			row,
			modifiers: crossterm::event::KeyModifiers::NONE,
		})
	}

	#[test]
	fn tree_arrow_and_directory_double_click_each_toggle_once() {
		let env = Environment::test_env();
		let mut files = RevisionFilesComponent::new(&env, None);
		let paths =
			[Path::new("./src/main.rs"), Path::new("./readme")];
		files.tree = FileTree::new(&paths, &BTreeSet::new()).unwrap();
		files.tree.collapse_but_root();
		files.show().unwrap();
		files.split.split(
			Rect::new(3, 4, 90, 8),
			&env.options,
			true,
			false,
		);
		let left = MouseEventKind::Down(MouseButton::Left);
		let arrow = mouse(left, 6, 6);
		for _ in 0..2 {
			assert!(files.event(&arrow).unwrap().is_consumed());
			assert_eq!(files.tree.iterate(0, 8).count(), 4);
		}
		assert_eq!(
			files.selected_item_path().as_deref(),
			Some("src")
		);
		let label = mouse(left, 8, 6);
		files.event(&label).unwrap();
		assert_eq!(files.tree.iterate(0, 8).count(), 4);
		files.event(&label).unwrap();
		assert_eq!(files.tree.iterate(0, 8).count(), 3);
		// The blank row below the last item must not activate the selection.
		for _ in 0..2 {
			files.event(&mouse(left, 8, 8)).unwrap();
		}
		assert_eq!(files.tree.iterate(0, 8).count(), 3);
	}

	#[test]
	fn scrolled_tree_and_preview_receive_only_their_own_mouse_events()
	{
		let env = Environment::test_env();
		let mut files = RevisionFilesComponent::new(&env, None);
		let paths =
			[Path::new("./a"), Path::new("./b"), Path::new("./c")];
		files.tree = FileTree::new(&paths, &BTreeSet::new()).unwrap();
		files.show().unwrap();
		files.tree.move_selection(MoveSelection::End);
		let mut terminal = ratatui::Terminal::new(
			ratatui::backend::TestBackend::new(100, 10),
		)
		.unwrap();
		terminal
			.draw(|f| files.draw(f, Rect::new(3, 4, 90, 4)).unwrap())
			.unwrap();
		assert_eq!(files.scroll.get_top(), 2);
		let left = MouseEventKind::Down(MouseButton::Left);
		files.event(&mouse(left, 3, 5)).unwrap();
		assert_eq!(files.selected_file_path().as_deref(), Some("c"));
		let file = mouse(left, 8, 5);
		files.event(&file).unwrap();
		assert_eq!(files.selected_file_path().as_deref(), Some("b"));
		files
			.event(&mouse(MouseEventKind::ScrollDown, 8, 2))
			.unwrap();
		assert_eq!(files.selected_file_path().as_deref(), Some("b"));
		files.event(&file).unwrap();
		assert!(!files.current_file.focused());
		files.event(&file).unwrap();
		assert!(files.current_file.focused());
		files
			.event(&mouse(MouseEventKind::ScrollDown, 8, 5))
			.unwrap();
		assert_eq!(files.selected_file_path().as_deref(), Some("c"));
		let preview = mouse(left, 85, 5);
		files.event(&preview).unwrap();
		files.event(&preview).unwrap();
		assert!(files.split.is_zoomed());
	}

	#[test]
	fn finder_lists_directories_and_can_select_them() {
		let env = Environment::test_env();
		let mut component = RevisionFilesComponent::new(&env, None);
		let paths = [
			Path::new("./docs/guide.md"),
			Path::new("./src/main.rs"),
		];
		component.tree =
			FileTree::new(&paths, &BTreeSet::new()).unwrap();

		let entries =
			finder_paths(&component.tree, paths.into_iter());
		assert!(entries.contains(&"./docs/".to_string()));
		assert!(entries.contains(&"./docs/guide.md".to_string()));
		assert!(!entries.contains(&"./".to_string()));

		component.find_file(Path::new("./docs/"));
		assert_eq!(
			component.selected_item_path().as_deref(),
			Some("docs")
		);
		assert!(component.tree.selected_file().is_none());
	}

	#[test]
	fn finder_keeps_repeated_nested_selections_visible() {
		let env = Environment::test_env();
		let mut component = RevisionFilesComponent::new(&env, None);
		let paths = [
			Path::new("./docs/nested/guide.md"),
			Path::new("./docs/index.md"),
			Path::new("./src/main.rs"),
		];
		component.tree =
			FileTree::new(&paths, &BTreeSet::new()).unwrap();

		for path in ["./docs/nested/guide.md", "./docs/nested/"] {
			for _ in 0..2 {
				component.find_file(Path::new(path));
				assert!(component
					.tree
					.iterate(0, usize::MAX)
					.any(|(item, selected)| selected
						&& item.info().full_path()
							== Path::new(path)));
			}
		}
	}

	#[test]
	fn directory_history_opens_for_selected_directory() {
		let env = Environment::test_env();
		let mut files = RevisionFilesComponent::new(&env, None);
		let paths = [
			Path::new("./src/one.rs"),
			Path::new("./src/two.rs"),
			Path::new("./other.rs"),
		];
		files.tree = FileTree::new(&paths, &BTreeSet::new()).unwrap();
		files.tree.select_file(Path::new("./src"));

		assert!(files.file_history());
		let Some(InternalEvent::OpenPopup(
			StackablePopupOpen::FileRevlog(request),
		)) = env.queue.pop()
		else {
			panic!("expected directory history popup");
		};
		assert_eq!(request.file_path, "src");
		assert!(request.is_directory);
	}

	#[test]
	fn background_preview_keeps_navigation_and_search() {
		let (dir, repo) = git2_testing::repo_init();
		let mut env = Environment::test_env();
		*env.repo.get_mut() = dir.path().to_path_buf().into();
		let (sender, receiver) = crossbeam_channel::unbounded();
		env.sender_git = sender;
		let wait = || {
			let ev = receiver
				.recv_timeout(std::time::Duration::from_secs(10))
				.unwrap();
			assert_eq!(ev, AsyncGitNotification::TreeFiles);
			AsyncNotification::Git(ev)
		};
		let text: String =
			(1..=40).map(|i| format!("line {i}\n")).collect();
		let mut builder = repo.treebuilder(None).unwrap();
		builder
			.insert(
				"readme",
				repo.blob(text.as_bytes()).unwrap(),
				0o100_644,
			)
			.unwrap();
		let tree = repo.find_tree(builder.write().unwrap()).unwrap();
		let sig = repo.signature().unwrap();
		let id = repo
			.commit(None, &sig, &sig, "readme", &tree, &[])
			.unwrap();
		let mut files = RevisionFilesComponent::new(
			&env,
			Some("./readme".into()),
		);
		files.set_commit(id.into()).unwrap();
		files.update(wait());
		assert_eq!(files.load_state, TreeLoadState::Ready);
		assert_eq!(files.file_index.len(), 1);
		assert!(files.pending_preview.is_some());
		files.set_focus(Focus::File);
		let search = GituiKeyEvent::new(
			env.key_config.keys.file_find.code,
			env.key_config.keys.file_find.modifiers,
		);
		files.event(&Event::Key((&search).into())).unwrap();
		assert!(env.queue.pop().is_none());
		files.goto_line(30);
		files.update(wait());
		let Some(InternalEvent::OpenContentSearch(lines)) =
			env.queue.pop()
		else {
			panic!("expected search after preview arrived");
		};
		assert_eq!(lines[29], "line 30");
		let mut terminal = ratatui::Terminal::new(
			ratatui::backend::TestBackend::new(100, 10),
		)
		.unwrap();
		terminal.draw(|f| files.draw(f, f.area()).unwrap()).unwrap();
		let row: String = terminal
			.backend()
			.buffer()
			.content()
			.iter()
			.map(ratatui::buffer::Cell::symbol)
			.collect();
		assert!(row.contains("line 30"));

		files.find_file(Path::new("."));
		files.update(wait());
		assert!(files
			.current_file
			.file_lines()
			.iter()
			.any(|l| l.contains("readme")));
		files.find_file(Path::new("./readme"));
		files.content_search_selected("line 8", 7, &[7]);
		files.update(wait());
		assert!(files.current_file.has_search());
	}

	#[test]
	fn completed_tree_cannot_replace_an_empty_repository() {
		let (dir, repo) = git2_testing::repo_init();
		let mut env = Environment::test_env();
		*env.repo.get_mut() = dir.path().to_path_buf().into();
		let (sender, receiver) = crossbeam_channel::unbounded();
		env.sender_git = sender;
		let mut files = RevisionFilesComponent::new(&env, None);
		files
			.set_commit(repo.head().unwrap().target().unwrap().into())
			.unwrap();
		let event = receiver
			.recv_timeout(std::time::Duration::from_secs(10))
			.unwrap();
		files.set_no_commits();
		files.update(AsyncNotification::Git(event));
		assert_eq!(files.load_state, TreeLoadState::NoCommits);
		assert!(files.files.is_none());
	}

	#[test]
	fn failed_tree_load_can_be_retried() {
		let (dir, repo) = git2_testing::repo_init();
		let env = Environment::test_env();
		*env.repo.borrow_mut() = dir.path().to_str().unwrap().into();
		let mut files = RevisionFilesComponent::new(&env, None);
		let head = repo.head().unwrap().target().unwrap().into();
		files.set_commit(head).unwrap();
		files.apply_tree_result(Err(asyncgit::Error::NoHead.into()));

		assert!(matches!(
			files.load_state,
			TreeLoadState::Failed(ref message)
				if message.contains("no head found")
		));
		assert!(files.files.is_none());
		assert!(files.can_retry());

		let retry = GituiKeyEvent::new(
			env.key_config.keys.enter.code,
			env.key_config.keys.enter.modifiers,
		);
		assert!(files
			.event(&Event::Key((&retry).into()))
			.unwrap()
			.is_consumed());
		assert_eq!(files.load_state, TreeLoadState::Loading);
	}

	#[test]
	fn empty_commit_is_ready_without_files() {
		let env = Environment::test_env();
		let mut files = RevisionFilesComponent::new(&env, None);
		files.apply_tree_result(LoadedTree::new(Vec::new()));
		assert_eq!(files.load_state, TreeLoadState::Ready);
		assert!(files.files.as_ref().is_some_and(|f| f.is_empty()));
		files.visible = true;
		let mut commands = Vec::new();
		files.commands(&mut commands, false);
		assert!(!commands.iter().any(|cmd| cmd.show_in_quickbar()));
		assert!(!files.can_retry());
	}

	#[test]
	fn missing_commit_shows_retryable_error() {
		let (dir, _repo) = git2_testing::repo_init();
		let env = Environment::test_env();
		*env.repo.borrow_mut() = dir.path().to_str().unwrap().into();
		let mut files = RevisionFilesComponent::new(&env, None);
		let missing = git2::Oid::from_str(
			"0000000000000000000000000000000000000000",
		)
		.unwrap()
		.into();

		files.set_commit(missing).unwrap();
		assert!(matches!(
			files.load_state,
			TreeLoadState::Failed(ref message)
				if message.starts_with("Unable to read commit:")
		));
		assert!(files.revision().is_none());
		assert!(files.can_retry());
		files.retry_files().unwrap();
		assert!(files.can_retry());
	}
}
