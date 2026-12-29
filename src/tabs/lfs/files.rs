use super::{lfs, LfsFileFilter};
use std::collections::HashMap;

/// Row numbers always refer to the same immutable overview. Build the
/// path and rule indexes on the scan worker before publishing it.
#[derive(Clone)]
pub(super) struct IndexedOverview {
	pub data: lfs::LfsOverview,
	pub pending_count: usize,
	pub pending_bytes: u64,
	by_path: Vec<usize>,
	folded: Vec<String>,
	samples: HashMap<String, Vec<usize>>,
	filter: LfsFileFilter,
	query: String,
	pub rows: Vec<usize>,
}

impl From<lfs::LfsOverview> for IndexedOverview {
	fn from(data: lfs::LfsOverview) -> Self {
		let rows: Vec<_> = (0..data.files.len()).collect();
		let mut by_path = rows.clone();
		by_path
			.sort_unstable_by_key(|&i| data.files[i].path.as_str());
		let mut pending_count = 0;
		let mut pending_bytes = 0_u64;
		let mut folded = Vec::with_capacity(rows.len());
		let mut samples = HashMap::<String, Vec<usize>>::new();
		for (i, file) in data.files.iter().enumerate() {
			folded.push(file.path.to_lowercase());
			if file.status == lfs::LfsWorktreeStatus::Pointer {
				pending_count += 1;
				pending_bytes =
					pending_bytes.saturating_add(file.size);
			}
			if let Some(rule) = &file.matched_rule {
				if let Some(indices) = samples.get_mut(rule) {
					if indices.len() < 10 {
						indices.push(i);
					}
				} else {
					samples.insert(rule.clone(), vec![i]);
				}
			}
		}
		Self {
			data,
			pending_count,
			pending_bytes,
			by_path,
			folded,
			samples,
			filter: LfsFileFilter::All,
			query: String::new(),
			rows,
		}
	}
}

impl IndexedOverview {
	pub fn filter(&mut self, filter: LfsFileFilter, text: &str) {
		let query = text.trim().to_lowercase();
		if self.filter == filter && self.query == query {
			return;
		}
		// Extending a search can only remove matches. Backspacing or
		// changing status must also consider previously hidden rows.
		if self.filter != filter || !query.starts_with(&self.query) {
			self.rows.clear();
			self.rows.extend(0..self.data.files.len());
		}
		self.rows.retain(|&i| {
			let status = self.data.files[i].status;
			let matches = match filter {
				LfsFileFilter::All => true,
				LfsFileFilter::Pointer => {
					status == lfs::LfsWorktreeStatus::Pointer
				}
				LfsFileFilter::Cached => {
					status == lfs::LfsWorktreeStatus::CachedPointer
				}
				LfsFileFilter::Ready => {
					status == lfs::LfsWorktreeStatus::Ready
				}
			};
			matches
				&& (query.is_empty()
					|| self.folded[i].contains(&query))
		});
		self.filter = filter;
		self.query = query;
	}

	pub fn file(&self, row: usize) -> Option<&lfs::LfsTrackedFile> {
		self.rows.get(row).map(|&i| &self.data.files[i])
	}

	pub fn find_path(&self, path: &str) -> Option<usize> {
		self.by_path
			.binary_search_by(|&i| {
				self.data.files[i].path.as_str().cmp(path)
			})
			.ok()
			.map(|i| self.by_path[i])
	}

	pub fn rule_samples(
		&self,
		rule: &str,
	) -> impl Iterator<Item = &lfs::LfsTrackedFile> {
		self.samples
			.get(rule)
			.into_iter()
			.flatten()
			.map(|&i| &self.data.files[i])
	}
}
