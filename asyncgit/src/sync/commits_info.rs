use std::fmt::Display;

use super::RepoPath;
use crate::{
	error::Result,
	sync::{commit_details::get_author_of_commit, repository::repo},
};
use git2::{Oid, Repository};
use scopetime::scope_time;
use unicode_truncate::UnicodeTruncateStr;

/// identifies a single commit
#[derive(
	Debug, Copy, Clone, PartialEq, Eq, Hash, Ord, PartialOrd,
)]
pub struct CommitId(Oid);

impl Default for CommitId {
	fn default() -> Self {
		Self(Oid::ZERO_SHA1)
	}
}

impl CommitId {
	/// create new `CommitId`
	pub const fn new(id: Oid) -> Self {
		Self(id)
	}

	///
	pub(crate) const fn get_oid(self) -> Oid {
		self.0
	}

	/// 7 chars short hash
	pub fn get_short_string(&self) -> String {
		let mut s = self.to_string();
		s.truncate(7);
		s
	}

	/// Tries to retrieve the `CommitId` form the revision if exists in the given repository
	pub fn from_revision(
		repo_path: &RepoPath,
		revision: &str,
	) -> Result<Self> {
		scope_time!("CommitId::from_revision");

		let repo = repo(repo_path)?;

		let commit_obj = repo.revparse_single(revision)?;
		Ok(commit_obj.id().into())
	}

	/// Tries to convert a &str representation of a commit id into
	/// a `CommitId`
	pub fn from_str_unchecked(commit_id_str: &str) -> Result<Self> {
		match Oid::from_str(commit_id_str) {
			Err(e) => Err(crate::Error::Generic(format!(
				"Could not convert {}",
				e.message()
			))),
			Ok(v) => Ok(Self::new(v)),
		}
	}
}

impl Display for CommitId {
	fn fmt(
		&self,
		f: &mut std::fmt::Formatter<'_>,
	) -> std::fmt::Result {
		write!(f, "{}", self.0)
	}
}

impl From<CommitId> for Oid {
	fn from(id: CommitId) -> Self {
		id.0
	}
}

impl From<Oid> for CommitId {
	fn from(id: Oid) -> Self {
		Self::new(id)
	}
}

///
#[derive(Debug, Clone)]
pub struct CommitInfo {
	///
	pub message: String,
	///
	pub time: i64,
	///
	pub author: String,
	///
	pub id: CommitId,
}

///
pub fn get_commits_info(
	repo_path: &RepoPath,
	ids: &[CommitId],
	message_length_limit: usize,
) -> Result<Vec<CommitInfo>> {
	scope_time!("get_commits_info");

	let repo = repo(repo_path)?;
	get_commits_info_repo(&repo, ids, message_length_limit)
}

pub(super) fn get_commits_info_repo(
	repo: &Repository,
	ids: &[CommitId],
	message_length_limit: usize,
) -> Result<Vec<CommitInfo>> {
	let mailmap = repo.mailmap()?;
	let mut res = Vec::with_capacity(ids.len());

	for id in ids {
		let c = repo.find_commit((*id).into())?;
		let message = get_message(&c, Some(message_length_limit));
		let author = get_author_of_commit(&c, &mailmap)
			.name()
			.ok()
			.map_or_else(
				|| String::from("<unknown>"),
				String::from,
			);
		res.push(CommitInfo {
			message,
			author,
			time: c.time().seconds(),
			id: CommitId(c.id()),
		});
	}

	Ok(res)
}

/// Full messages from the most recent commits reachable from HEAD.
/// Repositories without any commits return an empty list.
pub fn get_recent_commit_messages(
	repo_path: &RepoPath,
	limit: usize,
) -> Result<Vec<String>> {
	let repo = repo(repo_path)?;
	let head = match repo.head() {
		Ok(head) => head,
		Err(error)
			if matches!(
				error.code(),
				git2::ErrorCode::UnbornBranch
					| git2::ErrorCode::NotFound
			) =>
		{
			return Ok(Vec::new());
		}
		Err(error) => return Err(error.into()),
	};
	let mut walk = repo.revwalk()?;
	walk.set_sorting(git2::Sort::TOPOLOGICAL | git2::Sort::TIME)?;
	walk.push(head.peel_to_commit()?.id())?;
	walk.take(limit)
		.map(|id| {
			let commit = repo.find_commit(id?)?;
			Ok(get_message(&commit, None))
		})
		.collect()
}

