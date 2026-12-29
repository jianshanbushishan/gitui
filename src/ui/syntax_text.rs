use asyncgit::{
	asyncjob::{AsyncJob, RunParams},
	ProgressPercent,
};
use ratatui::text::{Line, Span};
use scopetime::scope_time;
use std::{
	collections::{BTreeMap, HashMap},
	ops::Range,
	path::{Path, PathBuf},
	sync::{Arc, LazyLock, Mutex},
	time::{Duration, Instant},
};
use syntect::{
	highlighting::{
		FontStyle, HighlightState, Highlighter,
		RangedHighlightIterator, Style, Theme, ThemeSet,
	},
	parsing::{ParseState, ScopeStack, SyntaxReference, SyntaxSet},
};

use crate::{AsyncAppNotification, SyntaxHighlightProgress};

pub const DEFAULT_SYNTAX_THEME: &str = "base16-eighties.dark";
/// Skip `syntect` regex parsing on lines longer than 4 KiB (e.g. minified
/// JS/JSON bundles) to guarantee bounded UI/worker latency.
pub const MAX_SYNTAX_LINE_BYTES: usize = 4_096;
/// Bound in-memory directory tree output on massive flat folders.
const MAX_DIR_LISTING_LINES: usize = 5_000;

struct SyntaxLine {
	items: Vec<(Style, Range<usize>)>,
}

/// Native in-process syntax-highlighted text or pre-formatted lines
/// (e.g. in-memory directory tree preview).
pub struct SyntaxText {
	inner: SyntaxTextInner,
	path: PathBuf,
}

enum SyntaxTextInner {
	Syntect {
		text: String,
		lines: Vec<SyntaxLine>,
		line_numbers: bool,
	},
	Formatted(Vec<Line<'static>>),
}

static SYNTAX_SET: LazyLock<SyntaxSet> =
	LazyLock::new(two_face::syntax::extra_no_newlines);
static DEFAULT_THEMES: LazyLock<ThemeSet> =
	LazyLock::new(ThemeSet::load_defaults);
static THEME_CACHE: LazyLock<Mutex<HashMap<String, Arc<Theme>>>> =
	LazyLock::new(|| Mutex::new(HashMap::new()));

/// Load and cache a `syntect` highlighting theme by name, supporting live
/// theme switches at runtime without process restart.
pub fn resolve_syntax_theme(syntax: &str) -> Arc<Theme> {
	let mut cache = THEME_CACHE
		.lock()
		.unwrap_or_else(std::sync::PoisonError::into_inner);
	if let Some(theme) = cache.get(syntax) {
		return Arc::clone(theme);
	}

	let loaded = load_syntax_theme_uncached(syntax);
	let arc = Arc::new(loaded);
	cache.insert(syntax.to_owned(), Arc::clone(&arc));
	arc
}

fn load_syntax_theme_uncached(syntax: &str) -> Theme {
	if let Ok(config_dir) = crate::args::get_app_config_path() {
		let theme_path = config_dir.join(format!("{syntax}.tmTheme"));
		match ThemeSet::get_theme(&theme_path) {
			Ok(t) => return t,
			Err(e) => log::debug!(
				"could not load '{}': {e}, trying built-in themes",
				theme_path.display()
			),
		}
	}

	if let Some(t) = DEFAULT_THEMES.themes.get(syntax) {
		return t.clone();
	}

	log::warn!(
		"syntax theme '{syntax}' not found; falling back to '{DEFAULT_SYNTAX_THEME}'"
	);
	DEFAULT_THEMES
		.themes
		.get(DEFAULT_SYNTAX_THEME)
		.cloned()
		.unwrap_or_default()
}

/// Detect syntax purely in-memory from file name, extension, and optional
/// first line (never opens relative paths on disk against CWD).
fn find_syntax(
	path: &Path,
	first_line: Option<&str>,
) -> &'static SyntaxReference {
	if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
		if let Some(syn) = SYNTAX_SET.find_syntax_by_token(name) {
			return syn;
		}
		if let Some(ext) = path.extension().and_then(|s| s.to_str()) {
			if let Some(syn) =
				SYNTAX_SET.find_syntax_by_extension(ext)
			{
				return syn;
			}
			// `.svg` renders as highlighted XML source when resvg is absent.
			if ext.eq_ignore_ascii_case("svg") {
				if let Some(syn) =
					SYNTAX_SET.find_syntax_by_extension("xml")
				{
					return syn;
				}
			}
		}
	}
	if let Some(line) = first_line {
		if let Some(syn) = SYNTAX_SET.find_syntax_by_first_line(line)
		{
			return syn;
		}
	}
	SYNTAX_SET.find_syntax_plain_text()
}

