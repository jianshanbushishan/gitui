//! Lightweight atomic in-memory interactive rebase engine.
//!
//! Supports `pick`, `reword`, `squash`, `fixup`, `drop`, and reordering
//! over a linear commit range `base..=HEAD`. The entire rewritten commit
//! graph is constructed in the ODB before touching the branch ref, index,
//! or working tree; if any step conflicts, the repository is left 100%
//! untouched with detailed conflict diagnostics.

use super::{
	commit::signature_allow_undefined_name,
	commit_details::get_author_of_commit,
	commits_info::get_message,
	lfs,
	repository::repo,
	sign::{create_signed_commit, Sign, SignBuilder},
	utils::get_head_repo,
	CommitId, RepoPath,
};
use crate::error::{Error, Result};
use git2::{
	build::CheckoutBuilder, Commit, Oid, Repository, RepositoryState,
	Signature, StatusOptions, StatusShow, Tree,
};
use scopetime::scope_time;
use std::collections::BTreeSet;

/// Maximum commits included in a single interactive rebase session.
pub const MAX_INTERACTIVE_REBASE_COMMITS: usize = 100;

/// Ensures the repository is in `Clean` state and has no tracked staged
/// or unstaged modifications. Untracked files are allowed (safe checkout
/// refuses to overwrite colliding untracked files).
pub(super) fn ensure_clean_worktree_and_index(
	repo: &Repository,
) -> Result<()> {
	if repo.state() != RepositoryState::Clean {
		return Err(Error::Generic(format!(
			"repository has an unfinished operation in progress ({:?})",
			repo.state()
		)));
	}

	if repo.is_bare() && !repo.is_worktree() {
		return Err(Error::NoWorkDir);
	}

	let mut opts = StatusOptions::new();
	// A staged rename is already dirty as a deletion and an addition.
	// Skip similarity matching when all we need is a clean/dirty check.
	opts.show(StatusShow::IndexAndWorkdir)
		.include_untracked(false);

	let statuses = repo.statuses(Some(&mut opts))?;
	if !statuses.is_empty() {
		return Err(Error::UncommittedChanges);
	}

	Ok(())
}

/// Operation to execute on a commit during interactive rebase.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum RebaseAction {
	/// Keep commit as-is.
	Pick,
	/// Keep commit changes and replace its commit message.
	Reword,
	/// Fold commit changes into the previous kept commit and combine messages.
	Squash,
	/// Fold commit changes into the previous kept commit and discard this message.
	Fixup,
	/// Drop commit from history.
	Drop,
}

impl RebaseAction {
	/// Cycles through available actions in editor order.
	#[must_use]
	pub const fn next(self) -> Self {
		match self {
			Self::Pick => Self::Reword,
			Self::Reword => Self::Squash,
			Self::Squash => Self::Fixup,
			Self::Fixup => Self::Drop,
			Self::Drop => Self::Pick,
		}
	}

	/// Short lowercase git-todo verb name.
	#[must_use]
	pub const fn label(self) -> &'static str {
		match self {
			Self::Pick => "pick",
			Self::Reword => "reword",
			Self::Squash => "squash",
			Self::Fixup => "fixup",
			Self::Drop => "drop",
		}
	}
}

/// A single step in an interactive rebase plan (ordered oldest to newest).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebaseStep {
	/// Original commit ID.
	pub id: CommitId,
	/// Action to apply.
	pub action: RebaseAction,
	/// Message to use for `Reword` (or appended text for `Squash`).
	pub message: String,
}

/// Execution plan passed to [`execute_interactive_rebase`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InteractiveRebasePlan {
	/// Parent commit immediately before the oldest commit in the range
	/// (`None` when rebasing from the root commit).
	pub base: Option<CommitId>,
	/// Expected `HEAD` when the plan was prepared.
	pub expected_head: CommitId,
	/// Ordered steps from oldest (applied first) to newest (applied last).
	pub steps: Vec<RebaseStep>,
}