///
pub fn get_commit_info(
	repo_path: &RepoPath,
	commit_id: &CommitId,
) -> Result<CommitInfo> {
	scope_time!("get_commit_info");

	let repo = repo(repo_path)?;
	let mailmap = repo.mailmap()?;
	let commit = repo.find_commit((*commit_id).into())?;

	let message = get_message(&commit, None);
	let author_sig = get_author_of_commit(&commit, &mailmap);
	let author =
		String::from_utf8_lossy(author_sig.name_bytes()).into_owned();

	Ok(CommitInfo {
		message,
		author,
		time: commit.time().seconds(),
		id: CommitId::new(commit.id()),
	})
}

/// if `message_limit` is set the message will be
/// limited to the first line and truncated to fit
pub fn get_message(
	c: &git2::Commit,
	message_limit: Option<usize>,
) -> String {
	let msg = String::from_utf8_lossy(c.message_bytes());
	let msg = msg.trim();

	message_limit.map_or_else(
		|| msg.to_string(),
		|limit| {
			let msg = msg.lines().next().unwrap_or_default();
			msg.unicode_truncate(limit).0.to_string()
		},
	)
}

#[cfg(test)]
mod tests {
	use super::{get_commits_info, get_recent_commit_messages};
	use crate::{
		error::Result,
		sync::{
			commit, stage_add_file, tests::repo_init_empty,
			utils::get_head_repo, CommitId, RepoPath,
		},
	};
	use std::{fs::File, io::Write, path::Path};

	#[test]
	fn recent_messages_preserve_language_body_order_and_limit() {
		let (dir, repo) = repo_init_empty().unwrap();
		let repo_path = dir.path().to_path_buf().into();
		let tree_id = repo.index().unwrap().write_tree().unwrap();
		let tree = repo.find_tree(tree_id).unwrap();
		let sig = repo.signature().unwrap();
		let messages = [
			"feat: 添加搜索\n\n支持中文提交日志。\n\n- 增加过滤\n- 保留格式",
			"fix(ui): 修复光标位置\n\n恢复输入光标。",
			"docs: 更新说明",
		];
		let mut parent_id = None;
		for message in messages {
			let parent =
				parent_id.map(|id| repo.find_commit(id).unwrap());
			let parents = parent.iter().collect::<Vec<_>>();
			parent_id = Some(
				repo.commit(
					Some("HEAD"),
					&sig,
					&sig,
					message,
					&tree,
					&parents,
				)
				.unwrap(),
			);
		}
		// A commit on an unrelated branch must not become a style example.
		repo.commit(
			Some("refs/heads/unrelated"),
			&sig,
			&sig,
			"unrelated style",
			&tree,
			&[],
		)
		.unwrap();
		assert_eq!(
			get_recent_commit_messages(&repo_path, 10).unwrap(),
			messages.into_iter().rev().collect::<Vec<_>>()
		);
		assert_eq!(
			get_recent_commit_messages(&repo_path, 2).unwrap(),
			vec![messages[2], messages[1]]
		);
		assert!(get_recent_commit_messages(&repo_path, 0)
			.unwrap()
			.is_empty());
		repo.set_head_detached(parent_id.unwrap()).unwrap();
		assert_eq!(
			get_recent_commit_messages(&repo_path, 1).unwrap(),
			vec![messages[2]]
		);
	}

	#[test]
	fn recent_messages_allow_initial_commit() {
		let (dir, _repo) = repo_init_empty().unwrap();
		let repo_path = dir.path().to_path_buf().into();
		assert!(get_recent_commit_messages(&repo_path, 10)
			.unwrap()
			.is_empty());
	}

