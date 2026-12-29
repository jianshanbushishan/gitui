//! sync git api (various methods)

use super::{
	lfs, repository::repo, CommitId, RepoPath,
	ShowUntrackedFilesConfig,
};
use crate::{
	error::{Error, Result},
	sync::config::untracked_files_config_repo,
};
use git2::{IndexAddOption, Repository};
use scopetime::scope_time;
use std::{
	ffi::OsStr,
	fs::File,
	io::Write,
	path::{Path, PathBuf},
};

///
#[derive(PartialEq, Eq, Debug, Clone)]
pub struct Head {
	///
	pub name: String,
	///
	pub id: CommitId,
}

///
pub fn repo_open_error(repo_path: &RepoPath) -> Option<String> {
	repo(repo_path).err().map(|e| e.to_string())
}

///
pub(crate) fn work_dir(repo: &Repository) -> Result<&Path> {
	repo.workdir().ok_or(Error::NoWorkDir)
}

/// path to .git folder
pub fn repo_dir(repo_path: &RepoPath) -> Result<PathBuf> {
	let repo = repo(repo_path)?;
	Ok(repo.path().to_owned())
}

///
pub fn repo_work_dir(repo_path: &RepoPath) -> Result<String> {
	let repo = repo(repo_path)?;
	work_dir(&repo)?.to_str().map_or_else(
		|| Err(Error::Generic("invalid workdir".to_string())),
		|workdir| Ok(workdir.to_string()),
	)
}

///
pub fn get_head(repo_path: &RepoPath) -> Result<CommitId> {
	let repo = repo(repo_path)?;
	get_head_repo(&repo)
}

///
pub fn get_head_tuple(repo_path: &RepoPath) -> Result<Head> {
	let repo = repo(repo_path)?;
	let id = get_head_repo(&repo)?;
	let name = get_head_refname(&repo)?;

	Ok(Head { name, id })
}

///
pub fn get_head_refname(repo: &Repository) -> Result<String> {
	let head = repo.head()?;
	let ref_name = bytes2string(head.name_bytes())?;

	Ok(ref_name)
}

///
pub fn get_head_repo(repo: &Repository) -> Result<CommitId> {
	scope_time!("get_head_repo");

	let head = repo.head()?.target();

	head.map_or(Err(Error::NoHead), |head_id| Ok(head_id.into()))
}

/// add a file diff from workingdir to stage (will not add removed files see `stage_addremoved`)
pub fn stage_add_file(
	repo_path: &RepoPath,
	path: &Path,
) -> Result<()> {
	scope_time!("stage_add_file");

	let repo = repo(repo_path)?;
	let is_lfs_repo = lfs::is_repo(&repo)?;
	if is_lfs_repo
		|| lfs::is_path_with_repo_hint(&repo, path, Some(false))?
	{
		lfs::require_ready(&repo)?;
		return lfs::git(
			&repo,
			[
				OsStr::new("--literal-pathspecs"),
				OsStr::new("add"),
				OsStr::new("--"),
				path.as_os_str(),
			],
			false,
		)
		.map(|_| ());
	}

	let mut index = repo.index()?;

	index.add_path(path)?;
	index.write()?;

	Ok(())
}

/// like `stage_add_file` but uses a pattern to match/glob multiple files/folders
pub fn stage_add_all(
	repo_path: &RepoPath,
	pattern: &str,
	stage_untracked: Option<ShowUntrackedFilesConfig>,
) -> Result<()> {
	scope_time!("stage_add_all");

	let repo = repo(repo_path)?;

	let stage_untracked = if let Some(config) = stage_untracked {
		config
	} else {
		untracked_files_config_repo(&repo)?
	};
	let path = path_or_repo_root(pattern);
	if lfs::is_repo(&repo)? || lfs::is_any_path(&repo, path)? {
		lfs::require_ready(&repo)?;
		let mode = if stage_untracked.include_untracked() {
			"--all"
		} else {
			"--update"
		};
		return lfs::git(
			&repo,
			["--literal-pathspecs", "add", mode, "--", path],
			false,
		)
		.map(|_| ());
	}

	let mut index = repo.index()?;
	if stage_untracked.include_untracked() {
		index.add_all(
			vec![pattern],
			IndexAddOption::DEFAULT,
			None,
		)?;
	} else {
		index.update_all(vec![pattern], None)?;
	}

	index.write()?;

	Ok(())
}

