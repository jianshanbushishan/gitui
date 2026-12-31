//! Git LFS detection, pointer metadata and explicit object transfers.

mod download_progress;
mod scan_process;

pub use download_progress::DownloadProgress;

use super::{git_cli, repo, CommitId, RepoPath};
use crate::error::{Error, Result};
use git2::{ObjectType, Repository, TreeWalkMode, TreeWalkResult};
use rayon::prelude::*;
use serde::Deserialize;
use std::{
	collections::HashSet,
	ffi::OsStr,
	fs,
	io::Read,
	path::{Component, Path, PathBuf},
	sync::{
		atomic::{AtomicBool, Ordering},
		Mutex, OnceLock,
	},
	time::SystemTime,
};

const POINTER_LIMIT: usize = 1024;
type TreeCache = Vec<(PathBuf, git2::Oid, bool)>;
static TREE_CACHE: OnceLock<Mutex<TreeCache>> = OnceLock::new();

#[derive(Clone, Eq, PartialEq)]
struct IndexFingerprint {
	modified: Option<SystemTime>,
	file_len: u64,
	entry_count: usize,
}

struct CachedIndexAttrs {
	fingerprint: IndexFingerprint,
	has_lfsconfig: bool,
	gitattributes: Vec<(Vec<u8>, git2::Oid)>,
}

type IndexAttrCache = Vec<(PathBuf, CachedIndexAttrs)>;
static INDEX_ATTR_CACHE: OnceLock<Mutex<IndexAttrCache>> =
	OnceLock::new();
const INDEX_CACHE_MIN_ENTRIES: usize = 512;

/// Identity and size of the actual file represented by a Git LFS pointer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LfsPointer {
	/// SHA-256 of the actual file.
	pub oid: String,
	/// Declared size in bytes.
	pub size: u64,
}

/// Version to inspect for LFS metadata.
#[derive(Clone, Copy, Debug)]
pub enum LfsSource {
	/// Working file, falling back to its index pointer for identity.
	Worktree,
	/// Staged file.
	Index,
	/// File in a specific commit.
	Commit(CommitId),
}

/// Form of the selected file in the working tree.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LfsWorktree {
	/// There is no working file at this path.
	Missing,
	/// The working file contains a pointer.
	Pointer,
	/// The working file contains regular content.
	Content,
	/// No working-tree information is available.
	Unknown,
}

/// File metadata, separate from the Git modification state.
#[derive(Clone, Debug)]
pub struct LfsFileInfo {
	/// Pointer belonging to the selected version, if known.
	pub pointer: Option<LfsPointer>,
	/// Whether that pointer's object exists in the local LFS cache.
	pub local_object: Option<bool>,
	/// Form of the path in the working tree.
	pub worktree: LfsWorktree,
}

/// Installed client, effective filters and presence of a pre-push hook.
#[derive(Clone, Debug)]
pub struct LfsEnvironment {
	/// Version reported by Git LFS, when available.
	pub version: Option<String>,
	/// Effective clean and smudge filter setup.
	pub filters_ready: bool,
	/// Whether a pre-push hook is present. Custom hooks may chain to LFS.
	pub pre_push_hook: bool,
}

/// Parse a bounded Git LFS pointer without reading or downloading its object.
pub fn parse_pointer(bytes: &[u8]) -> Option<LfsPointer> {
	if bytes.len() >= POINTER_LIMIT {
		return None;
	}
	let text = std::str::from_utf8(bytes).ok()?;
	let mut lines = text.lines();
	if !matches!(
		lines.next()?,
		"version https://git-lfs.github.com/spec/v1"
			| "version https://hawser.github.com/spec/v1"
			| "version http://git-media.io/v/2"
	) {
		return None;
	}
	let mut oid = None;
	let mut size = None;
	for line in lines {
		if let Some(value) = line.strip_prefix("oid sha256:") {
			if oid.is_some() || !valid_oid(value) {
				return None;
			}
			oid = Some(value.to_owned());
		} else if let Some(value) = line.strip_prefix("size ") {
			if oid.is_none()
				|| size.is_some()
				|| !value.bytes().all(|b| b.is_ascii_digit())
			{
				return None;
			}
			size = u64::try_from(value.parse::<i64>().ok()?).ok();
		} else {
			let (key, value) =
				line.strip_prefix("ext-")?.split_once(" sha256:")?;
			let (priority, name) = key.split_once('-')?;
			if size.is_some()
				|| priority.parse::<u8>().ok()? > 9
				|| name.is_empty()
				|| !valid_oid(value)
			{
				return None;
			}
		}
	}
	Some(LfsPointer {
		oid: oid?,
		size: size?,
	})
}

