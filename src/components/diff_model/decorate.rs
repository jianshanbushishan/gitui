use super::{
	word_diff_ranges_with_scratch, DiffModel, FileDiff, SbsRowKind,
	MAX_WORD_DIFF_PAIRS_PER_BLOCK, MAX_WORD_DIFF_PAIRS_PER_DIFF,
};
use crate::{
	ui::{resolve_syntax_theme, style::SharedTheme, DiffParser},
	AsyncAppNotification,
};
use crossbeam_channel::Sender;
use std::{
	cell::Cell,
	collections::{HashMap, HashSet},
	ops::Range,
	path::Path,
	sync::{
		atomic::{AtomicBool, Ordering},
		Arc, Mutex, OnceLock, Weak,
	},
};
use syntect::highlighting::Highlighter;

const MAX_PARSE_ROWS: usize = 4000;
const SYNC_BYTES: usize = 256 * 1024;
const SYNC_LINES: usize = 4096;

#[derive(Default)]
struct Snapshot {
	model: OnceLock<Arc<DiffModel>>,
	cancelled: AtomicBool,
	pending: Mutex<Option<Request>>,
}

struct Request {
	rows: Vec<usize>,
	path: String,
	syntax: String,
	generation: u64,
}

/// Each request publishes to a private slot. Even A -> B -> A cannot
/// publish results from the first A into the active component.
pub struct ModelSlot {
	slot: Arc<Snapshot>,
	sender: Sender<AsyncAppNotification>,
	viewport: Cell<Option<(usize, usize, bool)>>,
}

// Keep Oniguruma's thread-affine state on one lazily started thread.
// Rapid switches during cold syntax initialization must not start more
// parsers or retain a queue of obsolete diff snapshots.
type PaintJob = (Weak<Snapshot>, Sender<AsyncAppNotification>);
static PAINTER: OnceLock<Sender<Option<PaintJob>>> = OnceLock::new();

fn start_painter() -> Sender<Option<PaintJob>> {
	let (tx, rx) = crossbeam_channel::unbounded::<Option<PaintJob>>();
	std::thread::spawn(move || {
		// At most one entry per active view (status, comparison or history).
		let mut workers: Vec<(Weak<Snapshot>, Worker)> = Vec::new();
		for job in rx {
			workers.retain(|(key, _)| {
				key.upgrade().is_some_and(|s| {
					!s.cancelled.load(Ordering::Acquire)
				})
			});
			let Some((key, sender)) = job else {
				continue;
			};
			let Some(slot) = key.upgrade() else {
				continue;
			};
			if slot.cancelled.load(Ordering::Acquire) {
				continue;
			}
			if let Some((_, worker)) =
				workers.iter_mut().find(|(id, _)| id.ptr_eq(&key))
			{
				slot.process(&sender, worker);
			} else {
				let mut worker = Worker::default();
				slot.process(&sender, &mut worker);
				workers.push((key, worker));
			}
		}
	});
	tx
}

impl ModelSlot {
	pub fn new(sender: Sender<AsyncAppNotification>) -> Self {
		Self {
			slot: Arc::default(),
			sender,
			viewport: Cell::new(None),
		}
	}
	pub fn as_ref(&self) -> Option<&DiffModel> {
		self.slot.model.get().map(AsRef::as_ref)
	}
	pub fn shared(&self) -> Option<Arc<DiffModel>> {
		self.slot.model.get().cloned()
	}
	fn release_parser(&self) {
		self.slot.cancelled.store(true, Ordering::Release);
		if self.viewport.take().is_some() {
			if let Some(painter) = PAINTER.get() {
				let _ = painter.send(None);
			}
		}
	}
	pub fn clear(&mut self) {
		self.release_parser();
		let old = std::mem::take(&mut self.slot);
		if old
			.model
			.get()
			.is_some_and(|m| m.unified.len() > SYNC_LINES)
		{
			rayon_core::spawn(move || drop(old));
		}
	}
	pub fn load(&mut self, diff: Arc<FileDiff>) {
		self.clear();
		let asynchronous = diff.lines > SYNC_LINES
			|| diff
				.hunks
				.iter()
				.flat_map(|h| &h.lines)
				.map(|l| l.content.len())
				.sum::<usize>()
				> SYNC_BYTES;
		let slot = self.slot.clone();
		let sender = self.sender.clone();
		let build = move || {
			if let Some(model) =
				DiffModel::build(&diff, &slot.cancelled)
			{
				if !slot.cancelled.load(Ordering::Acquire) {
					let _ = slot.model.set(Arc::new(model));
					if asynchronous {
						let _ = sender
							.send(AsyncAppNotification::DiffReady);
					}
				}
			}
		};
		if asynchronous {
			rayon_core::spawn(build);
		} else {
			build();
		}
	}
	pub fn retheme(&self) {
		if let Some(m) = self.as_ref() {
			m.theme_generation.fetch_add(1, Ordering::AcqRel);
		}
		self.viewport.set(None);
	}
	pub fn decorate(
		&self,
		path: &str,
		theme: &SharedTheme,
		visible: Range<usize>,
		sbs: bool,
	) {
		if visible.is_empty()
			|| self.viewport.replace(Some((
				visible.start,
				visible.end,
				sbs,
			))) == Some((visible.start, visible.end, sbs))
		{
			return;
		}
		let Some(model) = self.as_ref() else {
			return;
		};
		let len = if sbs {
			model.sbs.len()
		} else {
			model.unified.len()
		};
		let height = visible.len();
		let ranges = [
			visible.clone(),
			visible.end..len.min(visible.end + height),
			visible.start.saturating_sub(height)..visible.start,
		];
		let rows = ranges
			.into_iter()
			.flatten()
			.map(|i| if sbs { i } else { model.unified[i].split })
			.collect();
		let request = Request {
			path: path.to_owned(),
			syntax: theme.get_syntax(),
			generation: model
				.theme_generation
				.load(Ordering::Acquire),
			rows,
		};
		// A queued request can always be superseded. At most one worker
		// owns the parser checkpoints, and the UI never locks them.
		let mut pending = self
			.slot
			.pending
			.lock()
			.unwrap_or_else(std::sync::PoisonError::into_inner);
		if pending.replace(request).is_some() {
			return;
		}
		drop(pending);
		let _ = PAINTER.get_or_init(start_painter).send(Some((
			Arc::downgrade(&self.slot),
			self.sender.clone(),
		)));
	}
}
impl Drop for ModelSlot {
	fn drop(&mut self) {
		self.release_parser();
	}
}