pub(super) fn path_or_repo_root(path: &str) -> &str {
	if path == "*" {
		"."
	} else {
		path
	}
}

/// Undo the most recent commit, preserving both the index and worktree.
pub fn undo_last_commit(repo_path: &RepoPath) -> Result<()> {
	let repo = repo(repo_path)?;
	reset_to_parent(&repo, get_head_repo(&repo)?)
}

fn reset_to_parent(repo: &Repository, id: CommitId) -> Result<()> {
	let parent = repo.find_commit(id.into())?.parent(0)?;
	repo.reset(parent.as_object(), git2::ResetType::Soft, None)?;
	Ok(())
}

/// Mutually exclusive corrections offered by the history view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommitCorrection {
	/// Keep the changes staged and move an unpublished HEAD back one commit.
	Undo,
	/// Stage the inverse without rewriting published or older history.
	Revert,
}

fn correction(
	repo: &Repository,
	commit: &git2::Commit<'_>,
) -> Result<Option<CommitCorrection>> {
	if repo.state() != git2::RepositoryState::Clean || repo.is_bare()
	{
		return Ok(None);
	}
	correction_at_head(repo, commit, get_head_repo(repo)?)
}

fn correction_at_head(
	repo: &Repository,
	commit: &git2::Commit<'_>,
	head: CommitId,
) -> Result<Option<CommitCorrection>> {
	if head == CommitId::new(commit.id()) {
		// Equivalent to "git rev-list -1 HEAD --not --remotes". Include
		// other remotes and branches that have advanced past this commit.
		let mut walk = repo.revwalk()?;
		walk.push(commit.id())?;
		walk.hide_glob("refs/remotes/*")?;
		if walk.next().transpose()?.is_some() {
			return Ok(commit
				.parent(0)
				.ok()
				.map(|_| CommitCorrection::Undo));
		}
	}
	// Reverting a merge would require a mainline parent selection.
	Ok((commit.parent_count() <= 1)
		.then_some(CommitCorrection::Revert))
}

/// Check the current refs again when handling a shortcut or confirmation.
pub fn commit_correction(
	repo_path: &RepoPath,
	id: CommitId,
) -> Result<Option<CommitCorrection>> {
	let repo = repo(repo_path)?;
	let commit = repo.find_commit(id.into())?;
	correction(&repo, &commit)
}

/// Recheck the menu choice in case HEAD or the remote refs have changed.
pub fn revert_if_available(
	repo_path: &RepoPath,
	id: CommitId,
) -> Result<bool> {
	if commit_correction(repo_path, id)?
		!= Some(CommitCorrection::Revert)
	{
		return Ok(false);
	}
	super::revert_commit(repo_path, id)?;
	Ok(true)
}

/// Actions available when the history menu opens.
#[derive(Default)]
pub struct HistoryActions {
	/// Available correction for this commit, if any.
	pub correction: Option<CommitCorrection>,
	/// Reword requires a parent and an idle repository.
	pub reword: bool,
	/// Interactive rebase requires a clean, linear range.
	pub rebase: bool,
	/// Resetting a clean index and worktree to HEAD would do nothing.
	pub reset: bool,
}

