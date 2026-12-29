use crate::{
	error::Result,
	sync::{
		self, commit_files::OldNew, diff::DiffOptions, CommitId,
		RepoPath,
	},
	AsyncGitNotification, FileDiff,
};
use crossbeam_channel::Sender;
use std::sync::{Arc, Mutex};

///
#[derive(Debug, Hash, Clone, PartialEq, Eq)]
pub enum DiffType {
	/// diff two commits
	Commits(OldNew<CommitId>),
	/// diff in a given commit
	Commit(CommitId),
	/// diff against staged file
	Stage,
	/// diff against file in workdir
	WorkDir,
}

///
#[derive(Debug, Hash, Clone, PartialEq, Eq)]
pub struct DiffParams {
	/// path to the file to diff
	pub path: String,
	/// what kind of diff
	pub diff_type: DiffType,
	/// diff options
	pub options: DiffOptions,
}

#[derive(Clone)]
struct LastResult {
	params: Arc<DiffParams>,
	result: Arc<FileDiff>,
}

#[derive(Default)]
struct DiffState {
	// Each new selection gets a distinct identity, even for A -> B -> A.
	// Polls of the same selection share it so slow diffs cannot starve.
	current: Option<Arc<DiffParams>>,
	result: Option<Arc<FileDiff>>,
	last: Option<LastResult>,
	queued: Option<Arc<DiffParams>>,
	running: bool,
}

/// Computes one diff at a time, retaining only the latest queued request.
pub struct AsyncDiff {
	state: Arc<Mutex<DiffState>>,
	sender: Sender<AsyncGitNotification>,
	repo: RepoPath,
}

impl AsyncDiff {
	///
	pub fn new(
		repo: RepoPath,
		sender: &Sender<AsyncGitNotification>,
	) -> Self {
		Self {
			repo,
			state: Arc::new(Mutex::new(DiffState::default())),
			sender: sender.clone(),
		}
	}

	///
	pub fn last(&self) -> Result<Option<(DiffParams, FileDiff)>> {
		Ok(self.last_arc()?.map(|(p, r)| (p, (*r).clone())))
	}

	/// Zero-copy access to the last completed diff for this selection.
	pub fn last_arc(
		&self,
	) -> Result<Option<(DiffParams, Arc<FileDiff>)>> {
		let state = self.state.lock()?;
		Ok(state.current.as_deref().zip(state.result.as_ref()).map(
			|(params, result)| (params.clone(), Arc::clone(result)),
		))
	}

	/// Discard pending work when the selection no longer shows a diff.
	pub fn cancel(&self) -> Result<()> {
		let mut state = self.state.lock()?;
		state.current = None;
		state.result = None;
		state.queued = None;
		Ok(())
	}

	/// Refresh the current selection, coalescing changes during a running diff.
	pub fn refresh(&self) -> Result<()> {
		self.enqueue(None, Self::get_diff)?;
		Ok(())
	}

	///
	pub fn is_pending(&self) -> bool {
		self.state.lock().is_ok_and(|state| state.running)
	}

	///
	pub fn request(
		&self,
		params: DiffParams,
	) -> Result<Option<FileDiff>> {
		Ok(self.request_arc(params)?.map(|diff| (*diff).clone()))
	}

	/// Zero-copy shared variant of [`Self::request`].
	pub fn request_arc(
		&self,
		params: DiffParams,
	) -> Result<Option<Arc<FileDiff>>> {
		self.enqueue(Some(params), Self::get_diff)
	}

	fn enqueue(
		&self,
		params: Option<DiffParams>,
		mut compute: impl FnMut(&RepoPath, &DiffParams) -> Result<FileDiff>
			+ Send
			+ 'static,
	) -> Result<Option<Arc<FileDiff>>> {
		{
			let mut state = self.state.lock()?;
			if let Some(params) = params {
				if state.current.as_deref() == Some(&params) {
					return Ok(state.result.clone());
				}
				state.current = Some(Arc::new(params));
				state.result = None;
			}
			let Some(current) = &state.current else {
				return Ok(None);
			};
			state.queued = Some(Arc::clone(current));
			if state.running {
				return Ok(None);
			}
			// Reserve the worker before dispatch so intervening requests
			// replace the queued selection instead of spawning more jobs.
			state.running = true;
		}

		let state = Arc::clone(&self.state);
		let sender = self.sender.clone();
		let repo = self.repo.clone();
		rayon_core::spawn(move || {
			if let Err(error) = Self::run_pending(
				&repo,
				&state,
				&sender,
				&mut compute,
			) {
				log::error!("diff worker: {error}");
			}
		});
		Ok(None)
	}