/// Commit metadata presented in the interactive rebase editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebaseCommitSummary {
	/// Commit ID.
	pub id: CommitId,
	/// 7-character short hash.
	pub short_hash: String,
	/// Author display name.
	pub author: String,
	/// Single-line commit subject.
	pub summary: String,
	/// Full commit message.
	pub full_message: String,
}

/// Prepared linear range ready for interactive editing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedInteractiveRebase {
	/// Parent commit immediately before `commits[0]` (`None` if root commit).
	pub base: Option<CommitId>,
	/// `HEAD` commit ID at preparation time.
	pub head: CommitId,
	/// Commits in application order: oldest first, `head` last.
	pub commits: Vec<RebaseCommitSummary>,
}

/// Validation failure reasons for an [`InteractiveRebasePlan`].
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum PlanValidationError {
	/// Plan has zero steps.
	EmptyPlan,
	/// All commits are dropped and there is no parent base commit.
	CannotDropAllFromRoot,
	/// The first non-dropped commit is `Squash` or `Fixup`.
	FirstKeptCannotSquashOrFixup,
	/// A `Reword` step has an empty or whitespace-only message.
	EmptyRewordMessage,
}

impl PlanValidationError {
	/// Default English diagnostic message.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::EmptyPlan => "interactive rebase plan is empty",
			Self::CannotDropAllFromRoot => {
				"cannot drop all commits from root"
			}
			Self::FirstKeptCannotSquashOrFixup => {
				"first kept commit cannot be squash or fixup"
			}
			Self::EmptyRewordMessage => {
				"reword commit message cannot be empty"
			}
		}
	}
}

/// Validates an [`InteractiveRebasePlan`] without touching the repository.
pub fn validate_interactive_rebase_plan(
	plan: &InteractiveRebasePlan,
) -> std::result::Result<(), PlanValidationError> {
	if plan.steps.is_empty() {
		return Err(PlanValidationError::EmptyPlan);
	}

	let first_kept =
		plan.steps.iter().find(|s| s.action != RebaseAction::Drop);

	match first_kept {
		None => {
			if plan.base.is_none() {
				return Err(
					PlanValidationError::CannotDropAllFromRoot,
				);
			}
		}
		Some(step)
			if matches!(
				step.action,
				RebaseAction::Squash | RebaseAction::Fixup
			) =>
		{
			return Err(
				PlanValidationError::FirstKeptCannotSquashOrFixup,
			);
		}
		Some(_) => {}
	}

	for step in &plan.steps {
		if step.action == RebaseAction::Reword
			&& step.message.trim().is_empty()
		{
			return Err(PlanValidationError::EmptyRewordMessage);
		}
	}

	Ok(())
}

/// Return the nonempty first-parent range, newest first, without reading messages.
pub(super) fn linear_range(
	repo: &Repository,
	oldest_inclusive: CommitId,
	max_commits: usize,
) -> Result<Vec<Commit<'_>>> {
	let head_commit = repo.head()?.peel_to_commit()?;

	let limit = max_commits.max(1);
	let mut commits = Vec::new();
	let mut cur = head_commit;

	loop {
		let cur_id = CommitId::new(cur.id());
		if cur.parent_count() > 1 {
			return Err(Error::Generic(format!(
				"interactive rebase does not support merge commits in range ({})",
				cur_id.get_short_string()
			)));
		}

		if cur_id == oldest_inclusive {
			commits.push(cur);
			return Ok(commits);
		}

		if commits.len() + 1 >= limit {
			return Err(Error::Generic(format!(
				"interactive rebase range exceeds {limit} commits"
			)));
		}

		if cur.parent_count() == 0 {
			return Err(Error::Generic(
				"selected commit is not an ancestor of HEAD on the first-parent line"
					.to_string(),
			));
		}

		let parent = cur.parent(0)?;
		commits.push(cur);
		cur = parent;
	}
}

