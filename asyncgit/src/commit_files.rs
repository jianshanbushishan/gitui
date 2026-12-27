use crate::{
	error::Result,
	sync::{self, commit_files::OldNew, CommitId, RepoPath},
	AsyncGitNotification, StatusItem,
};
use crossbeam_channel::Sender;
use std::sync::{
	atomic::{AtomicU64, AtomicUsize, Ordering},
	Arc, Mutex,
};

type ResultType = Arc<[StatusItem]>;
struct Request<R, A>(R, A);

///
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct CommitFilesParams {
	///
	pub id: CommitId,
	///
	pub other: Option<CommitId>,
}

impl From<CommitId> for CommitFilesParams {
	fn from(id: CommitId) -> Self {
		Self { id, other: None }
	}
}

impl From<(CommitId, CommitId)> for CommitFilesParams {
	fn from((id, other): (CommitId, CommitId)) -> Self {
		Self {
			id,
			other: Some(other),
		}
	}
}

impl From<OldNew<CommitId>> for CommitFilesParams {
	fn from(old_new: OldNew<CommitId>) -> Self {
		Self {
			id: old_new.new,
			other: Some(old_new.old),
		}
	}
}

///
pub struct AsyncCommitFiles {
	current:
		Arc<Mutex<Option<Request<CommitFilesParams, ResultType>>>>,
	sender: Sender<AsyncGitNotification>,
	pending: Arc<AtomicUsize>,
	/// Monotonic request generation preventing `A -> B -> A` stale writebacks.
	generation: Arc<AtomicU64>,
	/// The params + generation we want to fetch (may differ from current if pending)
	desired: Arc<Mutex<Option<(u64, CommitFilesParams)>>>,
	repo: RepoPath,
}

impl AsyncCommitFiles {
	///
	pub fn new(
		repo: RepoPath,
		sender: &Sender<AsyncGitNotification>,
	) -> Self {
		Self {
			repo,
			current: Arc::new(Mutex::new(None)),
			sender: sender.clone(),
			pending: Arc::new(AtomicUsize::new(0)),
			generation: Arc::new(AtomicU64::new(0)),
			desired: Arc::new(Mutex::new(None)),
		}
	}

	///
	pub fn current(
		&self,
	) -> Result<Option<(CommitFilesParams, Vec<StatusItem>)>> {
		Ok(self
			.current_arc()?
			.map(|(params, items)| (params, items.to_vec())))
	}

	/// Zero-copy shared access to the latest fetched commit files.
	pub fn current_arc(
		&self,
	) -> Result<Option<(CommitFilesParams, Arc<[StatusItem]>)>> {
		let c = self.current.lock()?;

		c.as_ref()
			.map_or(Ok(None), |c| Ok(Some((c.0, Arc::clone(&c.1)))))
	}

	///
	pub fn is_pending(&self) -> bool {
		self.pending.load(Ordering::Acquire) > 0
	}

	///
	pub fn fetch(&self, params: CommitFilesParams) -> Result<()> {
		log::trace!("request: {params:?}");

		let gen = self.generation.fetch_add(1, Ordering::AcqRel) + 1;

		// Check if we already have this data AND bump generation so any
		// in-flight worker for a different commit `B` cannot overwrite `A`.
		{
			let current = self.current.lock()?;
			let mut desired = self.desired.lock()?;
			if current.as_ref().is_some_and(|c| c.0 == params) {
				*desired = None;
				return Ok(());
			}
			*desired = Some((gen, params));
		}

		// Atomically claim the single worker slot so concurrent fetches
		// cannot spawn duplicate workers.
		if self
			.pending
			.compare_exchange(
				0,
				1,
				Ordering::AcqRel,
				Ordering::Acquire,
			)
			.is_err()
		{
			return Ok(());
		}

		let arc_current = Arc::clone(&self.current);
		let sender = self.sender.clone();
		let arc_pending = Arc::clone(&self.pending);
		let arc_desired = Arc::clone(&self.desired);
		let arc_gen = Arc::clone(&self.generation);
		let repo = self.repo.clone();

		rayon_core::spawn(move || loop {
			let next_params = arc_desired
				.lock()
				.ok()
				.and_then(|mut desired| desired.take());

			let Some((target_gen, target)) = next_params else {
				arc_pending.store(0, Ordering::Release);
				let has_more =
					arc_desired.lock().is_ok_and(|d| d.is_some());
				if has_more
					&& arc_pending
						.compare_exchange(
							0,
							1,
							Ordering::AcqRel,
							Ordering::Acquire,
						)
						.is_ok()
				{
					continue;
				}
				return;
			};

			if arc_gen.load(Ordering::Acquire) != target_gen {
				continue;
			}

			let already_loaded = arc_current
				.lock()
				.is_ok_and(|c| c.as_ref().is_some_and(|r| r.0 == target));
			if already_loaded {
				continue;
			}

			let published = match Self::fetch_helper(
				&repo,
				target,
				target_gen,
				&arc_gen,
				&arc_current,
			) {
				Ok(published) => published,
				Err(error) => {
					log::error!("get_commit_files error: {error}");
					true
				}
			};
			let has_newer =
				arc_desired.lock().is_ok_and(|d| d.is_some());
			if !has_newer {
				arc_pending.store(0, Ordering::Release);
				if published {
					let _ = sender
						.send(AsyncGitNotification::CommitFiles);
				}
				let raced =
					arc_desired.lock().is_ok_and(|d| d.is_some());
				if raced
					&& arc_pending
						.compare_exchange(
							0,
							1,
							Ordering::AcqRel,
							Ordering::Acquire,
						)
						.is_ok()
				{
					continue;
				}
				return;
			}
		});

		Ok(())
	}

	fn fetch_helper(
		repo_path: &RepoPath,
		params: CommitFilesParams,
		target_gen: u64,
		arc_gen: &AtomicU64,
		arc_current: &Arc<
			Mutex<Option<Request<CommitFilesParams, ResultType>>>,
		>,
	) -> Result<bool> {
		let res: Arc<[StatusItem]> = sync::get_commit_files(
			repo_path,
			params.id,
			params.other,
		)?
		.into();

		log::trace!("get_commit_files: {:?} ({})", params, res.len());

		let mut current = arc_current.lock()?;
		if arc_gen.load(Ordering::Acquire) != target_gen {
			return Ok(false);
		}
		*current = Some(Request(params, res));
		Ok(true)
	}
}
