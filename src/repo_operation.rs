use crate::AsyncAppNotification;
use anyhow::Result;
use asyncgit::sync::{
	self, lfs,
	status::{self, StatusType},
	BranchInfo, CommitId, InteractiveRebasePlan, RepoPath, ResetType,
	ShowUntrackedFilesConfig,
};
use crossbeam_channel::{bounded, Receiver, Sender};
use std::{
	path::PathBuf,
	sync::{
		atomic::{AtomicBool, AtomicU64, Ordering},
		Arc, Mutex,
	},
	thread,
};

static NEXT_OPERATION_ID: AtomicU64 = AtomicU64::new(1);

pub enum RepoOperation {
	Stage {
		path: PathBuf,
		removed: bool,
		last: bool,
	},
	StageAll {
		path: String,
		config: Option<ShowUntrackedFilesConfig>,
		last: bool,
	},
	Unstage {
		path: String,
		last: bool,
	},
	Discard(String),
	CheckoutBranch {
		branch: BranchInfo,
		check_changes: bool,
		discard: bool,
	},
	CheckoutCommit(CommitId),
	ResetRepo {
		id: CommitId,
		kind: ResetType,
	},
	InteractiveRebase(InteractiveRebasePlan),
	FinishPull(String),
	InitializeLfs,
	DownloadLfs(Option<String>),
	RestoreLfs,
}

pub enum OperationOutcome {
	Done,
	LastFileMoved,
	CheckoutOptions(BranchInfo),
	CheckoutDone {
		reopen_branches: bool,
	},
	PullMerge {
		incoming: usize,
		rebase: bool,
	},
	LfsDone {
		title: &'static str,
		message: &'static str,
	},
	InteractiveRebaseDone {
		new_head: CommitId,
	},
	Cancelled,
}

pub fn literal_selection(path: String) -> String {
	if path == "*" {
		"./*".into()
	} else {
		path
	}
}

impl RepoOperation {
	pub const fn label(&self) -> &'static str {
		match self {
			Self::Stage { .. } | Self::StageAll { .. } => {
				"Staging files"
			}
			Self::Unstage { .. } => "Unstaging files",
			Self::Discard(_) => "Restoring working tree",
			Self::CheckoutBranch { .. } | Self::CheckoutCommit(_) => {
				"Checking out"
			}
			Self::ResetRepo { .. } => "Resetting repository",
			Self::InteractiveRebase(_) => "Interactive rebase",
			Self::FinishPull(_) => "Pull",
			Self::InitializeLfs => "Initializing Git LFS",
			Self::DownloadLfs(_) => "Downloading LFS objects",
			Self::RestoreLfs => "Restoring local LFS objects",
		}
	}

	#[allow(clippy::too_many_lines)]
	fn run(
		self,
		repo: &RepoPath,
		progress: impl FnMut(lfs::DownloadProgress) + Send,
		cancelled: &AtomicBool,
	) -> Result<OperationOutcome> {
		let last_file_moved = match self {
			Self::Stage {
				path,
				removed,
				last,
			} => {
				if removed {
					sync::stage_addremoved(repo, &path)?;
				} else {
					sync::stage_add_file(repo, &path)?;
				}
				last
			}
			Self::StageAll { path, config, last } => {
				sync::stage_add_all(repo, &path, config)?;
				last
			}
			Self::Unstage { path, last } => {
				sync::reset_stage(repo, &path)?;
				last
			}
			Self::Discard(path) => {
				sync::reset_workdir(repo, &path)?;
				false
			}
			Self::CheckoutBranch {
				branch,
				check_changes,
				discard,
			} => {
				if check_changes
					&& !status::get_status(
						repo,
						StatusType::WorkingDir,
						None,
					)?
					.is_empty()
				{
					return Ok(OperationOutcome::CheckoutOptions(
						branch,
					));
				}
				if discard {
					status::discard_status(repo)?;
				}
				let local = branch.is_local();
				if local {
					sync::checkout_branch(repo, &branch.name)?;
				} else {
					sync::branch::checkout_remote_branch(
						repo, &branch,
					)?;
				}
				return Ok(OperationOutcome::CheckoutDone {
					reopen_branches: !local || !check_changes,
				});
			}
			Self::CheckoutCommit(commit) => {
				sync::checkout_commit(repo, commit)?;
				false
			}
			Self::ResetRepo { id, kind } => {
				sync::reset_repo(repo, id, kind)?;
				false
			}
			Self::InteractiveRebase(plan) => {
				let new_head =
					sync::execute_interactive_rebase(repo, &plan)?;
				return Ok(OperationOutcome::InteractiveRebaseDone {
					new_head,
				});
			}
			Self::FinishPull(branch) => {
				return finish_pull(repo, &branch)
			}
			Self::InitializeLfs => {
				lfs::initialize(repo)?;
				return Ok(OperationOutcome::LfsDone {
					title: "Git LFS initialized",
					message: "Setup completed for this repository.",
				});
			}
			Self::DownloadLfs(path) => {
				return download_lfs(
					repo,
					path.as_deref(),
					progress,
					cancelled,
				);
			}
			Self::RestoreLfs => {
				lfs::restore_local(repo, None)?;
				return Ok(OperationOutcome::LfsDone {
					title: "LFS restore complete",
					message:
						"Finished restoring from local LFS storage.",
				});
			}
		};
		Ok(if last_file_moved {
			OperationOutcome::LastFileMoved
		} else {
			OperationOutcome::Done
		})
	}
}

