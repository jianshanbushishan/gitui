//! Clip each source row once, then overlay syntax, word and search ranges.

use super::{DiffModel, SbsRowKind, UnifiedRow};
use crate::{
	components::syntax_text::case_insensitive_ranges,
	ui::style::Theme,
};
use asyncgit::DiffLineType;
use ratatui::{
	buffer::Buffer,
	layout::Rect,
	style::{Modifier, Style},
	symbols,
	text::{Line, Span},
};
use std::{
	fmt::Write,
	ops::Range,
	sync::{atomic::Ordering, Mutex, MutexGuard, OnceLock},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

type Token = (Style, Range<usize>);
type Search<'a> = Option<(&'a str, bool, Option<usize>)>;

const CHECKPOINT_COLUMNS: usize = 64;

#[derive(Clone, Copy, Default)]
struct Checkpoint {
	byte: usize,
	column: usize,
}

struct Columns {
	width: usize,
	// None means every byte occupies exactly one display cell.
	points: Option<Box<[Checkpoint]>>,
}

#[derive(Debug, PartialEq, Eq)]
struct Visible {
	bytes: Range<usize>,
	left_pad: usize,
	right_pad: usize,
}

impl Columns {
	fn new(text: &str) -> Self {
		if text.bytes().all(|b| (b' '..=b'~').contains(&b)) {
			return Self {
				width: text.len(),
				points: None,
			};
		}
		let mut points = Vec::new();
		let mut width = 0;
		let mut next = CHECKPOINT_COLUMNS;
		for (byte, g) in text.grapheme_indices(true) {
			if width >= next {
				points.push(Checkpoint {
					byte,
					column: width,
				});
				next = width + CHECKPOINT_COLUMNS;
			}
			width += g.width();
		}
		Self {
			width,
			points: Some(points.into_boxed_slice()),
		}
	}

	fn checkpoint(
		&self,
		before: impl Fn(&Checkpoint) -> bool,
	) -> Checkpoint {
		let points = self.points.as_deref().unwrap_or_default();
		let n = points.partition_point(before);
		points[..n].last().copied().unwrap_or_default()
	}

	fn column_at(&self, text: &str, byte: usize) -> usize {
		if self.points.is_none() {
			return byte.min(self.width);
		}
		let mut pos = self.checkpoint(|p| p.byte <= byte);
		for g in text[pos.byte..].graphemes(true) {
			if pos.byte + g.len() > byte {
				break;
			}
			pos.column += g.width();
			pos.byte += g.len();
		}
		pos.column
	}

	fn clip(
		&self,
		text: &str,
		offset: usize,
		width: usize,
	) -> Visible {
		if self.points.is_none() {
			let start = offset.min(text.len());
			let count = width.min(text.len() - start);
			return Visible {
				bytes: start..start + count,
				left_pad: 0,
				right_pad: width - count,
			};
		}
		let mut pos = self.checkpoint(|p| p.column <= offset);
		let mut rest = text[pos.byte..].graphemes(true);
		// Stop immediately on an exact boundary. Only a partially
		// hidden wide grapheme contributes leading filler cells.
		while pos.column < offset {
			let Some(g) = rest.next() else { break };
			pos.column += g.width();
			pos.byte += g.len();
		}
		let left_pad = pos.column.saturating_sub(offset).min(width);
		let start = pos.byte;
		let mut remaining = width - left_pad;
		for g in rest {
			let cells = g.width();
			if cells > remaining {
				break;
			}
			pos.byte += g.len();
			remaining -= cells;
		}
		Visible {
			bytes: start..pos.byte,
			left_pad,
			right_pad: remaining,
		}
	}
}

// Keep a single, bounded neighborhood of complete graphemes for long
// Unicode lines. Adjacent scrolls reuse both edges, even after a resize.
// Byte offsets refer to the immutable source, independent of theme or search.
#[derive(Default)]
struct Window {
	edges: Vec<Checkpoint>,
}

