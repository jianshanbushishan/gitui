//! Native in-process diff model powering both Unified and Side-by-Side
//! views with cached per-hunk word-diff, `syntect` syntax highlighting,
//! single-copy span storage, and O(viewport-width) borrowed row rendering.

use crate::{
	components::syntax_text::highlight_line_matches,
	string_utils::tabs_to_spaces,
	ui::{highlight_lines_sync, style::Theme},
};
use asyncgit::{
	sync::diff::DiffLinePosition, DiffLine, DiffLineType, FileDiff,
};
use ratatui::{
	style::{Color, Modifier, Style},
	symbols,
	text::{Line, Span},
};
use std::{borrow::Cow, ops::Range, path::Path};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Skip in-process syntax parsing on massive diffs (> 4,000 lines) so huge
/// generated diffs remain instantaneous while keeping normal code diffs rich.
const MAX_SYNTAX_HIGHLIGHT_LINES: usize = 4_000;
/// Short-circuit word-diff before tokenizing on very long lines (e.g. minified code).
const MAX_WORD_DIFF_LINE_BYTES: usize = 2_048;
/// Cap total word-diff line pairs per diff build to bound UI-thread latency.
const MAX_WORD_DIFF_PAIRS_PER_DIFF: usize = 500;
/// Cap paired lines per contiguous delete/add block.
const MAX_WORD_DIFF_PAIRS_PER_BLOCK: usize = 256;

/// One row in Unified mode (single source of truth for both Unified and SBS).
pub struct UnifiedRow {
	pub hunk_idx: usize,
	pub end_of_hunk: bool,
	pub line_type: DiffLineType,
	pub position: DiffLinePosition,
	pub plain: String,
	pub spans: Vec<Span<'static>>,
}

/// Side-by-Side row indexing directly into [`DiffModel::unified`] to avoid
/// duplicating strings and highlighted spans across views.
pub enum SbsRowKind {
	Header(usize),
	Split {
		left: Option<usize>,
		right: Option<usize>,
	},
}

/// One row in Side-by-Side mode with exact hunk metadata.
pub struct SbsRow {
	pub hunk_idx: usize,
	pub end_of_hunk: bool,
	pub kind: SbsRowKind,
}

/// Precomputed native diff representation built once per diff/theme change.
pub struct DiffModel {
	pub unified: Vec<UnifiedRow>,
	pub sbs: Vec<SbsRow>,
	pub unified_hunk_offsets: Vec<usize>,
	pub sbs_hunk_offsets: Vec<usize>,
	pub line_num_width: usize,
	pub max_lineno: u32,
	pub added: usize,
	pub deleted: usize,
	pub longest_unified: usize,
	pub longest_sbs_cell: usize,
}

