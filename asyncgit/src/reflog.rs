use crate::{
	error::Result,
	sync::{get_reflog, ReflogEntry},
	AsyncGitNotification,
};
use crossbeam_channel::Sender;
use std::{
	path::PathBuf,
	sync::{
		atomic::{AtomicBool, Ordering},
		Arc, Mutex,
	},
	thread,
	time::{Duration, Instant, SystemTime},
};

///
#[derive(PartialEq, Eq, Debug, Clone)]
pub enum FetchStatus {
	/// previous fetch still running
	Pending,
	/// no change expected
	NoChange,
	/// new walk was started
	Started,
}

///
pub struct AsyncReflogResult {
	///
	pub entries: Vec<ReflogEntry>,
	#[allow(dead_code)]
	///
	pub duration: Duration,
}

///
pub struct AsyncReflog {
	current: Arc<Mutex<AsyncReflogResult>>,
	/// Track modification time of `logs/HEAD` to detect changes
	reflog_mtime: Arc<Mutex<Option<SystemTime>>>,
	sender: Sender<AsyncGitNotification>,
	pending: Arc<AtomicBool>,
	repo: crate::sync::RepoPath,
}

impl AsyncReflog {
	///
	pub fn new(
		repo: crate::sync::RepoPath,
		sender: &Sender<AsyncGitNotification>,
	) -> Self {
		Self {
			repo,
			current: Arc::new(Mutex::new(AsyncReflogResult {
				entries: Vec::new(),
				duration: Duration::default(),
			})),
			reflog_mtime: Arc::new(Mutex::new(None)),
			sender: sender.clone(),
			pending: Arc::new(AtomicBool::new(false)),
		}
	}

	///
	pub fn count(&self) -> Result<usize> {
		Ok(self.current.lock()?.entries.len())
	}

	///
	pub fn get_items(&self) -> Result<Vec<ReflogEntry>> {
		Ok(self.current.lock()?.entries.clone())
	}

	///
	pub fn is_pending(&self) -> bool {
		self.pending.load(Ordering::Acquire)
	}

	/// Resolve the `logs/HEAD` path via libgit2 so linked worktrees,
	/// submodules, and detached `GIT_DIR` layouts are handled accurately.
	fn reflog_path(&self) -> Option<PathBuf> {
		let resolved = self.repo.resolve().ok()?;
		let direct = resolved.git_dir.join("logs").join("HEAD");
		if direct.exists() {
			return Some(direct);
		}
		let common = resolved.common_dir.join("logs").join("HEAD");
		if common.exists() {
			return Some(common);
		}
		Some(direct)
	}

	/// Check if reflog file has been modified since last fetch
	fn reflog_changed(&self) -> Result<bool> {
		let stored_mtime = *self.reflog_mtime.lock()?;

		let Some(stored_mtime) = stored_mtime else {
			return Ok(true);
		};

		if let Some(reflog_path) = self.reflog_path() {
			if let Ok(metadata) = std::fs::metadata(&reflog_path) {
				if let Ok(current_mtime) = metadata.modified() {
					return Ok(current_mtime != stored_mtime);
				}
			}
		}

		Ok(true)
	}

	/// Fetch reflog data, only if changed since last fetch
	pub fn fetch(&self) -> Result<FetchStatus> {
		if self.pending.load(Ordering::Acquire) {
			return Ok(FetchStatus::Pending);
		}

		if !self.reflog_changed()? {
			return Ok(FetchStatus::NoChange);
		}

		self.pending.store(true, Ordering::Release);

		let sender = self.sender.clone();
		let current = self.current.clone();
		let reflog_mtime = self.reflog_mtime.clone();
		let pending = self.pending.clone();
		let repo = self.repo.clone();
		let reflog_path = self.reflog_path();

		thread::spawn(move || {
			let start = Instant::now();
			let result = get_reflog(&repo);
			let mut notify = false;

			match result {
				Ok(entries) => {
					let duration = start.elapsed();

					if let Some(path) = &reflog_path {
						if let Ok(metadata) = std::fs::metadata(path) {
							if let Ok(mut mtime) = reflog_mtime.lock()
							{
								*mtime = metadata.modified().ok();
							}
						}
					}

					if let Ok(mut current) = current.lock() {
						*current =
							AsyncReflogResult { entries, duration };
					}
					notify = true;
				}
				Err(e) => {
					log::error!("failed to get reflog: {e}");
				}
			}

			// Publish idle state BEFORE notifying UI observers.
			pending.store(false, Ordering::Release);
			if notify {
				let _ = sender.send(AsyncGitNotification::Reflog);
			}
		});

		Ok(FetchStatus::Started)
	}
}
