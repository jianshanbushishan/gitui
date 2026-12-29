use crate::{
	sync::{
		diff::{
			status_diff, DiffLinePosition, DiffOptions, DiffVersion,
		},
		repo,
		utils::work_dir,
		RepoPath,
	},
	Error, FileDiff, Result,
};
use git2::{DiffLineType, IndexEntry, IndexTime, Oid};
use std::{fs, io::Write, path::Path, sync::Arc};

#[cfg(test)]
mod tests;

/// A selection made against the ordered rows of one side-by-side diff.
pub struct PairedEdit {
	/// The exact diff that was displayed when the selection was made.
	pub diff: Arc<FileDiff>,
	/// Settings used to compute that diff.
	pub options: DiffOptions,
	/// Every changed row in display order and whether it was selected.
	/// An insertion or deletion has only one line number.
	pub rows: Vec<(DiffLinePosition, bool)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Operation {
	Stage,
	Unstage,
	Discard,
}

fn stale() -> Error {
	Error::Generic(
		"Diff changed. Refresh and select the lines again.".into(),
	)
}

impl PairedEdit {
	/// Copy selected working tree changes into the index.
	pub fn stage(&self, repo: &RepoPath, path: &str) -> Result<()> {
		self.apply(repo, path, Operation::Stage)
	}

	/// Restore selected index changes from HEAD.
	pub fn unstage(&self, repo: &RepoPath, path: &str) -> Result<()> {
		self.apply(repo, path, Operation::Unstage)
	}

	/// Restore selected working tree changes from the index.
	pub fn discard(&self, repo: &RepoPath, path: &str) -> Result<()> {
		self.apply(repo, path, Operation::Discard)
	}

