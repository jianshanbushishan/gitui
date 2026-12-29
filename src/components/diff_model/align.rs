//! Monotone alignment inside one delete/add run. Work is capped across the file.
use super::UnifiedRow;
use std::ops::Range;

const WINDOW: usize = 12;
const MAX_CELLS: usize = 4096;

// Common ends are particularly useful for edits to literals and identifiers.
// Limit the bytes inspected, including whitespace, on generated lines.
fn score(left: &str, right: &str) -> i32 {
	let (a, b) = (left.as_bytes(), right.as_bytes());
	if a.len().max(b.len()) > 512 {
		return 1;
	}
	let (a, b) = (a.trim_ascii(), b.trim_ascii());
	if a == b {
		return 100;
	}
	if a.eq_ignore_ascii_case(b) {
		return 90;
	}
	let prefix = a.iter().zip(b).take_while(|(x, y)| x == y).count();
	let suffix = a[prefix..]
		.iter()
		.rev()
		.zip(b[prefix..].iter().rev())
		.take_while(|(x, y)| x == y)
		.count();
	let ratio = (prefix + suffix) * 100 / a.len().max(b.len()).max(1);
	if ratio >= 35 {
		i32::try_from(ratio).unwrap_or(100)
	} else if a.len().max(b.len()) <= 4 {
		1
	} else {
		-1
	}
}

pub(super) fn align(
	rows: &[UnifiedRow],
	mut old: Range<usize>,
	mut new: Range<usize>,
	budget: &mut usize,
	mut push: impl FnMut(Option<usize>, Option<usize>),
) {
	let (n, m) = (old.len(), new.len());
	let cells = n.saturating_mul(m);
	if cells > 0
		&& cells <= MAX_CELLS
		&& cells <= *budget
		&& n.abs_diff(m) <= WINDOW
	{
		*budget -= cells;
		let stride = m + 1;
		let mut best = vec![0; (n + 1) * stride];
		let mut choice = vec![0_u8; n * stride];
		for i in (0..n).rev() {
			for j in (0..m).rev() {
				let k = i * stride + j;
				let pair = score(
					&rows[old.start + i].plain,
					&rows[new.start + j].plain,
				) + best[k + stride + 1];
				let del = best[k + stride];
				let add = best[k + 1];
				best[k] = pair.max(del).max(add);
				choice[k] = if pair == best[k] {
					0
				} else if del >= add {
					1
				} else {
					2
				};
			}
		}
		while !old.is_empty() && !new.is_empty() {
			match choice[(n - old.len()) * stride + (m - new.len())] {
				1 => push(old.next(), None),
				2 => push(None, new.next()),
				_ => push(old.next(), new.next()),
			}
		}
	}
	// Long blocks use bounded lookahead for a displaced anchor, then fall
	// back to positional pairing once the per-file work budget is spent.
	while !old.is_empty() && !new.is_empty() {
		if *budget > 0 && old.len() != new.len() {
			let more_new = old.len() < new.len();
			let distance = old
				.len()
				.abs_diff(new.len())
				.min(WINDOW)
				.min(*budget - 1);
			*budget -= distance + 1;
			let mut best = (0, 0);
			for d in 0..=distance {
				let a = old.start + if more_new { 0 } else { d };
				let b = new.start + if more_new { d } else { 0 };
				let value = score(&rows[a].plain, &rows[b].plain);
				if value > best.0 {
					best = (value, d);
				}
			}
			if best.0 >= 60 {
				for _ in 0..best.1 {
					if more_new {
						push(None, new.next());
					} else {
						push(old.next(), None);
					}
				}
			}
		}
		push(old.next(), new.next());
	}
	for i in old {
		push(Some(i), None);
	}
	for i in new {
		push(None, Some(i));
	}
}