impl Window {
	fn clip(
		&mut self,
		columns: &Columns,
		text: &str,
		offset: usize,
		width: usize,
	) -> Visible {
		let limit = offset.saturating_add(width).min(columns.width);
		if self.edges.first().is_none_or(|p| p.column > offset)
			|| self.edges.last().is_none_or(|p| p.column < limit)
		{
			let before = offset.saturating_sub(CHECKPOINT_COLUMNS);
			let mut edge = columns.checkpoint(|p| p.column <= before);
			self.edges.clear();
			self.edges.push(edge);
			let until = limit.saturating_add(CHECKPOINT_COLUMNS);
			for g in text[edge.byte..].graphemes(true) {
				edge.byte += g.len();
				edge.column += g.width();
				self.edges.push(edge);
				if edge.column >= until {
					break;
				}
			}
		}
		let a = self.edges.partition_point(|p| p.column < offset);
		let start = self.edges[a];
		let b = self.edges.partition_point(|p| p.column <= limit);
		let end = self.edges[b.saturating_sub(1).max(a)];
		let left_pad = (start.column - offset).min(width);
		Visible {
			bytes: start.byte..end.byte,
			left_pad,
			right_pad: width - left_pad - (end.column - start.column),
		}
	}
}

struct Syntax {
	generation: u64,
	tokens: Box<[Token]>,
}

#[derive(Default)]
struct Matches {
	needle: String,
	ranges: Vec<Range<usize>>,
}

pub(super) struct RowDisplay {
	columns: Columns,
	cache: OnceLock<Box<RowCache>>,
}

// Allocate style and search state only for rows that enter the viewport.
#[derive(Default)]
struct RowCache {
	window: Mutex<Option<Box<Window>>>,
	old_context: Mutex<Option<Box<Syntax>>>,
	syntax: Mutex<Option<Box<Syntax>>>,
	words: OnceLock<Box<[Range<usize>]>>,
	matches: Mutex<Option<Box<Matches>>>,
}

impl RowDisplay {
	pub(super) fn new(plain: &str) -> Self {
		Self {
			columns: Columns::new(plain),
			cache: OnceLock::new(),
		}
	}

	fn cache(&self) -> &RowCache {
		self.cache.get_or_init(Box::default)
	}

	fn clip(
		&self,
		text: &str,
		offset: usize,
		width: usize,
	) -> Visible {
		if self.columns.points.is_none()
			|| text.len() < 4096
			|| width > 1024
			|| offset >= self.columns.width
		{
			return self.columns.clip(text, offset, width);
		}
		self.cache()
			.window
			.lock()
			.unwrap_or_else(std::sync::PoisonError::into_inner)
			.get_or_insert_with(Box::default)
			.clip(&self.columns, text, offset, width)
	}

	pub(super) const fn width(&self) -> usize {
		self.columns.width
	}

	pub(super) fn set_syntax(
		&self,
		generation: u64,
		tokens: Vec<Token>,
	) {
		self.store_syntax(generation, tokens, false);
	}

	pub(super) fn store_syntax(
		&self,
		generation: u64,
		tokens: Vec<Token>,
		old_context: bool,
	) {
		let syntax = Box::new(Syntax {
			generation,
			tokens: tokens.into_boxed_slice(),
		});
		let target = if old_context {
			&self.cache().old_context
		} else {
			&self.cache().syntax
		};
		let mut current = target
			.lock()
			.unwrap_or_else(std::sync::PoisonError::into_inner);
		if current
			.as_ref()
			.is_none_or(|prev| prev.generation <= generation)
		{
			*current = Some(syntax);
		}
	}

	pub(super) fn set_words(&self, words: Vec<Range<usize>>) {
		let _ = self.cache().words.set(words.into_boxed_slice());
	}