impl DiffModel {
	#[allow(clippy::too_many_lines)]
	pub fn build(path: &str, diff: &FileDiff, theme: &Theme) -> Self {
		let total_lines: usize =
			diff.hunks.iter().map(|h| h.lines.len()).sum();

		let mut added = 0_usize;
		let mut deleted = 0_usize;
		let mut max_lineno = 0_u32;

		// Expand tabs and strip trailing line endings once.
		let mut plain_lines: Vec<Vec<String>> =
			Vec::with_capacity(diff.hunks.len());
		for hunk in &diff.hunks {
			let mut hunk_plain = Vec::with_capacity(hunk.lines.len());
			for line in &hunk.lines {
				match line.line_type {
					DiffLineType::Add => added += 1,
					DiffLineType::Delete => deleted += 1,
					_ => {}
				}
				if let Some(n) = line.position.old_lineno {
					max_lineno = max_lineno.max(n);
				}
				if let Some(n) = line.position.new_lineno {
					max_lineno = max_lineno.max(n);
				}
				let cleaned =
					line.content.trim_end_matches(['\n', '\r']);
				hunk_plain.push(tabs_to_spaces(cleaned.to_owned()));
			}
			plain_lines.push(hunk_plain);
		}

		let line_num_width = if max_lineno == 0 {
			1
		} else {
			usize::try_from(max_lineno.ilog10()).unwrap_or(0) + 1
		};

		// Native in-process syntax highlighting (bounded to avoid latency
		// spikes on giant generated diffs).
		let syntax_spans: Vec<Vec<(Style, Range<usize>)>> =
			if total_lines > 0
				&& total_lines <= MAX_SYNTAX_HIGHLIGHT_LINES
			{
				let flat: Vec<&str> = plain_lines
					.iter()
					.flat_map(|h| h.iter().map(String::as_str))
					.collect();
				highlight_lines_sync(
					Path::new(path),
					&flat,
					&theme.get_syntax(),
				)
			} else {
				Vec::new()
			};

		let mut unified = Vec::with_capacity(total_lines);
		let mut sbs = Vec::with_capacity(total_lines);
		let mut unified_hunk_offsets =
			Vec::with_capacity(diff.hunks.len());
		let mut sbs_hunk_offsets =
			Vec::with_capacity(diff.hunks.len());
		let mut longest_unified = 0_usize;
		let mut longest_sbs_cell = 0_usize;
		let mut flat_cursor = 0_usize;
		let mut word_diff_budget = MAX_WORD_DIFF_PAIRS_PER_DIFF;
		let mut dp_scratch: Vec<u16> = Vec::new();

		for (hunk_idx, (hunk, hunk_plain)) in
			diff.hunks.iter().zip(plain_lines).enumerate()
		{
			let unified_base = unified.len();
			unified_hunk_offsets.push(unified_base);
			sbs_hunk_offsets.push(sbs.len());

			let word_diffs = compute_hunk_word_diffs(
				&hunk.lines,
				&hunk_plain,
				&mut word_diff_budget,
				&mut dp_scratch,
			);
			let hunk_len = hunk.lines.len();

			// Move plain lines and built spans directly into `unified` (single copy).
			for (local_idx, (line, plain)) in
				hunk.lines.iter().zip(hunk_plain).enumerate()
			{
				let syn = syntax_spans
					.get(flat_cursor + local_idx)
					.map_or(&[][..], Vec::as_slice);
				let wd = word_diffs
					.get(local_idx)
					.map_or(&[][..], Vec::as_slice);
				let spans = build_styled_spans(
					&plain,
					line.line_type,
					syn,
					wd,
					theme,
				);
				let display_w = plain.width();
				longest_unified = longest_unified.max(display_w);
				longest_sbs_cell = longest_sbs_cell.max(display_w);

				unified.push(UnifiedRow {
					hunk_idx,
					end_of_hunk: local_idx + 1 == hunk_len,
					line_type: line.line_type,
					position: line.position,
					plain,
					spans,
				});
			}

			// Build paired Side-by-Side index rows referencing `unified`.
			let sbs_start = sbs.len();
			let mut i = 0_usize;
			while i < hunk_len {
				match hunk.lines[i].line_type {
					DiffLineType::Header => {
						sbs.push(SbsRow {
							hunk_idx,
							end_of_hunk: false,
							kind: SbsRowKind::Header(unified_base + i),
						});
						i += 1;
					}
					DiffLineType::None => {
						let u = unified_base + i;
						sbs.push(SbsRow {
							hunk_idx,
							end_of_hunk: false,
							kind: SbsRowKind::Split {
								left: Some(u),
								right: Some(u),
							},
						});
						i += 1;
					}
					DiffLineType::Delete | DiffLineType::Add => {
						let del_start = i;
						while i < hunk_len
							&& hunk.lines[i].line_type
								== DiffLineType::Delete
						{
							i += 1;
						}
						let del_end = i;
						let add_start = i;
						while i < hunk_len
							&& hunk.lines[i].line_type
								== DiffLineType::Add
						{
							i += 1;
						}
						let add_end = i;

						let del_count = del_end - del_start;
						let add_count = add_end - add_start;
						let rows = del_count.max(add_count);

						for offset in 0..rows {
							let left = (offset < del_count)
								.then_some(unified_base + del_start + offset);
							let right = (offset < add_count)
								.then_some(unified_base + add_start + offset);
							sbs.push(SbsRow {
								hunk_idx,
								end_of_hunk: false,
								kind: SbsRowKind::Split { left, right },
							});
						}
					}
				}
			}
			if sbs.len() > sbs_start {
				if let Some(last) = sbs.last_mut() {
					last.end_of_hunk = true;
				}
			}

			flat_cursor += hunk_len;
		}

		Self {
			unified,
			sbs,
			unified_hunk_offsets,
			sbs_hunk_offsets,
			line_num_width,
			max_lineno,
			added,
			deleted,
			longest_unified,
			longest_sbs_cell,
		}
	}

	/// Collect all stageable/resettable `DiffLinePosition`s represented by SBS row `row_idx`.
	pub fn sbs_push_change_positions(
		&self,
		row_idx: usize,
		out: &mut Vec<DiffLinePosition>,
	) {
		let Some(row) = self.sbs.get(row_idx) else {
			return;
		};
		if let SbsRowKind::Split { left, right } = row.kind {
			if let Some(cell) = left.and_then(|i| self.unified.get(i)) {
				if cell.line_type == DiffLineType::Delete {
					out.push(cell.position);
				}
			}
			if let Some(cell) = right.and_then(|i| self.unified.get(i))
			{
				if cell.line_type == DiffLineType::Add {
					out.push(cell.position);
				}
			}
		}
	}

	/// Zero-allocation check for whether SBS row `row_idx` has any Add/Delete line.
	pub fn sbs_has_change_positions(&self, row_idx: usize) -> bool {
		let Some(row) = self.sbs.get(row_idx) else {
			return false;
		};
		match row.kind {
			SbsRowKind::Header(_) => false,
			SbsRowKind::Split { left, right } => {
				left.and_then(|i| self.unified.get(i)).is_some_and(
					|c| c.line_type == DiffLineType::Delete,
				) || right.and_then(|i| self.unified.get(i)).is_some_and(
					|c| c.line_type == DiffLineType::Add,
				)
			}
		}
	}