fn valid_oid(value: &str) -> bool {
	value.len() == 64
		&& value
			.bytes()
			.all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn git(
	repo: &Repository,
	args: impl IntoIterator<Item = impl AsRef<OsStr>>,
	skip_smudge: bool,
) -> Result<Vec<u8>> {
	git_cli::checked(git_cli::output(repo, args, skip_smudge)?)
}

fn blob_pointer_in_odb(
	odb: &git2::Odb<'_>,
	id: git2::Oid,
) -> Result<Option<LfsPointer>> {
	let (size, kind) = odb.read_header(id)?;
	if kind != ObjectType::Blob || size >= POINTER_LIMIT {
		return Ok(None);
	}
	Ok(parse_pointer(odb.read(id)?.data()))
}

fn blob_pointer(
	repo: &Repository,
	id: git2::Oid,
) -> Option<LfsPointer> {
	let odb = repo.odb().ok()?;
	blob_pointer_in_odb(&odb, id).ok().flatten()
}

fn index_pointer(
	repo: &Repository,
	path: &Path,
) -> Option<LfsPointer> {
	blob_pointer(repo, repo.index().ok()?.get_path(path, 0)?.id)
}

fn tree_pointer(
	repo: &Repository,
	tree: &git2::Tree<'_>,
	path: &Path,
) -> Option<LfsPointer> {
	let entry = tree.get_path(path).ok()?;
	if !matches!(entry.filemode(), 0o100_644 | 0o100_755) {
		return None;
	}
	blob_pointer(repo, entry.id())
}

fn attributes_use_lfs(bytes: &[u8]) -> bool {
	bytes.split(|b| *b == b'\n').any(|line| {
		let mut fields = line
			.split(u8::is_ascii_whitespace)
			.filter(|s| !s.is_empty());
		fields.next().is_some_and(|first| !first.starts_with(b"#"))
			&& fields.any(|field| field == b"filter=lfs")
	})
}

fn attributes_file_uses_lfs(path: &Path) -> bool {
	fs::read(path).is_ok_and(|bytes| attributes_use_lfs(&bytes))
}

fn attributes_blob_uses_lfs(
	repo: &Repository,
	id: git2::Oid,
) -> bool {
	repo.find_blob(id)
		.is_ok_and(|blob| attributes_use_lfs(blob.content()))
}

/// Whether the current repository has LFS rules or repository-local LFS configuration.
pub fn is_repo(repo: &Repository) -> Result<bool> {
	is_repo_inner(repo, false)
}

/// A reused status handle needs a soft index refresh, but only when
/// config and worktree attributes did not already select native Git.
pub(super) fn is_status_repo(repo: &Repository) -> Result<bool> {
	is_repo_inner(repo, true)
}

fn is_repo_inner(repo: &Repository, refresh: bool) -> Result<bool> {
	let config = repo.config()?;
	if config.get_string("lfs.url").is_ok()
		|| config
			.get_path("core.attributesfile")
			.is_ok_and(|path| attributes_file_uses_lfs(&path))
		|| attributes_file_uses_lfs(
			&repo.commondir().join("info/attributes"),
		) || default_attributes_path()
		.is_some_and(|p| attributes_file_uses_lfs(&p))
	{
		return Ok(true);
	}
	let workdir = repo.workdir();
	if workdir.is_some_and(|p| {
		p.join(".lfsconfig").exists()
			|| attributes_file_uses_lfs(&p.join(".gitattributes"))
	}) {
		return Ok(true);
	}
	if !repo.is_bare() {
		let mut index = repo.index()?;
		if refresh {
			index.read(false)?;
		}
		if index.get_path(Path::new(".lfsconfig"), 0).is_some() {
			return Ok(true);
		}
		if let Some(root_attr) =
			index.get_path(Path::new(".gitattributes"), 0)
		{
			if attributes_blob_uses_lfs(repo, root_attr.id) {
				return Ok(true);
			}
		}

		if index_has_lfs_attrs(repo, &index, workdir)? {
			return Ok(true);
		}
	}
	if repo.head().is_ok() {
		return is_repo_at(repo, "HEAD");
	}
	Ok(false)
}

fn index_has_lfs_attrs(
	repo: &Repository,
	index: &git2::Index,
	workdir: Option<&Path>,
) -> Result<bool> {
	let entry_count = index.len();
	let index_path = index.path().map_or_else(|| repo.path().join("index"), Path::to_path_buf);
	let fingerprint = if entry_count >= INDEX_CACHE_MIN_ENTRIES {
		fs::metadata(&index_path).ok().map(|meta| IndexFingerprint {
			modified: meta.modified().ok(),
			file_len: meta.len(),
			entry_count,
		})
	} else {
		None
	};

	if let Some(ref fp) = fingerprint {
		let cache = INDEX_ATTR_CACHE.get_or_init(Mutex::default);
		if let Some(entry) = cache
			.lock()?
			.iter()
			.find(|(p, c)| p == &index_path && c.fingerprint == *fp)
		{
			if entry.1.has_lfsconfig {
				return Ok(true);
			}
			for (path_bytes, id) in &entry.1.gitattributes {
				if attributes_blob_uses_lfs(repo, *id)
					|| workdir
						.zip(std::str::from_utf8(path_bytes).ok())
						.is_some_and(|(dir, path)| {
							attributes_file_uses_lfs(&dir.join(path))
						}) {
					return Ok(true);
				}
			}
			return Ok(false);
		}
	}

	let mut has_lfsconfig = false;
	let mut gitattributes = Vec::new();
	for entry in index.iter() {
		if entry.path == b".lfsconfig" {
			has_lfsconfig = true;
			if fingerprint.is_none() {
				return Ok(true);
			}
		} else if entry.path == b".gitattributes"
			|| entry.path.ends_with(b"/.gitattributes")
		{
			if fingerprint.is_some() {
				gitattributes.push((entry.path, entry.id));
			} else if attributes_blob_uses_lfs(repo, entry.id)
				|| workdir
					.zip(std::str::from_utf8(&entry.path).ok())
					.is_some_and(|(dir, path)| {
						attributes_file_uses_lfs(&dir.join(path))
					}) {
				return Ok(true);
			}
		}
	}

	let found = has_lfsconfig
		|| gitattributes.iter().any(|(path_bytes, id)| {
			attributes_blob_uses_lfs(repo, *id)
				|| workdir
					.zip(std::str::from_utf8(path_bytes).ok())
					.is_some_and(|(dir, path)| {
						attributes_file_uses_lfs(&dir.join(path))
					})
		});

	if let Some(fp) = fingerprint {
		let cache = INDEX_ATTR_CACHE.get_or_init(Mutex::default);
		let mut guard = cache.lock()?;
		if let Some(slot) =
			guard.iter_mut().find(|(p, _)| p == &index_path)
		{
			slot.1 = CachedIndexAttrs {
				fingerprint: fp,
				has_lfsconfig,
				gitattributes,
			};
		} else {
			if guard.len() >= 64 {
				guard.clear();
			}
			guard.push((
				index_path,
				CachedIndexAttrs {
					fingerprint: fp,
					has_lfsconfig,
					gitattributes,
				},
			));
		}
	}

	Ok(found)
}

fn default_attributes_path() -> Option<PathBuf> {
	let config = std::env::var_os("XDG_CONFIG_HOME")
		.filter(|value| !value.is_empty())
		.map(PathBuf::from)
		.or_else(|| {
			dirs::home_dir().map(|home| home.join(".config"))
		})?;
	Some(config.join("git/attributes"))
}

/// Whether a target commit contains LFS attributes or configuration.
pub fn is_repo_at(
	repo: &Repository,
	reference: &str,
) -> Result<bool> {
	let object = repo.revparse_single(reference)?;
	let peeled = object.peel(ObjectType::Any)?;
	let tree = match peeled.kind() {
		Some(ObjectType::Commit | ObjectType::Tree) => {
			peeled.peel_to_tree()?
		}
		Some(ObjectType::Blob) => {
			return Ok(blob_pointer(repo, peeled.id()).is_some())
		}
		_ => return Ok(false),
	};
	is_repo_at_tree(repo, &tree)
}

fn is_repo_at_tree(
	repo: &Repository,
	tree: &git2::Tree<'_>,
) -> Result<bool> {
	// Tree contents are immutable. Cache only this decision, never worktree
	// attributes or effective configuration which can change between scans.
	let cache = TREE_CACHE.get_or_init(Mutex::default);
	let commondir = repo.commondir();
	let tree_id = tree.id();
	if let Some((_, _, found)) = cache
		.lock()?
		.iter()
		.find(|(dir, id, _)| dir.as_path() == commondir && *id == tree_id)
	{
		return Ok(*found);
	}
	let mut found = tree.get_name(".lfsconfig").is_some();
	if !found {
		let walk = tree.walk(TreeWalkMode::PreOrder, |_, entry| {
			if entry.name_bytes() == b".gitattributes"
				&& attributes_blob_uses_lfs(repo, entry.id())
			{
				found = true;
				TreeWalkResult::Abort
			} else {
				TreeWalkResult::Ok
			}
		});
		if !found {
			walk?;
		}
	}
	let mut cache = cache.lock()?;
	if !cache
		.iter()
		.any(|(dir, id, _)| dir.as_path() == commondir && *id == tree_id)
	{
		if cache.len() >= 64 {
			cache.clear();
		}
		cache.push((commondir.to_path_buf(), tree_id, found));
	}
	Ok(found)
}

pub(crate) fn guard(
	repo: &Repository,
	operation: &str,
	target: Option<&str>,
) -> Result<()> {
	if is_repo(repo)?
		|| target
			.map_or(Ok(false), |target| is_repo_at(repo, target))?
	{
		return Err(Error::Generic(format!(
			"{operation} is not supported in Git LFS repositories yet. Use Git from the command line."
		)));
	}
	Ok(())
}

pub(crate) fn ensure_push_hook(
	repo: &Repository,
	refspec_sources: impl IntoIterator<Item = impl AsRef<str>>,
	remote_tips: &[git2::Oid],
) -> Result<()> {
	let refuse = || {
		Error::Generic(
        "Git LFS requires a pre-push hook. Initialize Git LFS for this repository or configure the existing hooks path.".into(),
    )
	};
	let mut walk = repo.revwalk()?;
	let mut has_sources = false;
	for source in refspec_sources {
		if !has_sources && is_repo(repo)? {
			return Err(refuse());
		}
		has_sources = true;
		let object = repo.revparse_single(source.as_ref())?;
		if let Ok(commit) = object.peel_to_commit() {
			if is_repo_at_tree(repo, &commit.tree()?)? {
				return Err(refuse());
			}
			walk.push(commit.id())?;
		} else {
			let peeled = object.peel(ObjectType::Any)?;
			match peeled.kind() {
				Some(ObjectType::Commit | ObjectType::Tree) => {
					if is_repo_at_tree(repo, &peeled.peel_to_tree()?)?
					{
						return Err(refuse());
					}
				}
				Some(ObjectType::Blob)
					if blob_pointer(repo, peeled.id()).is_some() =>
				{
					return Err(refuse());
				}
				_ => {}
			}
		}
	}
	for tip in remote_tips {
		// The advertised remote history may not be present locally yet.
		if let Ok(commit) = repo
			.find_object(*tip, None)
			.and_then(|o| o.peel_to_commit())
		{
			walk.hide(commit.id())?;
		}
	}
	// Tip attributes alone miss LFS objects added and removed in unpushed
	// history. Inspect only changed blobs, without loading large assets.
	let odb = repo.odb()?;
	let mut inspected = HashSet::new();
	for id in walk {
		let commit = repo.find_commit(id?)?;
		let tree = commit.tree()?;
		let parent = if commit.parent_count() == 0 {
			None
		} else {
			Some(commit.parent(0)?.tree()?)
		};
		let diff = repo.diff_tree_to_tree(
			parent.as_ref(),
			Some(&tree),
			None,
		)?;
		for delta in diff.deltas() {
			let id = delta.new_file().id();
			if !id.is_zero()
				&& inspected.insert(id)
				&& blob_pointer_in_odb(&odb, id)
					.is_ok_and(|pointer| pointer.is_some())
			{
				return Err(refuse());
			}
		}
	}
	Ok(())
}

fn git_lfs_version(
	repo: &Repository,
	cancelled: Option<&AtomicBool>,
) -> Option<String> {
	let output =
		scan_process::git(repo, ["lfs", "version"], cancelled)
			.ok()?;
	Some(String::from_utf8_lossy(&output).trim().to_owned())
}

fn config_value(repo: &Repository, name: &str) -> Option<String> {
	let bytes = git(repo, ["config", "--get", name], false).ok()?;
	Some(String::from_utf8_lossy(&bytes).trim().to_owned())
}

fn filters_ready(
	repo: &Repository,
	cancelled: Option<&AtomicBool>,
) -> bool {
	// Fetch all four filter.lfs.* keys in a single `git config` invocation
	// (using `--null` so values containing newlines parse unambiguously)
	// while still honoring Git's system/global/env config precedence.
	let Ok(output) = scan_process::git(
		repo,
		[
			"config",
			"--null",
			"--get-regexp",
			r"^filter\.lfs\.(required|process|clean|smudge)$",
		],
		cancelled,
	) else {
		return false;
	};
	let mut required = false;
	let mut has_process = false;
	let mut has_clean = false;
	let mut has_smudge = false;
	for entry in output.split(|&b| b == 0) {
		if entry.is_empty() {
			continue;
		}
		let Some(nl) = entry.iter().position(|&b| b == b'\n') else {
			continue;
		};
		let key = &entry[..nl];
		let val = String::from_utf8_lossy(&entry[nl + 1..]);
		let val = val.trim();
		if key.eq_ignore_ascii_case(b"filter.lfs.required") {
			required = val.eq_ignore_ascii_case("true")
				|| val.eq_ignore_ascii_case("yes")
				|| val.eq_ignore_ascii_case("on")
				|| val == "1";
		} else if key.eq_ignore_ascii_case(b"filter.lfs.process") {
			has_process = !val.is_empty();
		} else if key.eq_ignore_ascii_case(b"filter.lfs.clean") {
			has_clean = !val.is_empty();
		} else if key.eq_ignore_ascii_case(b"filter.lfs.smudge") {
			has_smudge = !val.is_empty();
		}
	}
	required && (has_process || (has_clean && has_smudge))
}

pub(crate) fn require_ready(repo: &Repository) -> Result<()> {
	check_ready(repo, None)
}

fn check_ready(
	repo: &Repository,
	cancelled: Option<&AtomicBool>,
) -> Result<()> {
	if git_lfs_version(repo, cancelled).is_none() {
		return Err(Error::Generic("Git LFS is required for this operation. Install git-lfs and try again.".into()));
	}
	if !filters_ready(repo, cancelled) {
		return Err(Error::Generic("Git LFS filters are not configured. Initialize Git LFS for this repository.".into()));
	}
	Ok(())
}

/// Inspect the Git LFS environment without changing configuration.
pub fn environment(repo_path: &RepoPath) -> Result<LfsEnvironment> {
	let repo = repo(repo_path)?;
	Ok(LfsEnvironment {
		version: git_lfs_version(&repo, None),
		filters_ready: filters_ready(&repo, None),
		pre_push_hook: git2_hooks::hook_available(
			&repo,
			None,
			git2_hooks::HOOK_PRE_PUSH,
		)?,
	})
}

/// Install local filters and the standard hook, preserving an existing custom hook.
pub fn initialize(repo_path: &RepoPath) -> Result<()> {
	let repo = repo(repo_path)?;
	let output = git(
		&repo,
		[
			"rev-parse",
			"--path-format=absolute",
			"--git-path",
			"hooks/pre-push",
		],
		false,
	)?;
	let hook = PathBuf::from(
		String::from_utf8(output)?.trim_end_matches(['\r', '\n']),
	);
	if !within_repo(&repo, &hook)? {
		return Err(Error::Generic(
			"The configured hooks directory is outside this repository. Integrate Git LFS into that hook from the command line.".into(),
		));
	}
	git(&repo, ["lfs", "install", "--local"], false)?;
	Ok(())
}

fn within_repo(repo: &Repository, path: &Path) -> Result<bool> {
	let common = repo.commondir().canonicalize()?;
	let worktree =
		repo.workdir().map(Path::canonicalize).transpose()?;
	for ancestor in path.ancestors() {
		match ancestor.canonicalize() {
			Ok(absolute) => {
				return Ok(absolute.starts_with(&common)
					|| worktree.as_ref().is_some_and(|root| {
						absolute.starts_with(root)
					}))
			}
			Err(error)
				if error.kind() == std::io::ErrorKind::NotFound => {}
			Err(error) => return Err(error.into()),
		}
	}
	Ok(false)
}

fn checked_path(path: &Path) -> Result<&str> {
	if path.components().next().is_none()
		|| !path
			.components()
			.all(|part| matches!(part, Component::Normal(_)))
	{
		return Err(Error::Generic(
			"Expected a repository-relative Git LFS file path."
				.into(),
		));
	}
	path.to_str().ok_or_else(|| {
		Error::Generic("Git LFS file path is not UTF-8.".into())
	})
}

fn attributed_paths(
	repo: &Repository,
	paths: &[&str],
) -> Result<HashSet<String>> {
	attributed_path_bytes(
		repo,
		paths.iter().map(|path| path.as_bytes()),
	)?
	.into_iter()
	.map(|path| Ok(String::from_utf8(path)?))
	.collect()
}

fn attributed_path_bytes<'a>(
	repo: &Repository,
	paths: impl IntoIterator<Item = &'a [u8]>,
) -> Result<HashSet<Vec<u8>>> {
	let input = paths
		.into_iter()
		.flat_map(|path| path.iter().copied().chain([0]))
		.collect::<Vec<_>>();
	if input.is_empty() {
		return Ok(HashSet::new());
	}
	let output = git_cli::with_input(
		repo,
		["check-attr", "-z", "--stdin", "filter"],
		input,
		false,
	)?;
	let fields: Vec<_> = output
		.strip_suffix(&[0])
		.unwrap_or(&output)
		.split(|byte| *byte == 0)
		.collect();
	let mut tracked = HashSet::new();
	let (entries, remainder) = fields.as_chunks::<3>();
	if !remainder.is_empty() {
		return Err(Error::Generic(
			"Invalid response from git check-attr.".into(),
		));
	}
	for [path, _, value] in entries {
		if *value == b"lfs" {
			tracked.insert(path.to_vec());
		}
	}
	Ok(tracked)
}