/// Loads the linear commit range `oldest_inclusive..=HEAD` for interactive rebase.
///
/// Rejects dirty working trees/indexes, merge commits inside the range,
/// commits not on the first-parent chain of `HEAD`, and ranges larger
/// than `max_commits`.
pub fn prepare_interactive_rebase(
	repo_path: &RepoPath,
	oldest_inclusive: CommitId,
	max_commits: usize,
) -> Result<PreparedInteractiveRebase> {
	scope_time!("prepare_interactive_rebase");

	let repo = repo(repo_path)?;
	ensure_clean_worktree_and_index(&repo)?;

	let range = linear_range(&repo, oldest_inclusive, max_commits)?;
	let head_id = CommitId::new(range[0].id());
	let base = range
		.last()
		.and_then(|commit| commit.parent_ids().next())
		.map(CommitId::new);
	let mailmap = repo.mailmap()?;
	let mut commits = Vec::with_capacity(range.len());
	for cur in range {
		let cur_id = CommitId::new(cur.id());
		let author = get_author_of_commit(&cur, &mailmap)
			.name()
			.ok()
			.map_or_else(|| String::from("<unknown>"), String::from);
		let full_message = get_message(&cur, None);
		let summary = get_message(&cur, Some(120));

		commits.push(RebaseCommitSummary {
			id: cur_id,
			short_hash: cur_id.get_short_string(),
			author,
			summary,
			full_message,
		});
	}

	commits.reverse();

	Ok(PreparedInteractiveRebase {
		base,
		head: head_id,
		commits,
	})
}

fn empty_tree(repo: &Repository) -> Result<Tree<'_>> {
	let id = repo.treebuilder(None)?.write()?;
	Ok(repo.find_tree(id)?)
}

fn replay_commit_tree<'repo>(
	repo: &'repo Repository,
	orig: &Commit<'repo>,
	onto_tip: Option<Oid>,
) -> Result<Tree<'repo>> {
	let ancestor_tree = if orig.parent_count() >= 1 {
		orig.parent(0)?.tree()?
	} else {
		empty_tree(repo)?
	};
	let our_tree = match onto_tip {
		Some(oid) => repo.find_commit(oid)?.tree()?,
		None => empty_tree(repo)?,
	};
	let their_tree = orig.tree()?;

	let mut idx = repo.merge_trees(
		&ancestor_tree,
		&our_tree,
		&their_tree,
		None,
	)?;

	if idx.has_conflicts() {
		let mut paths = BTreeSet::new();
		for conflict in idx.conflicts()? {
			let entry = conflict?;
			let path_bytes = entry
				.our
				.as_ref()
				.or(entry.their.as_ref())
				.or(entry.ancestor.as_ref())
				.map(|e| e.path.as_slice());
			if let Some(bytes) = path_bytes {
				paths.insert(
					String::from_utf8_lossy(bytes).into_owned(),
				);
			}
		}

		let shown: Vec<String> =
			paths.iter().take(5).cloned().collect();
		let extra = paths.len().saturating_sub(shown.len());
		let path_summary = if shown.is_empty() {
			String::from("<unknown file>")
		} else if extra > 0 {
			format!("{} (+{extra} more)", shown.join(", "))
		} else {
			shown.join(", ")
		};
		let short = CommitId::new(orig.id()).get_short_string();
		let subject = get_message(orig, Some(60));
		return Err(Error::Generic(format!(
			"Conflict applying {short} ({subject}) in {path_summary}. Repository left unchanged."
		)));
	}

	let tree_id = idx.write_tree_to(repo)?;
	Ok(repo.find_tree(tree_id)?)
}

fn write_detached_commit(
	repo: &Repository,
	author: &Signature<'_>,
	committer: &Signature<'_>,
	msg: &str,
	tree: &Tree<'_>,
	parent: Option<&Commit<'_>>,
	signer: Option<&dyn Sign>,
) -> Result<Oid> {
	let parents: Vec<&Commit<'_>> = parent.into_iter().collect();
	if let Some(signer) = signer {
		create_signed_commit(
			repo, signer, author, committer, msg, tree, &parents,
		)
	} else {
		Ok(repo.commit(
			None, author, committer, msg, tree, &parents,
		)?)
	}
}

