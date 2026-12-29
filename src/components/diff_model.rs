//! Layout-independent diff snapshot shared by rendering, editing and search.
mod align;
mod decorate;
mod render;
use crate::string_utils::tabs_to_spaces;
use asyncgit::{
	sync::diff::DiffLinePosition, DiffLineType, FileDiff,
};
pub(super) use decorate::ModelSlot;
pub(super) use render::write_lines;
use render::RowDisplay;
use std::{
	ops::Range,
	sync::atomic::{AtomicBool, AtomicU64, Ordering},
};

const MAX_WORD_DIFF_LINE_BYTES: usize = 2048;
const MAX_WORD_DIFF_PAIRS_PER_DIFF: usize = 500;
const MAX_WORD_DIFF_PAIRS_PER_BLOCK: usize = 256;

pub struct UnifiedRow {
	pub hunk_idx: usize,
	pub end_of_hunk: bool,
	pub line_type: DiffLineType,
	pub position: DiffLinePosition,
	pub plain: String,
	pub split: usize,
	display: RowDisplay,
}
pub enum SbsRowKind {
	Header(usize),
	Split {
		left: Option<usize>,
		right: Option<usize>,
	},
}

pub struct SbsRow {
	pub hunk_idx: usize,
	pub end_of_hunk: bool,
	pub kind: SbsRowKind,
	block: usize,
}

impl SbsRow {
	pub const fn cells(&self) -> (Option<usize>, Option<usize>) {
		match self.kind {
			SbsRowKind::Header(u) => (Some(u), Some(u)),
			SbsRowKind::Split { left, right } => (left, right),
		}
	}
	pub fn primary(&self, left_side: bool) -> Option<usize> {
		let (l, r) = self.cells();
		if left_side {
			l.or(r)
		} else {
			r.or(l)
		}
	}
}

// Old and new numbers are monotone individually. A mixed list is not.
#[derive(Default)]
struct Locations {
	old: Vec<(u32, usize)>,
	new: Vec<(u32, usize)>,
}
impl Locations {
	fn closest(&self, target: u32) -> Option<usize> {
		[&self.new, &self.old]
			.into_iter()
			.enumerate()
			.flat_map(|(side, items)| {
				let p = items.partition_point(|&(n, _)| n < target);
				items[p.saturating_sub(1)..(p + 1).min(items.len())]
					.iter()
					.map(move |&(n, i)| (n.abs_diff(target), side, i))
			})
			.min()
			.map(|(_, _, i)| i)
	}
}

#[derive(Default)]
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
	locations: Locations,
	theme_generation: AtomicU64,
}

const LONG_LINE: usize = 4096;

fn prepare_text(line: &asyncgit::DiffLine) -> (String, RowDisplay) {
	let plain = tabs_to_spaces(
		line.content.trim_end_matches(['\r', '\n']).to_owned(),
	);
	let display = RowDisplay::new(&plain);
	(plain, display)
}

// Segmentation of many very long Unicode lines dominates opening generated
// files. Only schedule independent rows when this is already a background
// build. The source order and the pairing budget stay deterministic.
fn prepare_long_rows(
	lines: &[asyncgit::DiffLine],
	cancelled: &AtomicBool,
) -> impl Iterator<Item = (usize, (String, RowDisplay))> {
	let mut pending = Vec::new();
	let mut bytes = 0;
	for (index, line) in lines.iter().enumerate() {
		if line.content.len() >= LONG_LINE && !line.content.is_ascii()
		{
			bytes += line.content.len();
			pending.push((index, None));
		}
	}
	if pending.len() > 1 && bytes > 256 * 1024 {
		rayon_core::scope(|scope| {
			for (index, value) in &mut pending {
				let line = &lines[*index];
				scope.spawn(move |_| {
					if !cancelled.load(Ordering::Relaxed) {
						*value = Some(prepare_text(line));
					}
				});
			}
		});
	}
	pending
		.into_iter()
		.filter_map(|(i, text)| text.map(|pair| (i, pair)))
}