	fn matches(
		&self,
		plain: &str,
		needle: &str,
	) -> MutexGuard<'_, Option<Box<Matches>>> {
		let mut cache = self
			.cache()
			.matches
			.lock()
			.unwrap_or_else(std::sync::PoisonError::into_inner);
		let entry = cache.get_or_insert_with(Box::default);
		if entry.needle != needle {
			needle.clone_into(&mut entry.needle);
			entry.ranges = case_insensitive_ranges(plain, needle);
		}
		cache
	}

	pub(super) fn match_column(
		&self,
		plain: &str,
		needle: &str,
	) -> Option<usize> {
		let byte = self
			.matches(plain, needle)
			.as_ref()?
			.ranges
			.first()?
			.start;
		Some(self.columns.column_at(plain, byte))
	}
}

struct Layers<'a> {
	syntax: &'a [Token],
	words: &'a [Range<usize>],
	matches: &'a [Range<usize>],
	active: bool,
}

// All layers are sorted, non-overlapping byte ranges in the same string.
// Skip offscreen runs by binary search, then advance only at transitions.
fn layer_at<'a, T>(
	layer: &mut &'a [T],
	range_of: impl Fn(&T) -> &Range<usize>,
	unit: &Range<usize>,
	end: &mut usize,
) -> Option<&'a T> {
	while layer
		.first()
		.is_some_and(|item| range_of(item).end <= unit.start)
	{
		*layer = &layer[1..];
	}
	let item = layer.first()?;
	let range = range_of(item);
	if range.start < unit.end {
		*end = (*end).min(range.end);
		Some(item)
	} else {
		*end = (*end).min(range.start);
		None
	}
}

struct Paint<'a> {
	theme: &'a Theme,
	selected: bool,
	line_type: DiffLineType,
	base: Style,
}

impl<'a> Paint<'a> {
	fn new(
		theme: &'a Theme,
		selected: bool,
		line_type: DiffLineType,
	) -> Self {
		let mut base = theme.diff_line(line_type, false);
		base.bg = match line_type {
			DiffLineType::Add => Some(theme.diff_add_bg()),
			DiffLineType::Delete => Some(theme.diff_delete_bg()),
			_ => None,
		};
		Self {
			theme,
			selected,
			line_type,
			base,
		}
	}

	const fn default_style(&self) -> Style {
		self.theme.apply_select(self.base, self.selected)
	}

	fn style(
		&self,
		layers: &mut Layers<'_>,
		unit: &Range<usize>,
		end: &mut usize,
	) -> Style {
		let mut style = self.base;
		if let Some((token, _)) =
			layer_at(&mut layers.syntax, |t| &t.1, unit, end)
		{
			style = *token;
			style.bg = self.base.bg.or(style.bg);
		}
		if layer_at(&mut layers.words, |r| r, unit, end).is_some() {
			style.bg = match self.line_type {
				DiffLineType::Add => {
					Some(self.theme.diff_add_word_bg())
				}
				DiffLineType::Delete => {
					Some(self.theme.diff_delete_word_bg())
				}
				_ => style.bg,
			};
			style = style
				.add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
		}
		if layer_at(&mut layers.matches, |r| r, unit, end).is_some() {
			style = style.add_modifier(Modifier::REVERSED);
			if layers.active {
				style = style.add_modifier(Modifier::BOLD);
			}
		}
		self.theme.apply_select(style, self.selected)
	}

	fn push_runs<'s>(
		&self,
		out: &mut Vec<Span<'s>>,
		plain: &'s str,
		bytes: Range<usize>,
		ascii: bool,
		mut layers: Layers<'_>,
	) {
		let mut start = bytes.start;
		if layers.syntax.is_empty()
			&& layers.words.is_empty()
			&& layers.matches.is_empty()
		{
			out.push(Span::styled(
				&plain[bytes],
				self.default_style(),
			));
		} else if ascii {
			while start < bytes.end {
				let mut end = bytes.end;
				let style = self.style(
					&mut layers,
					&(start..start + 1),
					&mut end,
				);
				out.push(Span::styled(&plain[start..end], style));
				start = end;
			}
		} else {
			// A match or token boundary can fall inside an accent or
			// emoji sequence. Never split such a unit between spans.
			let mut end = start;
			let mut style = self.default_style();
			for (i, g) in plain[bytes.clone()].grapheme_indices(true)
			{
				let cursor = bytes.start + i;
				if cursor + g.len() > end {
					if start < cursor {
						out.push(Span::styled(
							&plain[start..cursor],
							style,
						));
					}
					start = cursor;
					end = bytes.end;
					style = self.style(
						&mut layers,
						&(cursor..cursor + g.len()),
						&mut end,
					);
				}
			}
			out.push(Span::styled(&plain[start..bytes.end], style));
		}
	}
}