fn apply_rebase_step(
	repo: &Repository,
	step: &RebaseStep,
	committer: &Signature<'_>,
	signer: Option<&dyn Sign>,
	current_tip: &mut Option<Oid>,
	can_fast_forward: &mut bool,
) -> Result<()> {
	if step.action == RebaseAction::Drop {
		*can_fast_forward = false;
		return Ok(());
	}

	let orig = repo.find_commit(step.id.into())?;
	if orig.parent_count() > 1 {
		return Err(Error::Generic(format!(
			"interactive rebase does not support merge commits ({})",
			step.id.get_short_string()
		)));
	}

	let orig_parent_id = orig.parent_id(0).ok();
	let orig_msg =
		String::from_utf8_lossy(orig.message_bytes()).into_owned();

	match step.action {
		RebaseAction::Pick => {
			if *can_fast_forward && orig_parent_id == *current_tip {
				*current_tip = Some(orig.id());
				return Ok(());
			}
			*can_fast_forward = false;

			let tree =
				replay_commit_tree(repo, &orig, *current_tip)?;
			let parent = current_tip
				.map(|oid| repo.find_commit(oid))
				.transpose()?;
			let new_oid = write_detached_commit(
				repo,
				&orig.author(),
				committer,
				&orig_msg,
				&tree,
				parent.as_ref(),
				signer,
			)?;
			*current_tip = Some(new_oid);
		}
		RebaseAction::Reword => {
			*can_fast_forward = false;

			let tree = if orig_parent_id == *current_tip {
				orig.tree()?
			} else {
				replay_commit_tree(repo, &orig, *current_tip)?
			};
			let parent = current_tip
				.map(|oid| repo.find_commit(oid))
				.transpose()?;
			let new_oid = write_detached_commit(
				repo,
				&orig.author(),
				committer,
				&step.message,
				&tree,
				parent.as_ref(),
				signer,
			)?;
			*current_tip = Some(new_oid);
		}
		RebaseAction::Squash | RebaseAction::Fixup => {
			*can_fast_forward = false;

			let tip_oid = current_tip.ok_or_else(|| {
				Error::Generic(
					PlanValidationError::FirstKeptCannotSquashOrFixup
						.as_str()
						.to_string(),
				)
			})?;
			let tip_commit = repo.find_commit(tip_oid)?;
			let tree =
				replay_commit_tree(repo, &orig, Some(tip_oid))?;
			let squashed_parent = tip_commit.parent(0).ok();
			let tip_msg =
				String::from_utf8_lossy(tip_commit.message_bytes());
			let combined_msg = if step.action == RebaseAction::Squash
			{
				let extra = if step.message.trim().is_empty() {
					orig_msg.trim()
				} else {
					step.message.trim()
				};
				format!("{}\n\n{}", tip_msg.trim_end(), extra)
			} else {
				tip_msg.into_owned()
			};

			let new_oid = write_detached_commit(
				repo,
				&tip_commit.author(),
				committer,
				&combined_msg,
				&tree,
				squashed_parent.as_ref(),
				signer,
			)?;
			*current_tip = Some(new_oid);
		}
		RebaseAction::Drop => unreachable!(),
	}

	Ok(())
}