impl DiffModel {
	fn build(
		diff: &FileDiff,
		cancelled: &AtomicBool,
	) -> Option<Self> {
		let mut model = Self {
			unified: Vec::with_capacity(diff.lines),
			sbs: Vec::with_capacity(diff.lines),
			..Self::default()
		};
		let mut budget = 32768;
		for (hunk_idx, hunk) in diff.hunks.iter().enumerate() {
			let base = model.unified.len();
			model.unified_hunk_offsets.push(base);
			model.sbs_hunk_offsets.push(model.sbs.len());
			let split_base = model.sbs.len();
			let mut prepared = None;
			for (i, line) in hunk.lines.iter().enumerate() {
				if i % 128 == 0 && cancelled.load(Ordering::Relaxed) {
					return None;
				}
				let position = line.position;
				let line_type = line.line_type;
				match line_type {
					DiffLineType::Add
						if position.new_lineno.is_some() =>
					{
						model.added += 1;
					}
					DiffLineType::Delete
						if position.old_lineno.is_some() =>
					{
						model.deleted += 1;
					}
					_ => {}
				}
				if let Some(n) = position.old_lineno {
					model.max_lineno = model.max_lineno.max(n);
					if position.new_lineno.is_none() {
						model.locations.old.push((n, base + i));
					}
				}
				if let Some(n) = position.new_lineno {
					model.max_lineno = model.max_lineno.max(n);
					model.locations.new.push((n, base + i));
				}
				// Short lines never need a prepass or a job queue.
				let (plain, display) = if line.content.len()
					< LONG_LINE
				{
					prepare_text(line)
				} else {
					prepared
						.get_or_insert_with(|| {
							prepare_long_rows(&hunk.lines, cancelled)
								.peekable()
						})
						.next_if(|(index, _)| *index == i)
						.map_or_else(
							|| prepare_text(line),
							|(_, pair)| pair,
						)
				};
				model.longest_unified =
					model.longest_unified.max(display.width());
				model.longest_sbs_cell =
					model.longest_sbs_cell.max(display.width());
				model.unified.push(UnifiedRow {
					hunk_idx,
					end_of_hunk: i + 1 == hunk.lines.len(),
					line_type,
					position,
					plain,
					display,
					split: split_base + i,
				});
			}
			model.pair_hunk(base, hunk_idx, &mut budget);
		}
		model.line_num_width = usize::try_from(
			model.max_lineno.checked_ilog10().unwrap_or(0),
		)
		.unwrap_or(0)
			+ 1;
		Some(model)
	}

	fn pair_hunk(
		&mut self,
		mut i: usize,
		hunk_idx: usize,
		budget: &mut usize,
	) {
		let start = self.sbs.len();
		let mut remap = None;
		let end = self.unified.len();
		while i < end {
			let block = i;
			let split = self.sbs.len();
			let mut push = |kind| {
				self.sbs.push(SbsRow {
					hunk_idx,
					end_of_hunk: false,
					kind,
					block,
				});
			};
			match self.unified[i].line_type {
				DiffLineType::Header => {
					push(SbsRowKind::Header(i));
					i += 1;
				}
				DiffLineType::None => {
					push(SbsRowKind::Split {
						left: Some(i),
						right: Some(i),
					});
					i += 1;
				}
				DiffLineType::Delete | DiffLineType::Add => {
					while i < end
						&& self.unified[i].line_type
							== DiffLineType::Delete
					{
						i += 1;
					}
					let mid = i;
					while i < end
						&& self.unified[i].line_type
							== DiffLineType::Add
					{
						i += 1;
					}
					// One-sided runs keep their natural row indices. Only
					// replacements can shift subsequent mappings in this hunk.
					if block < mid && mid < i && remap.is_none() {
						remap = Some(split);
					}
					// libgit2 reports a no-newline diagnostic after the last
					// source line. Never let it pair with editable content.
					let marker = |start: usize, end: usize| {
						(end > start
							&& self.unified[end - 1].position
								== DiffLinePosition::default())
						.then(|| end - 1)
					};
					let left = marker(block, mid);
					let right = marker(mid, i);
					align::align(
						&self.unified,
						block..left.unwrap_or(mid),
						mid..right.unwrap_or(i),
						budget,
						|left, right| {
							push(SbsRowKind::Split { left, right });
						},
					);
					if left.is_some() || right.is_some() {
						push(SbsRowKind::Split { left, right });
					}
				}
			}
		}
		if let Some(first) = remap {
			for (i, row) in self.sbs.iter().enumerate().skip(first) {
				let (l, r) = row.cells();
				for u in l.into_iter().chain(r) {
					self.unified[u].split = i;
				}
			}
		}
		if let Some(last) = self.sbs[start..].last_mut() {
			last.end_of_hunk = true;
		}
	}

	pub fn closest(&self, target: u32) -> Option<usize> {
		self.locations.closest(target)
	}
	pub fn match_column(
		&self,
		source: usize,
		needle: &str,
	) -> Option<usize> {
		let row = self.unified.get(source)?;
		row.display.match_column(&row.plain, needle)
	}
	pub fn change(&self, idx: usize) -> Option<DiffLinePosition> {
		let (l, r) = self.sbs.get(idx)?.cells();
		let old_lineno = l
			.map(|i| &self.unified[i])
			.filter(|r| r.line_type == DiffLineType::Delete)
			.and_then(|r| r.position.old_lineno);
		let new_lineno = r
			.map(|i| &self.unified[i])
			.filter(|r| r.line_type == DiffLineType::Add)
			.and_then(|r| r.position.new_lineno);
		(old_lineno.is_some() || new_lineno.is_some()).then_some(
			DiffLinePosition {
				old_lineno,
				new_lineno,
			},
		)
	}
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
				dp[(i + 1) * stride + j].max(dp[i * stride + (j + 1)])
			};
		}
	}

	let mut old_changed: Vec<Range<usize>> = Vec::new();
	let mut new_changed: Vec<Range<usize>> = Vec::new();
	let (mut i, mut j) = (0_usize, 0_usize);
	let push_merged = |list: &mut Vec<Range<usize>>,
	                   r: Range<usize>| {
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
		} else if dp[(i + 1) * stride + j] >= dp[i * stride + (j + 1)]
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