/// One continuous side of one diff hunk. Never feed patch headers or
/// lines from the opposite version into this parser.
pub struct DiffParser {
	state: ParseState,
	colors: HighlightState,
}
impl DiffParser {
	pub fn new(
		path: &Path,
		first_line: &str,
		highlighter: &Highlighter<'_>,
	) -> Self {
		Self {
			state: ParseState::new(find_syntax(
				path,
				Some(first_line),
			)),
			colors: HighlightState::new(
				highlighter,
				ScopeStack::new(),
			),
		}
	}
	pub fn line(
		&mut self,
		line: &str,
		highlighter: &Highlighter<'_>,
	) -> Vec<(ratatui::style::Style, Range<usize>)> {
		if line.len() > MAX_SYNTAX_LINE_BYTES {
			return Vec::new();
		}
		self.state.parse_line(line, &SYNTAX_SET).map_or_else(
			|_| Vec::new(),
			|ops| {
				RangedHighlightIterator::new(
					&mut self.colors,
					&ops,
					line,
					highlighter,
				)
				.map(|(style, _, range)| {
					(syntect_style_to_tui(&style), range)
				})
				.collect()
			},
		)
	}
}

pub struct AsyncProgressBuffer {
	current: usize,
	total: usize,
	last_send: Option<Instant>,
	min_interval: Duration,
}

impl AsyncProgressBuffer {
	pub const fn new(total: usize, min_interval: Duration) -> Self {
		Self {
			current: 0,
			total,
			last_send: None,
			min_interval,
		}
	}

	pub fn send_progress(&mut self) -> ProgressPercent {
		self.last_send = Some(Instant::now());
		ProgressPercent::new(self.current, self.total)
	}

	pub fn update(&mut self, current: usize) -> bool {
		self.current = current;
		self.last_send.is_none_or(|last_send| {
			last_send.elapsed() > self.min_interval
		})
	}
}

impl SyntaxText {
	pub fn new(
		text: String,
		file_path: &Path,
		params: &RunParams<AsyncAppNotification, ProgressPercent>,
		syntax: &str,
		line_numbers: bool,
	) -> asyncgit::Result<Self> {
		scope_time!("syntax_highlighting");
		let first_line = text.lines().next();
		let mut state = {
			scope_time!("syntax_highlighting.0");
			let syntax_ref = find_syntax(file_path, first_line);
			ParseState::new(syntax_ref)
		};

		let theme = resolve_syntax_theme(syntax);
		let highlighter = Highlighter::new(&theme);
		let total_count = text.lines().count();
		let mut syntax_lines: Vec<SyntaxLine> =
			Vec::with_capacity(total_count);

		let mut highlight_state =
			HighlightState::new(&highlighter, ScopeStack::new());

		{
			let mut buffer = AsyncProgressBuffer::new(
				total_count,
				Duration::from_millis(200),
			);
			params.set_progress(buffer.send_progress())?;
			params.send(AsyncAppNotification::SyntaxHighlighting(
				SyntaxHighlightProgress::Progress,
			))?;

			for (number, line) in text.lines().enumerate() {
				if line.len() > MAX_SYNTAX_LINE_BYTES {
					syntax_lines
						.push(SyntaxLine { items: Vec::new() });
				} else {
					let ops = state
						.parse_line(line, &SYNTAX_SET)
						.map_err(|e| {
							log::error!("syntax error: {e:?}");
							asyncgit::Error::Generic(
								"syntax error".to_string(),
							)
						})?;
					let iter = RangedHighlightIterator::new(
						&mut highlight_state,
						&ops[..],
						line,
						&highlighter,
					);

					syntax_lines.push(SyntaxLine {
						items: iter
							.map(|(style, _, range)| (style, range))
							.collect(),
					});
				}

				if buffer.update(number) {
					params.set_progress(buffer.send_progress())?;
					params.send(
						AsyncAppNotification::SyntaxHighlighting(
							SyntaxHighlightProgress::Progress,
						),
					)?;
				}
			}
		}

		Ok(Self {
			inner: SyntaxTextInner::Syntect {
				text,
				lines: syntax_lines,
				line_numbers,
			},
			path: file_path.into(),
		})
	}