	/// Best line number for opening the external editor or matching `GotoLine`.
	pub fn sbs_preferred_lineno(&self, row_idx: usize) -> Option<u32> {
		let row = self.sbs.get(row_idx)?;
		match row.kind {
			SbsRowKind::Header(_) => None,
			SbsRowKind::Split { left, right } => right
				.and_then(|i| self.unified.get(i))
				.and_then(|c| c.position.new_lineno)
				.or_else(|| {
					left.and_then(|i| self.unified.get(i))
						.and_then(|c| c.position.old_lineno)
				}),
		}
	}

	/// Clean source line text for clipboard copy (prefers new side, falls
	/// back to old side for pure deletions).
	pub fn sbs_copy_text(&self, row_idx: usize) -> Option<&str> {
		let row = self.sbs.get(row_idx)?;
		match row.kind {
			SbsRowKind::Header(u) => {
				self.unified.get(u).map(|r| r.plain.as_str())
			}
			SbsRowKind::Split { left, right } => right
				.or(left)
				.and_then(|i| self.unified.get(i))
				.map(|r| r.plain.as_str()),
		}
	}

	/// Searchable plain text covering both sides of SBS row `row_idx`.
	pub fn sbs_searchable_text(&self, row_idx: usize) -> String {
		let Some(row) = self.sbs.get(row_idx) else {
			return String::new();
		};
		match row.kind {
			SbsRowKind::Header(u) => self
				.unified
				.get(u)
				.map_or_else(String::new, |r| r.plain.clone()),
			SbsRowKind::Split { left, right } => {
				let l = left.and_then(|i| self.unified.get(i));
				let r = right.and_then(|i| self.unified.get(i));
				match (l, r) {
					(Some(l), Some(r)) if l.plain == r.plain => {
						r.plain.clone()
					}
					(Some(l), Some(r)) => {
						format!("{} {}", l.plain, r.plain)
					}
					(Some(l), None) => l.plain.clone(),
					(None, Some(r)) => r.plain.clone(),
					(None, None) => String::new(),
				}
			}
		}
	}

	/// Render one Unified row at `row_idx` using O(viewport-width) borrowed slicing.
	#[allow(clippy::too_many_arguments)]
	pub fn render_unified_row<'a>(
		&'a self,
		row_idx: usize,
		inner_width: u16,
		selected: bool,
		hunk_selected: bool,
		scrolled_right: usize,
		theme: &Theme,
		search: Option<(&str, bool)>,
	) -> Option<Line<'a>> {
		let row = self.unified.get(row_idx)?;
		let marker_style = theme.diff_hunk_marker(hunk_selected);
		let marker = if row.end_of_hunk {
			symbols::line::BOTTOM_LEFT
		} else if row.line_type == DiffLineType::Header {
			symbols::line::TOP_LEFT
		} else {
			symbols::line::VERTICAL
		};

		let w = self.line_num_width;
		let old_s = row.position.old_lineno.map_or_else(
			|| " ".repeat(w),
			|n| format!("{n:w$}"),
		);
		let new_s = row.position.new_lineno.map_or_else(
			|| " ".repeat(w),
			|n| format!("{n:w$}"),
		);
		let gutter_style = theme.text(false, selected);
		let row_style =
			diff_row_style(row.line_type, selected, theme);

		let prefix_w = 1 + w + 1 + w + 1; // marker + old + ' ' + new + ' '
		let content_budget =
			usize::from(inner_width).saturating_sub(prefix_w);

		let mut spans: Vec<Span<'a>> = Vec::with_capacity(11);
		spans.push(Span::styled(marker, marker_style));
		spans.push(Span::styled(
			format!("{old_s} {new_s} "),
			gutter_style,
		));

		push_content_viewport(
			&mut spans,
			row,
			row_style,
			content_budget,
			scrolled_right,
			selected,
			theme,
			search,
		);
		Some(Line::from(spans))
	}

	/// Render one Side-by-Side row at `row_idx` into exact `inner_width` cells.
	#[allow(clippy::too_many_arguments)]
	pub fn render_sbs_row<'a>(
		&'a self,
		row_idx: usize,
		inner_width: u16,
		selected: bool,
		hunk_selected: bool,
		scrolled_right: usize,
		theme: &Theme,
		search: Option<(&str, bool)>,
	) -> Option<Line<'a>> {
		let row = self.sbs.get(row_idx)?;
		let total_w = usize::from(inner_width);
		if total_w < 6 {
			return Some(Line::default());
		}

		let marker_style = theme.diff_hunk_marker(hunk_selected);

		match row.kind {
			SbsRowKind::Header(u) => {
				let header = self
					.unified
					.get(u)
					.map_or("", |r| r.plain.as_str());
				let style =
					theme.diff_line(DiffLineType::Header, selected);
				let mut content = vec![Span::styled(
					header.to_owned(),
					style,
				)];
				if let Some((needle, is_active)) = search {
					let mut tmp = Line::from(content);
					highlight_line_matches(&mut tmp, needle, is_active);
					content = tmp.spans;
				}
				content = trim_spans_horizontal(content, scrolled_right);
				let mut spans: Vec<Span<'a>> =
					Vec::with_capacity(2 + content.len());
				spans.push(Span::styled(
					symbols::line::TOP_LEFT,
					marker_style,
				));
				spans.push(Span::styled(" ", style));
				spans.extend(content);
				pad_or_clip_owned(&mut spans, total_w, style.bg);
				Some(Line::from(spans))
			}
			SbsRowKind::Split { left, right } => {
				// Layout: [left_w] │ [right_w]
				let left_w = total_w.saturating_sub(1) / 2;
				let right_w =
					total_w.saturating_sub(1).saturating_sub(left_w);
				let marker = if row.end_of_hunk {
					symbols::line::BOTTOM_LEFT
				} else {
					symbols::line::VERTICAL
				};

				let mut out: Vec<Span<'a>> = Vec::with_capacity(16);
				out.push(Span::styled(marker, marker_style));
				self.push_sbs_half(
					&mut out,
					left.and_then(|i| self.unified.get(i)),
					true,
					left_w.saturating_sub(1),
					selected,
					scrolled_right,
					theme,
					search,
				);
				out.push(Span::styled(
					"│",
					theme.text(false, selected),
				));
				self.push_sbs_half(
					&mut out,
					right.and_then(|i| self.unified.get(i)),
					false,
					right_w,
					selected,
					scrolled_right,
					theme,
					search,
				);
				Some(Line::from(out))
			}
		}
	}

	#[allow(clippy::too_many_arguments)]
	fn push_sbs_half<'a>(
		&'a self,
		out: &mut Vec<Span<'a>>,
		cell: Option<&'a UnifiedRow>,
		is_left: bool,
		width: usize,
		selected: bool,
		scrolled_right: usize,
		theme: &Theme,
		search: Option<(&str, bool)>,
	) {
		if width == 0 {
			return;
		}
		let w = self.line_num_width;
		let Some(cell) = cell else {
			let bg = if selected {
				theme.selection_bg()
			} else {
				theme.diff_empty_bg()
			};
			out.push(Span::styled(
				" ".repeat(width),
				Style::default().bg(bg),
			));
			return;
		};

		let lineno = if is_left {
			cell.position.old_lineno
		} else {
			cell.position.new_lineno
		};
		let num_s = lineno.map_or_else(
			|| " ".repeat(w),
			|n| format!("{n:w$}"),
		);
		let gutter_style = theme.text(false, selected);
		let row_style =
			diff_row_style(cell.line_type, selected, theme);

		let prefix = format!("{num_s} ");
		let prefix_w = w + 1; // num_s + ' '
		if width <= prefix_w {
			let mut tiny: Vec<Span<'a>> =
				vec![Span::styled(prefix, gutter_style)];
			pad_or_clip_owned(&mut tiny, width, row_style.bg);
			out.extend(tiny);
			return;
		}

		out.push(Span::styled(prefix, gutter_style));

		let content_w = width.saturating_sub(prefix_w);
		push_content_viewport(
			out,
			cell,
			row_style,
			content_w,
			scrolled_right,
			selected,
			theme,
			search,
		);
	}
}

