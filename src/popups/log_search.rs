use crate::components::{
	visibility_blocking, CommandBlocking, CommandInfo, Component,
	DrawableComponent, EventState, InputType, TextInputComponent,
};
use crate::{
	app::Environment,
	keys::{key_match, SharedKeyConfig},
	queue::{InternalEvent, Queue},
	strings::{self, popup_commit_sha_invalid},
	ui::{self, style::SharedTheme},
	AsyncAppNotification,
};
use anyhow::Result;
use asyncgit::asyncjob::{AsyncJob, AsyncSingleJob, RunParams};
use asyncgit::sync::{
	CommitId, LogFilterSearchOptions, RepoPath, RepoPathRef,
	SearchFields, SearchOptions,
};
use crossterm::event::{Event, MouseButton, MouseEventKind};
use ratatui::{
	layout::{
		Alignment, Constraint, Direction, Layout, Margin, Rect,
	},
	text::{Line, Span},
	widgets::{Block, Borders, Paragraph},
	Frame,
};
use std::cell::Cell;
use std::time::{Duration, Instant};

const CURSOR_BLINK_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Selection {
	EnterText,
	FuzzyOption,
	CaseOption,
	FilterResultsOption,
	SummarySearch,
	MessageBodySearch,
	FilenameSearch,
	AuthorsSearch,
	CommitHashSearch,
}

enum PopupMode {
	Search,
	JumpCommitSha,
}

#[derive(Clone)]
struct ResolveRevision {
	repo: RepoPath,
	revision: String,
	generation: u64,
	id: Option<CommitId>,
}

impl AsyncJob for ResolveRevision {
	type Notification = AsyncAppNotification;
	type Progress = ();

	fn run(
		&mut self,
		_: RunParams<Self::Notification, ()>,
	) -> asyncgit::Result<Self::Notification> {
		self.id =
			CommitId::from_revision(&self.repo, &self.revision).ok();
		Ok(AsyncAppNotification::RevisionResolved)
	}
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RevisionLookup {
	Idle,
	Validating,
	ConfirmWhenReady,
}

pub struct LogSearchPopup {
	resolver: AsyncSingleJob<ResolveRevision>,
	revision: String,
	generation: u64,
	lookup: RevisionLookup,
	repo: RepoPathRef,
	queue: Queue,
	visible: bool,
	mode: PopupMode,
	selection: Selection,
	option_area: Cell<Rect>,
	key_config: SharedKeyConfig,
	find_text: TextInputComponent,
	options: (SearchFields, SearchOptions),
	theme: SharedTheme,
	jump_commit_id: Option<CommitId>,
	file_history: bool,
	previous_filter_results: Option<bool>,
	last_query: String,
	blink_started: Instant,
	blink_visible: bool,
}

impl LogSearchPopup {
	///
	pub fn new(env: &Environment) -> Self {
		let mut find_text =
			TextInputComponent::new(env, "", "search text", false)
				.with_input_type(InputType::Singleline);
		find_text.embed();
		find_text.enabled(true);

		Self {
			repo: env.repo.clone(),
			resolver: AsyncSingleJob::new(env.sender_app.clone()),
			revision: String::new(),
			generation: 0,
			lookup: RevisionLookup::Idle,
			queue: env.queue.clone(),
			visible: false,
			mode: PopupMode::Search,
			key_config: env.key_config.clone(),
			options: (
				// Enable search fields by default (FILENAMES off for performance)
				SearchFields::MESSAGE_SUMMARY
					| SearchFields::MESSAGE_BODY
					| SearchFields::AUTHORS
					| SearchFields::COMMIT_HASHES,
				// Disable fuzzy search by default (use exact match)
				SearchOptions::FILTER_RESULTS,
			),
			theme: env.theme.clone(),
			find_text,
			selection: Selection::EnterText,
			option_area: Cell::default(),
			jump_commit_id: None,
			file_history: false,
			previous_filter_results: None,
			last_query: String::new(),
			blink_started: Instant::now(),
			blink_visible: true,
		}
	}

	pub fn open(&mut self) -> Result<()> {
		if let Some(previous) = self.previous_filter_results.take() {
			self.options
				.1
				.set(SearchOptions::FILTER_RESULTS, previous);
		}
		self.file_history = false;
		self.open_search()
	}