fn pad(out: &mut Vec<Span<'_>>, count: usize, style: Style) {
	const SPACES: &str = concat!(
		"                                ",
		"                                ",
		"                                ",
		"                                ",
	);
	if count == 0 {
		return;
	}
	if let Some(spaces) = SPACES.get(..count) {
		out.push(Span::styled(spaces, style));
	} else {
		out.push(Span::styled(" ".repeat(count), style));
	}
}

#[derive(Clone, Copy)]
struct Viewport<'a> {
	old_context: bool,
	theme: &'a Theme,
	generation: u64,
	offset: usize,
	search: Search<'a>,
}

impl Viewport<'_> {
	fn push<'s>(
		&self,
		out: &mut Vec<Span<'s>>,
		row: &'s UnifiedRow,
		index: usize,
		selected: bool,
		width: usize,
	) {
		if width == 0 {
			return;
		}
		let paint = Paint::new(self.theme, selected, row.line_type);
		let style = paint.default_style();
		if row.plain.is_empty()
			&& matches!(
				row.line_type,
				DiffLineType::Add | DiffLineType::Delete
			) {
			let mark = self.theme.line_break();
			let visible =
				Columns::new(&mark).clip(&mark, self.offset, width);
			pad(out, visible.left_pad, style);
			if !visible.bytes.is_empty() {
				out.push(Span::styled(
					mark[visible.bytes].to_owned(),
					style,
				));
			}
			pad(out, visible.right_pad, style);
			return;
		}
		let display = &row.display;
		let visible = display.clip(&row.plain, self.offset, width);
		pad(out, visible.left_pad, style);
		if !visible.bytes.is_empty() {
			let search = self.search.filter(|(_, _, side)| {
				side.is_none_or(|i| i == index)
			});
			let matches = search.map(|(query, _, _)| {
				display.matches(&row.plain, query)
			});
			let ranges = matches
				.as_deref()
				.and_then(Option::as_deref)
				.map_or(&[][..], |m| m.ranges.as_slice());
			let cache = display.cache();
			let colors = if self.old_context {
				&cache.old_context
			} else {
				&cache.syntax
			};
			let syntax = colors
				.lock()
				.unwrap_or_else(std::sync::PoisonError::into_inner);
			let tokens = syntax
				.as_deref()
				.filter(|s| s.generation == self.generation)
				.map_or(&[][..], |s| s.tokens.as_ref());
			let words =
				cache.words.get().map_or(&[][..], AsRef::as_ref);
			let start = visible.bytes.start;
			let layers = Layers {
				syntax: &tokens[tokens
					.partition_point(|(_, r)| r.end <= start)..],
				words: &words
					[words.partition_point(|r| r.end <= start)..],
				matches: &ranges
					[ranges.partition_point(|r| r.end <= start)..],
				active: search.is_some_and(|(_, active, _)| active),
			};
			paint.push_runs(
				out,
				&row.plain,
				visible.bytes,
				display.columns.points.is_none(),
				layers,
			);
			drop(syntax);
			drop(matches);
		}
		pad(out, visible.right_pad, style);
	}
}