/// Push horizontally scrolled, viewport-clipped, and right-padded spans for
/// `row` directly into `out`.
///
/// Fast path (no active search match on this row): borrows `&str` slices from
/// `row.spans` directly in a single pass, stopping as soon as `max_width`
/// display columns are filled — `O(viewport_width)` with zero token `String` clones.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn push_content_viewport<'a>(
	out: &mut Vec<Span<'a>>,
	row: &'a UnifiedRow,
	row_style: Style,
	max_width: usize,
	scrolled_right: usize,
	selected: bool,
	theme: &Theme,
	search: Option<(&str, bool)>,
) {
	if max_width == 0 {
		return;
	}
	let fill_bg = row_style.bg;

	if row.spans.is_empty()
		&& matches!(
			row.line_type,
			DiffLineType::Add | DiffLineType::Delete
		) {
		let mut tmp =
			vec![Span::styled(theme.line_break(), row_style)];
		if scrolled_right > 0 {
			tmp = trim_spans_horizontal(tmp, scrolled_right);
		}
		pad_or_clip_owned(&mut tmp, max_width, fill_bg);
		out.extend(tmp);
		return;
	}

	if let Some((needle, is_active)) = search {
		// Search-match path (only executed for rows actually matching query):
		// highlight spans first, then apply horizontal scroll + clip + pad.
		let mut tmp = Line::from(row.spans.clone());
		highlight_line_matches(&mut tmp, needle, is_active);
		let mut spans =
			trim_spans_horizontal(tmp.spans, scrolled_right);
		if selected {
			for sp in &mut spans {
				sp.style = theme.apply_select(sp.style, true);
			}
		}
		pad_or_clip_owned(&mut spans, max_width, fill_bg);
		out.extend(spans);
		return;
	}

	// Zero-clone borrowed viewport slicing path.
	let mut skip = scrolled_right;
	let mut used = 0_usize;

	for span in &row.spans {
		if used >= max_width {
			break;
		}
		let text = span.content.as_ref();
		let style = theme.apply_select(span.style, selected);

		let visible_slice = if skip > 0 {
			let mut byte_skip = 0_usize;
			let mut pad_remainder = 0_usize;
			for g in text.graphemes(true) {
				let w = g.width();
				if w <= skip {
					skip -= w;
					byte_skip += g.len();
				} else {
					// Odd-column scroll landed mid-grapheme on a wide CJK cell:
					// consume the wide grapheme and emit filler spaces for its
					// visible trailing columns so trailing text stays reachable.
					byte_skip += g.len();
					pad_remainder = w - skip;
					skip = 0;
					break;
				}
			}
			if pad_remainder > 0 {
				let take = pad_remainder.min(max_width - used);
				if take > 0 {
					out.push(Span::styled(
						Cow::Owned(" ".repeat(take)),
						style,
					));
					used += take;
				}
				if used >= max_width {
					break;
				}
			}
			if byte_skip >= text.len() {
				continue;
			}
			&text[byte_skip..]
		} else {
			text
		};

		let rem = max_width - used;
		let slice_w = visible_slice.width();
		if slice_w <= rem {
			out.push(Span::styled(Cow::Borrowed(visible_slice), style));
			used += slice_w;
		} else {
			let mut take_bytes = 0_usize;
			let mut taken_w = 0_usize;
			for g in visible_slice.graphemes(true) {
				let gw = g.width();
				if taken_w + gw > rem {
					break;
				}
				taken_w += gw;
				take_bytes += g.len();
			}
			if take_bytes > 0 {
				out.push(Span::styled(
					Cow::Borrowed(&visible_slice[..take_bytes]),
					style,
				));
				used += taken_w;
			}
			break;
		}
	}

	if used < max_width {
		let pad_style =
			fill_bg.map_or_else(Style::default, |bg| {
				Style::default().bg(bg)
			});
		out.push(Span::styled(
			Cow::Owned(" ".repeat(max_width - used)),
			pad_style,
		));
	}
}