	pub fn open_for_file_history(&mut self) -> Result<()> {
		if self.previous_filter_results.is_none() {
			self.previous_filter_results = Some(
				self.options
					.1
					.contains(SearchOptions::FILTER_RESULTS),
			);
		}
		self.file_history = true;
		self.options.1.insert(SearchOptions::FILTER_RESULTS);
		self.open_search()
	}

	fn open_search(&mut self) -> Result<()> {
		self.show()?;
		self.selection = Selection::EnterText;
		self.find_text.show()?;
		self.find_text.enabled(true);

		self.set_mode(&PopupMode::Search);
		if !self.last_query.is_empty() {
			self.find_text.set_text(self.last_query.clone());
			let end_col =
				u16::try_from(self.last_query.chars().count())
					.unwrap_or(u16::MAX);
			self.find_text.set_cursor(0, end_col);
		}

		Ok(())
	}

	fn set_mode(&mut self, mode: &PopupMode) {
		self.cancel_revision();
		self.find_text.set_text(String::new());

		match mode {
			PopupMode::Search => {
				self.mode = PopupMode::Search;
				self.find_text.set_default_msg("search text".into());
				self.find_text.enabled(matches!(
					self.selection,
					Selection::EnterText
				));
			}
			PopupMode::JumpCommitSha => {
				self.mode = PopupMode::JumpCommitSha;
				self.jump_commit_id = None;
				self.find_text.set_default_msg("commit sha".into());
				self.find_text.enabled(false);
				self.selection = Selection::EnterText;
			}
		}
		self.reset_cursor_blink();
	}

	fn reset_cursor_blink(&mut self) {
		self.blink_started = Instant::now();
		self.blink_visible = true;
		self.find_text.set_cursor_visible(true);
	}

	/// Return whether the cursor changed and the popup needs a redraw.
	pub fn update_cursor_blink(&mut self, now: Instant) -> bool {
		if !self.is_input_mode() {
			return false;
		}
		let elapsed =
			now.saturating_duration_since(self.blink_started);
		let visible = (elapsed.as_millis()
			/ CURSOR_BLINK_INTERVAL.as_millis())
		.is_multiple_of(2);
		if visible == self.blink_visible {
			return false;
		}
		self.blink_visible = visible;
		self.find_text.set_cursor_visible(visible);
		true
	}

	fn execute_confirm(&mut self) {
		self.hide();

		if !self.is_valid() {
			return;
		}

		match self.mode {
			PopupMode::Search => {
				let pattern = self.find_text.get_text().to_string();
				self.last_query.clone_from(&pattern);
				let options = LogFilterSearchOptions {
					fields: self.options.0,
					options: self.options.1,
					search_pattern: pattern,
				};
				self.queue.push(if self.file_history {
					InternalEvent::FileHistorySearch(options)
				} else {
					InternalEvent::CommitSearch(options)
				});
			}
			PopupMode::JumpCommitSha => {
				let commit_id = self.jump_commit_id
                    .expect("Commit id must have value here because it's already validated");
				self.queue.push(InternalEvent::SelectCommitInRevlog(
					commit_id,
				));
			}
		}
	}

	fn is_valid(&self) -> bool {
		match self.mode {
			PopupMode::Search => {
				!self.find_text.get_text().trim().is_empty()
			}
			PopupMode::JumpCommitSha => self.jump_commit_id.is_some(),
		}
	}

	fn cancel_revision(&mut self) {
		self.resolver.cancel();
		self.generation = self.generation.wrapping_add(1);
		self.revision.clear();
		self.lookup = RevisionLookup::Idle;
	}

	fn validate_commit_sha(&mut self) {
		let revision = self.find_text.get_text().trim();
		// Cursor keys are consumed by the editor too.
		if revision == self.revision {
			return;
		}
		let revision = revision.to_owned();
		self.cancel_revision();
		self.jump_commit_id = None;
		if !revision.is_empty() {
			self.revision.clone_from(&revision);
			self.lookup = RevisionLookup::Validating;
			self.resolver.spawn(ResolveRevision {
				repo: self.repo.borrow().clone(),
				revision,
				generation: self.generation,
				id: None,
			});
		}
	}