	/// Build a `SyntaxText` from pre-formatted Ratatui lines (e.g. an
	/// in-memory directory tree listing).
	pub const fn from_lines(
		lines: Vec<Line<'static>>,
		path: PathBuf,
	) -> Self {
		Self {
			inner: SyntaxTextInner::Formatted(lines),
			path,
		}
	}

	///
	pub fn path(&self) -> &Path {
		&self.path
	}

	/// Whether rendered lines include a leading line-number gutter span.
	pub const fn has_line_numbers(&self) -> bool {
		matches!(
			self.inner,
			SyntaxTextInner::Syntect {
				line_numbers: true,
				..
			}
		)
	}

	/// Return the underlying raw source text if syntect-highlighted, allowing
	/// live theme switches to re-highlight without re-reading disk/blobs.
	pub fn raw_source(&self) -> Option<&str> {
		match &self.inner {
			SyntaxTextInner::Syntect { text, .. } => Some(text),
			SyntaxTextInner::Formatted(_) => None,
		}
	}

	/// Total line count in O(1) without cloning source lines.
	pub const fn line_count(&self) -> usize {
		match &self.inner {
			SyntaxTextInner::Syntect { lines, .. } => lines.len(),
			SyntaxTextInner::Formatted(lines) => lines.len(),
		}
	}

	/// Return the plain (unstyled, gutter-free) source lines of this text
	/// for in-content search.
	pub fn source_lines(&self) -> Vec<String> {
		match &self.inner {
			SyntaxTextInner::Syntect { text, .. } => {
				text.lines().map(ToString::to_string).collect()
			}
			SyntaxTextInner::Formatted(lines) => lines
				.iter()
				.map(|line| {
					line.spans
						.iter()
						.map(|span| span.content.as_ref())
						.collect::<String>()
				})
				.collect(),
		}
	}

	/// Materialize styled text with owned span contents so callers can cache
	/// it across frames without rebuilding every span.
	pub fn to_owned_text(
		&self,
		gutter_style: ratatui::style::Style,
	) -> ratatui::text::Text<'static> {
		match &self.inner {
			SyntaxTextInner::Formatted(lines) => lines.clone().into(),
			SyntaxTextInner::Syntect {
				text,
				lines,
				line_numbers,
			} => {
				let total = lines.len().max(1);
				let num_w =
					usize::try_from(total.ilog10()).unwrap_or(0) + 1;
				let mut result_lines =
					Vec::with_capacity(lines.len());
				for (idx, (syntax_line, line_content)) in
					lines.iter().zip(text.lines()).enumerate()
				{
					let extra = usize::from(*line_numbers);
					let mut line = Line::from(Vec::with_capacity(
						syntax_line.items.len() + extra,
					));
					if *line_numbers {
						line.spans.push(Span::styled(
							format!("{:>num_w$} │ ", idx + 1),
							gutter_style,
						));
					}
					if syntax_line.items.is_empty()
						&& !line_content.is_empty()
					{
						line.spans
							.push(Span::raw(line_content.to_owned()));
					} else {
						for (style, range) in &syntax_line.items {
							line.spans.push(Span::styled(
								line_content[range.clone()]
									.to_string(),
								syntect_style_to_tui(style),
							));
						}
					}
					result_lines.push(line);
				}
				result_lines.into()
			}
		}
	}
}

fn syntect_style_to_tui(style: &Style) -> ratatui::style::Style {
	let mut res = ratatui::style::Style::default().fg(
		ratatui::style::Color::Rgb(
			style.foreground.r,
			style.foreground.g,
			style.foreground.b,
		),
	);

	if style.font_style.contains(FontStyle::BOLD) {
		res = res.add_modifier(ratatui::style::Modifier::BOLD);
	}
	if style.font_style.contains(FontStyle::ITALIC) {
		res = res.add_modifier(ratatui::style::Modifier::ITALIC);
	}
	if style.font_style.contains(FontStyle::UNDERLINE) {
		res = res.add_modifier(ratatui::style::Modifier::UNDERLINED);
	}

	res
}

#[derive(Default)]
struct DirNode {
	dirs: BTreeMap<String, Self>,
	files: Vec<String>,
	/// Count of immediate or deeper entries omitted once `depth == max_depth`.
	descendant_count: usize,
}