impl Snapshot {
	fn process(
		&self,
		sender: &Sender<AsyncAppNotification>,
		worker: &mut Worker,
	) {
		let request = self
			.pending
			.lock()
			.unwrap_or_else(std::sync::PoisonError::into_inner)
			.take();
		let (Some(model), Some(req)) = (self.model.get(), request)
		else {
			return;
		};
		let stale = || {
			self.cancelled.load(Ordering::Acquire)
				|| model.theme_generation.load(Ordering::Acquire)
					!= req.generation
		};
		if stale() {
			return;
		}
		let mut changed = false;
		for &i in &req.rows {
			if stale() {
				return;
			}
			changed |= worker.words(model, i);
		}
		if changed {
			let _ = sender.send(AsyncAppNotification::DiffReady);
		}
		if worker.generation != req.generation {
			worker.cursors.clear();
			worker.parsed = 0;
			worker.generation = req.generation;
		}
		if worker.parsed >= MAX_PARSE_ROWS {
			return;
		}
		let theme = resolve_syntax_theme(&req.syntax);
		let highlighter = Highlighter::new(&theme);
		let mut batch = 0;

		for &i in &req.rows {
			let hunk = model.sbs[i].hunk_idx;
			let cursor =
				worker.cursors.entry(hunk).or_insert_with(|| {
					Cursor {
						next: model.sbs_hunk_offsets[hunk],
						..Cursor::default()
					}
				});
			// Restore the parser by walking unparsed source lines in
			// bounded batches. A newer viewport can preempt this work.
			if i.saturating_sub(cursor.next)
				>= MAX_PARSE_ROWS - worker.parsed
			{
				continue;
			}
			while cursor.next <= i {
				if stale() {
					return;
				}
				if batch >= 24 {
					if cursor.next > i.saturating_sub(24) {
						let _ = sender
							.send(AsyncAppNotification::DiffReady);
					}
					batch = 0;
					if self.pending.lock().is_ok_and(|p| p.is_some())
					{
						return;
					}
				}
				cursor.advance(model, &req, &highlighter);
				batch += 1;
				worker.parsed += 1;
				if worker.parsed >= MAX_PARSE_ROWS {
					break;
				}
			}
			if worker.parsed >= MAX_PARSE_ROWS {
				break;
			}
		}

		if batch != 0 {
			let _ = sender.send(AsyncAppNotification::DiffReady);
		}
	}
}

#[derive(Default)]
struct Worker {
	generation: u64,
	parsed: usize,
	cursors: HashMap<usize, Cursor>,
	pairs: HashSet<usize>,
	per_block: HashMap<usize, usize>,
	scratch: Vec<u16>,
}
impl Worker {
	fn words(&mut self, m: &DiffModel, i: usize) -> bool {
		let row = &m.sbs[i];
		let (Some(l), Some(r)) = row.cells() else {
			return false;
		};
		if l == r
			|| self.pairs.len() >= MAX_WORD_DIFF_PAIRS_PER_DIFF
			|| self.pairs.contains(&i)
		{
			return false;
		}
		let count = self.per_block.entry(row.block).or_default();
		if *count >= MAX_WORD_DIFF_PAIRS_PER_BLOCK {
			return false;
		}
		*count += 1;
		self.pairs.insert(i);
		let (old, new) = (&m.unified[l], &m.unified[r]);
		let (old_ranges, new_ranges) = word_diff_ranges_with_scratch(
			&old.plain,
			&new.plain,
			&mut self.scratch,
		);
		old.display.set_words(old_ranges);
		new.display.set_words(new_ranges);
		true
	}
}

#[derive(Default)]
struct Cursor {
	next: usize,
	sides: [Option<DiffParser>; 2],
}
impl Cursor {
	fn advance(
		&mut self,
		m: &DiffModel,
		req: &Request,
		highlighter: &Highlighter<'_>,
	) {
		let row = &m.sbs[self.next];
		self.next += 1;
		let SbsRowKind::Split { left, right } = row.kind else {
			return;
		};
		for (side, index) in [left, right].into_iter().enumerate() {
			let Some(index) = index else {
				continue;
			};
			let source = &m.unified[index];
			if source.position
				== asyncgit::sync::diff::DiffLinePosition::default()
			{
				continue;
			}
			let parser = self.sides[side].get_or_insert_with(|| {
				DiffParser::new(
					Path::new(&req.path),
					&source.plain,
					highlighter,
				)
			});
			let tokens = parser.line(&source.plain, highlighter);
			if side == 0 && left == right {
				source.display.store_syntax(
					req.generation,
					tokens,
					true,
				);
			} else {
				source.display.set_syntax(req.generation, tokens);
			}
		}
	}
}