pub(crate) fn is_path(
	repo: &Repository,
	path: &Path,
) -> Result<bool> {
	is_path_with_repo_hint(repo, path, None)
}

pub(crate) fn is_path_with_repo_hint(
	repo: &Repository,
	path: &Path,
	repo_is_lfs: Option<bool>,
) -> Result<bool> {
	if index_pointer(repo, path).is_some() {
		return Ok(true);
	}
	// Avoid requiring an external Git for ordinary paths. Git provides the final
	// attribute result when repository or per-path configuration suggests LFS.
	let local_attr =
		repo.get_attr(
			path,
			"filter",
			git2::AttrCheckFlags::FILE_THEN_INDEX,
		)
		.ok()
		.flatten() == Some("lfs");
	let is_lfs_repo = match repo_is_lfs {
		Some(v) => v,
		None => {
			if local_attr {
				true
			} else {
				is_repo(repo)?
			}
		}
	};
	if local_attr || is_lfs_repo {
		let Some(path_str) = path.to_str() else {
			return Ok(local_attr);
		};
		return Ok(
			attributed_paths(repo, &[path_str])?.contains(path_str)
		);
	}
	Ok(false)
}

pub(crate) fn is_any_path(
	repo: &Repository,
	pattern: &str,
) -> Result<bool> {
	let mut command = git_cli::command(repo);
	let output = match command
		.args([
			"--literal-pathspecs",
			"ls-files",
			"-z",
			"--modified",
			"--others",
			"--exclude-standard",
			"--",
			pattern,
		])
		.output()
	{
		Ok(output) => git_cli::checked(output)?,
		Err(error)
			if error.kind() == std::io::ErrorKind::NotFound =>
		{
			return Ok(false)
		}
		Err(error) => return Err(error.into()),
	};
	let paths = output
		.split(|byte| *byte == 0)
		.filter(|path| !path.is_empty())
		.filter_map(|path| std::str::from_utf8(path).ok());
	// Most repositories have no LFS rules. Avoid spawning check-attr for
	// every ordinary bulk stage; Git remains authoritative for candidates.
	let candidates = paths
		.filter(|path| {
			repo.get_attr(
				Path::new(path),
				"filter",
				git2::AttrCheckFlags::FILE_THEN_INDEX,
			)
			.ok()
			.flatten() == Some("lfs")
		})
		.collect::<Vec<_>>();
	Ok(!candidates.is_empty()
		&& !attributed_paths(repo, &candidates)?.is_empty())
}

/// Find the given paths which match LFS attributes or contain an index pointer.
pub fn tracked_paths(
	repo_path: &RepoPath,
	paths: &[String],
) -> Result<HashSet<String>> {
	let repo = repo(repo_path)?;
	if paths.is_empty() {
		return Ok(HashSet::new());
	}
	let lfs_repo = is_repo(&repo)?;
	let candidates = paths
		.iter()
		.filter(|path| {
			lfs_repo
				|| repo
					.get_attr(
						Path::new(path),
						"filter",
						git2::AttrCheckFlags::FILE_THEN_INDEX,
					)
					.ok()
					.flatten() == Some("lfs")
		})
		.map(String::as_str)
		.collect::<Vec<_>>();
	let mut tracked = if candidates.is_empty() {
		HashSet::new()
	} else {
		attributed_paths(&repo, &candidates)?
	};
	let index = repo.index()?;
	for path in paths {
		if !tracked.contains(path)
			&& index.get_path(Path::new(path), 0).is_some_and(
				|entry| blob_pointer(&repo, entry.id).is_some(),
			) {
			tracked.insert(path.clone());
		}
	}
	Ok(tracked)
}

fn worktree_pointer(
	repo: &Repository,
	path: &Path,
) -> (LfsWorktree, Option<LfsPointer>) {
	let Some(root) = repo.workdir() else {
		return (LfsWorktree::Unknown, None);
	};
	file_pointer(&root.join(path))
}

fn file_pointer(path: &Path) -> (LfsWorktree, Option<LfsPointer>) {
	let metadata = match fs::symlink_metadata(path) {
		Ok(metadata) => metadata,
		Err(error)
			if error.kind() == std::io::ErrorKind::NotFound =>
		{
			return (LfsWorktree::Missing, None)
		}
		Err(_) => return (LfsWorktree::Unknown, None),
	};
	if !metadata.is_file() {
		return (LfsWorktree::Unknown, None);
	}
	if metadata.len() >= POINTER_LIMIT as u64 {
		return (LfsWorktree::Content, None);
	}
	let mut bytes = Vec::new();
	if fs::File::open(path)
		.and_then(|file| {
			file.take(POINTER_LIMIT as u64).read_to_end(&mut bytes)
		})
		.is_err()
	{
		return (LfsWorktree::Unknown, None);
	}
	parse_pointer(&bytes).map_or((LfsWorktree::Content, None), |p| {
		(LfsWorktree::Pointer, Some(p))
	})
}

fn lfs_env(repo: &Repository) -> Result<String> {
	read_lfs_env(repo, None)
}

fn read_lfs_env(
	repo: &Repository,
	cancelled: Option<&AtomicBool>,
) -> Result<String> {
	Ok(String::from_utf8(scan_process::git(
		repo,
		["lfs", "env"],
		cancelled,
	)?)?)
}

fn env_value<'a>(env: &'a str, key: &str) -> Option<&'a str> {
	env.lines()
		.find_map(|line| line.strip_prefix(key))
		.filter(|value| !value.is_empty())
}

fn media_directory(env: &str) -> Result<&Path> {
	env_value(env, "LocalMediaDir=")
		.map(Path::new)
		.ok_or_else(|| {
			Error::Generic(
				"Git LFS did not report its local object directory."
					.into(),
			)
		})
}

fn object_path(store: &Path, pointer: &LfsPointer) -> PathBuf {
	store
		.join(&pointer.oid[..2])
		.join(&pointer.oid[2..4])
		.join(&pointer.oid)
}

fn object_exists(
	repo: &Repository,
	pointer: &LfsPointer,
) -> Option<bool> {
	let env = lfs_env(repo).ok()?;
	Some(object_path(media_directory(&env).ok()?, pointer).is_file())
}

/// Inspect the pointer and local content status of one file.
pub fn file_info(
	repo_path: &RepoPath,
	path: &str,
	source: LfsSource,
) -> Result<Option<LfsFileInfo>> {
	let repo = repo(repo_path)?;
	let path = Path::new(path);
	checked_path(path)?;
	let (worktree, working_pointer) = worktree_pointer(&repo, path);
	let pointer = match source {
		LfsSource::Worktree => {
			working_pointer.or_else(|| index_pointer(&repo, path))
		}
		LfsSource::Index => index_pointer(&repo, path),
		LfsSource::Commit(commit) => {
			let tree = repo.find_commit(commit.into())?.tree()?;
			tree_pointer(&repo, &tree, path)
		}
	};
	if pointer.is_none()
		&& (matches!(source, LfsSource::Commit(_))
			|| !is_path(&repo, path)?)
	{
		return Ok(None);
	}
	let local_object =
		pointer.as_ref().and_then(|p| object_exists(&repo, p));
	Ok(Some(LfsFileInfo {
		pointer,
		local_object,
		worktree,
	}))
}

fn literal_pattern(path: &str) -> Result<String> {
	checked_path(Path::new(path))?;
	if path.contains(['\r', '\n', '\\'])
		|| path.ends_with(char::is_whitespace)
	{
		return Err(Error::Generic("This file name cannot be expressed as an exact Git LFS path filter.".into()));
	}
	let mut pattern = String::from("/");
	for ch in path.chars() {
		if matches!(ch, '*' | '?' | '[' | ']') {
			pattern.push('\\');
		}
		pattern.push(ch);
	}
	Ok(pattern)
}

#[derive(Deserialize)]
struct LfsFiles {
	files: Option<Vec<LfsPath>>,
}

#[derive(Deserialize)]
struct LfsPath {
	name: String,
	#[serde(default)]
	oid: Option<String>,
	#[serde(default)]
	size: Option<u64>,
}

fn lfs_files(
	repo: &Repository,
	args: &[&str],
) -> Result<Vec<LfsPath>> {
	list_files(repo, args, None)
}

fn list_files(
	repo: &Repository,
	args: &[&str],
	cancelled: Option<&AtomicBool>,
) -> Result<Vec<LfsPath>> {
	let output = scan_process::git(
		repo,
		["lfs", "ls-files", "--json"]
			.into_iter()
			.chain(args.iter().copied()),
		cancelled,
	)?;
	let list: LfsFiles =
		serde_json::from_slice(&output).map_err(|error| {
			Error::Generic(format!(
				"Could not read Git LFS file list: {error}"
			))
		})?;
	Ok(list.files.unwrap_or_default())
}

pub(super) fn head_tree(
	repo: &Repository,
) -> Result<Option<git2::Tree<'_>>> {
	match repo.head() {
		Ok(head) => Ok(Some(head.peel_to_tree()?)),
		Err(error)
			if error.code() == git2::ErrorCode::UnbornBranch =>
		{
			Ok(None)
		}
		Err(error) => Err(error.into()),
	}
}

/// A branch switch writes pointers only for incoming changes. A full LFS
/// inventory here also expands unrelated pointers and can trigger many
/// additional repository scans, one per checkout batch.
pub(super) fn checkout_changed(
	repo: &Repository,
	before: Option<&git2::Tree<'_>>,
) -> Result<()> {
	let after = repo.head()?.peel_to_tree()?;
	let diff = repo.diff_tree_to_tree(before, Some(&after), None)?;
	let odb = repo.odb()?;
	let mut paths = Vec::new();
	for delta in diff.deltas() {
		let file = delta.new_file();
		if file.id() == delta.old_file().id()
			|| !matches!(
				file.mode(),
				git2::FileMode::Blob | git2::FileMode::BlobExecutable
			)
			|| blob_pointer_in_odb(&odb, file.id())?.is_none()
		{
			continue;
		}
		if let Some(path) = file.path() {
			paths.push(checked_path(path)?);
		}
	}
	if paths.is_empty() {
		return Ok(());
	}
	// Git can carry local edits across a switch. Only expand pointers
	// that still match both the target tree and the refreshed index.
	checkout_index_paths(repo, &paths, Some(&after), &lfs_env(repo)?)
}

fn checkout_local(
	repo: &Repository,
	path: Option<&Path>,
) -> Result<()> {
	if let Some(path) = path {
		return checkout_index_local(repo, &[checked_path(path)?]);
	}
	let files = lfs_files(repo, &[])?;
	checkout_index_local(
		repo,
		&files
			.iter()
			.map(|file| file.name.as_str())
			.collect::<Vec<_>>(),
	)
}