	fn apply(
		&self,
		root: &RepoPath,
		path: &str,
		op: Operation,
	) -> Result<()> {
		let version = self.diff.version.ok_or_else(stale)?;
		if !self.rows.iter().any(|row| row.1)
			|| (self.diff.untracked && op != Operation::Stage)
			|| ![version.old_mode, version.new_mode]
				.iter()
				.all(|mode| matches!(mode, 0 | 0o100_644 | 0o100_755))
		{
			return Err(stale());
		}
		let repo = repo(root)?;
		super::ensure_partial_edit_allowed(&repo, path)?;
		let mut index = repo.index()?;
		index.read(true)?;
		let mut blocks = Changes::default();
		let current = status_diff(
			&repo,
			path,
			op == Operation::Unstage,
			self.options,
			|line| blocks.collect(line),
		)?;
		if current != *self.diff {
			return Err(stale());
		}
		drop(current);

		let workdir = work_dir(&repo)?;
		let file = workdir.join(path);
		let target = if op == Operation::Discard {
			// A deleted directory may have been replaced with a symlink
			// since the diff was displayed. Do not restore through it.
			for parent in Path::new(path).ancestors().skip(1) {
				if !parent.as_os_str().is_empty()
					&& !fs::symlink_metadata(workdir.join(parent))?
						.is_dir()
				{
					return Err(stale());
				}
			}
			read_worktree(&file, version.new_mode)?
		} else {
			let id = index_id(version, op);
			if id.is_zero() {
				Vec::new()
			} else {
				repo.find_blob(id)?.content().to_vec()
			}
		};
		let crlf = op == Operation::Discard
			&& worktree_uses_crlf(&target, version)?;
		let content =
			blocks.rebuild(&self.rows, &target, op, crlf)?;
		// Re-read immediately before writing. In particular, never replace
		// unrelated index changes made while we were rebuilding the file.
		index.read(true)?;
		let rel = Path::new(path);
		let entry = index.get_path(rel, 0);
		if entry.as_ref().map_or(Oid::ZERO_SHA1, |e| e.id)
			!= index_id(version, op)
			|| index.conflict_get(rel).is_ok()
		{
			return Err(stale());
		}
		if op == Operation::Discard {
			return replace_worktree(
				&file, &target, &content, version,
			);
		}
		let mode = if op == Operation::Stage {
			version.new_mode
		} else {
			version.old_mode
		};
		if content.is_empty() && mode == 0 {
			index.remove_path(rel)?;
		} else {
			let mut entry =
				entry.unwrap_or_else(|| new_entry(path, mode));
			// A partial blob no longer matches the cached worktree stat.
			entry.mtime = IndexTime::new(0, 0);
			entry.ctime = IndexTime::new(0, 0);
			index.add_frombuffer(&entry, &content)?;
		}
		index.write()?;
		Ok(())
	}
}

fn index_id(version: DiffVersion, op: Operation) -> Oid {
	if op == Operation::Unstage {
		version.new
	} else {
		version.old
	}
}

fn new_entry(path: &str, mode: u32) -> IndexEntry {
	IndexEntry {
		path: path.as_bytes().to_vec(),
		mode,
		id: Oid::ZERO_SHA1,
		ctime: IndexTime::new(0, 0),
		mtime: IndexTime::new(0, 0),
		dev: 0,
		ino: 0,
		uid: 0,
		gid: 0,
		file_size: 0,
		flags: 0,
		flags_extended: 0,
	}
}

fn read_worktree(file: &Path, mode: u32) -> Result<Vec<u8>> {
	match fs::symlink_metadata(file) {
		Ok(meta) if mode != 0 && meta.is_file() => {
			Ok(fs::read(file)?)
		}
		Err(e)
			if mode == 0
				&& e.kind() == std::io::ErrorKind::NotFound =>
		{
			Ok(Vec::new())
		}
		_ => Err(stale()),
	}
}

// libgit2 shows normalized LF bytes when Git's text filters are active.
// Only convert restored lines when the raw worktree demonstrably differs
// from that blob by CRLF normalization alone.
fn worktree_uses_crlf(
	target: &[u8],
	version: DiffVersion,
) -> Result<bool> {
	let matches = |bytes: &[u8]| {
		Oid::hash_object(git2::ObjectType::Blob, bytes)
			.map(|id| id == version.new)
	};
	if version.new_mode == 0 || matches(target)? {
		return Ok(false);
	}
	let mut normalized = Vec::with_capacity(target.len());
	for line in target.split_inclusive(|&byte| byte == b'\n') {
		if let Some(text) = line.strip_suffix(b"\r\n") {
			normalized.extend_from_slice(text);
			normalized.push(b'\n');
		} else {
			normalized.extend_from_slice(line);
		}
	}
	if !matches(&normalized)? {
		return Err(stale());
	}
	Ok(true)
}

fn replace_worktree(
	file: &Path,
	target: &[u8],
	content: &[u8],
	version: DiffVersion,
) -> Result<()> {
	let mut temp = tempfile::NamedTempFile::new_in(
		file.parent().ok_or_else(stale)?,
	)?;
	temp.write_all(content)?;
	if version.new_mode == 0 {
		#[cfg(unix)]
		{
			use std::os::unix::fs::PermissionsExt;
			temp.as_file().set_permissions(
				fs::Permissions::from_mode(version.old_mode & 0o777),
			)?;
		}
		temp.persist_noclobber(file).map_err(|e| e.error)?;
	} else {
		temp.as_file().set_permissions(
			fs::symlink_metadata(file)?.permissions(),
		)?;
		if read_worktree(file, version.new_mode)? != target {
			return Err(stale());
		}
		temp.persist(file).map_err(|e| e.error)?;
	}
	Ok(())
}

type RawLine = (u32, Vec<u8>);

#[derive(Default)]
struct Block {
	old: Vec<RawLine>,
	new: Vec<RawLine>,
}

#[derive(Default)]
struct Changes {
	blocks: Vec<Block>,
	boundary: bool,
}

impl Changes {
	fn collect(&mut self, line: &git2::DiffLine<'_>) {
		match line.origin_value() {
			DiffLineType::Context | DiffLineType::HunkHeader => {
				self.boundary = true;
				return;
			}
			DiffLineType::Addition | DiffLineType::Deletion => {}
			// A no-newline marker is neither a row nor a boundary.
			_ => return,
		}
		if self.boundary || self.blocks.is_empty() {
			self.blocks.push(Block::default());
			self.boundary = false;
		}
		if let Some(block) = self.blocks.last_mut() {
			if let Some(n) = line.old_lineno() {
				block.old.push((n, line.content().to_vec()));
			} else if let Some(n) = line.new_lineno() {
				block.new.push((n, line.content().to_vec()));
			}
		}
	}