	pub fn finish_revision(&mut self) {
		let Some(job) = self.resolver.take_last() else {
			return;
		};
		if self.generation != job.generation
			|| self.lookup == RevisionLookup::Idle
		{
			return;
		}
		let confirm = self.lookup == RevisionLookup::ConfirmWhenReady;
		self.lookup = RevisionLookup::Idle;
		if job.repo != *self.repo.borrow() {
			return;
		}
		self.jump_commit_id = job.id;
		if confirm && self.is_valid() {
			self.execute_confirm();
		}
	}

	/// Draw, keyboard navigation and hit-testing share the visible order.
	fn visible_options(
		&self,
	) -> impl Iterator<Item = (Selection, &'static str, bool)> {
		let (fields, options) = self.options;
		let history = self.file_history;
		[
			(
				Selection::FuzzyOption,
				"fuzzy search",
				options.contains(SearchOptions::FUZZY_SEARCH),
			),
			(
				Selection::CaseOption,
				"case sensitive",
				options.contains(SearchOptions::CASE_SENSITIVE),
			),
			(
				Selection::FilterResultsOption,
				"filter results",
				options.contains(SearchOptions::FILTER_RESULTS),
			),
			(
				Selection::SummarySearch,
				"summary",
				fields.contains(SearchFields::MESSAGE_SUMMARY),
			),
			(
				Selection::MessageBodySearch,
				"message body",
				fields.contains(SearchFields::MESSAGE_BODY),
			),
			(
				Selection::FilenameSearch,
				"committed files",
				fields.contains(SearchFields::FILENAMES),
			),
			(
				Selection::AuthorsSearch,
				"authors",
				fields.contains(SearchFields::AUTHORS),
			),
			(
				Selection::CommitHashSearch,
				"commit hash",
				fields.contains(SearchFields::COMMIT_HASHES),
			),
		]
		.into_iter()
		.filter(move |(item, _, _)| {
			!history || *item != Selection::FilterResultsOption
		})
	}

	fn get_text_options(&self) -> Vec<Line<'_>> {
		self.visible_options()
			.map(|(item, label, checked)| {
				let selected = self.selection == item;
				let prefix = if selected { "> " } else { "  " };
				let mark = if checked { "X" } else { " " };
				Line::from(Span::styled(
					format!("{prefix}[{mark}] {label}"),
					self.theme.text(true, selected),
				))
			})
			.collect()
	}

	const fn option_selected(&self) -> bool {
		!matches!(self.selection, Selection::EnterText)
	}

	fn toggle_option(&mut self) {
		match self.selection {
			Selection::EnterText => (),
			Selection::FuzzyOption => {
				self.options.1.toggle(SearchOptions::FUZZY_SEARCH);
			}
			Selection::CaseOption => {
				self.options.1.toggle(SearchOptions::CASE_SENSITIVE);
			}
			Selection::FilterResultsOption => {
				self.options.1.toggle(SearchOptions::FILTER_RESULTS);
			}
			Selection::SummarySearch => {
				self.options.0.toggle(SearchFields::MESSAGE_SUMMARY);

				if self.options.0.is_empty() {
					self.options
						.0
						.set(SearchFields::MESSAGE_BODY, true);
				}
			}
			Selection::MessageBodySearch => {
				self.options.0.toggle(SearchFields::MESSAGE_BODY);

				if self.options.0.is_empty() {
					self.options.0.set(SearchFields::FILENAMES, true);
				}
			}
			Selection::FilenameSearch => {
				self.options.0.toggle(SearchFields::FILENAMES);

				if self.options.0.is_empty() {
					self.options.0.set(SearchFields::AUTHORS, true);
				}
			}
			Selection::AuthorsSearch => {
				self.options.0.toggle(SearchFields::AUTHORS);

				if self.options.0.is_empty() {
					self.options
						.0
						.set(SearchFields::COMMIT_HASHES, true);
				}
			}
			Selection::CommitHashSearch => {
				self.options.0.toggle(SearchFields::COMMIT_HASHES);

				if self.options.0.is_empty() {
					self.options
						.0
						.set(SearchFields::MESSAGE_SUMMARY, true);
				}
			}
		}
	}

	fn move_selection(&mut self, up: bool) {
		let entries = || {
			std::iter::once(Selection::EnterText).chain(
				self.visible_options().map(|(item, _, _)| item),
			)
		};
		let count = entries().count();
		let current = entries()
			.position(|item| item == self.selection)
			.unwrap_or_default();
		let next = if up { current + count - 1 } else { current + 1 };
		let item = entries()
			.nth(next % count)
			.unwrap_or(Selection::EnterText);
		self.select(item);
	}