	fn run_pending(
		repo: &RepoPath,
		state: &Mutex<DiffState>,
		sender: &Sender<AsyncGitNotification>,
		compute: &mut impl FnMut(
			&RepoPath,
			&DiffParams,
		) -> Result<FileDiff>,
	) -> Result<()> {
		loop {
			let (params, previous) = {
				let mut state = state.lock()?;
				let Some(params) = state.queued.take() else {
					state.running = false;
					return Ok(());
				};
				(params, state.last.clone())
			};
			// Only this worker writes last. Compare and release large diffs
			// outside the mutex shared with the UI.
			let result = compute(repo, &params).map(|diff| {
				let unchanged = previous.as_ref().filter(|prev| {
					prev.params == params && *prev.result == diff
				});
				// A re-selected file needs a notification even if its
				// cached data is identical: the UI cleared the old view.
				unchanged.map_or_else(
					|| (Arc::new(diff), true),
					|prev| {
						(
							Arc::clone(&prev.result),
							!Arc::ptr_eq(&prev.params, &params),
						)
					},
				)
			});
			let (notify, done) = {
				let mut state = state.lock()?;
				let is_current =
					state.current.as_ref().is_some_and(|current| {
						Arc::ptr_eq(current, &params)
					});
				let mut notify = false;
				match &result {
					Ok((result, changed)) if is_current => {
						state.result = Some(Arc::clone(result));
						state.last = Some(LastResult {
							params,
							result: Arc::clone(result),
						});
						notify = *changed;
					}
					Err(error) => {
						log::error!("get_diff error: {error}");
						notify = is_current;
					}
					_ => (),
				}
				let done = state.queued.is_none();
				if done {
					state.running = false;
				}
				(notify, done)
			};
			if let Err(error) = sender.send(if notify {
				AsyncGitNotification::Diff
			} else {
				AsyncGitNotification::FinishUnchanged
			}) {
				log::error!("send diff: {error}");
			}
			if done {
				return Ok(());
			}
		}
	}