	fn rebuild(
		&self,
		rows: &[(DiffLinePosition, bool)],
		target: &[u8],
		op: Operation,
		crlf: bool,
	) -> Result<Vec<u8>> {
		let mut rows = rows.iter();
		let mut input = target.split_inclusive(|&b| b == b'\n');
		let mut out = Vec::with_capacity(target.len());
		let (mut next_old, mut next_new) = (1, 1);
		for block in &self.blocks {
			// Absolute source positions also locate a pure insertion
			// with no context on the target side (and vice versa).
			let gap = if let Some((n, _)) = block.old.first() {
				n.checked_sub(next_old)
			} else {
				block
					.new
					.first()
					.and_then(|(n, _)| n.checked_sub(next_new))
			}
			.ok_or_else(stale)?;
			for _ in 0..gap {
				append(
					&mut out,
					input.next().ok_or_else(stale)?,
					false,
				);
			}
			next_old += gap;
			next_new += gap;
			let mut old = block.old.iter();
			let mut new = block.new.iter();
			while old.len() != 0 || new.len() != 0 {
				let &(pos, selected) =
					rows.next().ok_or_else(stale)?;
				if pos.old_lineno.is_none()
					&& pos.new_lineno.is_none()
				{
					return Err(stale());
				}
				let left = take_line(
					&mut old,
					pos.old_lineno,
					&mut next_old,
				)?;
				let right = take_line(
					&mut new,
					pos.new_lineno,
					&mut next_new,
				)?;
				let (before, after) = if op == Operation::Stage {
					(left, right)
				} else {
					(right, left)
				};
				let original = if let Some(expected) = before {
					let actual = input.next().ok_or_else(stale)?;
					if expected != actual
						&& !(crlf
							&& actual.ends_with(b"\r\n")
							&& actual.strip_suffix(b"\r\n")
								== expected.strip_suffix(b"\n"))
					{
						return Err(stale());
					}
					Some(actual)
				} else {
					None
				};
				let chosen = if selected { after } else { original };
				if let Some(bytes) = chosen {
					append(&mut out, bytes, selected && crlf);
				}
			}
		}
		if rows.next().is_some() {
			return Err(stale());
		}
		for line in input {
			append(&mut out, line, false);
		}
		Ok(out)
	}
}

fn take_line<'a>(
	lines: &mut std::slice::Iter<'a, RawLine>,
	number: Option<u32>,
	next: &mut u32,
) -> Result<Option<&'a [u8]>> {
	let Some(number) = number else {
		return Ok(None);
	};
	let (n, bytes) = lines.next().ok_or_else(stale)?;
	if number != *next || number != *n {
		return Err(stale());
	}
	*next += 1;
	Ok(Some(bytes))
}

fn append(out: &mut Vec<u8>, line: &[u8], crlf: bool) {
	// An unterminated EOF can become an interior line after a partial
	// insertion. Never join its text to the following line.
	if !out.is_empty() && !out.ends_with(b"\n") {
		out.extend_from_slice(if crlf || line.ends_with(b"\r\n") {
			b"\r\n"
		} else {
			b"\n"
		});
	}
	if crlf && line.ends_with(b"\n") && !line.ends_with(b"\r\n") {
		out.extend_from_slice(&line[..line.len() - 1]);
		out.extend_from_slice(b"\r\n");
	} else {
		out.extend_from_slice(line);
	}
}