/// Expand existing pointers using their index version, including unborn HEAD.
pub(crate) fn checkout_index_local(
	repo: &Repository,
	paths: &[&str],
) -> Result<()> {
	checkout_index_paths(repo, paths, None, &lfs_env(repo)?)
}

fn checkout_index_paths(
	repo: &Repository,
	paths: &[&str],
	tree: Option<&git2::Tree<'_>>,
	env: &str,
) -> Result<()> {
	if paths.is_empty() {
		return Ok(());
	}
	let root = repo.workdir().ok_or(Error::NoWorkDir)?;
	let store = media_directory(env)?;
	let has_references =
		env_value(env, "LocalReferenceDirs=").is_some();
	let unborn = repo.head().is_err_and(|error| {
		error.code() == git2::ErrorCode::UnbornBranch
	});
	let mut index = repo.index()?;
	index.read(true)?;
	let candidates =
		checkout_candidates(repo, &index, root, paths, tree)?;
	if candidates.is_empty() {
		return Ok(());
	}
	let names =
		candidates.iter().map(|item| item.name).collect::<Vec<_>>();
	let attributed = attributed_paths(repo, &names)?;
	let mut remaining = 0;
	let mut fallback = Vec::new();
	for CheckoutCandidate {
		name,
		entry,
		original,
		permissions,
		pointer,
	} in candidates
	{
		let path = Path::new(name);
		if !attributed.contains(name) {
			continue;
		}
		let object = object_path(store, &pointer);
		if pointer.size != 0
			&& !object.is_file()
			&& (unborn || !has_references)
		{
			remaining += 1;
			continue;
		}
		// Native checkout applies extension filters and refreshes the index
		// stat cache after switching from a pointer to a different-sized file.
		if !unborn {
			fallback.push((path, literal_pattern(name)?));
			continue;
		}
		if original
			.split(|byte| *byte == b'\n')
			.any(|line| line.starts_with(b"ext-"))
		{
			return Err(Error::Generic("Git LFS extension files cannot be restored before the first commit.".into()));
		}
		let destination = root.join(path);
		let temporary = tempfile::NamedTempFile::new_in(
			destination.parent().ok_or(Error::NoWorkDir)?,
		)?;
		if pointer.size != 0
			&& fs::copy(object, temporary.path())? != pointer.size
		{
			return Err(Error::Generic(
				"The local Git LFS object has an unexpected size."
					.into(),
			));
		}
		fs::set_permissions(temporary.path(), permissions.clone())?;
		index.read(false)?;
		// Leave edits, deletions and index changes made during the copy intact.
		if index.get_path(path, 0).is_some_and(|current| {
			current.id == entry.id && current.mode == entry.mode
		}) && checkout_pointer(root, path).is_some_and(
			|(bytes, current_permissions)| {
				bytes == original
					&& current_permissions == permissions
			},
		) {
			temporary
				.persist(&destination)
				.map_err(|error| Error::Generic(error.to_string()))?;
		}
	}

	remaining += checkout_batches(repo, &fallback)?;
	if remaining != 0 {
		return Err(Error::Generic(format!(
			"{remaining} Git LFS file(s) are still pointers. Download the required LFS objects to restore them."
		)));
	}
	Ok(())
}

fn checkout_batches(
	repo: &Repository,
	paths: &[(&Path, String)],
) -> Result<usize> {
	// Each invocation scans the repository. Group short paths while leaving
	// space for command-line quoting and platform argument limits.
	let limit = if cfg!(windows) { 12_000 } else { 64_000 };
	let prefix = ["lfs", "checkout", "--"];
	let mut batch = prefix.to_vec();
	let mut used = 0;
	for (_, pattern) in paths {
		let cost = pattern.len() + 3;
		if used + cost > limit && used != 0 {
			git(repo, batch.iter().copied(), false)?;
			batch.truncate(prefix.len());
			used = 0;
		}
		used += cost;
		batch.push(pattern.as_str());
	}
	if used != 0 {
		git(repo, batch, false)?;
	}
	Ok(paths
		.iter()
		.filter(|(path, _)| {
			worktree_pointer(repo, path).0 == LfsWorktree::Pointer
		})
		.count())
}

struct CheckoutCandidate<'a> {
	name: &'a str,
	entry: git2::IndexEntry,
	original: Vec<u8>,
	permissions: fs::Permissions,
	pointer: LfsPointer,
}

fn checkout_candidates<'a>(
	repo: &Repository,
	index: &git2::Index,
	root: &Path,
	paths: &[&'a str],
	tree: Option<&git2::Tree<'_>>,
) -> Result<Vec<CheckoutCandidate<'a>>> {
	let mut candidates = Vec::new();
	let odb = repo.odb()?;
	for name in paths {
		let path = Path::new(name);
		checked_path(path)?;
		let Some((original, permissions)) =
			checkout_pointer(root, path)
		else {
			continue;
		};
		let Some(pointer) = parse_pointer(&original) else {
			continue;
		};
		let Some(entry) = index.get_path(path, 0) else {
			continue;
		};
		if !matches!(entry.mode, 0o100_644 | 0o100_755)
			|| !odb.read_header(entry.id).is_ok_and(|(size, kind)| {
				kind == ObjectType::Blob && size < POINTER_LIMIT
			}) || tree.is_some_and(|tree| {
			!tree
				.get_path(path)
				.is_ok_and(|item| item.id() == entry.id)
		}) {
			continue;
		}
		let blob = repo.find_blob(entry.id)?;
		// Compare all pointer lines, including extension identities. Git can
		// write CRLF line endings for paths with text conversion enabled.
		if !std::str::from_utf8(&original).is_ok_and(|original| {
			std::str::from_utf8(blob.content()).is_ok_and(|staged| {
				original.lines().eq(staged.lines())
			})
		}) {
			continue;
		}
		candidates.push(CheckoutCandidate {
			name,
			entry,
			original,
			permissions,
			pointer,
		});
	}
	Ok(candidates)
}

fn checkout_parent_is_safe(root: &Path, path: &Path) -> bool {
	// Do not follow a directory symlink from a tracked path into another tree.
	path.ancestors()
		.skip(1)
		.take_while(|path| !path.as_os_str().is_empty())
		.all(|parent| {
			fs::symlink_metadata(root.join(parent)).is_ok_and(
				|metadata| {
					metadata.is_dir()
						&& !metadata.file_type().is_symlink()
				},
			)
		})
}

fn checkout_pointer(
	root: &Path,
	path: &Path,
) -> Option<(Vec<u8>, fs::Permissions)> {
	let destination = root.join(path);
	let metadata = fs::symlink_metadata(&destination).ok()?;
	if !metadata.is_file()
		|| metadata.len() >= POINTER_LIMIT as u64
		|| !checkout_parent_is_safe(root, path)
	{
		return None;
	}
	let mut bytes = Vec::new();
	fs::File::open(destination)
		.ok()?
		.take(POINTER_LIMIT as u64)
		.read_to_end(&mut bytes)
		.ok()?;
	Some((bytes, metadata.permissions()))
}

/// Update the branch first with pointers, then materialize only the paths
/// changed by the update. A failed transfer leaves the new index and HEAD
/// intact, so downloads can be retried without pulling again.
pub(super) fn pull_fast_forward(
	repo: &Repository,
	branch: &git2::Reference<'_>,
	before: &git2::Commit<'_>,
	target: &git2::Commit<'_>,
	updating_lfs: impl FnOnce(),
) -> Result<()> {
	require_ready(repo)?;
	if !pull_head_matches(repo, branch, before.id())? {
		return Err(Error::Generic(
			"The checked-out branch changed during Pull.".into(),
		));
	}
	let target_id = target.id().to_string();
	let merged = git_cli::output(
		repo,
		[
			"merge",
			"--ff-only",
			"--no-autostash",
			"--no-overwrite-ignore",
			"--no-stat",
			"--",
			&target_id,
		],
		true,
	)?;
	if let Err(error) = git_cli::checked(merged) {
		if pull_head_matches(repo, branch, target.id())
			.unwrap_or(false)
		{
			return Err(pull_restore_error(&error));
		}
		return Err(Error::Generic(format!(
			"Git could not complete the fast-forward. Review the working tree for partially updated files before retrying.\n{error}"
		)));
	}
	updating_lfs();
	hydrate_pull_paths(repo, branch, before, target)
		.map_err(|error| pull_restore_error(&error))
}

fn pull_head_matches(
	repo: &Repository,
	branch: &git2::Reference<'_>,
	commit: git2::Oid,
) -> Result<bool> {
	let head = repo.head()?;
	Ok(head.name_bytes() == branch.name_bytes()
		&& head.target() == Some(commit))
}

fn pull_restore_error(error: &Error) -> Error {
	Error::Generic(format!(
		"The branch was updated, but Git LFS files could not be restored. \
			Open the Git LFS menu to retry downloading the affected files.\n{error}"
	))
}

struct PullPath<'a> {
	path: &'a Path,
	git_path: &'a [u8],
	id: git2::Oid,
	mode: u32,
	pointer: LfsPointer,
	snapshot: (Vec<u8>, fs::Permissions),
}

impl PullPath<'_> {
	fn matches_index(&self, index: &git2::Index) -> bool {
		index.get_path(self.path, 0).is_some_and(|entry| {
			entry.id == self.id && entry.mode == self.mode
		})
	}

	fn matches_worktree(&self, root: &Path) -> bool {
		checkout_pointer(root, self.path).as_ref()
			== Some(&self.snapshot)
	}
}

fn same_pointer_text(left: &[u8], right: &[u8]) -> bool {
	// Git may translate newlines when the path has text attributes.
	fn lines(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
		bytes
			.split(|byte| *byte == b'\n')
			.map(|line| line.strip_suffix(b"\r").unwrap_or(line))
	}
	left == right || lines(left).eq(lines(right))
}

fn pull_candidates<'a>(
	repo: &Repository,
	root: &Path,
	index: &git2::Index,
	diff: &'a git2::Diff<'_>,
) -> Result<Vec<PullPath<'a>>> {
	let odb = repo.odb()?;
	let mut candidates =
		diff.deltas()
			.filter_map(|delta| {
				let file = delta.new_file();
				let id = file.id();
				let mode = u32::from(file.mode());
				if id == delta.old_file().id()
					|| !matches!(mode, 0o100_644 | 0o100_755)
				{
					return None;
				}
				let (size, _) = odb.read_header(id).ok()?;
				if size >= POINTER_LIMIT {
					return None;
				}
				let blob = repo.find_blob(id).ok()?;
				let pointer = parse_pointer(blob.content())?;
				let git_path = file.path_bytes()?;
				#[cfg(windows)]
				std::str::from_utf8(git_path).ok()?;
				let path = file.path()?;
				if git_path.is_empty()
					|| !path.components().all(|part| {
						matches!(part, Component::Normal(_))
					}) {
					return None;
				}
				let snapshot = checkout_pointer(root, path)?;
				if !same_pointer_text(&snapshot.0, blob.content()) {
					return None;
				}
				let change = PullPath {
					path,
					git_path,
					id,
					mode,
					pointer,
					snapshot,
				};
				change.matches_index(index).then_some(change)
			})
			.collect::<Vec<_>>();
	let attributed = attributed_path_bytes(
		repo,
		candidates.iter().map(|change| change.git_path),
	)?;
	candidates.retain(|change| attributed.contains(change.git_path));
	Ok(candidates)
}