// Printable ASCII occupies exactly one cell per byte. Avoid segmenting
// gutters, padding and ordinary code with the Unicode grapheme iterator.
// Delegate everything else (including controls) to the terminal library.
pub fn write_lines(buf: &mut Buffer, area: Rect, lines: &[Line<'_>]) {
	if area.is_empty() {
		return;
	}
	for (y, line) in (area.top()..area.bottom()).zip(lines) {
		let mut x = area.left();
		for span in line {
			let remaining = area.right() - x;
			if remaining == 0 {
				break;
			}
			let text = span.content.as_ref();
			let style = line.style.patch(span.style);
			if text.bytes().all(|b| (b' '..=b'~').contains(&b)) {
				let n = u16::try_from(text.len())
					.unwrap_or(u16::MAX)
					.min(remaining);
				let start = buf.index_of(x, y);
				let cells =
					&mut buf.content[start..start + usize::from(n)];
				for (cell, b) in cells.iter_mut().zip(text.bytes()) {
					cell.set_char(char::from(b)).set_style(style);
				}
				x += n;
			} else {
				x = buf
					.set_stringn(
						x,
						y,
						text,
						usize::from(remaining),
						style,
					)
					.0;
			}
		}
	}
}

fn gutter<const N: usize>(
	numbers: [Option<u32>; N],
	width: usize,
) -> String {
	let mut text = String::with_capacity(N * (width + 1));
	for number in numbers {
		if let Some(n) = number {
			write!(text, "{n:width$} ").expect("writing to String");
		} else {
			text.extend(std::iter::repeat_n(' ', width + 1));
		}
	}
	text
}

const fn marker(end: bool, header: bool) -> &'static str {
	if end {
		symbols::line::BOTTOM_LEFT
	} else if header {
		symbols::line::TOP_LEFT
	} else {
		symbols::line::VERTICAL
	}
}

