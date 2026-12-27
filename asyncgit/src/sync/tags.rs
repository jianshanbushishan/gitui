use super::{
	commit_details::get_author_of_commit, commits_info::get_message,
	CommitId, RepoPath,
};
use crate::{error::Result, sync::repository::repo};
use scopetime::scope_time;
use std::collections::{BTreeMap, HashMap};

///
#[derive(Clone, Hash, PartialEq, Eq, Debug)]
pub struct Tag {
	/// tag name
	pub name: String,
	/// tag annotation
	pub annotation: Option<String>,
}

impl Tag {
	///
	pub fn new(name: &str) -> Self {
		Self {
			name: name.into(),
			annotation: None,
		}
	}
}

/// all tags pointing to a single commit
pub type CommitTags = Vec<Tag>;
/// hashmap of tag target commit hash to tag names
pub type Tags = BTreeMap<CommitId, CommitTags>;

///
#[derive(Clone)]
pub struct TagWithMetadata {
	///
	pub name: String,
	///
	pub author: String,
	///
	pub time: i64,
	///
	pub message: String,
	///
	pub commit_id: CommitId,
	///
	pub annotation: Option<String>,
}

static MAX_MESSAGE_WIDTH: usize = 100;

fn peel_tag_reference<'a>(
	repo: &'a git2::Repository,
	reference: &git2::Reference<'a>,
) -> Option<(git2::Commit<'a>, String, Option<String>)> {
	let fallback_name = reference.shorthand().ok()?.to_owned();
	let oid = reference.resolve().ok()?.target()?;
	let object = repo.find_object(oid, None).ok()?;

	match object.into_tag() {
		Ok(tag) => {
			let name = tag
				.name()
				.ok()
				.map_or(fallback_name, ToOwned::to_owned);
			let annotation = tag
				.message_bytes()
				.map(|b| String::from_utf8_lossy(b).into_owned());
			let commit = tag.as_object().peel_to_commit().ok()?;
			Some((commit, name, annotation))
		}
		Err(object) => {
			let commit = object.peel_to_commit().ok()?;
			Some((commit, fallback_name, None))
		}
	}
}

/// returns `Tags` type filled with all tags found in repo
pub fn get_tags(repo_path: &RepoPath) -> Result<Tags> {
	scope_time!("get_tags");

	let mut res = Tags::new();
	let repo = repo(repo_path)?;
	let references = repo.references_glob("refs/tags/*")?;

	for reference in references.flatten() {
		if let Some((commit, name, annotation)) =
			peel_tag_reference(&repo, &reference)
		{
			res.entry(CommitId::new(commit.id()))
				.or_default()
				.push(Tag { name, annotation });
		}
	}

	Ok(res)
}

///
pub fn get_tags_with_metadata(
	repo_path: &RepoPath,
) -> Result<Vec<TagWithMetadata>> {
	scope_time!("get_tags_with_metadata");

	let repo = repo(repo_path)?;
	let mailmap = repo.mailmap()?;
	let references = repo.references_glob("refs/tags/*")?;

	let mut commit_cache: HashMap<CommitId, (String, i64, String)> =
		HashMap::new();
	let mut tags: Vec<TagWithMetadata> = Vec::new();

	for reference in references.flatten() {
		if let Some((commit, name, annotation)) =
			peel_tag_reference(&repo, &reference)
		{
			let commit_id = CommitId::new(commit.id());
			let (author, time, message) = commit_cache
				.get(&commit_id)
				.cloned()
				.unwrap_or_else(|| {
					let author_sig =
						get_author_of_commit(&commit, &mailmap);
					let author = String::from_utf8_lossy(
						author_sig.name_bytes(),
					)
					.into_owned();
					let time = commit.time().seconds();
					let message =
						get_message(&commit, Some(MAX_MESSAGE_WIDTH));
					let entry = (author, time, message);
					commit_cache.insert(commit_id, entry.clone());
					entry
				});

			tags.push(TagWithMetadata {
				name,
				author,
				time,
				message,
				commit_id,
				annotation,
			});
		}
	}

	tags.sort_unstable_by_key(|b| std::cmp::Reverse(b.time));

	Ok(tags)
}

///
pub fn delete_tag(
	repo_path: &RepoPath,
	tag_name: &str,
) -> Result<()> {
	scope_time!("delete_tag");

	let repo = repo(repo_path)?;
	repo.tag_delete(tag_name)?;

	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::sync::tests::repo_init;
	use git2::ObjectType;

	#[test]
	fn test_smoke() {
		let (_td, repo) = repo_init().unwrap();
		let root = repo.path().parent().unwrap();
		let repo_path: &RepoPath =
			&root.as_os_str().to_str().unwrap().into();

		assert!(get_tags(repo_path).unwrap().is_empty());
	}

	#[test]
	fn test_multitags() {
		let (_td, repo) = repo_init().unwrap();
		let root = repo.path().parent().unwrap();
		let repo_path: &RepoPath =
			&root.as_os_str().to_str().unwrap().into();

		let sig = repo.signature().unwrap();
		let head_id = repo.head().unwrap().target().unwrap();
		let target = repo
			.find_object(
				repo.head().unwrap().target().unwrap(),
				Some(ObjectType::Commit),
			)
			.unwrap();

		repo.tag("a", &target, &sig, "", false).unwrap();
		repo.tag("b", &target, &sig, "", false).unwrap();

		assert_eq!(
			get_tags(repo_path).unwrap()[&CommitId::new(head_id)]
				.iter()
				.map(|t| &t.name)
				.collect::<Vec<_>>(),
			vec!["a", "b"]
		);

		let tags = get_tags_with_metadata(repo_path).unwrap();

		assert_eq!(tags.len(), 2);
		assert_eq!(tags[0].name, "a");
		assert_eq!(tags[0].message, "initial");
		assert_eq!(tags[1].name, "b");
		assert_eq!(tags[1].message, "initial");
		assert_eq!(tags[0].commit_id, tags[1].commit_id);

		delete_tag(repo_path, "a").unwrap();

		let tags = get_tags(repo_path).unwrap();

		assert_eq!(tags.len(), 1);

		delete_tag(repo_path, "b").unwrap();

		let tags = get_tags(repo_path).unwrap();

		assert_eq!(tags.len(), 0);
	}
}
