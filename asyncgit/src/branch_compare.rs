use crate::{
	asyncjob::{AsyncJob, RunParams},
	error::Result,
	sync::{self, BranchCompare, RepoPath},
	AsyncGitNotification,
};
use std::sync::{Arc, Mutex};

/// At most one kind of push can be useful for the current destination.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BranchPush {
	/// First publication or an independent push URL with no tracking data.
	Publish,
	/// Ordinary fast-forward push and the number of outgoing commits.
	FastForward(usize),
	/// Both histories have unique commits and a shared base.
	Force,
}

/// Independent comparisons for the pull upstream and actual push target.
#[derive(Debug, Default)]
pub struct BranchSync {
	/// Counts for the configured remote upstream.
	pub upstream: Option<BranchCompare>,
	/// An applicable push, if any.
	pub push: Option<BranchPush>,
}

fn push_action(
	repo: &git2::Repository,
	branch: &str,
	remote_name: &str,
	upstream: Option<&BranchCompare>,
) -> Result<Option<BranchPush>> {
	use sync::remotes::push::{
		branch_destination, tracking_reference,
	};
	let remote = repo.find_remote(remote_name)?;
	let destination = branch_destination(repo, branch)?;
	if !destination.starts_with("refs/heads/") {
		return Ok(None);
	}
	if remote
		.pushurl()?
		.is_some_and(|url| remote.url().ok() != Some(url))
	{
		// A separate push URL cannot be checked against the fetch history.
		return Ok(Some(BranchPush::Publish));
	}
	let tracking = tracking_reference(&remote, &destination)?;
	let local = repo.find_branch(branch, git2::BranchType::Local)?;
	let target = match repo.find_reference(&tracking) {
		Ok(reference) => reference.peel_to_commit()?.id(),
		Err(err) if err.code() == git2::ErrorCode::NotFound => {
			return Ok(Some(BranchPush::Publish));
		}
		Err(err) => return Err(err.into()),
	};
	let head = local.get().peel_to_commit()?.id();
	let same_upstream = local.upstream().is_ok_and(|reference| {
		reference.get().name_bytes() == tracking.as_bytes()
	});
	let (ahead, behind) =
		if let Some(counts) = upstream.filter(|_| same_upstream) {
			(counts.ahead, counts.behind)
		} else {
			repo.graph_ahead_behind(head, target)?
		};
	Ok(match (ahead, behind) {
		(0, _) => None,
		(_, 0) => Some(BranchPush::FastForward(ahead)),
		_ if same_upstream
			&& repo.merge_base(head, target).is_ok() =>
		{
			Some(BranchPush::Force)
		}
		_ => None,
	})
}

/// Resolve the current branch without assuming a failed comparison is a new branch.
pub fn branch_sync(
	path: &RepoPath,
	branch: &str,
) -> Result<BranchSync> {
	let repo = sync::repo(path)?;
	let head = repo.head()?;
	if !head.is_branch()
		|| head.shorthand_bytes() != branch.as_bytes()
	{
		return Ok(BranchSync::default());
	}
	let configured = sync::get_branch_remote(path, branch)?;
	let upstream = configured
		.as_deref()
		.filter(|name| repo.find_remote(name).is_ok())
		.and_then(|_| {
			sync::branch_compare_upstream(path, branch).ok()
		});
	let push =
		sync::remotes::get_default_remote_for_push_in_repo(&repo)
			.ok()
			.and_then(|remote| {
				// The push dialog prefers an existing upstream. Never suggest a
				// destructive operation if the configured push remote disagrees.
				let actual = configured.as_deref().unwrap_or(&remote);
				let action = push_action(
					&repo,
					branch,
					actual,
					upstream.as_ref(),
				)
				.ok()?;
				action.filter(|kind| {
					*kind != BranchPush::Force || actual == remote
				})
			});
	Ok(BranchSync { upstream, push })
}

enum JobState {
	Request {
		repo: RepoPath,
		branch: String,
	},
	Response {
		branch: String,
		result: Result<BranchSync>,
	},
}

/// Background job for the potentially expensive commit-graph walk used by
/// `graph_ahead_behind`.
#[derive(Clone)]
/// One background comparison between a local branch and its upstream.
pub struct AsyncBranchCompareJob {
	state: Arc<Mutex<Option<JobState>>>,
}

impl AsyncBranchCompareJob {
	/// Creates a comparison job for `branch` in `repo`.
	pub fn new(repo: RepoPath, branch: String) -> Self {
		Self {
			state: Arc::new(Mutex::new(Some(JobState::Request {
				repo,
				branch,
			}))),
		}
	}

	/// Takes the completed comparison result, if the job has run.
	pub fn result(&self) -> Option<(String, Result<BranchSync>)> {
		let mut state = self.state.lock().ok()?;
		match state.take()? {
			JobState::Request { .. } => None,
			JobState::Response { branch, result } => {
				Some((branch, result))
			}
		}
	}
}