impl DiffModel {
	fn viewport<'a>(
		&self,
		theme: &'a Theme,
		offset: usize,
		search: Search<'a>,
	) -> Viewport<'a> {
		Viewport {
			old_context: false,
			theme,
			offset,
			search,
			generation: self.theme_generation.load(Ordering::Acquire),
		}
	}

	#[allow(clippy::too_many_arguments)]
	pub fn render_unified_row<'a>(
		&'a self,
		row_idx: usize,
		inner_width: u16,
		selected: bool,
		hunk_selected: bool,
		scrolled_right: usize,
		theme: &Theme,
		search: Search<'_>,
	) -> Option<Line<'a>> {
		let row = self.unified.get(row_idx)?;
		let width = usize::from(inner_width);
		if width == 0 {
			return Some(Line::default());
		}
		let mut out = Vec::with_capacity(11);
		out.push(Span::styled(
			marker(
				row.end_of_hunk,
				row.line_type == DiffLineType::Header,
			),
			theme.diff_hunk_marker(hunk_selected),
		));
		let mut gutter = gutter(
			[row.position.old_lineno, row.position.new_lineno],
			self.line_num_width,
		);
		gutter.truncate(width - 1);
		let content = width - 1 - gutter.len();
		out.push(Span::styled(gutter, theme.text(false, selected)));
		self.viewport(theme, scrolled_right, search)
			.push(&mut out, row, row_idx, selected, content);
		Some(Line::from(out))
	}

	#[allow(clippy::too_many_arguments)]
	pub fn render_sbs_row<'a>(
		&'a self,
		row_idx: usize,
		inner_width: u16,
		selected: (bool, bool),
		hunk_selected: bool,
		scrolled_right: usize,
		theme: &Theme,
		search: Search<'_>,
	) -> Option<Line<'a>> {
		let row = self.sbs.get(row_idx)?;
		let width = usize::from(inner_width);
		if width < 2 {
			return Some(Line::raw(" ".repeat(width)));
		}
		let mut out = Vec::with_capacity(16);
		let view = self.viewport(theme, scrolled_right, search);
		out.push(Span::styled(
			marker(
				row.end_of_hunk,
				matches!(row.kind, SbsRowKind::Header(_)),
			),
			theme.diff_hunk_marker(hunk_selected),
		));
		match row.kind {
			SbsRowKind::Header(index) => {
				let header = self.unified.get(index)?;
				let selected = selected.0 || selected.1;
				out.push(Span::styled(
					" ",
					theme.diff_line(DiffLineType::Header, selected),
				));
				view.push(
					&mut out,
					header,
					index,
					selected,
					width - 2,
				);
			}
			SbsRowKind::Split { left, right } => {
				let divider = ((width - 1) / 2).max(1);
				self.push_half(
					&mut out,
					&view,
					left,
					true,
					divider - 1,
					selected.0,
				);
				out.push(Span::styled(
					symbols::line::VERTICAL,
					theme.text(false, selected.0 && selected.1),
				));
				self.push_half(
					&mut out,
					&view,
					right,
					false,
					width - divider - 1,
					selected.1,
				);
			}
		}
		Some(Line::from(out))
	}

	fn push_half<'a>(
		&'a self,
		out: &mut Vec<Span<'a>>,
		view: &Viewport<'_>,
		index: Option<usize>,
		left: bool,
		width: usize,
		selected: bool,
	) {
		let Some((index, row)) =
			index.and_then(|i| self.unified.get(i).map(|r| (i, r)))
		else {
			let bg = if selected {
				view.theme.selection_bg()
			} else {
				view.theme.diff_empty_bg()
			};
			pad(out, width, Style::default().bg(bg));
			return;
		};
		let number = if left {
			row.position.old_lineno
		} else {
			row.position.new_lineno
		};
		let mut gutter = gutter([number], self.line_num_width);
		gutter.truncate(width);
		let content = width - gutter.len();
		out.push(Span::styled(
			gutter,
			view.theme.text(false, selected),
		));
		let mut view = *view;
		view.old_context =
			left && row.line_type == DiffLineType::None;
		view.push(out, row, index, selected, content);
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::components::diff_model::SbsRow;
	use asyncgit::sync::diff::DiffLinePosition;
	use ratatui::style::Color;
	use std::borrow::Cow;

	fn row(plain: &str, line_type: DiffLineType) -> UnifiedRow {
		UnifiedRow {
			hunk_idx: 0,
			end_of_hunk: false,
			line_type,
			position: DiffLinePosition::default(),
			plain: plain.to_owned(),
			split: 0,
			display: RowDisplay::new(plain),
		}
	}

	fn render<'a>(
		row: &'a UnifiedRow,
		offset: usize,
		width: usize,
		query: Option<&str>,
	) -> Line<'a> {
		let mut out = Vec::new();
		Viewport {
			old_context: false,
			theme: &Theme::default(),
			generation: 1,
			offset,
			search: query.map(|q| (q, true, None)),
		}
		.push(&mut out, row, 0, false, width);
		Line::from(out)
	}

	#[test]
	fn horizontal_scroll_preserves_whole_graphemes_in_all_modes() {
		for (text, offset, expected) in [
			("abcdef", 1, "bcdef"),
			("中a文", 1, " a文"),
			("中a文", 2, "a文"),
			("中a文", 2, "a "),
			("ae\u{301}b", 1, "e\u{301}b"),
			("ae\u{301}b", 2, "b"),
			("a👩‍💻b", 1, "👩‍💻b"),
			("a👩‍💻b", 2, " b"),
			("a👩‍💻b", 3, "b"),
			("中a文", usize::MAX, "   "),
		] {
			for kind in [DiffLineType::Header, DiffLineType::Add] {
				let row = row(text, kind);
				for query in [None, Some(text)] {
					let line =
						render(&row, offset, expected.width(), query);
					assert_eq!(line.to_string(), expected);
					assert_eq!(line.width(), expected.width());
				}
			}
		}
	}

	#[test]
	fn sliding_window_matches_uncached_clipping_across_resizes() {
		let text = "中👩‍💻a\u{301}日本語🇨🇳z".repeat(4096);
		let display = RowDisplay::new(&text);
		let end = display.width();
		for offset in (31_880..32_120)
			.chain((31_900..32_100).rev())
			.chain([0, 1, 2, 3, end - 2, end - 1, end, usize::MAX])
		{
			for width in [0, 1, 2, 7, 73, 120, 1025] {
				assert_eq!(
					display.clip(&text, offset, width),
					display.columns.clip(&text, offset, width),
					"{offset} {width}"
				);
			}
		}
	}

	#[test]
	fn fast_buffer_writer_preserves_graphemes_styles_and_clipping() {
		let text = "中👩‍💻a\u{301}日本語".repeat(4096);
		let source = row(&text, DiffLineType::Add);
		let bounds = Rect::new(5, 8, 180, 5);
		for offset in [0, 1, 32000, 32001, 31990] {
			for width in [1, 2, 15, 75, 110] {
				let area = Rect::new(8, 10, width, 2);
				let lines = [
					Line::from(vec![
						Span::styled(
							" 123   ",
							Style::default().fg(Color::Red),
						),
						Span::raw("👋世界"),
						Span::raw("a\t\u{301}"),
						Span::raw("  text  ".repeat(30)),
					])
					.style(Style::default().bg(Color::Green)),
					render(
						&source,
						offset,
						usize::from(width),
						Some("💻"),
					),
				];
				let mut expected = Buffer::filled(
					bounds,
					ratatui::buffer::Cell::new("x"),
				);
				let mut actual = expected.clone();
				crate::ui::render_lines(&mut expected, area, &lines);
				write_lines(&mut actual, area, &lines);
				assert_eq!(expected, actual);
			}
		}
	}

	#[test]
	fn style_and_search_boundaries_cannot_split_a_grapheme() {
		let row = row("ae\u{301}👩‍💻!", DiffLineType::None);
		row.display.set_syntax(
			1,
			vec![
				(Style::default().fg(Color::Red), 0..2),
				(Style::default().fg(Color::Green), 2..8),
			],
		);
		let accent = render(&row, 1, 4, Some("\u{301}"));
		assert_eq!(accent.spans[0].content, "e\u{301}");
		assert!(accent.spans[0]
			.style
			.add_modifier
			.contains(Modifier::REVERSED));
		let emoji = render(&row, 1, 4, Some("💻"));
		assert_eq!(emoji.spans[1].content, "👩‍💻");
		assert!(emoji.spans[1]
			.style
			.add_modifier
			.contains(Modifier::REVERSED));
		assert_eq!(
			row.display.match_column(&row.plain, "💻"),
			Some(2)
		);
	}

	#[test]
	fn deep_scroll_uses_display_columns_and_original_byte_ranges() {
		let row = row(
			&format!("{}End", "中a".repeat(20_000)),
			DiffLineType::Add,
		);
		assert_eq!(row.display.width(), 60_003);
		assert_eq!(
			row.display.match_column(&row.plain, "END"),
			Some(60_000)
		);
		let line = render(&row, 59_998, 5, Some("END"));
		assert_eq!(line.to_string(), " aEnd");
		assert_eq!(
			row.display.match_column(&row.plain, "missing"),
			None
		);
	}

	#[test]
	fn syntax_changes_do_not_replace_text_words_or_newer_colors() {
		let row = row(&"abcdef".repeat(11_000), DiffLineType::Add);
		let syntax = (0..row.plain.len())
			.step_by(2)
			.map(|i| (Style::default().fg(Color::Blue), i..i + 2))
			.collect();
		row.display.set_syntax(1, syntax);
		row.display.set_syntax(0, Vec::new());
		row.display.set_words(vec![0..2, 60_002..60_004]);
		let line = render(&row, 60_001, 5, Some("BcD"));
		assert_eq!(line.to_string(), "bcdef");
		assert!(line
			.spans
			.iter()
			.all(|s| matches!(s.content, Cow::Borrowed(_))));
		assert_eq!(line.spans[0].content, "b");
		let cd = &line.spans[1];
		assert_eq!(cd.content, "cd");
		assert_eq!(cd.style.fg, Some(Color::Blue));
		assert!(cd
			.style
			.add_modifier
			.contains(Modifier::REVERSED | Modifier::UNDERLINED));
		row.display.set_syntax(
			2,
			vec![(
				Style::default().fg(Color::Red),
				0..row.plain.len(),
			)],
		);
		let stale = render(&row, 60_002, 2, None);
		assert_eq!(
			stale.spans[0].style.fg,
			Theme::default().diff_line(DiffLineType::Add, false).fg
		);
	}

	#[test]
	fn split_highlights_only_the_selected_and_matching_sources() {
		let model = DiffModel {
			unified: vec![
				row("abcdef", DiffLineType::Delete),
				row("abcdef", DiffLineType::Add),
			],
			sbs: vec![SbsRow {
				hunk_idx: 0,
				end_of_hunk: false,
				kind: SbsRowKind::Split {
					left: Some(0),
					right: Some(1),
				},
				block: 0,
			}],
			line_num_width: 1,
			..DiffModel::default()
		};
		let theme = Theme::default();
		let line = model
			.render_sbs_row(
				0,
				16,
				(true, false),
				false,
				1,
				&theme,
				Some(("bc", true, Some(1))),
			)
			.expect("paired row");
		assert_eq!(line.width(), 16);
		let left = line
			.spans
			.iter()
			.find(|s| s.content == "bcde")
			.expect("left text");
		assert_eq!(left.style.bg, Some(theme.selection_bg()));
		assert!(!left
			.style
			.add_modifier
			.contains(Modifier::REVERSED));
		let right = line
			.spans
			.iter()
			.find(|s| s.content == "bc")
			.expect("right match");
		assert_eq!(right.style.bg, Some(theme.diff_add_bg()));
		assert!(right
			.style
			.add_modifier
			.contains(Modifier::REVERSED));
	}
}

