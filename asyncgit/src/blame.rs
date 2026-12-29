use crate::{
	error::Result,
	hash,
	sync::{self, CommitId, FileBlame, RepoPath},
	AsyncGitNotification,
};
use crossbeam_channel::Sender;
use std::{
	hash::Hash,
	sync::{
		atomic::{AtomicU64, AtomicUsize, Ordering},
		Arc, Mutex,
	},
};

///
#[derive(Hash, Clone, PartialEq, Eq)]
pub struct BlameParams {
	/// path to the file to blame
	pub file_path: String,
	/// blame at a specific revision
	pub commit_id: Option<CommitId>,
}

#[derive(Default, Clone)]
struct LastResult<P, R> {
	params: P,
	result: R,
}

struct BlameState {
	current_hash: u64,
	current_result: Option<Arc<FileBlame>>,
	last: Option<LastResult<BlameParams, Arc<FileBlame>>>,
	desired: Option<(u64, u64, BlameParams)>,
}

///
pub struct AsyncBlame {
	state: Arc<Mutex<BlameState>>,
	sender: Sender<AsyncGitNotification>,
	pending: Arc<AtomicUsize>,
	generation: Arc<AtomicU64>,
	repo: RepoPath,
}

impl AsyncBlame {
	///
	pub fn new(
		repo: RepoPath,
		sender: &Sender<AsyncGitNotification>,
	) -> Self {
		Self {
			repo,
			state: Arc::new(Mutex::new(BlameState {
				current_hash: 0,
				current_result: None,
				last: None,
				desired: None,
			})),
			sender: sender.clone(),
			pending: Arc::new(AtomicUsize::new(0)),
			generation: Arc::new(AtomicU64::new(0)),
		}
	}

	///
	pub fn last(&self) -> Result<Option<(BlameParams, FileBlame)>> {
		Ok(self
			.last_arc()?
			.map(|(params, file)| (params, (*file).clone())))
	}

	/// Share the completed blame without copying every hunk and source line.
	pub fn last_arc(
		&self,
	) -> Result<Option<(BlameParams, Arc<FileBlame>)>> {
		let state = self.state.lock()?;
		Ok(state.last.as_ref().map(|last| {
			(last.params.clone(), Arc::clone(&last.result))
		}))
	}

	///
	pub fn refresh(&self) -> Result<()> {
		if let Ok(Some(param)) = self.get_last_param() {
			if self.is_pending() {
				let mut state = self.state.lock()?;
				state.current_result = None;
			} else {
				self.clear_current()?;
				self.request_arc(param)?;
			}
		}
		Ok(())
	}

	///
	pub fn is_pending(&self) -> bool {
		self.pending.load(Ordering::Acquire) > 0
	}

	///
	pub fn request(
		&self,
		params: BlameParams,
	) -> Result<Option<FileBlame>> {
		Ok(self.request_arc(params)?.map(|file| (*file).clone()))
	}

	/// Request blame, sharing the existing allocation on a cache hit.
	#[allow(clippy::too_many_lines)]
	pub fn request_arc(
		&self,
		params: BlameParams,
	) -> Result<Option<Arc<FileBlame>>> {
		log::trace!("request");

		let hash = hash(&params);
		let gen = self.generation.fetch_add(1, Ordering::AcqRel) + 1;

		{
			let mut state = self.state.lock()?;
			if state.current_hash == hash {
				if let Some(blame) = state.current_result.clone() {
					state.desired = None;
					return Ok(Some(blame));
				}
			}
			state.current_hash = hash;
			state.current_result = None;
			state.desired = Some((gen, hash, params));
		}

		// Coalesce onto a single worker so rapid requests never flood the
		// shared rayon pool or race on `last`.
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
			return Ok(None);
		}

		let arc_state = Arc::clone(&self.state);
		let sender = self.sender.clone();
		let arc_pending = Arc::clone(&self.pending);
		let arc_gen = Arc::clone(&self.generation);
		let repo = self.repo.clone();

		rayon_core::spawn(move || loop {
			let next = arc_state
				.lock()
				.ok()
				.and_then(|mut s| s.desired.take());

			let Some((target_gen, target_hash, target_params)) = next
			else {
				arc_pending.store(0, Ordering::Release);
				let has_more = arc_state
					.lock()
					.is_ok_and(|s| s.desired.is_some());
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

			let notify = match Self::get_blame_helper(
				&repo,
				target_params,
				&arc_state,
				&arc_gen,
				target_gen,
				target_hash,
			) {
				Err(err) => {
					log::error!("get_blame_helper error: {err}");
					true
				}
				Ok(notify) => notify,
			};

			let has_more =
				arc_state.lock().is_ok_and(|s| s.desired.is_some());
			if !has_more {
				arc_pending.store(0, Ordering::Release);
				let _ = sender.send(if notify {
					AsyncGitNotification::Blame
				} else {
					AsyncGitNotification::FinishUnchanged
				});
				let raced = arc_state
					.lock()
					.is_ok_and(|s| s.desired.is_some());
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

		Ok(None)
	}

	fn get_blame_helper(
		repo_path: &RepoPath,
		params: BlameParams,
		arc_state: &Arc<Mutex<BlameState>>,
		arc_gen: &AtomicU64,
		target_gen: u64,
		hash: u64,
	) -> Result<bool> {
		let file_blame = Arc::new(sync::blame::blame_file(
			repo_path,
			&params.file_path,
			params.commit_id,
		)?);

		// Atomic single-lock update eliminates the lock-gap race between
		// `current` and `last`.
		let mut state = arc_state.lock()?;
		if arc_gen.load(Ordering::Acquire) != target_gen
			|| state.current_hash != hash
		{
			return Ok(false);
		}
		state.current_result = Some(Arc::clone(&file_blame));
		state.last = Some(LastResult {
			result: file_blame,
			params,
		});
		Ok(true)
	}

	fn get_last_param(&self) -> Result<Option<BlameParams>> {
		Ok(self
			.state
			.lock()?
			.last
			.as_ref()
			.map(|last_result| last_result.params.clone()))
	}

	fn clear_current(&self) -> Result<()> {
		let mut state = self.state.lock()?;
		state.current_hash = 0;
		state.current_result = None;
		Ok(())
	}
}