impl DirNode {
	fn insert_path(&mut self, rel: &str, max_depth: u8) -> bool {
		let mut parts =
			rel.split('/').filter(|p| !p.is_empty()).peekable();
		if parts.peek().is_none() {
			return false;
		}
		let mut node = self;
		let mut depth = 0_u8;
		while let Some(part) = parts.next() {
			if parts.peek().is_none() {
				node.files.push(part.to_owned());
				return true;
			}
			let child = node.dirs.entry(part.to_owned()).or_default();
			depth += 1;
			if depth >= max_depth {
				child.descendant_count += 1;
				return true;
			}
			node = child;
		}
		false
	}

	fn render(
		&mut self,
		prefix: &str,
		depth: u8,
		max_depth: u8,
		theme: &crate::ui::style::Theme,
		out: &mut Vec<Line<'static>>,
		truncated: &mut usize,
	) {
		if depth >= max_depth {
			return;
		}
		let total = self.dirs.len() + self.files.len();
		let mut idx = 0_usize;

		for (name, child) in &mut self.dirs {
			idx += 1;
			if out.len() >= MAX_DIR_LISTING_LINES {
				*truncated += 1;
				continue;
			}
			let is_last = idx == total;
			let connector =
				if is_last { "└── " } else { "├── " };
			let child_count = child.dirs.len()
				+ child.files.len()
				+ child.descendant_count;
			let suffix = if depth + 1 >= max_depth && child_count > 0
			{
				format!("/ ({child_count})")
			} else {
				"/".to_owned()
			};
			out.push(Line::from(vec![
				Span::styled(
					format!("{prefix}{connector}"),
					theme.text(false, false),
				),
				Span::styled(
					format!("{name}{suffix}"),
					theme.branch(false, true),
				),
			]));
			if depth + 1 < max_depth {
				let next_prefix = if is_last {
					format!("{prefix}    ")
				} else {
					format!("{prefix}│   ")
				};
				child.render(
					&next_prefix,
					depth + 1,
					max_depth,
					theme,
					out,
					truncated,
				);
			}
		}

		self.files.sort_unstable();
		for name in self.files.drain(..) {
			idx += 1;
			if out.len() >= MAX_DIR_LISTING_LINES {
				*truncated += 1;
				continue;
			}
			let is_last = idx == total;
			let connector =
				if is_last { "└── " } else { "├── " };
			out.push(Line::from(vec![
				Span::styled(
					format!("{prefix}{connector}"),
					theme.text(false, false),
				),
				Span::styled(name, theme.text(true, false)),
			]));
		}
	}
}

/// Build an in-memory directory tree listing directly from a revision's
/// `TreeFile` paths (zero external `eza`/`ls` subprocesses, works even for
/// historical commits whose folders no longer exist in the working tree).
pub fn format_dir_listing(
	all_paths: &[&Path],
	dir: &str,
	max_depth: u8,
	theme: &crate::ui::style::Theme,
) -> Vec<Line<'static>> {
	let norm_dir = dir.trim_start_matches("./").trim_matches('/');
	let effective_depth = max_depth.max(1);
	let mut root = DirNode::default();
	let mut file_count = 0_usize;

	for &path in all_paths {
		let s = path.to_string_lossy();
		let clean = s.trim_start_matches("./").trim_matches('/');
		let rel = if norm_dir.is_empty() || norm_dir == "." {
			Some(clean)
		} else {
			clean
				.strip_prefix(norm_dir)
				.and_then(|rest| rest.strip_prefix('/'))
		};
		if let Some(rel) = rel {
			if root.insert_path(rel, effective_depth) {
				file_count += 1;
			}
		}
	}

	let header = if norm_dir.is_empty() || norm_dir == "." {
		format!(". ({file_count})")
	} else {
		format!("{norm_dir}/ ({file_count})")
	};
	let mut lines =
		vec![Line::from(Span::styled(header, theme.title(true)))];
	if file_count == 0 {
		lines.push(Line::from(Span::styled(
			crate::i18n::tr("(empty directory)", "（空目录）"),
			theme.text(false, false),
		)));
	} else {
		let mut truncated = 0_usize;
		root.render(
			"",
			0,
			effective_depth,
			theme,
			&mut lines,
			&mut truncated,
		);
		if truncated > 0 {
			lines.push(Line::from(Span::styled(
				format!("… ({truncated} more entries omitted)"),
				theme.text(false, false),
			)));
		}
	}
	lines
}

enum JobState {
	Request((String, String)),
	Response(SyntaxText),
}

#[derive(Clone, Default)]
pub struct AsyncSyntaxJob {
	state: Arc<Mutex<Option<JobState>>>,
	syntax: String,
	line_numbers: bool,
	generation: u64,
}

