use crate::{i18n::tr, AsyncAppNotification};
use asyncgit::{
	asyncjob::{AsyncJob, AsyncSingleJob, RunParams},
	sync::{get_commits_info, CommitId, CommitInfo, RepoPath},
};
use chrono::{DateTime, Duration, Local, Utc};
use crossbeam_channel::Sender;
use indexmap::IndexSet;
use std::{
	borrow::Cow, collections::HashMap, ops::Range, rc::Rc,
	slice::Iter,
};

#[cfg(feature = "ghemoji")]
use super::emoji::emojifi_string;
use super::string_width_align;

pub const AUTHOR_WIDTH: usize = 18;

type BoxStr = Box<str>;

#[derive(Clone)]
pub struct LogEntry {
	time: Option<DateTime<Local>>,
	pub date_str: BoxStr,
	pub author: BoxStr,
	pub author_aligned: BoxStr,
	pub msg: BoxStr,
	pub hash_short: BoxStr,
	pub id: CommitId,
	pub highlighted: bool,
}

impl From<CommitInfo> for LogEntry {
	fn from(c: CommitInfo) -> Self {
		let hash_short = c.id.get_short_string().into();

		let time = {
			let date = DateTime::from_timestamp(c.time, 0)
				.map(|d| d.naive_utc());
			if date.is_none() {
				log::error!("error reading commit date: {hash_short} - timestamp: {}",c.time);
			}
			DateTime::<Local>::from(
				DateTime::<Utc>::from_naive_utc_and_offset(
					date.unwrap_or_default(),
					Utc,
				),
			)
		};

		let date_str = time.format("%Y-%m-%d").to_string().into();
		let author = c.author;
		let author_aligned =
			string_width_align(&author, AUTHOR_WIDTH).into();
		let msg = c.message;

		// Replace markdown emojis with Unicode equivalent
		#[cfg(feature = "ghemoji")]
		let msg = emojifi_string(msg);

		Self {
			author: author.into(),
			author_aligned,
			msg: msg.into(),
			time: Some(time),
			date_str,
			hash_short,
			id: c.id,
			highlighted: false,
		}
	}
}

impl LogEntry {
	// The ID is already known. Selection, marks and diff requests can
	// use it immediately while the author, timestamp and summary load.
	fn pending(id: CommitId) -> Self {
		Self {
			id,
			hash_short: id.get_short_string().into(),
			time: None,
			date_str: BoxStr::default(),
			author: BoxStr::default(),
			author_aligned: BoxStr::default(),
			msg: "…".into(),
			highlighted: false,
		}
	}

	pub fn time_to_string(
		&self,
		now: DateTime<Local>,
	) -> Cow<'_, str> {
		let Some(time) = self.time else {
			return Cow::Borrowed("");
		};
		let delta = now - time;
		if delta < Duration::try_minutes(30).unwrap_or_default() {
			let delta_str = if delta
				< Duration::try_minutes(1).unwrap_or_default()
			{
				"<1m ago".to_string()
			} else {
				format!("{:0>2}m ago", delta.num_minutes())
			};
			Cow::Owned(format!("{delta_str: <10}"))
		} else if time.date_naive() == now.date_naive() {
			Cow::Owned(time.format("%T  ").to_string())
		} else {
			Cow::Borrowed(&self.date_str)
		}
	}
}

#[derive(Clone)]
struct LoadRows {
	repo: RepoPath,
	generation: u64,
	ids: Vec<CommitId>,
	width: usize,
	result: Result<Vec<LogEntry>, String>,
}

impl AsyncJob for LoadRows {
	type Notification = AsyncAppNotification;
	type Progress = ();

	fn run(
		&mut self,
		_: RunParams<Self::Notification, ()>,
	) -> asyncgit::Result<Self::Notification> {
		self.result =
			get_commits_info(&self.repo, &self.ids, self.width)
				.map(|info| {
					info.into_iter().map(LogEntry::from).collect()
				})
				.map_err(|err| err.to_string());
		Ok(AsyncAppNotification::CommitRows)
	}
}

pub struct ItemBatch {
	index_offset: usize,
	items: Vec<LogEntry>,
	highlighting: bool,
	loader: AsyncSingleJob<LoadRows>,
	generation: u64,
	loading: bool,
}

#[cfg(test)]
impl Default for ItemBatch {
	fn default() -> Self {
		Self::new(crossbeam_channel::unbounded().0)
	}
}

impl ItemBatch {
	pub fn new(sender: Sender<AsyncAppNotification>) -> Self {
		Self {
			index_offset: 0,
			items: Vec::new(),
			highlighting: false,
			loader: AsyncSingleJob::new(sender),
			generation: 0,
			loading: false,
		}
	}

	const fn last_idx(&self) -> usize {
		self.index_offset() + self.items.len()
	}

	///
	pub const fn index_offset(&self) -> usize {
		self.index_offset
	}

	///
	pub const fn highlighting(&self) -> bool {
		self.highlighting
	}