#[cfg(test)]
impl DiffModel {
	pub(crate) fn has_color(&self, row: usize) -> bool {
		self.unified[row]
			.display
			.cache()
			.syntax
			.lock()
			.unwrap()
			.as_ref()
			.is_some_and(|s| {
				s.generation
					== self.theme_generation.load(Ordering::Acquire)
			})
	}
}
#[cfg(test)]
mod parser_tests {
	use super::super::ModelSlot;
	use super::*;
	use crate::{app::Environment, AsyncAppNotification};
	use std::{sync::Arc, time::Duration};
	#[test]
	fn context_keeps_separate_parser_states_across_retheme(
	) -> anyhow::Result<()> {
		let env = Environment::test_env();
		let (sender, rx) = crossbeam_channel::unbounded();
		let mut slot = ModelSlot::new(sender);
		let mut diff = super::super::tests::sample_diff();
		let lines = &mut diff.hunks[0].lines;
		lines[2].content = "/*".into();
		lines[3].content = "fn run() {}".into();
		lines[4].line_type = DiffLineType::None;
		lines[4].position.old_lineno = Some(3);
		lines[4].content = "let x = 3;".into();
		slot.load(Arc::new(diff));
		let model = slot.shared().unwrap();
		for _ in 0..2 {
			assert!(!model.has_color(4));
			slot.decorate(
				"context.rs",
				&env.theme,
				0..model.sbs.len(),
				true,
			);
			while !model.has_color(4) {
				assert!(matches!(
					rx.recv_timeout(Duration::from_secs(10))?,
					AsyncAppNotification::DiffReady
				));
			}
			let cache = model.unified[4].display.cache();
			let tokens = |colors: &Mutex<Option<Box<Syntax>>>| {
				colors
					.lock()
					.unwrap()
					.as_ref()
					.unwrap()
					.tokens
					.clone()
			};
			assert_ne!(
				tokens(&cache.old_context),
				tokens(&cache.syntax)
			);
			slot.retheme();
			assert!(Arc::ptr_eq(&model, &slot.shared().unwrap()));
		}
		Ok(())
	}
}