	fn select(&mut self, item: Selection) {
		self.selection = item;
		self.find_text
			.enabled(matches!(self.selection, Selection::EnterText));
		if matches!(self.selection, Selection::EnterText) {
			self.reset_cursor_blink();
		} else {
			self.blink_visible = false;
			self.find_text.set_cursor_visible(false);
		}
	}

	fn draw_search_mode(
		&self,
		f: &mut Frame,
		area: Rect,
	) -> Result<()> {
		let area = ui::responsive_popup_rect(
			60,
			45,
			ui::Size::new(42, 12),
			ui::Size::new(68, 14),
			area,
		);

		ui::clear_popup_area(f, area);
		f.render_widget(
			Block::default()
				.borders(Borders::all())
				.border_type(ratatui::widgets::BorderType::Rounded)
				.border_style(self.theme.block(true))
				.title(Span::styled(
					strings::popup_title_log_search(),
					self.theme.title(true),
				)),
			area,
		);

		let chunks = Layout::default()
			.direction(Direction::Vertical)
			.constraints([
				Constraint::Length(1),
				Constraint::Percentage(100),
			])
			.split(area.inner(Margin {
				horizontal: 1,
				vertical: 1,
			}));

		self.find_text.draw(f, chunks[0])?;
		let mut rows = chunks[1];
		rows.y = rows.y.saturating_add(1);
		rows.height = rows.height.saturating_sub(1);
		self.option_area.set(rows);

		f.render_widget(
			Paragraph::new(self.get_text_options())
				.block(
					Block::default()
						.borders(Borders::TOP)
						.border_style(self.theme.block(true)),
				)
				.alignment(Alignment::Left),
			chunks[1],
		);

		Ok(())
	}

	fn draw_commit_sha_mode(
		&self,
		f: &mut Frame,
		area: Rect,
	) -> Result<()> {
		let show_invalid = self.lookup == RevisionLookup::Idle
			&& !self.is_valid()
			&& !self.find_text.get_text().trim().is_empty();
		let height = if show_invalid { 4 } else { 3 };
		let area = ui::responsive_popup_rect(
			60,
			15,
			ui::Size::new(40, height),
			ui::Size::new(68, height),
			area,
		);

		let block_style = if show_invalid {
			self.theme.text_danger()
		} else {
			self.theme.block(true)
		};

		ui::clear_popup_area(f, area);
		f.render_widget(
			Block::default()
				.borders(Borders::all())
				.border_type(ratatui::widgets::BorderType::Rounded)
				.border_style(block_style)
				.title(Span::styled(
					strings::popup_title_log_search(),
					self.theme.title(true),
				)),
			area,
		);

		let inner = area.inner(Margin {
			horizontal: 1,
			vertical: 1,
		});
		let constraints = if show_invalid {
			vec![Constraint::Length(1), Constraint::Length(1)]
		} else {
			vec![Constraint::Length(1)]
		};
		let chunks = Layout::default()
			.direction(Direction::Vertical)
			.constraints(constraints)
			.split(inner);

		self.find_text.draw(f, chunks[0])?;

		if show_invalid && chunks.len() > 1 {
			self.draw_invalid_sha(f, chunks[1]);
		}

		Ok(())
	}

	fn draw_invalid_sha(&self, f: &mut Frame, rect: Rect) {
		let w = Paragraph::new(popup_commit_sha_invalid())
			.style(self.theme.text_danger())
			.alignment(Alignment::Right);

		f.render_widget(w, rect);
	}

	#[inline]
	fn event_search_mode(
		&mut self,
		event: &crossterm::event::Event,
	) -> Result<EventState> {
		if let Event::Key(key) = &event {
			if key_match(key, self.key_config.keys.exit_popup) {
				self.hide();
			} else if key_match(key, self.key_config.keys.enter)
				&& self.is_valid()
			{
				self.execute_confirm();
			} else if key_match(key, self.key_config.keys.popup_up) {
				self.move_selection(true);
			} else if !self.file_history
				&& key_match(
					key,
					self.key_config.keys.find_commit_sha,
				) {
				self.set_mode(&PopupMode::JumpCommitSha);
			} else if key_match(key, self.key_config.keys.popup_down)
			{
				self.move_selection(false);
			} else if key_match(
				key,
				self.key_config.keys.log_mark_commit,
			) && self.option_selected()
			{
				self.toggle_option();
			} else if !self.option_selected()
				&& self.find_text.event(event)?.is_consumed()
			{
				self.reset_cursor_blink();
			}
		}

		Ok(EventState::Consumed)
	}

