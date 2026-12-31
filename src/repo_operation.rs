use crate::AsyncAppNotification;
use anyhow::Result;
use asyncgit::sync::{
	self,
	diff::DiffOptions,
	lfs,
	status::{self, StatusType},
	BranchInfo, BranchType, CommitId, InteractiveRebasePlan,
	PairedEdit, RepoPath, ResetType, ShowUntrackedFilesConfig,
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

/// Capture the exact file, selected range and diff settings at keypress.
pub enum PatchEdit {
	StageHunk(u64, DiffOptions),
	UnstageHunk(u64, DiffOptions),
	DiscardHunk(u64, DiffOptions),
	StageLines(PairedEdit),
	UnstageLines(PairedEdit),
	DiscardLines(PairedEdit),
}

impl PatchEdit {
	fn apply(
		self,
		repo: &RepoPath,
		path: &str,
	) -> asyncgit::Result<()> {
		match self {
			Self::StageHunk(hash, options) => {
				sync::stage_hunk(repo, path, hash, Some(options))
			}
			Self::UnstageHunk(hash, options) => {
				sync::unstage_hunk(repo, path, hash, Some(options))
					.map(|_| ())
			}
			Self::DiscardHunk(hash, options) => {
				sync::reset_hunk(repo, path, hash, Some(options))
			}
			Self::StageLines(edit) => edit.stage(repo, path),
			Self::UnstageLines(edit) => edit.unstage(repo, path),
			Self::DiscardLines(edit) => edit.discard(repo, path),
		}
	}
}

pub enum RepoOperation {
	Patch(String, PatchEdit),
	StashSave {
		message: Option<String>,
		include_untracked: bool,
		keep_index: bool,
	},
	StashDrop(Vec<CommitId>),
	StashPop(CommitId),
	StashApply(CommitId),
	MergeBranch(String, BranchType),
	RebaseBranch(String, BranchType),
	IntegratePull {
		branch: String,
		rebase: bool,
	},
	AbortPending,
	AbortRebase,
	ContinueRebase,
	Revert(CommitId),
	Undo(CommitId),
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
	DownloadLfs(Vec<String>),
	RestoreLfs(Vec<String>),
	TrackLfsPattern(String),
	UntrackLfsPattern(String),
	PruneLfs,
}

pub enum OperationOutcome {
	Done,
	ShowStatus,
	StashSaved,
	StashDropped,
	StashPopped,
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
		message: String,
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
			Self::Patch(_, edit) => match edit {
				PatchEdit::StageHunk(..)
				| PatchEdit::StageLines(_) => "Staging changes",
				PatchEdit::UnstageHunk(..)
				| PatchEdit::UnstageLines(_) => "Unstaging changes",
				PatchEdit::DiscardHunk(..)
				| PatchEdit::DiscardLines(_) => "Discarding changes",
			},
			Self::StashSave { .. } => "Creating stash",
			Self::StashDrop(_) => "Dropping stash",
			Self::StashApply(_) => "Applying stash",
			Self::StashPop(_) => "Popping stash",
			Self::MergeBranch(..) => "Merging branch",
			Self::RebaseBranch(..) => "Rebasing branch",
			Self::IntegratePull { .. } => {
				"Integrating upstream changes"
			}
			Self::AbortPending => "Aborting operation",
			Self::AbortRebase => "Aborting rebase",
			Self::ContinueRebase => "Continuing rebase",
			Self::Undo(_) => "Undoing commit",
			Self::Revert(_) => "Reverting commit",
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
			Self::RestoreLfs(_) => "Restoring local LFS objects",
			Self::TrackLfsPattern(_) => "Adding LFS tracking rule",
			Self::UntrackLfsPattern(_) => {
				"Removing LFS tracking rule"
			}
			Self::PruneLfs => "Pruning Git LFS cache",
		}
	}

	#[allow(clippy::too_many_lines)]
	fn run(
		self,
		repo: &RepoPath,
		progress: impl FnMut(lfs::DownloadProgress) + Send,
		head_updated: impl FnOnce(),
		cancelled: &AtomicBool,
	) -> Result<OperationOutcome> {
		let last_file_moved = match self {
			Self::Patch(path, edit) => {
				edit.apply(repo, &path)?;
				false
			}
			Self::StashSave {
				message,
				include_untracked,
				keep_index,
			} => {
				sync::stash_save(
					repo,
					message.as_deref(),
					include_untracked,
					keep_index,
				)?;
				return Ok(OperationOutcome::StashSaved);
			}
			Self::StashDrop(ids) => {
				for id in ids {
					sync::stash_drop(repo, id)?;
				}
				return Ok(OperationOutcome::StashDropped);
			}
			Self::StashApply(id) => {
				sync::stash_apply(repo, id, false)?;
				return Ok(OperationOutcome::ShowStatus);
			}
			Self::StashPop(id) => {
				sync::stash_pop(repo, id)?;
				return Ok(OperationOutcome::StashPopped);
			}
			Self::MergeBranch(branch, kind) => {
				sync::merge_branch(repo, &branch, kind)?;
				return after_integration(repo);
			}
			Self::RebaseBranch(branch, kind) => {
				sync::rebase_branch(repo, &branch, kind)?;
				return after_integration(repo);
			}
			Self::IntegratePull { branch, rebase } => {
				status::ensure_clean_for_sync(repo)?;
				if rebase {
					sync::merge_upstream_rebase(repo, &branch)?;
				} else {
					sync::merge_upstream_commit(repo, &branch)?;
				}
				return after_integration(repo);
			}
			Self::AbortPending => {
				sync::abort_pending_state(repo)?;
				false
			}
			Self::AbortRebase => {
				sync::abort_pending_rebase(repo)?;
				false
			}
			Self::ContinueRebase => {
				sync::continue_pending_rebase(repo)?;
				false
			}
			Self::Undo(id) => {
				sync::utils::undo_commit_if_head(repo, id)?;
				return Ok(OperationOutcome::ShowStatus);
			}
			Self::Revert(id) => {
				return Ok(
					if sync::utils::revert_if_available(repo, id)? {
						OperationOutcome::ShowStatus
					} else {
						OperationOutcome::Cancelled
					},
				);
			}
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
				sync::branch::checkout_branch_with_progress(
					repo,
					&branch,
					head_updated,
				)?;
				return Ok(OperationOutcome::CheckoutDone {
					reopen_branches: !branch.is_local()
						|| !check_changes,
				});
			}
			Self::CheckoutCommit(commit) => {
				sync::branch::checkout_commit_with_progress(
					repo,
					commit,
					head_updated,
				)?;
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
				return finish_pull(repo, &branch, head_updated)
			}
			Self::InitializeLfs => {
				lfs::initialize(repo)?;
				return Ok(OperationOutcome::LfsDone {
					title: "Git LFS initialized",
					message: "Setup completed for this repository."
						.into(),
				});
			}
			Self::DownloadLfs(paths) => {
				return download_lfs(
					repo, &paths, progress, cancelled,
				);
			}
			Self::RestoreLfs(paths) => {
				lfs::restore_paths(repo, &paths)?;
				return Ok(OperationOutcome::LfsDone {
					title: "LFS restore complete",
					message: if paths.is_empty() {
						"Finished restoring cached LFS objects."
							.into()
					} else {
						format!(
							"Restored {} selected LFS file(s) from cache.",
							paths.len()
						)
					},
				});
			}
			Self::TrackLfsPattern(pattern) => {
				lfs::track_pattern(repo, &pattern)?;
				return Ok(OperationOutcome::LfsDone {
					title: "LFS tracking rule added",
					message: format!(
						"Added '{pattern}' to .gitattributes."
					),
				});
			}
			Self::UntrackLfsPattern(pattern) => {
				lfs::untrack_pattern(repo, &pattern)?;
				return Ok(OperationOutcome::LfsDone {
					title: "LFS tracking rule removed",
					message: format!(
						"Removed '{pattern}' from .gitattributes."
					),
				});
			}
			Self::PruneLfs => {
				let summary = lfs::prune_cache(repo)?;
				return Ok(OperationOutcome::LfsDone {
					title: "LFS cache pruned",
					message: summary,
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
	paths: &[String],
	progress: impl FnMut(lfs::DownloadProgress) + Send,
	cancelled: &AtomicBool,
) -> Result<OperationOutcome> {
	let result = lfs::download_paths_with_progress_cancellable(
		repo, None, paths, progress, cancelled,
	);
	if matches!(result, Err(asyncgit::Error::LfsCancelled)) {
		return Ok(OperationOutcome::Cancelled);
	}
	result?;
	Ok(OperationOutcome::LfsDone {
		title: "LFS download complete",
		message: if paths.is_empty() {
			"Processed LFS objects for the current commit.".into()
		} else {
			format!(
				"Processed LFS objects for {} selected file(s).",
				paths.len()
			)
		},
	})
}

fn after_integration(repo: &RepoPath) -> Result<OperationOutcome> {
	if sync::repo_state(repo)? == sync::RepoState::Clean {
		Ok(OperationOutcome::Done)
	} else {
		Ok(OperationOutcome::ShowStatus)
	}
}

fn finish_pull(
	repo: &RepoPath,
	branch: &str,
	head_updated: impl FnOnce(),
) -> Result<OperationOutcome> {
	status::ensure_clean_for_sync(repo)?;
	let incoming =
		sync::branch_compare_upstream(repo, branch)?.behind;
	if incoming == 0 {
		return Ok(OperationOutcome::Done);
	}
	match sync::branch::merge_ff::fast_forward_with_progress(
		repo,
		branch,
		head_updated,
	) {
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
	pub phase: Option<&'static str>,
	pub is_pull: bool,
	pub refresh_lfs: bool,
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
		let is_pull = matches!(
			operation,
			RepoOperation::FinishPull(_)
				| RepoOperation::IntegratePull { .. }
		);
		let refresh_lfs = matches!(
			operation,
			RepoOperation::CheckoutBranch { .. }
				| RepoOperation::CheckoutCommit(_)
				| RepoOperation::FinishPull(_)
				| RepoOperation::InitializeLfs
				| RepoOperation::DownloadLfs(_)
				| RepoOperation::RestoreLfs(_)
				| RepoOperation::TrackLfsPattern(_)
				| RepoOperation::UntrackLfsPattern(_)
				| RepoOperation::PruneLfs
		);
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
					let mut progress =
						progress.lock().unwrap_or_else(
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
				let result = if worker_cancelled
					.load(Ordering::Relaxed)
				{
					Ok(OperationOutcome::Cancelled)
				} else {
					std::panic::catch_unwind(|| {
						operation.run(
							&repo,
							update_progress,
							|| {
								let _ = notification.send(
									AsyncAppNotification::LfsHeadUpdated(id),
								);
							},
							&worker_cancelled,
						)
					})
					.unwrap_or_else(|_| {
						Err(anyhow::anyhow!(
							"Repository operation stopped unexpectedly"
						))
					})
				};
				let _ = send.send(result);
				let _ = notification
					.send(AsyncAppNotification::RepoOperation(id));
			})?;
		Ok(Self {
			id,
			label,
			phase: None,
			is_pull,
			refresh_lfs,
			result,
			lfs_progress,
			cancelled,
		})
	}

	/// Only network downloads can be interrupted safely. Once restoration
	/// starts, wait for the real result of the worktree write.
	pub fn can_cancel(&self) -> bool {
		!self.is_cancelled()
			&& self.lfs_progress().is_some_and(|progress| {
				progress != lfs::DownloadProgress::Restoring
			})
	}

	pub fn cancel(&self) -> bool {
		if self.can_cancel() {
			self.cancelled.store(true, Ordering::Relaxed);
			return true;
		}
		false
	}

	pub fn is_cancelled(&self) -> bool {
		self.cancelled.load(Ordering::Relaxed)
	}

	pub fn status_label(&self) -> Option<&'static str> {
		if self.lfs_progress.is_some() {
			None
		} else {
			Some(self.phase.unwrap_or(self.label))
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
		self.result.try_recv()?
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn run_operation(
		path: &RepoPath,
		op: RepoOperation,
	) -> Result<OperationOutcome> {
		let (sender, receiver) = bounded(1);
		let pending =
			PendingOperation::start(path.clone(), op, sender)?;
		let notification = receiver
			.recv_timeout(std::time::Duration::from_secs(10))?;
		assert_eq!(
			notification,
			AsyncAppNotification::RepoOperation(pending.id)
		);
		pending.result()
	}

	#[test]
	fn background_patch_and_stash_preserve_changes_and_recheck_pull(
	) -> Result<()> {
		let (dir, _repo) = git2_testing::repo_init();
		let path = RepoPath::from(dir.path().to_path_buf());
		let name = "edit.txt";
		let file = dir.path().join(name);
		std::fs::write(&file, "initial\n")?;
		sync::stage_add_file(&path, std::path::Path::new(name))?;
		sync::commit(&path, "add file")?;
		std::fs::write(&file, "updated\n")?;
		let dirty_pull = run_operation(
			&path,
			RepoOperation::IntegratePull {
				branch: "main".into(),
				rebase: false,
			},
		);
		assert!(dirty_pull
			.err()
			.unwrap()
			.to_string()
			.contains("clean working tree"));
		let hash = sync::diff::get_diff(&path, name, false, None)?
			.hunks[0]
			.header_hash;
		run_operation(
			&path,
			RepoOperation::Patch(
				name.into(),
				PatchEdit::StageHunk(hash, DiffOptions::default()),
			),
		)?;
		let (index, worktree) =
			status::get_status_split(&path, None)?;
		assert_eq!(index.len(), 1);
		assert!(worktree.is_empty());
		let hash = sync::diff::get_diff(&path, name, true, None)?
			.hunks[0]
			.header_hash;
		run_operation(
			&path,
			RepoOperation::Patch(
				name.into(),
				PatchEdit::UnstageHunk(hash, DiffOptions::default()),
			),
		)?;
		let (index, worktree) =
			status::get_status_split(&path, None)?;
		assert!(index.is_empty());
		assert_eq!(worktree.len(), 1);
		assert!(matches!(
			run_operation(
				&path,
				RepoOperation::StashSave {
					message: Some("async stash".to_owned()),
					include_untracked: false,
					keep_index: false,
				}
			)?,
			OperationOutcome::StashSaved
		));
		assert_eq!(std::fs::read_to_string(&file)?, "initial\n");
		let id = sync::get_stashes(&path)?[0];
		assert!(matches!(
			run_operation(&path, RepoOperation::StashPop(id))?,
			OperationOutcome::StashPopped
		));
		assert_eq!(std::fs::read_to_string(&file)?, "updated\n");
		assert!(sync::get_stashes(&path)?.is_empty());
		Ok(())
	}

	#[test]
	fn late_cancel_preserves_the_worker_result() {
		let (tx, rx) = bounded(1);
		let op = PendingOperation {
			id: 1,
			label: "Downloading LFS objects",
			phase: None,
			is_pull: false,
			refresh_lfs: true,
			result: rx,
			lfs_progress: Some(Arc::new(Mutex::new(LfsProgress {
				value: lfs::DownloadProgress::Fetching,
				notification_pending: false,
			}))),
			cancelled: Arc::new(AtomicBool::new(false)),
		};
		assert!(!op.is_cancelled());
		tx.send(Err(anyhow::anyhow!("transfer failed"))).unwrap();
		assert!(op.cancel());
		assert!(op.is_cancelled());
		assert_eq!(
			op.result().err().unwrap().to_string(),
			"transfer failed"
		);
	}
}