impl AsyncSyntaxJob {
	pub fn new(
		content: String,
		path: String,
		syntax: String,
	) -> Self {
		Self {
			state: Arc::new(Mutex::new(Some(JobState::Request((
				content, path,
			))))),
			syntax,
			line_numbers: false,
			generation: 0,
		}
	}

	/// Enable a right-aligned line-number gutter in rendered output.
	pub const fn with_line_numbers(mut self, enable: bool) -> Self {
		self.line_numbers = enable;
		self
	}

	/// Identify the exact source revision, including same-path reloads.
	pub const fn with_generation(mut self, generation: u64) -> Self {
		self.generation = generation;
		self
	}

	pub const fn generation(&self) -> u64 {
		self.generation
	}

	///
	pub fn result(&self) -> Option<SyntaxText> {
		if let Ok(mut state) = self.state.lock() {
			if let Some(state) = state.take() {
				return match state {
					JobState::Request(_) => None,
					JobState::Response(text) => Some(text),
				};
			}
		}

		None
	}
}

impl AsyncJob for AsyncSyntaxJob {
	type Notification = AsyncAppNotification;
	type Progress = ProgressPercent;

	fn run(
		&mut self,
		params: RunParams<Self::Notification, Self::Progress>,
	) -> asyncgit::Result<Self::Notification> {
		let state = self.state.lock()?.take();

		let next_state = state.map(|state| match state {
			JobState::Request((content, path)) => {
				let fallback_lines: Vec<Line<'static>> = content
					.lines()
					.map(|l| Line::from(l.to_owned()))
					.collect();
				let syntax = SyntaxText::new(
					content,
					Path::new(&path),
					&params,
					&self.syntax,
					self.line_numbers,
				)
				.unwrap_or_else(|e| {
					log::error!("syntect highlight failed: {e}");
					SyntaxText::from_lines(
						fallback_lines,
						PathBuf::from(&path),
					)
				});
				JobState::Response(syntax)
			}
			JobState::Response(res) => JobState::Response(res),
		});

		if let Some(next_state) = next_state {
			*self.state.lock()? = Some(next_state);
		}

		Ok(AsyncAppNotification::SyntaxHighlighting(
			SyntaxHighlightProgress::Done,
		))
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn format_dir_listing_builds_in_memory_tree_respecting_depth() {
		let theme = crate::ui::style::Theme::default();
		let paths = [
			Path::new("./src/main.rs"),
			Path::new("./src/ui/mod.rs"),
			Path::new("./src/ui/style.rs"),
			Path::new("./Cargo.toml"),
		];
		let lines = format_dir_listing(&paths, "src", 2, &theme);
		let rendered: Vec<String> =
			lines.iter().map(ToString::to_string).collect();
		assert!(rendered[0].starts_with("src/ (3)"));
		assert!(rendered.iter().any(|l| l.contains("ui/")));
		assert!(rendered.iter().any(|l| l.contains("mod.rs")));
		assert!(rendered.iter().any(|l| l.contains("main.rs")));

		let shallow = format_dir_listing(&paths, "src", 1, &theme);
		let shallow_str: String = shallow
			.iter()
			.map(ToString::to_string)
			.collect::<Vec<_>>()
			.join("\n");
		assert!(shallow_str.contains("ui/ (2)"));
		assert!(!shallow_str.contains("mod.rs"));
	}

	#[test]
	fn diff_parser_handles_rust_and_svg_as_xml() {
		fn highlight_lines_sync(
			path: &Path,
			lines: &[&str],
			syntax: &str,
		) -> Vec<Vec<(ratatui::style::Style, Range<usize>)>> {
			let theme = resolve_syntax_theme(syntax);
			let highlighter = Highlighter::new(&theme);
			let mut parser =
				DiffParser::new(path, lines[0], &highlighter);
			lines
				.iter()
				.map(|line| parser.line(line, &highlighter))
				.collect()
		}
		let rs = highlight_lines_sync(
			Path::new("demo.rs"),
			&["fn main() { let x = 42; }"],
			DEFAULT_SYNTAX_THEME,
		);
		assert_eq!(rs.len(), 1);
		assert!(!rs[0].is_empty());

		let svg = highlight_lines_sync(
			Path::new("icon.svg"),
			&["<svg width=\"10\"></svg>"],
			DEFAULT_SYNTAX_THEME,
		);
		assert_eq!(svg.len(), 1);
		assert!(!svg[0].is_empty());
	}
}