	#[inline]
	fn event_commit_sha_mode(
		&mut self,
		event: &crossterm::event::Event,
	) -> Result<EventState> {
		if let Event::Key(key) = &event {
			if key_match(key, self.key_config.keys.exit_popup) {
				self.set_mode(&PopupMode::Search);
			} else if key_match(key, self.key_config.keys.enter) {
				if self.lookup != RevisionLookup::Idle {
					self.lookup = RevisionLookup::ConfirmWhenReady;
				} else if self.is_valid() {
					self.execute_confirm();
				}
			} else if self.find_text.event(event)?.is_consumed() {
				self.validate_commit_sha();
				self.find_text.enabled(
					!self.find_text.get_text().trim().is_empty(),
				);
				self.reset_cursor_blink();
			}
		}

		Ok(EventState::Consumed)
	}
}

impl DrawableComponent for LogSearchPopup {
	fn draw(&self, f: &mut Frame, area: Rect) -> Result<()> {
		if self.is_visible() {
			match self.mode {
				PopupMode::Search => {
					self.draw_search_mode(f, area)?;
				}
				PopupMode::JumpCommitSha => {
					self.draw_commit_sha_mode(f, area)?;
				}
			}
		}

		Ok(())
	}
}

impl Component for LogSearchPopup {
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

			if matches!(self.mode, PopupMode::Search) {
				out.push(
					CommandInfo::new(
						strings::commands::scroll_popup(
							&self.key_config,
						),
						true,
						true,
					)
					.order(1),
				);
				out.push(
					CommandInfo::new(
						strings::commands::toggle_option(
							&self.key_config,
						),
						self.option_selected(),
						true,
					)
					.order(1),
				);
				if !self.file_history {
					out.push(
						CommandInfo::new(
							strings::commands::find_commit_sha(
								&self.key_config,
							),
							true,
							true,
						)
						.order(1),
					);
				}
			}