fn diff_row_style(
	line_type: DiffLineType,
	selected: bool,
	theme: &Theme,
) -> Style {
	let mut style = theme.diff_line(line_type, selected);
	if !selected {
		style.bg = row_tint_bg(line_type, theme);
	}
	style
}

fn row_tint_bg(line_type: DiffLineType, theme: &Theme) -> Option<Color> {
	match line_type {
		DiffLineType::Add => Some(theme.diff_add_bg()),
		DiffLineType::Delete => Some(theme.diff_delete_bg()),
		_ => None,
	}
}

/// Merge `syntect` token foregrounds with diff semantic background tints
/// and per-word highlight ranges into owned Ratatui spans.
fn build_styled_spans(
	plain: &str,
	line_type: DiffLineType,
	syntax_ranges: &[(Style, Range<usize>)],
	word_diffs: &[Range<usize>],
	theme: &Theme,
) -> Vec<Span<'static>> {
	if plain.is_empty() {
		return Vec::new();
	}
	if line_type == DiffLineType::Header {
		return vec![Span::styled(
			plain.to_owned(),
			theme.diff_line(DiffLineType::Header, false),
		)];
	}

	let fallback_style = theme.diff_line(line_type, false);
	let tint_bg = row_tint_bg(line_type, theme);
	let word_bg = match line_type {
		DiffLineType::Add => Some(theme.diff_add_word_bg()),
		DiffLineType::Delete => Some(theme.diff_delete_word_bg()),
		_ => None,
	};

	// Collect all style transition boundaries (guaranteed valid UTF-8 char boundaries).
	let mut cuts: Vec<usize> =
		Vec::with_capacity(2 + syntax_ranges.len() * 2 + word_diffs.len() * 2);
	cuts.push(0);
	cuts.push(plain.len());
	for (_, r) in syntax_ranges {
		if r.start <= plain.len() && plain.is_char_boundary(r.start) {
			cuts.push(r.start);
		}
		if r.end <= plain.len() && plain.is_char_boundary(r.end) {
			cuts.push(r.end);
		}
	}
	for r in word_diffs {
		if r.start <= plain.len() && plain.is_char_boundary(r.start) {
			cuts.push(r.start);
		}
		if r.end <= plain.len() && plain.is_char_boundary(r.end) {
			cuts.push(r.end);
		}
	}
	cuts.sort_unstable();
	cuts.dedup();

	let mut syn_idx = 0_usize;
	let mut wd_idx = 0_usize;
	let mut out = Vec::with_capacity(cuts.len().saturating_sub(1));

	for pair in cuts.windows(2) {
		let (start, end) = (pair[0], pair[1]);
		if start >= end {
			continue;
		}
		while syn_idx < syntax_ranges.len()
			&& syntax_ranges[syn_idx].1.end <= start
		{
			syn_idx += 1;
		}
		while wd_idx < word_diffs.len()
			&& word_diffs[wd_idx].end <= start
		{
			wd_idx += 1;
		}

		let mut style = syntax_ranges
			.get(syn_idx)
			.filter(|(_, r)| r.start <= start && end <= r.end)
			.map_or(fallback_style, |(s, _)| *s);

		if let Some(bg) = tint_bg {
			style = style.bg(bg);
		}

		let in_word_diff = word_diffs
			.get(wd_idx)
			.is_some_and(|r| r.start <= start && end <= r.end);
		if in_word_diff {
			if let Some(bg) = word_bg {
				style = style.bg(bg);
			}
			style =
				style.add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
		}

		out.push(Span::styled(plain[start..end].to_owned(), style));
	}
	out
}

