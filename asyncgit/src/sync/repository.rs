use std::{
	cell::RefCell,
	path::{Path, PathBuf},
};

use git2::{Repository, RepositoryOpenFlags};

use crate::error::Result;

///
pub type RepoPathRef = RefCell<RepoPath>;

///
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum RepoPath {
	///
	Path(PathBuf),
	///
	Workdir {
		///
		gitdir: PathBuf,
		///
		workdir: PathBuf,
	},
}

/// Normalized repository layout resolved once via libgit2, handling standard
/// clones, linked worktrees, submodules, detached `GIT_DIR`, and bare repos.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedRepo {
	/// The repository's `.git` (or worktree gitdir) path.
	pub git_dir: PathBuf,
	/// Shared common gitdir (equals `git_dir` for normal repos; points to main
	/// `.git` for linked worktrees).
	pub common_dir: PathBuf,
	/// Working tree root, if non-bare.
	pub work_dir: Option<PathBuf>,
	/// Whether the repository is bare.
	pub is_bare: bool,
}

impl RepoPath {
	///
	pub fn gitpath(&self) -> &Path {
		match self {
			Self::Path(p) => p.as_path(),
			Self::Workdir { gitdir, .. } => gitdir.as_path(),
		}
	}

	///
	pub fn workdir(&self) -> Option<&Path> {
		match self {
			Self::Path(_) => None,
			Self::Workdir { workdir, .. } => Some(workdir.as_path()),
		}
	}

	/// Resolve concrete gitdir / commondir / workdir paths using libgit2.
	pub fn resolve(&self) -> Result<ResolvedRepo> {
		let r = repo(self)?;
		Ok(ResolvedRepo {
			git_dir: r.path().to_path_buf(),
			common_dir: r.commondir().to_path_buf(),
			work_dir: r.workdir().map(Path::to_path_buf),
			is_bare: r.is_bare(),
		})
	}
}

impl From<PathBuf> for RepoPath {
	fn from(value: PathBuf) -> Self {
		Self::Path(value)
	}
}

impl From<&str> for RepoPath {
	fn from(p: &str) -> Self {
		Self::Path(PathBuf::from(p))
	}
}

pub fn repo(repo_path: &RepoPath) -> Result<Repository> {
	let repo = match Repository::open_ext(
		repo_path.gitpath(),
		RepositoryOpenFlags::FROM_ENV,
		Vec::<&Path>::new(),
	) {
		Ok(r) => r,
		Err(err)
			if err.code() == git2::ErrorCode::NotFound
				&& std::env::var_os("GIT_DIR").is_some() =>
		{
			Repository::open_from_env()?
		}
		Err(err) => return Err(err.into()),
	};

	if let Some(workdir) = repo_path.workdir() {
		repo.set_workdir(workdir, false)?;
	}

	Ok(repo)
}