fn hydrate_pull_paths(
	repo: &Repository,
	branch: &git2::Reference<'_>,
	before: &git2::Commit<'_>,
	target: &git2::Commit<'_>,
) -> Result<()> {
	if !pull_head_matches(repo, branch, target.id())? {
		return Err(Error::Generic(
			"The checked-out branch changed before LFS download."
				.into(),
		));
	}
	let root = repo.workdir().ok_or(Error::NoWorkDir)?;
	let mut index = repo.index()?;
	index.read(true)?;
	let old_tree = before.tree()?;
	let new_tree = target.tree()?;
	let diff = repo.diff_tree_to_tree(
		Some(&old_tree),
		Some(&new_tree),
		None,
	)?;
	let mut candidates = pull_candidates(repo, root, &index, &diff)?;
	if candidates.is_empty() {
		return Ok(());
	}

	// Git skips rewriting an up-to-date worktree pointer in place. A fresh
	// destination forces the normal smudge filter to run, honoring the
	// user's skip-smudge, fetchinclude, and fetchexclude settings.
	let scratch = tempfile::tempdir_in(repo.path())?;
	#[cfg(windows)]
	let scratch_path = scratch.path().to_str().ok_or_else(|| {
		Error::Generic(
			"The temporary LFS directory path is not UTF-8.".into(),
		)
	})?;
	#[cfg(windows)]
	let scratch_path = scratch_path.replace('\\', "/");
	#[cfg(not(windows))]
	let scratch_path = scratch.path();
	let mut prefix = std::ffi::OsString::from("--prefix=");
	prefix.push(scratch_path);
	prefix.push("/");
	let input = candidates
		.iter()
		.flat_map(|change| change.git_path.iter().copied().chain([0]))
		.collect();
	git_cli::with_input(
		repo,
		[
			OsStr::new("checkout-index"),
			&prefix,
			OsStr::new("-z"),
			OsStr::new("--stdin"),
		],
		input,
		false,
	)?;

	// A pointer returned by the filter means smudge was skipped for this path.
	candidates.retain(|change| {
		let source = scratch.path().join(change.path);
		source.is_file()
			&& file_pointer(&source).1.as_ref()
				!= Some(&change.pointer)
	});
	drop(scratch);

	// Keep edits made while Git LFS was downloading.
	if !pull_head_matches(repo, branch, target.id())? {
		return Err(Error::Generic(
			"The checked-out branch changed during LFS download."
				.into(),
		));
	}
	index.read(true)?;
	let mut eligible = Vec::new();
	for change in candidates {
		if !change.matches_index(&index)
			|| !change.matches_worktree(root)
		{
			continue;
		}
		let pattern = literal_pattern(checked_path(change.path)?)?;
		eligible.push((change.path, pattern));
	}
	// Native LFS checkout restores the downloaded objects and updates Git's
	// cached file stats. Moving scratch files alone leaves them marked dirty.
	let remaining = checkout_batches(repo, &eligible)?;
	if remaining != 0 {
		return Err(Error::Generic(format!(
			"{remaining} Git LFS file(s) are still pointers."
		)));
	}
	Ok(())
}

/// Restore existing working-tree pointers using objects already in the local cache.
pub fn restore_local(
	repo_path: &RepoPath,
	path: Option<&str>,
) -> Result<()> {
	let repo = repo(repo_path)?;
	require_ready(&repo)?;
	checkout_local(&repo, path.map(Path::new))
}

/// Download objects referenced by the current commit and restore matching pointers.
pub fn download(
	repo_path: &RepoPath,
	remote: Option<&str>,
	path: Option<&str>,
) -> Result<()> {
	download_inner(repo_path, remote, path, None, None)
}

/// Download and restore matching pointers, reporting phases and any transfer progress from Git LFS.
pub fn download_with_progress(
	repo_path: &RepoPath,
	remote: Option<&str>,
	path: Option<&str>,
	mut progress: impl FnMut(DownloadProgress) + Send,
) -> Result<()> {
	progress(DownloadProgress::Fetching);
	download_inner(repo_path, remote, path, Some(&mut progress), None)
}

/// Download and restore matching pointers with cooperative child-process
/// cancellation (kills `git lfs fetch` promptly when `cancelled` becomes true).
pub fn download_with_progress_cancellable(
	repo_path: &RepoPath,
	remote: Option<&str>,
	path: Option<&str>,
	mut progress: impl FnMut(DownloadProgress) + Send,
	cancelled: &std::sync::atomic::AtomicBool,
) -> Result<()> {
	progress(DownloadProgress::Fetching);
	download_inner(
		repo_path,
		remote,
		path,
		Some(&mut progress),
		Some(cancelled),
	)
}

fn download_inner(
	repo_path: &RepoPath,
	remote: Option<&str>,
	path: Option<&str>,
	mut progress: Option<&mut dyn FnMut(DownloadProgress)>,
	cancelled: Option<&std::sync::atomic::AtomicBool>,
) -> Result<()> {
	let repo = repo(repo_path)?;
	require_ready(&repo)?;
	let head_ref = repo.head()?;
	let head = head_ref.peel_to_commit()?;
	let tree = head.tree()?;
	let head_id = head.id().to_string();
	let env = lfs_env(&repo)?;
	let mut args =
		vec!["-c", "lfs.fetchrecentalways=false", "lfs", "fetch"];
	let (include, exclude) = if let Some(path) = path {
		let file = Path::new(path);
		checked_path(file)?;
		let index = repo.index()?;
		if !tree.get_path(file).is_ok_and(|entry| {
			matches!(entry.filemode(), 0o100_644 | 0o100_755)
				&& index.get_path(file, 0).is_some_and(|staged| {
					matches!(staged.mode, 0o100_644 | 0o100_755)
						&& staged.id == entry.id()
				}) && blob_pointer(&repo, entry.id()).is_some()
		}) {
			return Err(Error::Generic("Select an LFS file whose index version matches HEAD.".into()));
		}
		if path.contains(',') {
			return Err(Error::Generic("Git LFS include filters cannot select this file alone. Download the current version instead.".into()));
		}
		(literal_pattern(path)?, "")
	} else {
		(
			env_value(&env, "FetchInclude=")
				.unwrap_or_default()
				.to_owned(),
			env_value(&env, "FetchExclude=").unwrap_or_default(),
		)
	};
	// Use the same effective settings for the fetch and the later tree scan.
	// ls-files does not apply configured fetch filters on its own.
	let include = format!("--include={include}");
	let exclude = format!("--exclude={exclude}");
	args.extend([include.as_str(), exclude.as_str()]);
	// An explicit ref needs an explicit remote. Git's upstream remote is the
	// normal default; Git LFS additionally accepts remote.lfsdefault.
	let default_remote;
	let remote = if let Some(remote) = remote {
		remote
	} else {
		default_remote = repo
			.head()
			.ok()
			.and_then(|head| {
				head.shorthand().ok().and_then(|name| {
					config_value(
						&repo,
						&format!("branch.{name}.remote"),
					)
				})
			})
			.or_else(|| config_value(&repo, "remote.lfsdefault"))
			.or_else(|| {
				super::get_default_remote_for_fetch(repo_path).ok()
			})
			.unwrap_or_else(|| "origin".into());
		&default_remote
	};
	args.extend(["--", remote, &head_id]);
	if let Some(progress) = progress.as_mut() {
		download_progress::fetch(
			&repo, &args, &tree, progress, cancelled,
		)?;
	} else {
		git(&repo, args, false)?;
	}
	let current = repo.head()?;
	if current.name_bytes() != head_ref.name_bytes()
		|| current.peel_to_commit()?.id() != head.id()
	{
		return Err(Error::Generic("Git LFS objects were downloaded, but HEAD changed. Run restore for the current version.".into()));
	}
	if let Some(progress) = progress {
		progress(DownloadProgress::Restoring);
	}
	if let Some(cancelled) = cancelled {
		check_cancelled(cancelled)?;
	}
	if let Some(path) = path {
		return checkout_index_paths(
			&repo,
			&[path],
			Some(&tree),
			&env,
		);
	}
	let files = lfs_files(&repo, &[&include, &exclude, &head_id])?;
	checkout_index_paths(
		&repo,
		&files
			.iter()
			.map(|file| file.name.as_str())
			.collect::<Vec<_>>(),
		Some(&tree),
		&env,
	)
}

/// High-level working-tree state for a file tracked by Git LFS.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LfsWorktreeStatus {
	/// Actual file content is present in the working tree.
	Ready,
	/// Working tree holds a pointer, and the real object exists in local LFS cache.
	CachedPointer,
	/// Working tree holds a pointer and the real object is missing locally.
	Pointer,
	/// Path is absent from the working tree.
	Missing,
	/// Status could not be determined.
	Unknown,
}

impl LfsWorktreeStatus {
	const fn sort_rank(self) -> u8 {
		match self {
			Self::Pointer => 0,
			Self::CachedPointer => 1,
			Self::Missing => 2,
			Self::Unknown => 3,
			Self::Ready => 4,
		}
	}
}

/// Inventory row for a single Git LFS-tracked file in the repository.
#[derive(Clone, Debug)]
pub struct LfsTrackedFile {
	/// Repository-relative path.
	pub path: String,
	/// SHA-256 object ID when known.
	pub oid: Option<String>,
	/// Declared size in bytes.
	pub size: u64,
	/// Whether the real object exists in the local LFS cache directory.
	pub local_object: bool,
	/// Combined working-tree/cache status.
	pub status: LfsWorktreeStatus,
	/// First matching `.gitattributes` `filter=lfs` pattern, if found.
	pub matched_rule: Option<String>,
}

/// Summary of a single `filter=lfs` rule found in `.gitattributes`.
#[derive(Clone, Debug)]
pub struct LfsTrackRule {
	/// Glob pattern as written in `.gitattributes`.
	pub pattern: String,
	/// Repository-relative attributes file path (e.g. `.gitattributes`).
	pub source_file: String,
	/// Number of tracked LFS files matching this rule.
	pub file_count: usize,
	/// Combined declared size of matching files.
	pub total_bytes: u64,
}

/// Summary of the local Git LFS environment and cache storage.
#[derive(Clone, Debug, Default)]
pub struct LfsCacheSummary {
	/// Reported `LocalMediaDir` path from `git lfs env`.
	pub local_media_dir: Option<String>,
	/// Reported `Endpoint` URL from `git lfs env`.
	pub endpoint: Option<String>,
	/// Reported `FetchInclude` config from `git lfs env`.
	pub fetch_include: Option<String>,
	/// Reported `FetchExclude` config from `git lfs env`.
	pub fetch_exclude: Option<String>,
	/// Total number of object files found in `LocalMediaDir`.
	pub total_objects: usize,
	/// Total size of all object files in `LocalMediaDir`.
	pub total_bytes: u64,
	/// Total size of unique objects referenced by current tracked files.
	pub referenced_bytes: u64,
}

/// Output of `git lfs prune --dry-run`.
#[derive(Clone, Debug, Default)]
pub struct LfsPrunePreview {
	/// Human-readable summary emitted by `git lfs prune --dry-run`.
	pub raw_summary: String,
	/// Best-effort parsed count of prunable objects.
	pub prunable_objects: Option<usize>,
	/// Best-effort parsed bytes reclaimable.
	pub prunable_bytes: Option<u64>,
}