/// Resolve commit and ref constraints without scanning the working tree.
/// Until a status snapshot arrives, omit actions that depend on cleanliness.
pub fn history_actions(
	repo_path: &RepoPath,
	id: CommitId,
	tracked_clean: Option<bool>,
) -> Result<HistoryActions> {
	use super::interactive_rebase::{
		linear_range, MAX_INTERACTIVE_REBASE_COMMITS,
	};
	let repo = repo(repo_path)?;
	let commit = repo.find_commit(id.into())?;
	if repo.state() != git2::RepositoryState::Clean || repo.is_bare()
	{
		return Ok(HistoryActions::default());
	}
	let head = get_head_repo(&repo)?;
	Ok(HistoryActions {
		correction: correction_at_head(&repo, &commit, head)?,
		reword: commit.parent_count() > 0,
		rebase: tracked_clean == Some(true)
			&& linear_range(
				&repo,
				id,
				MAX_INTERACTIVE_REBASE_COMMITS,
			)
			.is_ok(),
		reset: tracked_clean == Some(false) || head != id,
	})
}

/// Reject a stale selection if HEAD moved or was published during confirmation.
pub fn undo_commit_if_head(
	repo_path: &RepoPath,
	id: CommitId,
) -> Result<()> {
	let repo = repo(repo_path)?;
	let commit = repo.find_commit(id.into())?;
	if correction(&repo, &commit)? != Some(CommitCorrection::Undo) {
		return Err(Error::Generic(
			"Only an unpublished HEAD with a parent can be undone."
				.into(),
		));
	}
	reset_to_parent(&repo, id)
}

/// stage a removed file
pub fn stage_addremoved(
	repo_path: &RepoPath,
	path: &Path,
) -> Result<()> {
	scope_time!("stage_addremoved");

	let repo = repo(repo_path)?;
	if lfs::is_repo(&repo)? {
		return lfs::git(
			&repo,
			[
				OsStr::new("--literal-pathspecs"),
				OsStr::new("rm"),
				OsStr::new("--cached"),
				OsStr::new("-f"),
				OsStr::new("--"),
				path.as_os_str(),
			],
			false,
		)
		.map(|_| ());
	}

	let mut index = repo.index()?;

	index.remove_path(path)?;
	index.write()?;

	Ok(())
}

pub(crate) fn bytes2string(bytes: &[u8]) -> Result<String> {
	Ok(String::from_utf8(bytes.to_vec())?)
}

/// write a file in repo
pub(crate) fn repo_write_file(
	repo: &Repository,
	file: &str,
	content: &str,
) -> Result<()> {
	let dir = work_dir(repo)?.join(file);
	let file_path = dir.to_str().ok_or_else(|| {
		Error::Generic(String::from("invalid file path"))
	})?;
	let mut file = File::create(file_path)?;
	file.write_all(content.as_bytes())?;
	Ok(())
}

///
pub fn read_file(path: &Path) -> Result<String> {
	use std::io::Read;

	let mut file = File::open(path)?;
	let mut buffer = Vec::new();
	file.read_to_end(&mut buffer)?;

	Ok(String::from_utf8(buffer)?)
}

