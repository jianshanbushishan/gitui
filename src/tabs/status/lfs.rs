use super::LfsState;
use crate::AsyncAppNotification;
use asyncgit::{
	asyncjob::{AsyncJob, RunParams},
	sync::{lfs, RepoPath},
	StatusPair,
};
use std::{
	collections::HashSet,
	rc::Rc,
	sync::{
		atomic::{AtomicBool, Ordering},
		Arc,
	},
	time::Instant,
};

// A second repository open (and possibly git check-attr process) only
// pays off for larger scans. Never split an ordinary background refresh.
const PRIORITY_THRESHOLD: usize = 128;

impl LfsState {
	pub(super) fn apply_paths(&mut self) -> bool {
		// The scan may have completed before the UI handles its first
		// notification. Prefer a complete result and ignore late progress.
		if let Some(job) = self
			.paths_job
			.take_last()
			.filter(|job| job.generation == self.paths_generation)
		{
			self.paths = Rc::new(job.tracked);
			self.examined_paths = job.examined;
			self.error = job.error;
			self.applied_paths_generation = job.generation;
			return true;
		}
		self.paths_job
			.progress()
			.flatten()
			.is_some_and(|result| self.apply_path(result))
	}

	fn apply_path(&mut self, result: PathResult) -> bool {
		if result.generation != self.paths_generation {
			return false;
		}
		if self.paths_generation == self.applied_paths_generation
			|| !self.examined_paths.insert(result.path.clone())
		{
			return false;
		}
		if result.tracked {
			Rc::make_mut(&mut self.paths).insert(result.path);
		}
		true
	}

	pub(super) fn record_wait(&mut self, path: Option<&str>) {
		let pending = path.filter(|path| {
			self.paths_generation != self.applied_paths_generation
				&& !self.examined_paths.contains(*path)
		});
		if self.waiting.as_ref().map(|(file, _)| file.as_str())
			== pending
		{
			return;
		}
		if let Some((file, start)) = self.waiting.take() {
			log::debug!(
				"Status LFS selection wait: {:?}, resolved={}",
				start.elapsed(),
				path == Some(file.as_str())
					&& self.examined_paths.contains(&file)
			);
		}
		self.waiting =
			pending.map(|file| (file.to_owned(), Instant::now()));
	}
}

#[derive(Clone, PartialEq)]
pub(super) struct PathResult {
	pub generation: u64,
	pub path: String,
	pub tracked: bool,
}

#[derive(Clone)]
pub(super) struct PathsJob {
	pub repo: RepoPath,
	pub status: StatusPair,
	pub generation: u64,
	pub cancelled: Arc<AtomicBool>,
	pub priority: Option<String>,
	pub tracked: HashSet<String>,
	pub examined: HashSet<String>,
	pub error: Option<String>,
}

impl PathsJob {
	fn scan(
		&mut self,
		mut check: impl FnMut(
			&RepoPath,
			&[String],
		)
			-> asyncgit::Result<HashSet<String>>,
		publish: impl FnOnce(PathResult) -> asyncgit::Result<()>,
	) -> asyncgit::Result<()> {
		if self.cancelled.load(Ordering::Relaxed) {
			return Ok(());
		}
		if let Some(path) = self.priority.take().filter(|_| {
			self.status.staged.len() + self.status.workdir.len()
				>= PRIORITY_THRESHOLD
		}) {
			self.tracked =
				check(&self.repo, std::slice::from_ref(&path))?;
			if self.cancelled.load(Ordering::Relaxed) {
				return Ok(());
			}
			self.examined.insert(path.clone());
			publish(PathResult {
				generation: self.generation,
				tracked: self.tracked.contains(&path),
				path,
			})?;
		}
		let mut paths = self
			.status
			.staged
			.iter()
			.chain(self.status.workdir.iter())
			.filter(|item| !self.examined.contains(&item.path))
			.map(|item| item.path.clone())
			.collect::<Vec<_>>();
		paths.sort_unstable();
		paths.dedup();
		if !paths.is_empty()
			&& !self.cancelled.load(Ordering::Relaxed)
		{
			self.tracked.extend(check(&self.repo, &paths)?);
			self.examined.extend(paths);
		}
		Ok(())
	}
}

impl AsyncJob for PathsJob {
	type Notification = AsyncAppNotification;
	type Progress = Option<PathResult>;

	fn run(
		&mut self,
		params: RunParams<Self::Notification, Self::Progress>,
	) -> asyncgit::Result<Self::Notification> {
		if let Err(error) = self.scan(lfs::tracked_paths, |result| {
			params.set_progress(Some(result))?;
			params.send(AsyncAppNotification::LfsStatus)
		}) {
			log::debug!("Could not annotate Git LFS paths: {error}");
			self.error = Some(error.to_string());
		}
		Ok(AsyncAppNotification::LfsStatus)
	}
}

#[derive(Clone)]
pub(super) struct SelectionJob {
	pub repo: RepoPath,
	pub generation: u64,
	pub file: (String, bool),
	pub lines: Vec<String>,
}

impl AsyncJob for SelectionJob {
	type Notification = AsyncAppNotification;
	type Progress = ();