	#[test]
	fn test_log() -> Result<()> {
		let file_path = Path::new("foo");
		let (_td, repo) = repo_init_empty().unwrap();
		let root = repo.path().parent().unwrap();
		let repo_path: &RepoPath =
			&root.as_os_str().to_str().unwrap().into();

		File::create(root.join(file_path))?.write_all(b"a")?;
		stage_add_file(repo_path, file_path).unwrap();
		let c1 = commit(repo_path, "commit1").unwrap();
		File::create(root.join(file_path))?.write_all(b"a")?;
		stage_add_file(repo_path, file_path).unwrap();
		let c2 = commit(repo_path, "commit2").unwrap();

		let res = get_commits_info(repo_path, &[c2, c1], 50).unwrap();

		assert_eq!(res.len(), 2);
		assert_eq!(res[0].message.as_str(), "commit2");
		assert_eq!(res[0].author.as_str(), "name");
		assert_eq!(res[1].message.as_str(), "commit1");

		File::create(root.join(".mailmap"))?
			.write_all(b"new name <newemail> <email>")?;
		let res = get_commits_info(repo_path, &[c2], 50).unwrap();

		assert_eq!(res[0].author.as_str(), "new name");

		Ok(())
	}

	#[test]
	fn test_log_first_msg_line() -> Result<()> {
		let file_path = Path::new("foo");
		let (_td, repo) = repo_init_empty().unwrap();
		let root = repo.path().parent().unwrap();
		let repo_path: &RepoPath =
			&root.as_os_str().to_str().unwrap().into();

		File::create(root.join(file_path))?.write_all(b"a")?;
		stage_add_file(repo_path, file_path).unwrap();
		let c1 = commit(repo_path, "subject\nbody").unwrap();

		let res = get_commits_info(repo_path, &[c1], 50).unwrap();

		assert_eq!(res.len(), 1);
		assert_eq!(res[0].message.as_str(), "subject");

		Ok(())
	}

	#[test]
	fn test_invalid_utf8() -> Result<()> {
		let file_path = Path::new("foo");
		let (_td, repo) = repo_init_empty().unwrap();
		let root = repo.path().parent().unwrap();
		let repo_path: &RepoPath =
			&root.as_os_str().to_str().unwrap().into();

		File::create(root.join(file_path))?.write_all(b"a")?;
		stage_add_file(repo_path, file_path).unwrap();

		// Write a raw commit object with non-UTF-8 message bytes safely via ODB
		let tree_id = repo.index().unwrap().write_tree().unwrap();
		let mut raw = format!(
			"tree {tree_id}\nauthor name <email> 0 +0000\ncommitter name <email> 0 +0000\n\n"
		)
		.into_bytes();
		raw.extend_from_slice(b"test msg \xc3\x73");
		let oid = repo
			.odb()
			.unwrap()
			.write(git2::ObjectType::Commit, &raw)
			.unwrap();
		let head_ref = repo
			.find_reference("HEAD")
			.ok()
			.and_then(|r| {
				r.symbolic_target()
					.ok()
					.flatten()
					.map(str::to_owned)
			})
			.unwrap_or_else(|| "refs/heads/master".to_owned());
		repo.reference(&head_ref, oid, true, "raw commit").unwrap();

		let res = get_commits_info(
			repo_path,
			&[get_head_repo(&repo).unwrap()],
			50,
		)
		.unwrap();

		assert_eq!(res.len(), 1);
		dbg!(&res[0].message);
		assert!(res[0].message.starts_with("test msg"));

		Ok(())
	}

	#[test]
	fn test_get_commit_from_revision() -> Result<()> {
		let (_td, repo) = repo_init_empty().unwrap();
		let root = repo.path().parent().unwrap();
		let repo_path: &RepoPath =
			&root.as_os_str().to_str().unwrap().into();

		let foo_file = Path::new("foo");
		File::create(root.join(foo_file))?.write_all(b"a")?;
		stage_add_file(repo_path, foo_file).unwrap();
		let c1 = commit(repo_path, "subject: foo\nbody").unwrap();
		let c1_rev = c1.get_short_string();

		assert_eq!(
			CommitId::from_revision(repo_path, c1_rev.as_str())
				.unwrap(),
			c1
		);

		const FOREIGN_HASH: &str =
			"d6d7d55cb6e4ba7301d6a11a657aab4211e5777e";
		assert!(
			CommitId::from_revision(repo_path, FOREIGN_HASH).is_err()
		);

		Ok(())
	}
}