/// Complete snapshot powering the dedicated Git LFS workspace tab.
#[derive(Clone, Debug)]
pub struct LfsOverview {
	/// Whether the repository configures Git LFS rules or `.lfsconfig`.
	pub is_lfs_repo: bool,
	/// Client/filter/hook diagnostics.
	pub env: LfsEnvironment,
	/// Tracked LFS files sorted with actionable pointers first.
	pub files: Vec<LfsTrackedFile>,
	/// `.gitattributes` rules with `filter=lfs`.
	pub rules: Vec<LfsTrackRule>,
	/// Local LFS cache and endpoint summary.
	pub cache: LfsCacheSummary,
}

/// Collect an asynchronous-friendly snapshot of Git LFS status, tracked files,
/// `.gitattributes` rules, and local cache usage.
pub fn overview(repo_path: &RepoPath) -> Result<LfsOverview> {
	overview_cancellable(repo_path, &AtomicBool::new(false), |_| {})
}

fn check_cancelled(cancelled: &AtomicBool) -> Result<()> {
	if cancelled.load(Ordering::Relaxed) {
		return Err(Error::LfsCancelled);
	}
	Ok(())
}

/// Collect the overview only while its tab is visible.
/// Register change tracking before reading the inventory and object store.
pub fn overview_cancellable(
	repo_path: &RepoPath,
	cancelled: &AtomicBool,
	before_scan: impl FnOnce(Option<&Path>),
) -> Result<LfsOverview> {
	check_cancelled(cancelled)?;
	let repo = repo(repo_path)?;
	let is_lfs_repo = is_repo(&repo)?;
	check_cancelled(cancelled)?;
	// A single invocation provides both the version and the media paths.
	let raw_env = if is_lfs_repo {
		read_lfs_env(&repo, Some(cancelled)).ok()
	} else {
		None
	};
	let version = if is_lfs_repo {
		raw_env
			.as_deref()
			.and_then(|s| s.lines().next())
			.map(str::trim)
			.filter(|s| !s.is_empty())
			.map(str::to_owned)
	} else {
		git_lfs_version(&repo, Some(cancelled))
	};
	let env = LfsEnvironment {
		version,
		filters_ready: filters_ready(&repo, Some(cancelled)),
		pre_push_hook: git2_hooks::hook_available(
			&repo,
			None,
			git2_hooks::HOOK_PRE_PUSH,
		)?,
	};
	check_cancelled(cancelled)?;
	if !is_lfs_repo {
		return Ok(LfsOverview {
			is_lfs_repo,
			env,
			files: Vec::new(),
			rules: Vec::new(),
			cache: LfsCacheSummary::default(),
		});
	}

	let setting = |key| {
		raw_env
			.as_deref()
			.and_then(|s| env_value(s, key))
			.map(str::to_owned)
	};
	let local_media_dir = setting("LocalMediaDir=");
	let endpoint = setting("Endpoint=");
	let fetch_include = setting("FetchInclude=");
	let fetch_exclude = setting("FetchExclude=");

	check_cancelled(cancelled)?;
	let media_path = local_media_dir.as_deref().map(Path::new);
	before_scan(media_path);
	let root = repo.workdir();
	let index = repo.index().ok();
	let mut rules = collect_lfs_rules(&repo, root, index.as_ref());
	check_cancelled(cancelled)?;
	let raw_files = if env.version.is_some() {
		overview_paths(&repo, index.as_ref(), cancelled)?
	} else {
		Vec::new()
	};
	check_cancelled(cancelled)?;

	let (mut files, total_objects, total_bytes) =
		scan_worktree_and_cache(
			raw_files, root, media_path, cancelled,
		)?;
	let referenced_bytes =
		summarize_files(&mut files, &mut rules, cancelled)?;
	files.sort_unstable_by(|a, b| {
		a.status
			.sort_rank()
			.cmp(&b.status.sort_rank())
			.then_with(|| a.path.cmp(&b.path))
	});
	check_cancelled(cancelled)?;

	Ok(LfsOverview {
		is_lfs_repo: true,
		env,
		files,
		rules,
		cache: LfsCacheSummary {
			local_media_dir,
			endpoint,
			fetch_include,
			fetch_exclude,
			total_objects,
			total_bytes,
			referenced_bytes,
		},
	})
}

fn scan_worktree_and_cache(
	raw_files: Vec<LfsPath>,
	root: Option<&Path>,
	media_path: Option<&Path>,
	cancelled: &AtomicBool,
) -> Result<(Vec<LfsTrackedFile>, usize, u64)> {
	// Keep filesystem I/O out of the shared workers used for UI updates.
	let workers = std::thread::available_parallelism()
		.map_or(2, usize::from)
		.min(8);
	let pool = rayon::ThreadPoolBuilder::new()
		.num_threads(workers)
		.build()?;
	let (rows, totals) = pool.install(|| {
		rayon::join(
			|| {
				raw_files
					.into_par_iter()
					.map(|file| {
						check_cancelled(cancelled)?;
						Ok(overview_row(file, root, media_path))
					})
					.collect::<Result<Vec<_>>>()
			},
			|| {
				media_path.map_or(Ok((0, 0)), |store| {
					scan_lfs_media_dir(store, cancelled)
				})
			},
		)
	});
	let (total_objects, total_bytes) = totals?;
	Ok((rows?, total_objects, total_bytes))
}

// Git LFS lists staged pointers first and also includes HEAD pointers
// removed or replaced in the index. Read only small Git blobs, never the
// asset payloads. Fall back to Git LFS for conflicts or unreadable objects.
fn indexed_paths(
	repo: &Repository,
	index: &git2::Index,
	cancelled: &AtomicBool,
) -> Result<Option<Vec<LfsPath>>> {
	if repo.is_bare() || index.has_conflicts() {
		return Ok(None);
	}
	let tree = head_tree(repo)?;
	let odb = repo.odb()?;
	let pointer = |id| blob_pointer_in_odb(&odb, id);
	let mut paths = Vec::new();
	for entry in index.iter() {
		check_cancelled(cancelled)?;
		if entry.mode & 0o170_000 != 0o100_000 {
			continue;
		}
		if let Some(ptr) = pointer(entry.id)? {
			paths.push(LfsPath {
				name: String::from_utf8(entry.path)?,
				oid: Some(ptr.oid),
				size: Some(ptr.size),
			});
		}
	}
	if let Some(tree) = tree {
		let diff =
			repo.diff_tree_to_index(Some(&tree), Some(index), None)?;
		for delta in diff.deltas() {
			check_cancelled(cancelled)?;
			let old = delta.old_file();
			if !matches!(
				old.mode(),
				git2::FileMode::Blob | git2::FileMode::BlobExecutable
			) {
				continue;
			}
			if let Some(ptr) = pointer(old.id())? {
				let Some(name) = old.path().and_then(Path::to_str)
				else {
					return Ok(None);
				};
				if delta.new_file().exists()
					&& pointer(delta.new_file().id())?.is_some()
				{
					continue;
				}
				paths.push(LfsPath {
					name: name.to_owned(),
					oid: Some(ptr.oid),
					size: Some(ptr.size),
				});
			}
		}
	}
	Ok(Some(paths))
}

fn overview_paths(
	repo: &Repository,
	index: Option<&git2::Index>,
	cancelled: &AtomicBool,
) -> Result<Vec<LfsPath>> {
	if let Some(idx) = index {
		if let Ok(Some(files)) = indexed_paths(repo, idx, cancelled) {
			return Ok(files);
		}
	}
	check_cancelled(cancelled)?;
	let mut files = list_files(repo, &[], Some(cancelled))?;
	check_cancelled(cancelled)?;
	if let (Some(idx), Ok(odb)) = (index, repo.odb()) {
		for file in &mut files {
			check_cancelled(cancelled)?;
			if file.oid.as_deref().is_some_and(valid_oid)
				&& file.size.unwrap_or_default() != 0
			{
				continue;
			}
			if let Some(pointer) =
				idx.get_path(Path::new(&file.name), 0).and_then(
					|entry| {
						blob_pointer_in_odb(&odb, entry.id).ok().flatten()
					},
				) {
				if !file.oid.as_deref().is_some_and(valid_oid) {
					file.oid = Some(pointer.oid);
				}
				if file.size.unwrap_or_default() == 0 {
					file.size = Some(pointer.size);
				}
			}
		}
	}
	Ok(files)
}

fn overview_row(
	item: LfsPath,
	root: Option<&Path>,
	media: Option<&Path>,
) -> LfsTrackedFile {
	let oid = item.oid.filter(|s| valid_oid(s));
	let local_object =
		oid.as_deref().zip(media).is_some_and(|(o, store)| {
			store.join(&o[..2]).join(&o[2..4]).join(o).is_file()
		});
	let kind = root.map_or(LfsWorktree::Unknown, |dir| {
		file_pointer(&dir.join(&item.name)).0
	});
	let status = match kind {
		LfsWorktree::Content => LfsWorktreeStatus::Ready,
		LfsWorktree::Pointer if local_object => {
			LfsWorktreeStatus::CachedPointer
		}
		LfsWorktree::Pointer => LfsWorktreeStatus::Pointer,
		LfsWorktree::Missing => LfsWorktreeStatus::Missing,
		LfsWorktree::Unknown => LfsWorktreeStatus::Unknown,
	};
	LfsTrackedFile {
		path: item.name,
		oid,
		size: item.size.unwrap_or_default(),
		local_object,
		status,
		matched_rule: None,
	}
}

fn summarize_files(
	files: &mut [LfsTrackedFile],
	rules: &mut [LfsTrackRule],
	cancelled: &AtomicBool,
) -> Result<u64> {
	let suffixes: Vec<_> = rules
		.iter()
		.map(|rule| insensitive_extension(&rule.pattern))
		.collect();
	let mut referenced = HashSet::with_capacity(files.len());
	let mut bytes = 0_u64;
	for file in files {
		check_cancelled(cancelled)?;
		if file
			.oid
			.as_deref()
			.is_some_and(|oid| referenced.insert(oid))
		{
			bytes = bytes.saturating_add(file.size);
		}
		let ext = file.path.rsplit_once('.').map(|(_, ext)| ext);
		for (rule, suffix) in rules.iter_mut().zip(&suffixes) {
			let matched = if let Some(suffix) = suffix {
				ext.is_some_and(|ext| {
					ext.eq_ignore_ascii_case(suffix)
				}) && file.path.starts_with(
					rule.source_file
						.strip_suffix(".gitattributes")
						.unwrap_or(""),
				)
			} else {
				rule_matches_path(
					&rule.source_file,
					&rule.pattern,
					&file.path,
				)
			};
			if matched {
				file.matched_rule
					.get_or_insert_with(|| rule.pattern.clone());
				rule.file_count = rule.file_count.saturating_add(1);
				rule.total_bytes =
					rule.total_bytes.saturating_add(file.size);
			}
		}
	}
	Ok(bytes)
}

// Compile common case-paired extensions such as "*.[uU][aA]..." once.
fn insensitive_extension(pattern: &str) -> Option<String> {
	let mut chars = pattern.strip_prefix("*.")?.chars();
	let mut extension = String::new();
	while let Some(c) = chars.next() {
		if c == '[' {
			let a = chars.next()?;
			let b = chars.next()?;
			if !a.is_ascii_alphabetic()
				|| a == b
				|| !a.eq_ignore_ascii_case(&b)
				|| chars.next()? != ']'
			{
				return None;
			}
			extension.push(a);
		} else if c.is_ascii_digit() || matches!(c, '-' | '_') {
			extension.push(c);
		} else {
			return None;
		}
	}
	Some(extension)
}

