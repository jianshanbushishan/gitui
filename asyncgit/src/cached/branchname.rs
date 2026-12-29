use crate::{
	error::Result,
	sync::{self, branch::get_branch_name_repo, RepoPathRef},
};

/// Lightweight cached reader for the current checked-out branch name.
/// Avoids peeling `HEAD` to a commit object on every lookup.
pub struct BranchName {
	last_result: Option<String>,
	repo: RepoPathRef,
}

impl BranchName {
	///
	pub const fn new(repo: RepoPathRef) -> Self {
		Self {
			repo,
			last_result: None,
		}
	}

	///
	pub fn lookup(&mut self) -> Result<String> {
		self.last_result = None;
		let repo = sync::repo(&self.repo.borrow())?;
		let branch_name = get_branch_name_repo(&repo)?;
		self.last_result = Some(branch_name.clone());
		Ok(branch_name)
	}

	///
	pub fn last(&self) -> Option<String> {
		self.last_result.clone()
	}

	/// Borrow the cached branch name without allocating.
	pub fn last_str(&self) -> Option<&str> {
		self.last_result.as_deref()
	}
}