impl AsyncJob for AsyncBranchCompareJob {
	type Notification = AsyncGitNotification;
	type Progress = ();

	fn run(
		&mut self,
		_params: RunParams<Self::Notification, Self::Progress>,
	) -> Result<Self::Notification> {
		let state = self.state.lock()?.take();
		let next_state = state.map(|state| match state {
			JobState::Request { repo, branch } => {
				let result = branch_sync(&repo, &branch);
				JobState::Response { branch, result }
			}
			JobState::Response { branch, result } => {
				JobState::Response { branch, result }
			}
		});
		*self.state.lock()? = next_state;
		Ok(AsyncGitNotification::BranchCompare)
	}
}

#[cfg(test)]
mod tests {
	use super::AsyncBranchCompareJob;
	use crate::{
		asyncjob::AsyncSingleJob, sync::RepoPath,
		AsyncGitNotification,
	};
	use crossbeam_channel::unbounded;
	use std::time::Duration;

	#[test]
	fn compare_the_actual_push_target_before_offering_force() {
		use super::{branch_sync, BranchPush};
		use crate::sync::tests::{
			repo_clone, repo_init, write_commit_file,
		};
		let (remote_dir, remote) = repo_init().unwrap();
		let (dir, local) =
			repo_clone(remote_dir.path().to_str().unwrap()).unwrap();
		let path = RepoPath::from(dir.path().to_path_buf());
		let branch =
			local.head().unwrap().shorthand().unwrap().to_owned();
		let compare = || branch_sync(&path, &branch).unwrap();
		let fetch = || {
			local
				.find_remote("origin")
				.unwrap()
				.fetch(&[] as &[&str], None, None)
				.unwrap()
		};

		assert_eq!(compare().push, None);
		assert_eq!(compare().upstream.unwrap().behind, 0);
		write_commit_file(
			&remote,
			"remote",
			"remote",
			"remote change",
		);
		fetch();
		assert_eq!(compare().upstream.unwrap().behind, 1);
		assert_eq!(compare().push, None);
		write_commit_file(&local, "local", "local", "local change");
		assert_eq!(compare().push, Some(BranchPush::Force));

		local
			.remote_set_pushurl(
				"origin",
				Some(dir.path().to_str().unwrap()),
			)
			.unwrap();
		assert_ne!(compare().push, Some(BranchPush::Force));
		local.remote_set_pushurl("origin", None).unwrap();
		let merge_key = format!("branch.{branch}.merge");
		local
			.config()
			.unwrap()
			.set_str(&merge_key, "refs/heads/missing")
			.unwrap();
		assert_eq!(compare().push, None);
		local
			.config()
			.unwrap()
			.set_str(&merge_key, &format!("refs/heads/{branch}"))
			.unwrap();

		let head = local.head().unwrap().target().unwrap();
		local.set_head_detached(head).unwrap();
		assert_eq!(compare().push, None);
		assert_eq!(branch_sync(&path, "HEAD").unwrap().push, None);
	}

	#[test]
	fn new_branch_and_ahead_branch_never_offer_force() {
		use super::{branch_sync, BranchPush};
		use crate::sync::tests::{
			repo_clone, repo_init, write_commit_file,
		};
		let (remote_dir, _remote) = repo_init().unwrap();
		let (dir, local) =
			repo_clone(remote_dir.path().to_str().unwrap()).unwrap();
		let path = RepoPath::from(dir.path().to_path_buf());
		let branch =
			local.head().unwrap().shorthand().unwrap().to_owned();
		write_commit_file(&local, "new-file", "new", "new change");
		assert_eq!(
			branch_sync(&path, &branch).unwrap().push,
			Some(BranchPush::FastForward(1))
		);
		let head = local.head().unwrap().peel_to_commit().unwrap();
		local.branch("topic", &head, false).unwrap();
		local.set_head("refs/heads/topic").unwrap();
		let state = branch_sync(&path, "topic").unwrap();
		assert_eq!(state.push, Some(BranchPush::Publish));
		assert!(state.upstream.is_none());
		local.remote_delete("origin").unwrap();
		assert_eq!(branch_sync(&path, "topic").unwrap().push, None);
	}

	#[test]
	fn completed_result_preserves_requested_branch() {
		let temp = tempfile::TempDir::new().unwrap();
		let (sender, receiver) = unbounded();
		let jobs = AsyncSingleJob::new(sender);
		jobs.spawn(AsyncBranchCompareJob::new(
			RepoPath::from(temp.path().to_path_buf()),
			"feature/requested".to_string(),
		));

		assert_eq!(
			receiver.recv_timeout(Duration::from_secs(5)).unwrap(),
			AsyncGitNotification::BranchCompare
		);
		let (branch, _result) =
			jobs.take_last().unwrap().result().unwrap();
		assert_eq!(branch, "feature/requested");
	}
}