	/// shortcut to get an `Iter` of our internal items
	pub fn iter(&self) -> Iter<'_, LogEntry> {
		self.items.iter()
	}

	/// clear current list of items
	pub fn clear(&mut self) {
		self.loader.cancel();
		self.loading = false;
		self.items.clear();
		self.index_offset = 0;
		self.highlighting = false;
	}

	pub const fn loading(&self) -> bool {
		self.loading
	}

	/// Install IDs immediately, reusing formatted rows shared with the
	/// previous window. Only missing metadata needs a repository read.
	pub fn request(
		&mut self,
		repo: &RepoPath,
		start: usize,
		ids: &[CommitId],
		width: usize,
		highlights: Option<&Rc<IndexSet<CommitId>>>,
	) {
		let mut ready: HashMap<_, _> = self
			.items
			.drain(..)
			.filter(|entry| entry.time.is_some())
			.map(|entry| (entry.id, entry))
			.collect();
		let mut missing = Vec::new();
		self.items.extend(ids.iter().map(|&id| {
			ready.remove(&id).unwrap_or_else(|| {
				missing.push(id);
				LogEntry::pending(id)
			})
		}));
		self.index_offset = start;
		self.set_highlights(highlights);
		self.generation = self.generation.wrapping_add(1);
		self.loading = !missing.is_empty();
		if self.loading {
			self.loader.spawn_io(LoadRows {
				repo: repo.clone(),
				generation: self.generation,
				ids: missing,
				width,
				result: Ok(Vec::new()),
			});
		} else {
			self.loader.cancel();
		}
	}

	pub fn finish_loading(&mut self, repo: &RepoPath) {
		let Some(job) = self.loader.take_last() else {
			return;
		};
		if !self.loading || self.generation != job.generation {
			return;
		}
		if job.repo != *repo {
			self.clear();
			return;
		}
		self.loading = false;
		let pending =
			self.items.iter_mut().filter(|e| e.time.is_none());
		match job.result {
			Ok(rows) => {
				for (entry, mut row) in pending.zip(rows) {
					debug_assert_eq!(entry.id, row.id);
					row.highlighted = entry.highlighted;
					*entry = row;
				}
			}
			Err(error) => {
				log::warn!("Cannot read commit rows: {error}");
				for entry in pending {
					entry.msg = tr(
						"Commit details unavailable",
						"无法读取提交详情",
					)
					.into();
				}
			}
		}
	}

	#[cfg(test)]
	pub fn set_items(
		&mut self,
		start_index: usize,
		commits: Vec<CommitInfo>,
		highlighted: Option<&Rc<IndexSet<CommitId>>>,
	) {
		self.clear();

		if !commits.is_empty() {
			self.items
				.extend(commits.into_iter().map(LogEntry::from));
			self.index_offset = start_index;
			self.set_highlights(highlighted);
		}
	}

	pub fn set_highlights(
		&mut self,
		highlighted: Option<&Rc<IndexSet<CommitId>>>,
	) {
		self.highlighting = highlighted.is_some();
		for entry in &mut self.items {
			entry.highlighted = highlighted
				.is_some_and(|ids| ids.contains(&entry.id));
		}
	}

	/// Keep a full screen on either side of the selection. Fetch extra
	/// rows on a miss so moving one row rarely needs another Git read.
	pub fn missing_range(
		&self,
		selection: usize,
		height: usize,
		total: usize,
	) -> Option<Range<usize>> {
		if selection >= total {
			return None;
		}
		let page = height.max(32);
		if selection.saturating_sub(page) >= self.index_offset()
			&& selection.saturating_add(page).min(total)
				<= self.last_idx()
		{
			return None;
		}
		let start = selection.saturating_sub(2 * page);
		Some(start..start.saturating_add(4 * page).min(total))
	}
}

impl<'a> IntoIterator for &'a ItemBatch {
	type IntoIter = std::slice::Iter<
		'a,
		crate::components::utils::logitems::LogEntry,
	>;
	type Item = &'a crate::components::utils::logitems::LogEntry;
	fn into_iter(self) -> Self::IntoIter {
		self.iter()
	}
}

#[cfg(test)]
mod batch_tests {
	use super::*;

	#[test]
	fn cleared_history_ignores_a_late_completion() {
		let (dir, repo) = git2_testing::repo_init();
		let path = dir.path().to_path_buf().into();
		let head =
			repo.head().unwrap().peel_to_commit().unwrap().id();
		let (sender, receiver) = crossbeam_channel::unbounded();
		let mut rows = ItemBatch::new(sender);
		rows.request(&path, 0, &[head.into()], 100, None);
		let event = receiver
			.recv_timeout(std::time::Duration::from_secs(10))
			.unwrap();
		assert_eq!(event, AsyncAppNotification::CommitRows);
		rows.clear();
		rows.finish_loading(&path);
		assert!(!rows.loading());
		assert_eq!(rows.iter().len(), 0);
	}
}

#[cfg(test)]
#[cfg(feature = "ghemoji")]
mod tests {
	use super::*;

	fn test_conversion(s: &str) -> String {
		emojifi_string(s.into())
	}

	#[test]
	fn test_emojifi_string_conversion_cases() {
		assert_eq!(
			&test_conversion("It's :hammer: time!"),
			"It's 🔨 time!"
		);
		assert_eq!(
			&test_conversion(":red_circle::orange_circle::yellow_circle::green_circle::large_blue_circle::purple_circle:"),
			"🔴🟠🟡🟢🔵🟣"
		);
		assert_eq!(
			&test_conversion("It's raining :cat:s and :dog:s"),
			"It's raining 🐱s and 🐶s"
		);
		assert_eq!(&test_conversion(":crab: rules!"), "🦀 rules!");
	}

	#[test]
	fn test_emojifi_string_no_conversion_cases() {
		assert_eq!(&test_conversion("123"), "123");
		assert_eq!(
			&test_conversion("This :should_not_convert:"),
			"This :should_not_convert:"
		);
		assert_eq!(&test_conversion(":gopher:"), ":gopher:");
	}
}