	fn get_diff(
		repo_path: &RepoPath,
		params: &DiffParams,
	) -> Result<FileDiff> {
		match params.diff_type {
			DiffType::Stage => sync::diff::get_diff(
				repo_path,
				&params.path,
				true,
				Some(params.options),
			),
			DiffType::WorkDir => sync::diff::get_diff(
				repo_path,
				&params.path,
				false,
				Some(params.options),
			),
			DiffType::Commit(id) => sync::diff::get_diff_commit(
				repo_path,
				id,
				&params.path,
				Some(params.options),
			),
			DiffType::Commits(ids) => sync::diff::get_diff_commits(
				repo_path,
				ids,
				params.path.clone(),
				Some(params.options),
			),
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crossbeam_channel::unbounded;
	use std::time::Duration;

	fn params(path: &str) -> DiffParams {
		DiffParams {
			path: path.into(),
			diff_type: DiffType::WorkDir,
			options: DiffOptions::default(),
		}
	}

	#[test]
	fn file_switches_only_compute_latest_queued_selection() {
		let (sender, receiver) = unbounded();
		let (started_tx, started_rx) = unbounded();
		let (release_tx, release_rx) = unbounded();
		let diff = AsyncDiff::new(RepoPath::from("."), &sender);
		diff.enqueue(Some(params("first")), move |_, params| {
			started_tx.send(params.path.clone()).unwrap();
			release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
			Ok(FileDiff::default())
		})
		.unwrap();
		assert!(diff.is_pending());
		assert_eq!(
			started_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
			"first"
		);
		for index in 0..100 {
			diff.request(params(&index.to_string())).unwrap();
		}
		diff.request(params("latest")).unwrap();
		release_tx.send(()).unwrap();
		let next =
			started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
		let obsolete_was_discarded = diff.last().unwrap().is_none();
		let still_pending = diff.is_pending();
		release_tx.send(()).unwrap();
		assert_eq!(next, "latest");
		assert!(obsolete_was_discarded);
		assert!(still_pending);
		receiver.recv_timeout(Duration::from_secs(5)).unwrap();
		receiver.recv_timeout(Duration::from_secs(5)).unwrap();
		assert!(!diff.is_pending());
		assert_eq!(diff.last().unwrap().unwrap().0.path, "latest");
		assert!(diff.request(params("latest")).unwrap().is_some());
		assert!(!diff.is_pending());
		assert!(started_rx.try_recv().is_err());
	}

	#[test]
	fn refresh_during_diff_publishes_and_reruns_current_selection() {
		let (sender, receiver) = unbounded();
		let (started_tx, started_rx) = unbounded();
		let (release_tx, release_rx) = unbounded();
		let diff = AsyncDiff::new(RepoPath::from("."), &sender);
		let mut count = 0;
		diff.enqueue(Some(params("file")), move |_, params| {
			started_tx.send(params.path.clone()).unwrap();
			release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
			count += 1;
			Ok(FileDiff {
				lines: count,
				..FileDiff::default()
			})
		})
		.unwrap();
		started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
		// No completed result exists yet. Refresh must still retain this target.
		diff.refresh().unwrap();
		diff.refresh().unwrap();
		release_tx.send(()).unwrap();
		let next =
			started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
		let first = diff.last().unwrap();
		release_tx.send(()).unwrap();
		assert_eq!(next, "file");
		assert_eq!(first.unwrap().1.lines, 1);
		receiver.recv_timeout(Duration::from_secs(5)).unwrap();
		receiver.recv_timeout(Duration::from_secs(5)).unwrap();
		assert_eq!(diff.last().unwrap().unwrap().1.lines, 2);
		assert!(!diff.is_pending());
	}

	#[test]
	fn unchanged_refresh_reuses_shared_result() {
		let (sender, receiver) = unbounded();
		let diff = AsyncDiff::new(RepoPath::from("."), &sender);
		let compute =
			|_: &RepoPath, _: &DiffParams| Ok(FileDiff::default());
		diff.enqueue(Some(params("file")), compute).unwrap();
		assert_eq!(
			receiver.recv_timeout(Duration::from_secs(5)).unwrap(),
			AsyncGitNotification::Diff
		);
		let first = diff.last_arc().unwrap().unwrap().1;
		diff.enqueue(None, compute).unwrap();
		assert_eq!(
			receiver.recv_timeout(Duration::from_secs(5)).unwrap(),
			AsyncGitNotification::FinishUnchanged
		);
		let last = diff.last_arc().unwrap().unwrap().1;
		let current =
			diff.request_arc(params("file")).unwrap().unwrap();
		assert!(Arc::ptr_eq(&first, &last));
		assert!(Arc::ptr_eq(&first, &current));
	}

	#[test]
	fn reselect_discards_old_work_and_notifies_even_if_equal() {
		let (sender, receiver) = unbounded();
		let (started_tx, started_rx) = unbounded();
		let (release_tx, release_rx) = unbounded();
		let diff = AsyncDiff::new(RepoPath::from("."), &sender);
		let timeout = Duration::from_secs(5);
		diff.enqueue(Some(params("a")), |_, _| {
			Ok(FileDiff::default())
		})
		.unwrap();
		assert_eq!(
			receiver.recv_timeout(timeout).unwrap(),
			AsyncGitNotification::Diff
		);
		let initial = diff.last_arc().unwrap().unwrap().1;
		diff.enqueue(None, move |_, params| {
			started_tx.send(params.path.clone()).unwrap();
			let lines = release_rx.recv_timeout(timeout).unwrap();
			Ok(FileDiff {
				lines,
				..FileDiff::default()
			})
		})
		.unwrap();
		assert_eq!(started_rx.recv_timeout(timeout).unwrap(), "a");
		diff.request_arc(params("b")).unwrap();
		diff.request_arc(params("a")).unwrap();
		release_tx.send(1).unwrap();
		assert_eq!(
			receiver.recv_timeout(timeout).unwrap(),
			AsyncGitNotification::FinishUnchanged
		);
		assert_eq!(started_rx.recv_timeout(timeout).unwrap(), "a");
		assert!(diff.request_arc(params("a")).unwrap().is_none());
		assert!(diff.last_arc().unwrap().is_none());
		release_tx.send(0).unwrap();
		assert_eq!(
			receiver.recv_timeout(timeout).unwrap(),
			AsyncGitNotification::Diff
		);
		assert!(Arc::ptr_eq(
			&initial,
			&diff.request_arc(params("a")).unwrap().unwrap()
		));
	}

	#[test]
	fn cancel_invalidates_running_and_queued_requests() {
		let (sender, receiver) = unbounded();
		let (started_tx, started_rx) = unbounded();
		let (release_tx, release_rx) = unbounded();
		let diff = AsyncDiff::new(RepoPath::from("."), &sender);
		let timeout = Duration::from_secs(5);
		diff.enqueue(Some(params("a")), move |_, _| {
			started_tx.send(()).unwrap();
			release_rx.recv_timeout(timeout).unwrap();
			Ok(FileDiff::default())
		})
		.unwrap();
		started_rx.recv_timeout(timeout).unwrap();
		diff.request_arc(params("b")).unwrap();
		diff.cancel().unwrap();
		diff.refresh().unwrap();
		release_tx.send(()).unwrap();
		assert_eq!(
			receiver.recv_timeout(timeout).unwrap(),
			AsyncGitNotification::FinishUnchanged
		);
		assert!(!diff.is_pending());
		assert!(diff.last_arc().unwrap().is_none());
	}

	#[test]
	fn failed_diff_does_not_block_following_request() {
		let (sender, receiver) = unbounded();
		let diff = AsyncDiff::new(RepoPath::from("."), &sender);
		diff.enqueue(Some(params("bad")), |_, _| {
			Err(crate::Error::Generic("test failure".into()))
		})
		.unwrap();
		receiver.recv_timeout(Duration::from_secs(5)).unwrap();
		assert!(!diff.is_pending());
		diff.enqueue(Some(params("good")), |_, _| {
			Ok(FileDiff::default())
		})
		.unwrap();
		receiver.recv_timeout(Duration::from_secs(5)).unwrap();
		assert!(!diff.is_pending());
		assert_eq!(diff.last().unwrap().unwrap().0.path, "good");
	}
}