#[cfg(test)]
mod tests {
	use super::*;
	use crate::ui::style::Theme;
	use asyncgit::{sync::diff::Hunk, DiffLine};
	use unicode_width::UnicodeWidthStr;
	fn build(diff: &FileDiff) -> DiffModel {
		DiffModel::build(diff, &AtomicBool::new(false)).unwrap()
	}

	pub(super) fn sample_diff() -> FileDiff {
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
			..FileDiff::default()
		}
	}

	#[test]
	fn builds_paired_side_by_side_rows_with_exact_positions() {
		let model = build(&sample_diff());

		assert_eq!(model.added, 2);
		assert_eq!(model.deleted, 1);
		assert_eq!(model.max_lineno, 3);
		assert_eq!(model.unified.len(), 5);
		// Header + context + paired (del/add) + unpaired add = 4 rows
		assert_eq!(model.sbs.len(), 4);

		// Row 2 pairs old line 2 (Delete) with new line 2 (Add).
		assert_eq!(
			model.change(2),
			Some(DiffLinePosition {
				old_lineno: Some(2),
				new_lineno: Some(2)
			})
		);
		assert_eq!(
			model.change(3),
			Some(DiffLinePosition {
				old_lineno: None,
				new_lineno: Some(3)
			})
		);
		assert_eq!(model.sbs[2].primary(false), Some(3));
	}

	#[test]
	fn selected_diff_rows_use_selection_colors_across_columns() {
		let theme = Theme::default_light();
		let model = build(&sample_diff());
		let fg = theme.selection_fg();
		let bg = Some(theme.selection_bg());
		for search in [None, Some(("let", true, None))] {
			let unified = model
				.render_unified_row(
					2, 80, true, true, 0, &theme, search,
				)
				.unwrap();
			let split = model
				.render_sbs_row(
					2,
					80,
					(true, true),
					true,
					0,
					&theme,
					search,
				)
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
			..FileDiff::default()
		};
		let model = build(&diff);
		let line = model
			.render_sbs_row(
				0,
				60,
				(false, false),
				false,
				0,
				&theme,
				None,
			)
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
		let model = build(&sample_diff());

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
			.render_sbs_row(
				2,
				80,
				(false, false),
				false,
				0,
				&theme,
				None,
			)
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
	fn one_sided_hunks_keep_offsets_after_compacted_pairs() {
		let mut data = sample_diff();
		for side in [DiffLineType::Add, DiffLineType::Delete] {
			let mut hunk = sample_diff().hunks.remove(0);
			hunk.lines.retain(|line| {
				line.line_type == DiffLineType::Header
					|| line.line_type == side
			});
			data.lines += hunk.lines.len();
			data.hunks.push(hunk);
		}
		let model = build(&data);
		for (index, row) in model.unified.iter().enumerate() {
			let (l, r) = model.sbs[row.split].cells();
			assert!(l == Some(index) || r == Some(index));
		}
	}

	#[test]
	fn parallel_indexing_preserves_order_tabs_and_width() {
		let mut diff = sample_diff();
		for i in [2, 3, 4] {
			diff.hunks[0].lines[i].content =
				format!("{i}\t{}\r\n", "👩‍💻中".repeat(9000)).into();
		}
		let model = build(&diff);
		for i in [2, 3, 4] {
			let line = &model.unified[i];
			assert!(line.plain.starts_with(&format!("{i}  ")));
			assert_eq!(line.display.width(), 36003);
			assert_eq!(
				line.position,
				diff.hunks[0].lines[i].position
			);
		}
		assert_eq!(model.longest_sbs_cell, 36003);
		assert!(
			DiffModel::build(&diff, &AtomicBool::new(true)).is_none()
		);
	}
	#[test]
	fn eof_diagnostic_never_pairs_with_an_added_line() {
		let mut data = sample_diff();
		data.hunks[0].lines.insert(
			3,
			DiffLine {
				content: "No newline".into(),
				line_type: DiffLineType::Delete,
				position: DiffLinePosition::default(),
			},
		);
		data.lines += 1;
		let m = build(&data);
		let marker = m.unified[3].split;
		assert_eq!(m.sbs[marker].cells(), (Some(3), None));
		assert_eq!(m.change(marker), None);
		assert_eq!((m.added, m.deleted), (2, 1));
		assert_eq!(
			m.change(m.unified[4].split).unwrap().old_lineno,
			Some(2)
		);
	}
}