/// Atomically executes an [`InteractiveRebasePlan`] in memory and updates
/// `HEAD`, index, and working tree only if every step applies cleanly.
pub fn execute_interactive_rebase(
	repo_path: &RepoPath,
	plan: &InteractiveRebasePlan,
) -> Result<CommitId> {
	scope_time!("execute_interactive_rebase");

	validate_interactive_rebase_plan(plan)
		.map_err(|e| Error::Generic(e.as_str().to_string()))?;

	let repo = repo(repo_path)?;
	ensure_clean_worktree_and_index(&repo)?;
	lfs::guard(&repo, "Interactive rebase", None)?;

	let current_head = get_head_repo(&repo)?;
	if current_head != plan.expected_head {
		return Err(Error::Generic(
			"HEAD changed since the interactive rebase plan was prepared"
				.to_string(),
		));
	}

	let head_ref_name = {
		let head = repo.head()?;
		if head.is_branch() {
			head.name().ok().map(str::to_owned)
		} else {
			None
		}
	};

	let config = repo.config()?;
	let committer = signature_allow_undefined_name(&repo)?;
	let signer = if config.get_bool("commit.gpgsign").unwrap_or(false)
	{
		Some(SignBuilder::from_gitconfig(&repo, &config)?)
	} else {
		None
	};

	let mut current_tip: Option<Oid> =
		plan.base.map(CommitId::get_oid);
	let mut can_fast_forward = true;

	for step in &plan.steps {
		apply_rebase_step(
			&repo,
			step,
			&committer,
			signer.as_deref(),
			&mut current_tip,
			&mut can_fast_forward,
		)?;
	}

	let new_head_oid = current_tip.ok_or_else(|| {
		Error::Generic(
			PlanValidationError::CannotDropAllFromRoot
				.as_str()
				.to_string(),
		)
	})?;

	if new_head_oid == plan.expected_head.get_oid() {
		return Ok(CommitId::new(new_head_oid));
	}

	// Safely checkout target tree BEFORE moving branch ref so an
	// untracked-file collision aborts cleanly without moving HEAD.
	let new_commit = repo.find_commit(new_head_oid)?;
	let mut checkout_opts = CheckoutBuilder::new();
	checkout_opts.safe();
	repo.checkout_tree(
		new_commit.as_object(),
		Some(&mut checkout_opts),
	)?;

	if let Some(ref_name) = head_ref_name {
		let mut branch_ref = repo.find_reference(&ref_name)?;
		branch_ref.set_target(
			new_head_oid,
			"rebase (interactive): finished",
		)?;
	} else {
		repo.set_head_detached(new_head_oid)?;
	}

	let mut index = repo.index()?;
	index.read_tree(&new_commit.tree()?)?;
	index.write()?;

	Ok(CommitId::new(new_head_oid))
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::sync::{
		get_commits_info,
		tests::{
			get_commit_ids, get_statuses, repo_init_empty,
			write_commit_file,
		},
		utils::{repo_read_file, repo_write_file},
	};
	use pretty_assertions::assert_eq;

	fn plan_from_prepared(
		prep: &PreparedInteractiveRebase,
	) -> InteractiveRebasePlan {
		InteractiveRebasePlan {
			base: prep.base,
			expected_head: prep.head,
			steps: prep
				.commits
				.iter()
				.map(|c| RebaseStep {
					id: c.id,
					action: RebaseAction::Pick,
					message: c.full_message.clone(),
				})
				.collect(),
		}
	}

	#[test]
	fn test_pick_fast_forward_preserves_shas() {
		let (_td, repo) = repo_init_empty().unwrap();
		let root = repo.path().parent().unwrap();
		let repo_path: &RepoPath =
			&root.as_os_str().to_str().unwrap().into();

		let c1 = write_commit_file(&repo, "a.txt", "1\n", "c1");
		let c2 = write_commit_file(&repo, "b.txt", "2\n", "c2");
		let c3 = write_commit_file(&repo, "c.txt", "3\n", "c3");

		let prep =
			prepare_interactive_rebase(repo_path, c2, 50).unwrap();
		assert_eq!(prep.base, Some(c1));
		assert_eq!(prep.commits.len(), 2);
		assert_eq!(prep.commits[0].id, c2);
		assert_eq!(prep.commits[1].id, c3);

		let plan = plan_from_prepared(&prep);
		let new_head =
			execute_interactive_rebase(repo_path, &plan).unwrap();
		assert_eq!(new_head, c3);
		assert_eq!(get_commit_ids(&repo, 10), vec![c3, c2, c1]);
	}

	#[test]
	fn test_reword_squash_fixup_drop_and_reorder() {
		let (_td, repo) = repo_init_empty().unwrap();
		let root = repo.path().parent().unwrap();
		let repo_path: &RepoPath =
			&root.as_os_str().to_str().unwrap().into();

		let base = write_commit_file(&repo, "base.txt", "0\n", "base");
		let c1 = write_commit_file(&repo, "f1.txt", "1\n", "first");
		let c2 =
			write_commit_file(&repo, "f2.txt", "2\n", "squash me");
		let c3 = write_commit_file(&repo, "drop.txt", "x\n", "drop");
		let c4 =
			write_commit_file(&repo, "f4.txt", "4\n", "independent");
		let c5 = write_commit_file(&repo, "f4.txt", "4b\n", "fixup");

		let prep =
			prepare_interactive_rebase(repo_path, c1, 50).unwrap();
		assert_eq!(prep.base, Some(base));
		assert_eq!(prep.commits.len(), 5);

		// Reorder independent+fixup BEFORE reworded+squashed, drop c3:
		// [c4 (Pick), c5 (Fixup), c1 (Reword), c2 (Squash), c3 (Drop)]
		let plan = InteractiveRebasePlan {
			base: prep.base,
			expected_head: prep.head,
			steps: vec![
				RebaseStep {
					id: c4,
					action: RebaseAction::Pick,
					message: "independent".into(),
				},
				RebaseStep {
					id: c5,
					action: RebaseAction::Fixup,
					message: "fixup".into(),
				},
				RebaseStep {
					id: c1,
					action: RebaseAction::Reword,
					message: "feat: rewritten first".into(),
				},
				RebaseStep {
					id: c2,
					action: RebaseAction::Squash,
					message: "squash details".into(),
				},
				RebaseStep {
					id: c3,
					action: RebaseAction::Drop,
					message: "drop".into(),
				},
			],
		};

		let new_head =
			execute_interactive_rebase(repo_path, &plan).unwrap();
		assert_eq!(get_head_repo(&repo).unwrap(), new_head);
		assert_eq!(get_statuses(repo_path), (0, 0));

		// Working tree reflects dropped file removed & all other files kept
		assert!(!root.join("drop.txt").exists());
		assert_eq!(repo_read_file(&repo, "f1.txt").unwrap(), "1\n");
		assert_eq!(repo_read_file(&repo, "f2.txt").unwrap(), "2\n");
		assert_eq!(repo_read_file(&repo, "f4.txt").unwrap(), "4b\n");

		// Resulting history: [new_head (c1+c2), prev (c4+c5), base]
		let ids = get_commit_ids(&repo, 10);
		assert_eq!(ids.len(), 3);
		assert_eq!(ids[2], base);

		let head_commit = repo.find_commit(ids[0].into()).unwrap();
		assert_eq!(
			head_commit.message().unwrap(),
			"feat: rewritten first\n\nsquash details"
		);

		let infos = get_commits_info(repo_path, &ids, 80).unwrap();
		assert_eq!(infos[1].message, "independent");
	}

	#[test]
	fn test_conflict_leaves_repo_completely_untouched() {
		let (_td, repo) = repo_init_empty().unwrap();
		let root = repo.path().parent().unwrap();
		let repo_path: &RepoPath =
			&root.as_os_str().to_str().unwrap().into();

		write_commit_file(&repo, "shared.txt", "line0\n", "base");
		let c1 =
			write_commit_file(&repo, "shared.txt", "line1\n", "c1");
		let c2 =
			write_commit_file(&repo, "shared.txt", "line2\n", "c2");

		let prep =
			prepare_interactive_rebase(repo_path, c1, 50).unwrap();
		// Dropping c1 makes c2's patch (line1 -> line2) conflict against base (line0)
		let plan = InteractiveRebasePlan {
			base: prep.base,
			expected_head: prep.head,
			steps: vec![
				RebaseStep {
					id: c1,
					action: RebaseAction::Drop,
					message: "c1".into(),
				},
				RebaseStep {
					id: c2,
					action: RebaseAction::Pick,
					message: "c2".into(),
				},
			],
		};

		let err =
			execute_interactive_rebase(repo_path, &plan).unwrap_err();
		let msg = err.to_string();
		assert!(msg.contains("Conflict applying"));
		assert!(msg.contains("shared.txt"));

		// HEAD, history, and working tree are 100% unchanged
		assert_eq!(get_head_repo(&repo).unwrap(), c2);
		assert_eq!(get_statuses(repo_path), (0, 0));
		assert_eq!(
			repo_read_file(&repo, "shared.txt").unwrap(),
			"line2\n"
		);
	}

	#[test]
	fn test_rebase_including_root_commit() {
		let (_td, repo) = repo_init_empty().unwrap();
		let root = repo.path().parent().unwrap();
		let repo_path: &RepoPath =
			&root.as_os_str().to_str().unwrap().into();

		let c1 = write_commit_file(&repo, "a.txt", "1\n", "root");
		let c2 = write_commit_file(&repo, "b.txt", "2\n", "second");

		let prep =
			prepare_interactive_rebase(repo_path, c1, 50).unwrap();
		assert_eq!(prep.base, None);
		assert_eq!(prep.commits.len(), 2);

		let plan = InteractiveRebasePlan {
			base: None,
			expected_head: prep.head,
			steps: vec![
				RebaseStep {
					id: c1,
					action: RebaseAction::Reword,
					message: "new root".into(),
				},
				RebaseStep {
					id: c2,
					action: RebaseAction::Squash,
					message: "folded second".into(),
				},
			],
		};

		let new_head =
			execute_interactive_rebase(repo_path, &plan).unwrap();
		let ids = get_commit_ids(&repo, 10);
		assert_eq!(ids, vec![new_head]);
		assert_eq!(repo_read_file(&repo, "a.txt").unwrap(), "1\n");
		assert_eq!(repo_read_file(&repo, "b.txt").unwrap(), "2\n");
		assert_eq!(
			repo.find_commit(new_head.into())
				.unwrap()
				.message()
				.unwrap(),
			"new root\n\nfolded second"
		);
	}

	#[test]
	fn rebase_allows_untracked_files_but_rejects_staged_renames() {
		let (_td, repo) = repo_init_empty().unwrap();
		let root = repo.workdir().unwrap();
		let repo_path = root.to_path_buf().into();
		let c1 = write_commit_file(&repo, "a.txt", "1\n", "c1");
		repo_write_file(&repo, "untracked.txt", "local\n").unwrap();
		let prepared =
			prepare_interactive_rebase(&repo_path, c1, 50).unwrap();

		std::fs::rename(root.join("a.txt"), root.join("b.txt"))
			.unwrap();
		let mut index = repo.index().unwrap();
		index.remove_path(std::path::Path::new("a.txt")).unwrap();
		index.add_path(std::path::Path::new("b.txt")).unwrap();
		index.write().unwrap();
		assert!(matches!(
			prepare_interactive_rebase(&repo_path, c1, 50),
			Err(Error::UncommittedChanges)
		));
		assert!(matches!(
			execute_interactive_rebase(
				&repo_path,
				&plan_from_prepared(&prepared)
			),
			Err(Error::UncommittedChanges)
		));
	}

	#[test]
	fn test_plan_validation_and_dirty_rejection() {
		let (_td, repo) = repo_init_empty().unwrap();
		let root = repo.path().parent().unwrap();
		let repo_path: &RepoPath =
			&root.as_os_str().to_str().unwrap().into();

		let c1 = write_commit_file(&repo, "a.txt", "1\n", "c1");

		let bad_plan = InteractiveRebasePlan {
			base: None,
			expected_head: c1,
			steps: vec![RebaseStep {
				id: c1,
				action: RebaseAction::Squash,
				message: "c1".into(),
			}],
		};
		assert_eq!(
			validate_interactive_rebase_plan(&bad_plan),
			Err(PlanValidationError::FirstKeptCannotSquashOrFixup)
		);

		let drop_root = InteractiveRebasePlan {
			base: None,
			expected_head: c1,
			steps: vec![RebaseStep {
				id: c1,
				action: RebaseAction::Drop,
				message: "c1".into(),
			}],
		};
		assert_eq!(
			validate_interactive_rebase_plan(&drop_root),
			Err(PlanValidationError::CannotDropAllFromRoot)
		);

		// Dirty tracked file rejected during prepare
		repo_write_file(&repo, "a.txt", "dirty\n").unwrap();
		assert!(matches!(
			prepare_interactive_rebase(repo_path, c1, 50),
			Err(Error::UncommittedChanges)
		));
	}
}