#[cfg(test)]
pub(crate) fn repo_read_file(
	repo: &Repository,
	file: &str,
) -> Result<String> {
	use std::io::Read;

	let dir = work_dir(repo)?.join(file);
	let file_path = dir.to_str().ok_or_else(|| {
		Error::Generic(String::from("invalid file path"))
	})?;

	let mut file = File::open(file_path)?;
	let mut buffer = Vec::new();
	file.read_to_end(&mut buffer)?;

	Ok(String::from_utf8(buffer)?)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::sync::{
		commit,
		diff::get_diff,
		status::{get_status, StatusType},
		tests::{
			debug_cmd_print, get_statuses, repo_init,
			repo_init_empty, write_commit_file,
		},
	};
	use std::{
		env,
		fs::{self, remove_file, File},
		io::Write,
		path::Path,
	};

	#[test]
	fn test_stage_add_smoke() {
		let file_path = Path::new("foo");
		let (_td, repo) = repo_init_empty().unwrap();
		let root = repo.path().parent().unwrap();
		let repo_path = root.as_os_str().to_str().unwrap();

		assert!(stage_add_file(&repo_path.into(), file_path).is_err());
	}

	#[test]
	fn test_staging_one_file() {
		let file_path = Path::new("file1.txt");
		let (_td, repo) = repo_init().unwrap();
		let root = repo.path().parent().unwrap();
		let repo_path: &RepoPath =
			&root.as_os_str().to_str().unwrap().into();

		File::create(root.join(file_path))
			.unwrap()
			.write_all(b"test file1 content")
			.unwrap();

		File::create(root.join(Path::new("file2.txt")))
			.unwrap()
			.write_all(b"test file2 content")
			.unwrap();

		assert_eq!(get_statuses(repo_path), (2, 0));

		stage_add_file(repo_path, file_path).unwrap();

		assert_eq!(get_statuses(repo_path), (1, 1));
	}

	#[test]
	fn test_staging_one_file_from_different_sub_directory() {
		// This test case covers an interaction between current working directory and the way
		// `gitoxide` handles pathspecs.
		//
		// When staging a new file in one sub-directory, then running running `get_status` in a
		// different sub-directory, `repo.pathspec` in `get_status` has to initialized with
		// `empty_patterns_match_prefix` set to `false` for `get_status` to report the staged file’s
		// status.
		let file_path = Path::new("untracked/file1.txt");
		let (_td, repo) = repo_init().unwrap();
		let root = repo.path().parent().unwrap();
		let repo_path: &RepoPath =
			&root.as_os_str().to_str().unwrap().into();

		fs::create_dir(root.join("untracked")).unwrap();

		File::create(root.join(file_path))
			.unwrap()
			.write_all(b"test file1 content")
			.unwrap();

		let sub_dir_path = root.join("unrelated");

		fs::create_dir(root.join("unrelated")).unwrap();

		let current_dir = env::current_dir().unwrap();
		env::set_current_dir(sub_dir_path).unwrap();

		assert_eq!(get_statuses(repo_path), (1, 0));

		stage_add_file(repo_path, file_path).unwrap();

		assert_eq!(get_statuses(repo_path), (0, 1));

		env::set_current_dir(current_dir).unwrap();
	}

	#[test]
	fn test_staging_folder() -> Result<()> {
		let (_td, repo) = repo_init().unwrap();
		let root = repo.path().parent().unwrap();
		let repo_path: &RepoPath =
			&root.as_os_str().to_str().unwrap().into();

		let status_count = |s: StatusType| -> usize {
			get_status(repo_path, s, None).unwrap().len()
		};

		fs::create_dir_all(root.join("a/d"))?;
		File::create(root.join(Path::new("a/d/f1.txt")))?
			.write_all(b"foo")?;
		File::create(root.join(Path::new("a/d/f2.txt")))?
			.write_all(b"foo")?;
		File::create(root.join(Path::new("a/f3.txt")))?
			.write_all(b"foo")?;

		repo.config()?.set_str("status.showUntrackedFiles", "all")?;

		assert_eq!(status_count(StatusType::WorkingDir), 3);

		stage_add_all(repo_path, "a/d", None).unwrap();

		assert_eq!(status_count(StatusType::WorkingDir), 1);
		assert_eq!(status_count(StatusType::Stage), 2);

		Ok(())
	}

	#[test]
	fn test_undo_commit_empty_repo() {
		let (_td, repo) = repo_init().unwrap();
		let root = repo.path().parent().unwrap();
		let repo_path: &RepoPath =
			&root.as_os_str().to_str().unwrap().into();

		// expect to fail
		assert!(undo_last_commit(repo_path).is_err());
	}

	#[test]
	fn test_undo_commit() {
		let (_td, repo) = repo_init().unwrap();
		let root = repo.path().parent().unwrap();
		let repo_path: &RepoPath =
			&root.as_os_str().to_str().unwrap().into();

		// write commit file test.txt
		let c1 =
			write_commit_file(&repo, "test.txt", "content1", "c1");
		let _c2 =
			write_commit_file(&repo, "test.txt", "content2", "c2");
		assert!(undo_last_commit(repo_path).is_ok());

		// Make sure that HEAD points to c1
		assert_eq!(c1, get_head_repo(&repo).unwrap());

		// Make sure that now we have 1 file staged
		assert_eq!(get_statuses(repo_path), (0, 1));

		// And that file is test.txt
		let diff =
			get_diff(repo_path, "test.txt", true, None).unwrap();
		assert_eq!(&*diff.hunks[0].lines[0].content, "@@ -1 +1 @@");
	}

	#[test]
	fn test_not_staging_untracked_folder() -> Result<()> {
		let (_td, repo) = repo_init().unwrap();
		let root = repo.path().parent().unwrap();
		let repo_path: &RepoPath =
			&root.as_os_str().to_str().unwrap().into();

		fs::create_dir_all(root.join("a/d"))?;
		File::create(root.join(Path::new("a/d/f1.txt")))?
			.write_all(b"foo")?;
		File::create(root.join(Path::new("a/d/f2.txt")))?
			.write_all(b"foo")?;
		File::create(root.join(Path::new("f3.txt")))?
			.write_all(b"foo")?;

		repo.config()?.set_str("status.showUntrackedFiles", "all")?;

		assert_eq!(get_statuses(repo_path), (3, 0));

		repo.config()?.set_str("status.showUntrackedFiles", "no")?;

		assert_eq!(get_statuses(repo_path), (0, 0));

		stage_add_all(repo_path, "*", None).unwrap();

		assert_eq!(get_statuses(repo_path), (0, 0));

		Ok(())
	}

	#[test]
	fn test_staging_deleted_file() {
		let file_path = Path::new("file1.txt");
		let (_td, repo) = repo_init().unwrap();
		let root = repo.path().parent().unwrap();
		let repo_path: &RepoPath =
			&root.as_os_str().to_str().unwrap().into();

		let status_count = |s: StatusType| -> usize {
			get_status(repo_path, s, None).unwrap().len()
		};

		let full_path = &root.join(file_path);

		File::create(full_path)
			.unwrap()
			.write_all(b"test file1 content")
			.unwrap();

		stage_add_file(repo_path, file_path).unwrap();

		commit(repo_path, "commit msg").unwrap();

		// delete the file now
		assert!(remove_file(full_path).is_ok());

		// deleted file in diff now
		assert_eq!(status_count(StatusType::WorkingDir), 1);

		stage_addremoved(repo_path, file_path).unwrap();

		assert_eq!(status_count(StatusType::WorkingDir), 0);
		assert_eq!(status_count(StatusType::Stage), 1);
	}

	// see https://github.com/gitui-org/gitui/issues/108
	#[test]
	fn test_staging_sub_git_folder() -> Result<()> {
		let (_td, repo) = repo_init().unwrap();
		let root = repo.path().parent().unwrap();
		let repo_path: &RepoPath =
			&root.as_os_str().to_str().unwrap().into();

		let status_count = |s: StatusType| -> usize {
			get_status(repo_path, s, None).unwrap().len()
		};

		let sub = &root.join("sub");

		fs::create_dir_all(sub)?;

		debug_cmd_print(
			&sub.to_str().unwrap().into(),
			"git init subgit",
		);

		File::create(sub.join("subgit/foo.txt"))
			.unwrap()
			.write_all(b"content")
			.unwrap();

		assert_eq!(status_count(StatusType::WorkingDir), 1);

		//expect to fail
		assert!(stage_add_all(repo_path, "sub", None).is_err());

		Ok(())
	}

	#[test]
	fn test_head_empty() -> Result<()> {
		let (_td, repo) = repo_init_empty()?;
		let root = repo.path().parent().unwrap();
		let repo_path: &RepoPath =
			&root.as_os_str().to_str().unwrap().into();

		assert!(get_head(repo_path).is_err());

		Ok(())
	}

	#[test]
	fn test_head() -> Result<()> {
		let (_td, repo) = repo_init()?;
		let root = repo.path().parent().unwrap();
		let repo_path: &RepoPath =
			&root.as_os_str().to_str().unwrap().into();

		assert!(get_head(repo_path).is_ok());

		Ok(())
	}
}