fn download_lfs(
	repo: &RepoPath,
	path: Option<&str>,
	progress: impl FnMut(lfs::DownloadProgress) + Send,
	cancelled: &AtomicBool,
) -> Result<OperationOutcome> {
	lfs::download_with_progress_cancellable(
		repo,
		None,
		path,
		progress,
		cancelled,
	)?;
	Ok(OperationOutcome::LfsDone {
		title: "LFS download complete",
		message: if path.is_some() {
			"Processed LFS objects for the selected file."
		} else {
			"Processed LFS objects for the current commit."
		},
	})
}

fn finish_pull(
	repo: &RepoPath,
	branch: &str,
) -> Result<OperationOutcome> {
	let incoming =
		sync::branch_compare_upstream(repo, branch)?.behind;
	if incoming == 0 {
		return Ok(OperationOutcome::Done);
	}
	match sync::branch_merge_upstream_fastforward(repo, branch) {
		Ok(()) => Ok(OperationOutcome::Done),
		Err(asyncgit::Error::FastForwardNotPossible(_)) => {
			Ok(OperationOutcome::PullMerge {
				incoming,
				rebase: sync::config_is_pull_rebase(repo)
					.unwrap_or_default(),
			})
		}
		Err(error) => Err(error.into()),
	}
}

pub struct PendingOperation {
	pub id: u64,
	pub label: &'static str,
	pub refresh_branch_compare: bool,
	result: Receiver<Result<OperationOutcome>>,
	lfs_progress: Option<Arc<Mutex<LfsProgress>>>,
	cancelled: Arc<AtomicBool>,
}

struct LfsProgress {
	value: lfs::DownloadProgress,
	notification_pending: bool,
}

impl PendingOperation {
	pub fn start(
		repo: RepoPath,
		operation: RepoOperation,
		notification: Sender<AsyncAppNotification>,
	) -> Result<Self> {
		let id = NEXT_OPERATION_ID.fetch_add(1, Ordering::Relaxed);
		let label = operation.label();
		let refresh_branch_compare =
			matches!(operation, RepoOperation::FinishPull(_));
		let lfs_progress =
			matches!(operation, RepoOperation::DownloadLfs(_)).then(
				|| {
					Arc::new(Mutex::new(LfsProgress {
						value: lfs::DownloadProgress::Fetching,
						notification_pending: false,
					}))
				},
			);
		let worker_progress = lfs_progress.clone();
		let cancelled = Arc::new(AtomicBool::new(false));
		let worker_cancelled = Arc::clone(&cancelled);
		let (send, result) = bounded(1);
		thread::Builder::new()
			.name("gitui-repo-operation".into())
			.spawn(move || {
				let update_progress = |value| {
					if worker_cancelled.load(Ordering::Relaxed) {
						return;
					}
					let Some(progress) = &worker_progress else {
						return;
					};
					let mut progress = progress
						.lock()
						.unwrap_or_else(
							std::sync::PoisonError::into_inner,
						);
					if progress.value == value {
						return;
					}
					progress.value = value;
					// Keep the latest snapshot with at most one queued wake-up.
					let notify = !std::mem::replace(
						&mut progress.notification_pending,
						true,
					);
					drop(progress);
					if notify {
						let _ = notification.send(
							AsyncAppNotification::LfsDownloadProgress,
						);
					}
				};
				let result = if worker_cancelled.load(Ordering::Relaxed) {
					Ok(OperationOutcome::Cancelled)
				} else {
					let outcome = std::panic::catch_unwind(|| {
						operation.run(
							&repo,
							update_progress,
							&worker_cancelled,
						)
					})
					.unwrap_or_else(|_| {
						Err(anyhow::anyhow!(
							"Repository operation stopped unexpectedly"
						))
					});
					if worker_cancelled.load(Ordering::Relaxed) {
						Ok(OperationOutcome::Cancelled)
					} else {
						outcome
					}
				};
				let _ = send.send(result);
				let _ = notification
					.send(AsyncAppNotification::RepoOperation(id));
			})?;
		Ok(Self {
			id,
			label,
			refresh_branch_compare,
			result,
			lfs_progress,
			cancelled,
		})
	}

	/// Signal cooperative cancellation so UI unblocks immediately and any
	/// late completion outcome is silently suppressed.
	pub fn cancel(&self) {
		self.cancelled.store(true, Ordering::Relaxed);
	}

	pub fn is_cancelled(&self) -> bool {
		self.cancelled.load(Ordering::Relaxed)
	}

	pub const fn status_label(&self) -> Option<&'static str> {
		if self.lfs_progress.is_some() {
			None
		} else {
			Some(self.label)
		}
	}

	pub fn lfs_progress(&self) -> Option<lfs::DownloadProgress> {
		self.lfs_progress.as_ref().map(|progress| {
			progress
				.lock()
				.unwrap_or_else(std::sync::PoisonError::into_inner)
				.value
		})
	}

	pub fn acknowledge_lfs_progress(&self) {
		if let Some(progress) = &self.lfs_progress {
			progress
				.lock()
				.unwrap_or_else(std::sync::PoisonError::into_inner)
				.notification_pending = false;
		}
	}

	pub fn result(self) -> Result<OperationOutcome> {
		if self.is_cancelled() {
			return Ok(OperationOutcome::Cancelled);
		}
		self.result.try_recv()?
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn cancel_marks_pending_operation_cancelled() {
		let (_tx, rx) = bounded(1);
		let op = PendingOperation {
			id: 1,
			label: "Downloading LFS objects",
			refresh_branch_compare: false,
			result: rx,
			lfs_progress: None,
			cancelled: Arc::new(AtomicBool::new(false)),
		};
		assert!(!op.is_cancelled());
		op.cancel();
		assert!(op.is_cancelled());
		assert!(matches!(
			op.result().unwrap(),
			OperationOutcome::Cancelled
		));
	}
}