fn compute_hunk_word_diffs(
	lines: &[DiffLine],
	plain: &[String],
	budget: &mut usize,
	dp_scratch: &mut Vec<u16>,
) -> Vec<Vec<Range<usize>>> {
	let mut out = vec![Vec::new(); lines.len()];
	if *budget == 0 {
		return out;
	}
	let mut i = 0;
	while i < lines.len() && *budget > 0 {
		if lines[i].line_type != DiffLineType::Delete {
			i += 1;
			continue;
		}
		let del_start = i;
		while i < lines.len()
			&& lines[i].line_type == DiffLineType::Delete
		{
			i += 1;
		}
		let del_end = i;
		let add_start = i;
		while i < lines.len()
			&& lines[i].line_type == DiffLineType::Add
		{
			i += 1;
		}
		let add_end = i;
		let del_count = del_end - del_start;
		let add_count = add_end - add_start;
		let paired = del_count
			.min(add_count)
			.min(MAX_WORD_DIFF_PAIRS_PER_BLOCK)
			.min(*budget);
		// Pair corresponding delete/add lines even when block sizes differ
		// slightly, matching standard side-by-side expectations.
		if paired > 0 && del_count.abs_diff(add_count) <= 2 {
			for offset in 0..paired {
				let d_idx = del_start + offset;
				let a_idx = add_start + offset;
				let (old_r, new_r) = word_diff_ranges_with_scratch(
					&plain[d_idx],
					&plain[a_idx],
					dp_scratch,
				);
				out[d_idx] = old_r;
				out[a_idx] = new_r;
				*budget -= 1;
			}
		}
	}
	out
}

fn tokenize_for_word_diff(s: &str) -> Vec<Range<usize>> {
	let mut tokens = Vec::new();
	let mut start = None;
	for (idx, ch) in s.char_indices() {
		let is_word = ch.is_alphanumeric() || ch == '_';
		if is_word {
			if start.is_none() {
				start = Some(idx);
			}
		} else {
			if let Some(st) = start.take() {
				tokens.push(st..idx);
			}
			tokens.push(idx..idx + ch.len_utf8());
		}
	}
	if let Some(st) = start {
		tokens.push(st..s.len());
	}
	tokens
}

fn prefix_suffix_word_diff(
	old_s: &str,
	new_s: &str,
) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
	let prefix = old_s
		.char_indices()
		.zip(new_s.char_indices())
		.take_while(|((_, a), (_, b))| a == b)
		.map(|((idx, ch), _)| idx + ch.len_utf8())
		.last()
		.unwrap_or(0);
	let suffix = old_s[prefix..]
		.chars()
		.rev()
		.zip(new_s[prefix..].chars().rev())
		.take_while(|(a, b)| a == b)
		.map(|(a, _)| a.len_utf8())
		.sum::<usize>();
	let old_end = old_s.len().saturating_sub(suffix);
	let new_end = new_s.len().saturating_sub(suffix);
	let mut r_old = Vec::new();
	if old_end > prefix {
		r_old.push(prefix..old_end);
	}
	let mut r_new = Vec::new();
	if new_end > prefix {
		r_new.push(prefix..new_end);
	}
	(r_old, r_new)
}

fn word_diff_ranges_with_scratch(
	old_s: &str,
	new_s: &str,
	dp: &mut Vec<u16>,
) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
	if old_s.is_empty()
		|| new_s.is_empty()
		|| old_s.len() > MAX_WORD_DIFF_LINE_BYTES
		|| new_s.len() > MAX_WORD_DIFF_LINE_BYTES
	{
		return prefix_suffix_word_diff(old_s, new_s);
	}

	let old_tokens = tokenize_for_word_diff(old_s);
	let new_tokens = tokenize_for_word_diff(new_s);
	let n = old_tokens.len();
	let m = new_tokens.len();
	if n == 0 || m == 0 || n.saturating_mul(m) > 4096 {
		return prefix_suffix_word_diff(old_s, new_s);
	}

	let stride = m + 1;
	let needed = (n + 1) * stride;
	dp.clear();
	dp.resize(needed, 0);
	for i in (0..n).rev() {
		for j in (0..m).rev() {
			dp[i * stride + j] = if old_s[old_tokens[i].clone()]
				== new_s[new_tokens[j].clone()]
			{
				dp[(i + 1) * stride + (j + 1)] + 1
			} else {
				dp[(i + 1) * stride + j]
					.max(dp[i * stride + (j + 1)])
			};
		}
	}

	let mut old_changed: Vec<Range<usize>> = Vec::new();
	let mut new_changed: Vec<Range<usize>> = Vec::new();
	let (mut i, mut j) = (0_usize, 0_usize);
	let push_merged = |list: &mut Vec<Range<usize>>, r: Range<usize>| {
		if let Some(last) = list.last_mut() {
			if last.end == r.start {
				last.end = r.end;
				return;
			}
		}
		list.push(r);
	};
	while i < n && j < m {
		if old_s[old_tokens[i].clone()]
			== new_s[new_tokens[j].clone()]
		{
			i += 1;
			j += 1;
		} else if dp[(i + 1) * stride + j]
			>= dp[i * stride + (j + 1)]
		{
			push_merged(&mut old_changed, old_tokens[i].clone());
			i += 1;
		} else {
			push_merged(&mut new_changed, new_tokens[j].clone());
			j += 1;
		}
	}
	while i < n {
		push_merged(&mut old_changed, old_tokens[i].clone());
		i += 1;
	}
	while j < m {
		push_merged(&mut new_changed, new_tokens[j].clone());
		j += 1;
	}
	(old_changed, new_changed)
}