fn collect_lfs_rules(
	repo: &Repository,
	workdir: Option<&Path>,
	index: Option<&git2::Index>,
) -> Vec<LfsTrackRule> {
	let mut attr_sources = Vec::new();
	if workdir.is_some_and(|dir| dir.join(".gitattributes").is_file())
	{
		attr_sources.push(".gitattributes".to_owned());
	}
	if let Some(index) = index {
		for entry in index.iter() {
			if entry.path == b".gitattributes"
				|| entry.path.ends_with(b"/.gitattributes")
			{
				if let Ok(s) = std::str::from_utf8(&entry.path) {
					if !attr_sources.iter().any(|p| p == s) {
						attr_sources.push(s.to_owned());
					}
				}
			}
		}
	}

	let mut rules = Vec::new();
	let mut seen = HashSet::new();
	for source_file in attr_sources {
		let bytes = workdir
			.and_then(|dir| fs::read(dir.join(&source_file)).ok())
			.or_else(|| {
				index
					.and_then(|idx| {
						idx.get_path(Path::new(&source_file), 0)
					})
					.and_then(|entry| repo.find_blob(entry.id).ok())
					.map(|blob| blob.content().to_vec())
			});
		let Some(bytes) = bytes else {
			continue;
		};
		for pattern in parse_lfs_attr_patterns(&bytes) {
			let key = (source_file.clone(), pattern.clone());
			if seen.insert(key) {
				rules.push(LfsTrackRule {
					pattern,
					source_file: source_file.clone(),
					file_count: 0,
					total_bytes: 0,
				});
			}
		}
	}
	rules
}

fn parse_lfs_attr_patterns(bytes: &[u8]) -> Vec<String> {
	let mut out = Vec::new();
	let text = String::from_utf8_lossy(bytes);
	for line in text.lines() {
		let trimmed = line.trim();
		if trimmed.is_empty() || trimmed.starts_with('#') {
			continue;
		}
		let mut fields = trimmed.split_whitespace();
		let Some(pattern) = fields.next() else {
			continue;
		};
		if fields.any(|f| f == "filter=lfs") {
			out.push(pattern.replace("[[:space:]]", " "));
		}
	}
	out
}

fn rule_matches_path(
	source_file: &str,
	pattern: &str,
	file_path: &str,
) -> bool {
	let rel = if source_file == ".gitattributes" {
		file_path
	} else if let Some(dir) =
		source_file.strip_suffix(".gitattributes")
	{
		let Some(stripped) = file_path.strip_prefix(dir) else {
			return false;
		};
		stripped
	} else {
		file_path
	};
	let target = if pattern.contains('/') {
		rel.trim_start_matches('/')
	} else {
		rel.rsplit('/').next().unwrap_or(rel)
	};
	let pat = pattern.trim_start_matches('/');
	simple_glob_match(pat, target)
}

// Match without allocating two character arrays per file/rule pair.
// Backtracking moves by Unicode scalar, so '?' still counts one character.
fn simple_glob_match(mut pattern: &str, mut text: &str) -> bool {
	if let Some(suffix) = pattern.strip_prefix('*') {
		if !suffix.contains(['*', '?', '[']) {
			return text.ends_with(suffix);
		}
	}
	let mut star = None;
	while let Some(c) = text.chars().next() {
		if let Some(rest) = pattern.strip_prefix('*') {
			pattern = rest;
			star = Some((pattern, text));
			continue;
		}
		let next = pattern
			.strip_prefix('?')
			.or_else(|| {
				pattern
					.strip_prefix('[')
					.and_then(|tail| tail.split_once(']'))
					.and_then(|(set, rest)| {
						set.contains(c).then_some(rest)
					})
			})
			.or_else(|| pattern.strip_prefix(c));
		if let Some(rest) = next {
			pattern = rest;
			text = &text[c.len_utf8()..];
		} else if let Some((rest, retry)) = star {
			let Some(first) = retry.chars().next() else {
				return false;
			};
			text = &retry[first.len_utf8()..];
			pattern = rest;
			star = Some((rest, text));
		} else {
			return false;
		}
	}
	pattern.trim_start_matches('*').is_empty()
}

fn scan_lfs_media_dir(
	store: &Path,
	cancelled: &AtomicBool,
) -> Result<(usize, u64)> {
	let Ok(entries) = fs::read_dir(store) else {
		return Ok((0, 0));
	};
	let dirs: Vec<_> = entries
		.flatten()
		.filter(|e| e.file_name().len() == 2)
		.collect();
	dirs.into_par_iter()
		.map(|dir| {
			let mut count = 0_usize;
			let mut bytes = 0_u64;
			check_cancelled(cancelled)?;
			if let Ok(subdirs) = fs::read_dir(dir.path()) {
				for subdir in subdirs.flatten() {
					check_cancelled(cancelled)?;
					if subdir.file_name().len() != 2 {
						continue;
					}
					let Ok(objs) = fs::read_dir(subdir.path()) else {
						continue;
					};
					for obj in objs.flatten() {
						if let Ok(meta) = obj.metadata() {
							if meta.is_file() {
								count = count.saturating_add(1);
								bytes =
									bytes.saturating_add(meta.len());
							}
						}
					}
				}
			}
			Ok((count, bytes))
		})
		.try_reduce(
			|| (0, 0),
			|(n, a), (m, b)| {
				Ok((n.saturating_add(m), a.saturating_add(b)))
			},
		)
}

/// Run `git lfs prune --dry-run` to preview reclaimable local cache objects.
pub fn prune_dry_run(repo_path: &RepoPath) -> Result<LfsPrunePreview> {
	prune_dry_run_cancellable(repo_path, &AtomicBool::new(false))
}

/// Preview cache pruning while the LFS tab remains visible.
pub fn prune_dry_run_cancellable(
	repo_path: &RepoPath,
	cancelled: &AtomicBool,
) -> Result<LfsPrunePreview> {
	check_cancelled(cancelled)?;
	let repo = repo(repo_path)?;
	let ready = check_ready(&repo, Some(cancelled));
	check_cancelled(cancelled)?;
	ready?;
	let output = scan_process::git(
		&repo,
		["lfs", "prune", "--dry-run"],
		Some(cancelled),
	)?;
	let text = String::from_utf8_lossy(&output).trim().to_owned();
	let (prunable_objects, prunable_bytes) =
		parse_prune_summary(&text);
	Ok(LfsPrunePreview {
		raw_summary: if text.is_empty() {
			"No prunable objects reported.".into()
		} else {
			text
		},
		prunable_objects,
		prunable_bytes,
	})
}

fn parse_prune_summary(text: &str) -> (Option<usize>, Option<u64>) {
	// Typical git-lfs output contains e.g. "3 local objects, 2 retained" and
	// "1 file would be pruned (12 MB)" or "1 file pruned (12 MB)".
	let mut objects = None;
	let mut bytes = None;
	for line in text.lines() {
		let lower = line.to_ascii_lowercase();
		if lower.contains("would be pruned")
			|| lower.contains("file pruned")
			|| lower.contains("files pruned")
		{
			if let Some(first) = line.split_whitespace().next() {
				objects = first.parse::<usize>().ok();
			}
			if let Some(start) = line.find('(') {
				if let Some(end) = line[start + 1..].find(')') {
					bytes = parse_human_bytes(
						&line[start + 1..start + 1 + end],
					);
				}
			}
		}
	}
	(objects, bytes)
}

fn parse_human_bytes(s: &str) -> Option<u64> {
	let mut parts = s.split_whitespace();
	let num: f64 = parts.next()?.parse().ok()?;
	let unit = parts.next().unwrap_or("B").to_ascii_uppercase();
	let factor: f64 = match unit.as_str() {
		"B" => 1.0,
		"KB" | "KIB" => 1024.0,
		"MB" | "MIB" => 1024.0 * 1024.0,
		"GB" | "GIB" => 1024.0 * 1024.0 * 1024.0,
		"TB" | "TIB" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
		_ => return None,
	};
	#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
	let val = (num * factor).max(0.0) as u64;
	Some(val)
}

/// Prune unreferenced old objects from local Git LFS cache.
pub fn prune_cache(repo_path: &RepoPath) -> Result<String> {
	let repo = repo(repo_path)?;
	require_ready(&repo)?;
	let output = git(&repo, ["lfs", "prune"], false)?;
	let text = String::from_utf8_lossy(&output).trim().to_owned();
	Ok(if text.is_empty() {
		"Git LFS cache prune completed.".into()
	} else {
		text
	})
}

fn validate_track_pattern(pattern: &str) -> Result<&str> {
	let trimmed = pattern.trim();
	if trimmed.is_empty() {
		return Err(Error::Generic(
			"LFS tracking pattern cannot be empty.".into(),
		));
	}
	if trimmed.contains(['\r', '\n', '\0']) {
		return Err(Error::Generic(
			"LFS tracking pattern contains invalid characters.".into(),
		));
	}
	Ok(trimmed)
}

/// Add a `filter=lfs` tracking pattern via `git lfs track`.
pub fn track_pattern(
	repo_path: &RepoPath,
	pattern: &str,
) -> Result<()> {
	let pattern = validate_track_pattern(pattern)?;
	let repo = repo(repo_path)?;
	require_ready(&repo)?;
	git(&repo, ["lfs", "track", "--", pattern], false)?;
	Ok(())
}

/// Remove a `filter=lfs` tracking pattern via `git lfs untrack`.
pub fn untrack_pattern(
	repo_path: &RepoPath,
	pattern: &str,
) -> Result<()> {
	let pattern = validate_track_pattern(pattern)?;
	let repo = repo(repo_path)?;
	require_ready(&repo)?;
	git(&repo, ["lfs", "untrack", "--", pattern], false)?;
	Ok(())
}

/// Restore selected working-tree pointers (or all when `paths` is empty)
/// from local LFS cache.
pub fn restore_paths(
	repo_path: &RepoPath,
	paths: &[String],
) -> Result<()> {
	if paths.is_empty() {
		return restore_local(repo_path, None);
	}
	let repo = repo(repo_path)?;
	require_ready(&repo)?;
	let refs: Vec<&str> = paths.iter().map(String::as_str).collect();
	checkout_index_local(&repo, &refs)
}