			out.push(CommandInfo::new(
				strings::commands::confirm_action(&self.key_config),
				self.is_valid()
					|| self.lookup != RevisionLookup::Idle,
				self.visible,
			));
		}

		visibility_blocking(self)
	}

	fn event(
		&mut self,
		event: &crossterm::event::Event,
	) -> Result<EventState> {
		if !self.is_visible() {
			return Ok(EventState::NotConsumed);
		}

		if let Event::Mouse(mouse) = event {
			let pos = (mouse.column, mouse.row).into();
			let rows = self.option_area.get();
			match mouse.kind {
				MouseEventKind::Down(MouseButton::Right) => {
					match self.mode {
						PopupMode::Search => self.hide(),
						PopupMode::JumpCommitSha => {
							self.set_mode(&PopupMode::Search);
						}
					}
				}
				MouseEventKind::Down(MouseButton::Left)
					if self.find_text.get_area().contains(pos) =>
				{
					self.select(Selection::EnterText);
				}
				MouseEventKind::Down(MouseButton::Left)
					if matches!(self.mode, PopupMode::Search)
						&& rows.contains(pos) =>
				{
					if let Some((item, _, _)) = self
						.visible_options()
						.nth(usize::from(mouse.row - rows.y))
					{
						self.select(item);
						self.toggle_option();
					}
				}
				MouseEventKind::ScrollUp
				| MouseEventKind::ScrollDown
					if matches!(self.mode, PopupMode::Search)
						&& rows.contains(pos) =>
				{
					self.move_selection(
						mouse.kind == MouseEventKind::ScrollUp,
					);
				}
				_ => return Ok(EventState::NotConsumed),
			}
			return Ok(EventState::Consumed);
		}

		match self.mode {
			PopupMode::Search => self.event_search_mode(event),
			PopupMode::JumpCommitSha => {
				self.event_commit_sha_mode(event)
			}
		}
	}

	fn is_visible(&self) -> bool {
		self.visible
	}

	fn is_input_mode(&self) -> bool {
		self.is_visible()
			&& matches!(self.selection, Selection::EnterText)
			&& self.find_text.is_input_mode()
	}

	fn hide(&mut self) {
		self.cancel_revision();
		self.visible = false;
	}

	fn show(&mut self) -> Result<()> {
		self.visible = true;

		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::queue::InternalEvent;
	use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
	use ratatui::{backend::TestBackend, Terminal};

	#[test]
	fn mouse_toggles_the_visible_search_option_and_restores_input() {
		let mut popup = LogSearchPopup::new(&Environment::test_env());
		let mut terminal =
			Terminal::new(TestBackend::new(80, 22)).unwrap();
		let left = MouseEventKind::Down(MouseButton::Left);
		for history in [false, true] {
			if history {
				popup.open_for_file_history().unwrap();
			} else {
				popup.open().unwrap();
			}
			terminal
				.draw(|f| popup.draw(f, f.area()).unwrap())
				.unwrap();
			let rows = popup.option_area.get();
			popup
				.event(&crate::ui::mouse_event(
					left,
					rows.x + 3,
					rows.y + 2,
				))
				.unwrap();
			assert!(!popup.is_input_mode());
			assert_eq!(
				popup
					.options
					.1
					.contains(SearchOptions::FILTER_RESULTS),
				history
			);
			assert_eq!(
				popup
					.options
					.0
					.contains(SearchFields::MESSAGE_SUMMARY),
				!history
			);
			let text = popup.find_text.get_area();
			popup
				.event(&crate::ui::mouse_event(left, text.x, text.y))
				.unwrap();
			assert!(popup.is_input_mode());
			popup.hide();
		}
	}

	#[test]
	fn search_cursor_blinks_only_while_editable() {
		let env = Environment::test_env();
		let mut popup = LogSearchPopup::new(&env);
		let mut terminal =
			Terminal::new(TestBackend::new(80, 20)).unwrap();
		popup.open().unwrap();

		let cursor_is_visible =
			|popup: &LogSearchPopup,
			 terminal: &mut Terminal<TestBackend>| {
				terminal
					.draw(|frame| {
						popup.draw(frame, frame.area()).unwrap()
					})
					.unwrap();
				let area = popup.find_text.get_area();
				let (_, col) = popup.find_text.cursor().unwrap();
				terminal.backend().buffer()[(area.x + col, area.y)]
					.modifier
					.contains(ratatui::style::Modifier::REVERSED)
			};

		assert!(cursor_is_visible(&popup, &mut terminal));
		let started = popup.blink_started;
		assert!(!popup.update_cursor_blink(
			started + Duration::from_millis(499)
		));
		assert!(popup.update_cursor_blink(
			started + Duration::from_millis(500)
		));
		assert!(!cursor_is_visible(&popup, &mut terminal));
		assert!(popup.update_cursor_blink(
			started + Duration::from_millis(1000)
		));
		assert!(cursor_is_visible(&popup, &mut terminal));

		popup.move_selection(false);
		assert!(!cursor_is_visible(&popup, &mut terminal));
		assert!(!popup
			.update_cursor_blink(started + Duration::from_secs(3)));

		popup.move_selection(true);
		assert!(cursor_is_visible(&popup, &mut terminal));
		popup
			.event(&Event::Key(KeyEvent::new(
				KeyCode::Char('a'),
				KeyModifiers::NONE,
			)))
			.unwrap();
		assert_eq!(popup.find_text.get_text(), "a");
		assert!(cursor_is_visible(&popup, &mut terminal));
		assert!(popup.update_cursor_blink(
			popup.blink_started + CURSOR_BLINK_INTERVAL
		));
		assert!(!cursor_is_visible(&popup, &mut terminal));
	}

	#[test]
	fn input_mode_requires_visible_popup_and_text_selection() {
		let env = Environment::test_env();
		let mut popup = LogSearchPopup::new(&env);

		assert!(!popup.is_input_mode());
		popup.open().unwrap();
		assert!(popup.is_input_mode());

		popup.move_selection(false);
		assert!(!popup.is_input_mode());

		popup.move_selection(true);
		assert!(popup.is_input_mode());

		popup.hide();
		assert!(!popup.is_input_mode());
	}

	#[test]
	fn filter_results_is_checked_by_default_and_can_be_toggled() {
		let env = Environment::test_env();
		let mut popup = LogSearchPopup::new(&env);
		assert!(popup
			.options
			.1
			.contains(SearchOptions::FILTER_RESULTS));
		popup.open().unwrap();
		for _ in 0..3 {
			popup.move_selection(false);
		}
		assert!(matches!(
			popup.selection,
			Selection::FilterResultsOption
		));
		popup.toggle_option();
		assert!(!popup
			.options
			.1
			.contains(SearchOptions::FILTER_RESULTS));
		popup.find_text.set_text("term".into());
		popup.execute_confirm();
		assert!(matches!(
			env.queue.pop(),
			Some(InternalEvent::CommitSearch(options))
				if !options.options.contains(SearchOptions::FILTER_RESULTS)
		));
	}

	#[test]
	fn file_history_search_keeps_results_filtered_and_routes_to_history(
	) {
		let env = Environment::test_env();
		let mut popup = LogSearchPopup::new(&env);
		popup.options.1.remove(SearchOptions::FILTER_RESULTS);
		popup.open_for_file_history().unwrap();
		for _ in 0..3 {
			popup.move_selection(false);
		}
		assert!(matches!(popup.selection, Selection::SummarySearch));
		popup.find_text.set_text("needle".into());
		popup.execute_confirm();
		assert!(matches!(
			env.queue.pop(),
			Some(InternalEvent::FileHistorySearch(options))
				if options.search_pattern == "needle"
					&& options.options.contains(SearchOptions::FILTER_RESULTS)
		));
		popup.open().unwrap();
		assert!(!popup.file_history);
		assert!(!popup
			.options
			.1
			.contains(SearchOptions::FILTER_RESULTS));
	}

	#[test]
	fn jump_waits_for_the_current_revision_and_respects_escape() {
		let (dir, repo) = git2_testing::repo_init();
		let head = repo.head().unwrap().target().unwrap();
		let mut env = Environment::test_env();
		*env.repo.get_mut() = dir.path().to_path_buf().into();
		let (tx, rx) = crossbeam_channel::unbounded();
		env.sender_app = tx;
		let mut popup = LogSearchPopup::new(&env);
		popup.open().unwrap();
		popup.set_mode(&PopupMode::JumpCommitSha);
		let enter = Event::Key((&env.key_config.keys.enter).into());
		popup.find_text.set_text("HEAD".into());
		popup.validate_commit_sha();
		popup.event(&enter).unwrap();
		assert!(popup.lookup == RevisionLookup::ConfirmWhenReady);
		// Leave a completed reply in the queue until after Escape. If the
		// job hadn't started yet, cancel() could simply remove it.
		rx.recv_timeout(Duration::from_secs(5)).unwrap();
		popup
			.event(&Event::Key(
				(&env.key_config.keys.exit_popup).into(),
			))
			.unwrap();
		popup.finish_revision();
		assert!(env.queue.pop().is_none());
		assert!(popup.visible);

		popup.set_mode(&PopupMode::JumpCommitSha);
		popup.find_text.set_text("badref".into());
		popup.validate_commit_sha();
		popup.find_text.set_text("HEAD".into());
		popup.validate_commit_sha();
		popup.event(&enter).unwrap();
		while popup.lookup != RevisionLookup::Idle {
			rx.recv_timeout(Duration::from_secs(5)).unwrap();
			popup.finish_revision();
		}
		assert!(!popup.visible);
		assert!(
			matches!(env.queue.pop(), Some(InternalEvent::SelectCommitInRevlog(id)) if id == head.into())
		);
	}

	#[test]
	fn invalid_sha_does_not_overwrite_bottom_border() {
		let env = Environment::test_env();
		let mut popup = LogSearchPopup::new(&env);
		popup.open().unwrap();
		popup.set_mode(&PopupMode::JumpCommitSha);
		popup.find_text.set_text("not-a-sha".into());
		let mut terminal = ratatui::Terminal::new(
			ratatui::backend::TestBackend::new(80, 20),
		)
		.unwrap();
		terminal.draw(|f| popup.draw(f, f.area()).unwrap()).unwrap();
		let rendered = terminal.backend().to_string();
		assert!(rendered.contains(popup_commit_sha_invalid()));
		assert!(rendered.contains("╰────────"));
	}
}