fn trim_spans_horizontal(
	spans: Vec<Span<'static>>,
	mut offset: usize,
) -> Vec<Span<'static>> {
	if offset == 0 {
		return spans;
	}
	let mut out = Vec::with_capacity(spans.len());
	for span in spans {
		if offset == 0 {
			out.push(span);
			continue;
		}
		let text = span.content.as_ref();
		let mut byte_skip = 0_usize;
		let mut pad_remainder = 0_usize;
		for g in text.graphemes(true) {
			let w = g.width();
			if w <= offset {
				offset -= w;
				byte_skip += g.len();
			} else {
				byte_skip += g.len();
				pad_remainder = w - offset;
				offset = 0;
				break;
			}
		}
		if pad_remainder > 0 {
			out.push(Span::styled(
				" ".repeat(pad_remainder),
				span.style,
			));
		}
		if byte_skip < text.len() {
			out.push(Span::styled(
				text[byte_skip..].to_owned(),
				span.style,
			));
		}
	}
	out
}

/// Clip spans to fit strictly within `max_width` display columns (never
/// splitting a wide CJK grapheme across the column divider) and right-pad
/// with spaces so row tint / selection backgrounds span the full column.
fn pad_or_clip_owned(
	spans: &mut Vec<Span<'_>>,
	max_width: usize,
	fill_bg: Option<Color>,
) {
	if max_width == 0 {
		spans.clear();
		return;
	}
	let mut used = 0_usize;
	let mut clipped = Vec::with_capacity(spans.len() + 1);
	for span in spans.drain(..) {
		if used >= max_width {
			break;
		}
		let text = span.content.as_ref();
		let span_w = text.width();
		if used + span_w <= max_width {
			used += span_w;
			clipped.push(span);
		} else {
			let remaining = max_width - used;
			let mut take_bytes = 0_usize;
			let mut taken_w = 0_usize;
			for g in text.graphemes(true) {
				let gw = g.width();
				if taken_w + gw > remaining {
					break;
				}
				taken_w += gw;
				take_bytes += g.len();
			}
			if take_bytes > 0 {
				clipped.push(Span::styled(
					text[..take_bytes].to_owned(),
					span.style,
				));
				used += taken_w;
			}
			break;
		}
	}
	if used < max_width {
		let pad_style =
			fill_bg.map_or_else(Style::default, |bg| {
				Style::default().bg(bg)
			});
		clipped.push(Span::styled(
			Cow::Owned(" ".repeat(max_width - used)),
			pad_style,
		));
	}
	*spans = clipped;
}

#[cfg(test)]
mod tests {
	use super::*;
	use asyncgit::sync::diff::Hunk;

	fn sample_diff() -> FileDiff {
		FileDiff {
			hunks: vec![Hunk {
				header_hash: 1,
				lines: vec![
					DiffLine {
						content: "@@ -1,3 +1,3 @@".into(),
						line_type: DiffLineType::Header,
						position: DiffLinePosition::default(),
					},
					DiffLine {
						content: "fn main() {".into(),
						line_type: DiffLineType::None,
						position: DiffLinePosition {
							old_lineno: Some(1),
							new_lineno: Some(1),
						},
					},
					DiffLine {
						content: "    let x = 1;".into(),
						line_type: DiffLineType::Delete,
						position: DiffLinePosition {
							old_lineno: Some(2),
							new_lineno: None,
						},
					},
					DiffLine {
						content: "    let x = 2;".into(),
						line_type: DiffLineType::Add,
						position: DiffLinePosition {
							old_lineno: None,
							new_lineno: Some(2),
						},
					},
					DiffLine {
						content: "    println!(\"hi\");".into(),
						line_type: DiffLineType::Add,
						position: DiffLinePosition {
							old_lineno: None,
							new_lineno: Some(3),
						},
					},
				],
			}],
			lines: 5,
			size_delta: 20,
			sizes: (30, 50),
			untracked: false,
		}
	}