	fn run(
		&mut self,
		_: RunParams<Self::Notification, ()>,
	) -> asyncgit::Result<Self::Notification> {
		let source = if self.file.1 {
			lfs::LfsSource::Index
		} else {
			lfs::LfsSource::Worktree
		};
		self.lines =
			match lfs::file_info(&self.repo, &self.file.0, source) {
				Ok(Some(info)) => {
					crate::tabs::lfs_file_details(&info, source)
				}
				Ok(None) => {
					vec!["LFS path · pointer unavailable".into()]
				}
				Err(error) => vec![format!(
					"Could not read LFS information: {error}"
				)],
			};
		Ok(AsyncAppNotification::LfsSelection)
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use asyncgit::{StatusItem, StatusItemType};
	use std::cell::Cell;

	fn job(count: usize) -> PathsJob {
		let workdir = (0..count)
			.map(|id| StatusItem {
				path: format!("file{id}"),
				status: StatusItemType::Modified,
			})
			.collect::<Vec<_>>();
		PathsJob {
			repo: RepoPath::from("."),
			status: StatusPair {
				staged: [workdir[0].clone()].into(),
				workdir: workdir.into(),
				can_sync: false,
				can_stash: true,
			},
			generation: 7,
			cancelled: Arc::default(),
			priority: Some("file0".into()),
			tracked: HashSet::new(),
			examined: HashSet::new(),
			error: None,
		}
	}

	#[test]
	fn priority_precedes_batch_without_duplicate_checks() {
		let mut job = job(PRIORITY_THRESHOLD);
		let published = Cell::new(false);
		let mut seen = HashSet::new();
		job.scan(
			|_, paths| {
				if published.get() {
					assert_eq!(paths.len(), PRIORITY_THRESHOLD - 1);
				} else {
					assert_eq!(paths, ["file0"]);
				}
				for path in paths {
					assert!(seen.insert(path.clone()));
				}
				Ok([paths[0].clone()].into())
			},
			|result| {
				assert_eq!(result.generation, 7);
				assert_eq!(result.path, "file0");
				assert!(result.tracked);
				published.set(true);
				Ok(())
			},
		)
		.unwrap();
		assert!(published.get());
		assert_eq!(job.examined.len(), PRIORITY_THRESHOLD);
		assert_eq!(job.examined, seen);
		assert!(job.tracked.contains("file0"));
		assert_eq!(job.tracked.len(), 2);
	}

	#[test]
	fn small_or_background_scans_use_one_batch() {
		for (count, priority) in
			[(2, true), (PRIORITY_THRESHOLD, false)]
		{
			let mut job = job(count);
			if !priority {
				job.priority = None;
			}
			let mut batches = 0;
			job.scan(
				|_, paths| {
					batches += 1;
					assert_eq!(paths.len(), count);
					Ok(HashSet::new())
				},
				|_| unreachable!(),
			)
			.unwrap();
			assert_eq!(batches, 1);
			assert_eq!(job.examined.len(), count);
		}
	}

	#[test]
	fn superseded_selection_skips_publication_and_remainder() {
		let mut job = job(PRIORITY_THRESHOLD);
		let cancelled = Arc::clone(&job.cancelled);
		job.scan(
			|_, paths| {
				assert_eq!(paths, ["file0"]);
				cancelled.store(true, Ordering::Relaxed);
				Ok(HashSet::new())
			},
			|_| unreachable!(),
		)
		.unwrap();
		assert!(job.examined.is_empty());
	}

	#[test]
	fn failed_check_never_marks_a_path_as_examined() {
		let mut job = job(PRIORITY_THRESHOLD);
		assert!(job
			.scan(
				|_, _| Err(asyncgit::Error::Generic("failed".into())),
				|_| unreachable!(),
			)
			.is_err());
		assert!(job.examined.is_empty());
	}

	#[test]
	fn only_current_path_in_current_scan_can_release_the_diff() {
		use crate::{app::Environment, tabs::Status};
		let env = Environment::test_env();
		let mut status = Status::new(&env);
		status
			.index_wd
			.set_items(&[StatusItem {
				path: "selected".into(),
				status: StatusItemType::Modified,
			}])
			.unwrap();
		status.lfs.paths_generation = 2;
		status.update_diff().unwrap();
		assert!(status.lfs.waiting.is_some());
		assert!(!status.lfs.apply_path(PathResult {
			generation: 1,
			path: "selected".into(),
			tracked: false,
		}));
		assert!(status.lfs.apply_path(PathResult {
			generation: 2,
			path: "other".into(),
			tracked: true,
		}));
		status.update_diff().unwrap();
		assert!(status.lfs.waiting.is_some());
		assert!(!status.git_diff.is_pending());
		assert!(status.git_diff.last_arc().unwrap().is_none());
		status.lfs.applied_paths_generation = 2;
		status.lfs.error = Some("attribute check failed".into());
		assert!(!status.lfs.apply_path(PathResult {
			generation: 2,
			path: "selected".into(),
			tracked: false,
		}));
		status.update_diff().unwrap();
		assert!(status.lfs.waiting.is_none());
		assert!(status.right_pane == super::super::RightPane::Lfs);
		assert!(!status.git_diff.is_pending());
		assert!(status.git_diff.last_arc().unwrap().is_none());
	}
}