/// Download objects for `paths` (or entire current checkout when `paths` is empty)
/// and restore matching worktree pointers with progress and cancellation support.
#[allow(clippy::too_many_lines)]
pub fn download_paths_with_progress_cancellable(
	repo_path: &RepoPath,
	remote: Option<&str>,
	paths: &[String],
	mut progress: impl FnMut(DownloadProgress) + Send,
	cancelled: &std::sync::atomic::AtomicBool,
) -> Result<()> {
	progress(DownloadProgress::Fetching);
	if paths.is_empty() {
		return download_inner(
			repo_path,
			remote,
			None,
			Some(&mut progress),
			Some(cancelled),
		);
	}
	if paths.len() == 1 {
		return download_inner(
			repo_path,
			remote,
			Some(&paths[0]),
			Some(&mut progress),
			Some(cancelled),
		);
	}

	let repo = repo(repo_path)?;
	require_ready(&repo)?;
	let head_ref = repo.head()?;
	let head = head_ref.peel_to_commit()?;
	let tree = head.tree()?;
	let head_id = head.id().to_string();
	let index = repo.index()?;
	let env = lfs_env(&repo)?;

	let mut eligible_paths: Vec<&str> = Vec::new();
	let mut patterns: Vec<String> = Vec::new();
	for path in paths {
		let file = Path::new(path);
		checked_path(file)?;
		let is_pointer = tree.get_path(file).is_ok_and(|entry| {
			matches!(entry.filemode(), 0o100_644 | 0o100_755)
				&& index.get_path(file, 0).is_some_and(|staged| {
					matches!(staged.mode, 0o100_644 | 0o100_755)
						&& staged.id == entry.id()
				}) && blob_pointer(&repo, entry.id()).is_some()
		});
		if !is_pointer {
			continue;
		}
		if path.contains(',') {
			return Err(Error::Generic(
				"One of the selected file names contains a comma and cannot be batched with --include. Download the current version instead.".into(),
			));
		}
		patterns.push(literal_pattern(path)?);
		eligible_paths.push(path.as_str());
	}
	if eligible_paths.is_empty() {
		return Err(Error::Generic(
			"No selected LFS files have index pointers matching HEAD."
				.into(),
		));
	}

	let include = format!("--include={}", patterns.join(","));
	let default_remote;
	let remote = if let Some(remote) = remote {
		remote
	} else {
		default_remote = repo
			.head()
			.ok()
			.and_then(|h| {
				h.shorthand().ok().and_then(|name| {
					config_value(
						&repo,
						&format!("branch.{name}.remote"),
					)
				})
			})
			.or_else(|| config_value(&repo, "remote.lfsdefault"))
			.or_else(|| {
				super::get_default_remote_for_fetch(repo_path).ok()
			})
			.unwrap_or_else(|| "origin".into());
		&default_remote
	};
	let args = [
		"-c",
		"lfs.fetchrecentalways=false",
		"lfs",
		"fetch",
		include.as_str(),
		"--exclude=",
		"--",
		remote,
		&head_id,
	];
	download_progress::fetch(
		&repo,
		&args,
		&tree,
		&mut progress,
		Some(cancelled),
	)?;
	let current = repo.head()?;
	if current.name_bytes() != head_ref.name_bytes()
		|| current.peel_to_commit()?.id() != head.id()
	{
		return Err(Error::Generic(
			"Git LFS objects were downloaded, but HEAD changed. Run restore for the current version.".into(),
		));
	}
	progress(DownloadProgress::Restoring);
	check_cancelled(cancelled)?;
	checkout_index_paths(&repo, &eligible_paths, Some(&tree), &env)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::sync::tests::{repo_init, write_commit_file};

	#[test]
	fn missing_hook_checks_unpushed_history_after_lfs_file_removal() {
		let (_temp, repo) = repo_init().unwrap();
		let pointer = format!("version https://git-lfs.github.com/spec/v1\noid sha256:{}\nsize 42\n", "a".repeat(64));
		let lfs_commit = write_commit_file(
			&repo,
			"asset.bin",
			&pointer,
			"add pointer",
		);
		let mut index = repo.index().unwrap();
		index.remove_path(Path::new("asset.bin")).unwrap();
		index.write().unwrap();
		fs::remove_file(repo.workdir().unwrap().join("asset.bin"))
			.unwrap();
		write_commit_file(
			&repo,
			"notes.txt",
			"ordinary",
			"remove pointer",
		);
		assert!(!is_repo(&repo).unwrap());
		let error =
			ensure_push_hook(&repo, ["HEAD"], &[]).unwrap_err();
		assert!(error.to_string().contains("pre-push hook"));
		// Objects already reachable from the advertised remote tip do not
		// require a fresh LFS upload for an ordinary removal commit.
		ensure_push_hook(&repo, ["HEAD"], &[lfs_commit.into()])
			.unwrap();
		ensure_push_hook(&repo, std::iter::empty::<&str>(), &[])
			.unwrap();
	}

	#[test]
	fn deleted_staged_attributes_do_not_hide_lfs_in_head() {
		let (_temp, repo) = repo_init().unwrap();
		assert!(!is_repo_at(&repo, "HEAD").unwrap());
		write_commit_file(
			&repo,
			".gitattributes",
			"*.bin filter=lfs\n",
			"LFS rules",
		);
		let mut index = repo.index().unwrap();
		index.remove_path(Path::new(".gitattributes")).unwrap();
		index.write().unwrap();
		fs::remove_file(
			repo.workdir().unwrap().join(".gitattributes"),
		)
		.unwrap();
		assert!(is_repo(&repo).unwrap());
		assert!(is_repo_at(&repo, "HEAD").unwrap());
	}

	#[test]
	fn parse_rules_and_glob_matching() {
		let attrs = b"# comment\n*.fbx filter=lfs diff=lfs merge=lfs -text\nassets/*.png filter=lfs -text\n*.txt text\n";
		let patterns = parse_lfs_attr_patterns(attrs);
		assert_eq!(patterns, vec!["*.fbx", "assets/*.png"]);
		assert!(rule_matches_path(
			".gitattributes",
			"*.fbx",
			"assets/vfx/water_rain.fbx"
		));
		assert!(rule_matches_path(
			".gitattributes",
			"assets/*.png",
			"assets/mask.png"
		));
		assert!(!rule_matches_path(
			".gitattributes",
			"assets/*.png",
			"src/icon.png"
		));
		assert!(rule_matches_path(
			"assets/.gitattributes",
			"*.wav",
			"assets/audio/rain.wav"
		));
		assert!(!rule_matches_path(
			"assets/.gitattributes",
			"*.wav",
			"other/rain.wav"
		));
	}

	#[test]
	fn inventory_merges_staged_and_deleted_pointers() {
		let (_dir, repo) = repo_init().unwrap();
		let pointer = |id: char, size| {
			let oid = id.to_string().repeat(64);
			format!("version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize {size}\n")
		};
		write_commit_file(&repo, "a.bin", &pointer('a', 10), "add a");
		write_commit_file(&repo, "b.bin", &pointer('b', 20), "add b");
		write_commit_file(&repo, "c.bin", &pointer('c', 30), "add c");
		let mut index = repo.index().unwrap();
		index.remove_path(Path::new("a.bin")).unwrap();
		for (name, data) in [
			("renamed.bin", pointer('a', 10)),
			("b.bin", pointer('d', 40)),
			("c.bin", "plain file".to_owned()),
		] {
			fs::write(repo.workdir().unwrap().join(name), data)
				.unwrap();
			index.add_path(Path::new(name)).unwrap();
		}
		index.write().unwrap();
		let mut listing =
			indexed_paths(&repo, &index, &AtomicBool::new(false))
				.unwrap()
				.unwrap()
				.into_iter()
				.map(|item| (item.name, item.size.unwrap()))
				.collect::<Vec<_>>();
		listing.sort_unstable();
		assert_eq!(
			listing,
			vec![
				("a.bin".to_owned(), 10),
				("b.bin".to_owned(), 40),
				("c.bin".to_owned(), 30),
				("renamed.bin".to_owned(), 10),
			]
		);
	}

	#[test]
	fn overview_counts_rules_and_deduplicates_cached_objects() {
		let dir = tempfile::tempdir().unwrap();
		let root = dir.path();
		let store = root.join("objects");
		let oid = "a".repeat(64);
		let ptr = format!("version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize 5000\n");
		let cache = store.join("aa/aa");
		fs::create_dir_all(&cache).unwrap();
		fs::write(cache.join(&oid), [0; 5000]).unwrap();
		fs::write(root.join("model.UaSsEt"), &ptr).unwrap();
		fs::write(root.join("audio.mp3"), [0; 1024]).unwrap();
		fs::create_dir(root.join("art")).unwrap();
		fs::write(root.join("art/材质.UASSET"), &ptr).unwrap();
		let make = |name: &str, oid: String| {
			overview_row(
				LfsPath {
					name: name.into(),
					oid: Some(oid),
					size: Some(5000),
				},
				Some(root),
				Some(&store),
			)
		};
		let mut rows = vec![
			make("model.UaSsEt", oid.clone()),
			make("audio.mp3", oid.clone()),
			make("art/材质.UASSET", "b".repeat(64)),
			make("missing.Uasset", oid),
		];
		assert_eq!(rows[0].status, LfsWorktreeStatus::CachedPointer);
		assert_eq!(rows[1].status, LfsWorktreeStatus::Ready);
		assert_eq!(rows[2].status, LfsWorktreeStatus::Pointer);
		assert_eq!(rows[3].status, LfsWorktreeStatus::Missing);
		let rule = |source: &str, pattern: &str| LfsTrackRule {
			source_file: source.to_owned(),
			pattern: pattern.to_owned(),
			file_count: 0,
			total_bytes: 0,
		};
		let asset = "*.[uU][aA][sS][sS][eE][tT]";
		let mut rules = vec![
			rule(".gitattributes", asset),
			rule("art/.gitattributes", asset),
			rule(".gitattributes", "*.[mM][pP]3"),
			rule(".gitattributes", "art/??.UASSET"),
		];
		let cancelled = AtomicBool::new(false);
		assert_eq!(
			summarize_files(&mut rows, &mut rules, &cancelled)
				.unwrap(),
			10000
		);
		assert_eq!(rows[2].matched_rule.as_deref(), Some(asset));
		assert_eq!(rules[0].file_count, 3);
		assert_eq!(rules[0].total_bytes, 15000);
		assert_eq!(rules[1].file_count, 1);
		assert_eq!(rules[2].file_count, 1);
		assert_eq!(rules[3].file_count, 1);
		assert!(simple_glob_match("*.[sS][oO].*", "lib.SO.3"));
		assert!(!simple_glob_match("*.png", "file.PNG"));
		assert_eq!(
			scan_lfs_media_dir(&store, &cancelled).unwrap(),
			(1, 5000)
		);
		cancelled.store(true, Ordering::Relaxed);
		assert!(scan_lfs_media_dir(&store, &cancelled).is_err());
		assert!(overview_cancellable(
			&RepoPath::from(root.to_path_buf()),
			&cancelled,
			|_| {}
		)
		.unwrap_err()
		.to_string()
		.contains("cancelled"));
	}

	#[test]
	fn overview_non_lfs_repo_returns_fast_empty_state() {
		let (temp, _repo) = repo_init().unwrap();
		let path = RepoPath::Path(temp.path().to_path_buf());
		let data = overview(&path).unwrap();
		assert!(!data.is_lfs_repo);
		assert!(data.files.is_empty());
		assert!(data.rules.is_empty());
	}

	#[test]
	fn overview_collects_rules_in_lfs_repo() {
		let (temp, repo) = repo_init().unwrap();
		write_commit_file(
			&repo,
			".gitattributes",
			"*.fbx filter=lfs diff=lfs merge=lfs -text\n",
			"add lfs rule",
		);
		let path = RepoPath::Path(temp.path().to_path_buf());
		let data = overview(&path).unwrap();
		assert!(data.is_lfs_repo);
		assert_eq!(data.rules.len(), 1);
		assert_eq!(data.rules[0].pattern, "*.fbx");
	}
}