	#[test]
	fn builds_paired_side_by_side_rows_with_exact_positions() {
		let theme = Theme::default();
		let model = DiffModel::build("src/main.rs", &sample_diff(), &theme);

		assert_eq!(model.added, 2);
		assert_eq!(model.deleted, 1);
		assert_eq!(model.max_lineno, 3);
		assert_eq!(model.unified.len(), 5);
		// Header + context + paired (del/add) + unpaired add = 4 rows
		assert_eq!(model.sbs.len(), 4);

		// Row 2 pairs old line 2 (Delete) with new line 2 (Add).
		let mut pos = Vec::new();
		model.sbs_push_change_positions(2, &mut pos);
		assert_eq!(pos.len(), 2);
		assert_eq!(pos[0].old_lineno, Some(2));
		assert_eq!(pos[1].new_lineno, Some(2));
		assert!(model.sbs_has_change_positions(2));
		assert_eq!(model.sbs_preferred_lineno(2), Some(2));
		assert_eq!(model.sbs_copy_text(2), Some("    let x = 2;"));

		// Row 3 has only new line 3 (Add).
		pos.clear();
		model.sbs_push_change_positions(3, &mut pos);
		assert_eq!(pos.len(), 1);
		assert_eq!(pos[0].new_lineno, Some(3));
	}

	#[test]
	fn selected_diff_rows_use_selection_colors_across_columns() {
		let theme = Theme::default_light();
		let model =
			DiffModel::build("main.rs", &sample_diff(), &theme);
		let fg = theme.selection_fg();
		let bg = Some(theme.selection_bg());
		for search in [None, Some(("let", true))] {
			let unified = model
				.render_unified_row(
					2, 80, true, true, 0, &theme, search,
				)
				.unwrap();
			let split = model
				.render_sbs_row(2, 80, true, true, 0, &theme, search)
				.unwrap();
			for line in [unified, split] {
				for span in line.spans {
					if !span.content.trim().is_empty() {
						assert_eq!(span.style.fg, fg);
						assert_eq!(span.style.bg, bg);
					}
				}
			}
		}
	}

	#[test]
	fn renders_sbs_row_to_exact_column_width_with_cjk() {
		let theme = Theme::default();
		let diff = FileDiff {
			hunks: vec![Hunk {
				header_hash: 1,
				lines: vec![
					DiffLine {
						content: "中文测试变量 = 100".into(),
						line_type: DiffLineType::Delete,
						position: DiffLinePosition {
							old_lineno: Some(1),
							new_lineno: None,
						},
					},
					DiffLine {
						content: "中文测试变量 = 200".into(),
						line_type: DiffLineType::Add,
						position: DiffLinePosition {
							old_lineno: None,
							new_lineno: Some(1),
						},
					},
				],
			}],
			lines: 2,
			size_delta: 0,
			sizes: (20, 20),
			untracked: false,
		};
		let model = DiffModel::build("demo.rs", &diff, &theme);
		let line = model
			.render_sbs_row(0, 60, false, false, 0, &theme, None)
			.unwrap();
		let w: usize = line
			.spans
			.iter()
			.map(|s| s.content.as_ref().width())
			.sum();
		assert_eq!(w, 60);
	}

	#[test]
	fn diff_rows_omit_leading_plus_and_minus_signs() {
		let theme = Theme::default();
		let model =
			DiffModel::build("src/main.rs", &sample_diff(), &theme);

		let del_row = model
			.render_unified_row(2, 80, false, false, 0, &theme, None)
			.unwrap();
		let del_text: String = del_row
			.spans
			.iter()
			.map(|s| s.content.as_ref())
			.collect();
		assert!(del_text.starts_with("│2       let x = 1;"));
		assert_eq!(del_text.width(), 80);
		assert!(del_row
			.spans
			.iter()
			.any(|s| s.style.bg == Some(theme.diff_delete_bg())));

		let add_row = model
			.render_unified_row(3, 80, false, false, 0, &theme, None)
			.unwrap();
		let add_text: String = add_row
			.spans
			.iter()
			.map(|s| s.content.as_ref())
			.collect();
		assert!(add_text.starts_with("│  2     let x = 2;"));
		assert_eq!(add_text.width(), 80);
		assert!(add_row
			.spans
			.iter()
			.any(|s| s.style.bg == Some(theme.diff_add_bg())));

		let sbs_row = model
			.render_sbs_row(2, 80, false, false, 0, &theme, None)
			.unwrap();
		let sbs_text: String = sbs_row
			.spans
			.iter()
			.map(|s| s.content.as_ref())
			.collect();
		assert!(sbs_text.starts_with("│2     let x = 1;"));
		assert!(sbs_text.contains("│2     let x = 2;"));
		assert!(!sbs_text.contains('-'));
		assert!(!sbs_text.contains('+'));
		assert_eq!(sbs_text.width(), 80);
	}

	#[test]
	fn odd_offset_cjk_horizontal_scroll_reveals_trailing_chars() {
		let spans = vec![Span::raw("中a文".to_owned())];
		let trimmed = trim_spans_horizontal(spans, 1);
		let text: String =
			trimmed.iter().map(|s| s.content.as_ref()).collect();
		assert_eq!(text, " a文");
		assert_eq!(text.width(), 4);
	}
}
