use crate::{
	queue::{InternalEvent, Queue},
	strings, AsyncAppNotification,
};
use anyhow::Result;
use asyncgit::{
	asyncjob::{AsyncJob, AsyncSingleJob, RunParams},
	sync::{tree_file_content, RepoPath, TreeFile},
};
use crossbeam_channel::Sender;
use std::{fs::File, io::Read, path::PathBuf};

/// Preserve each view's original source. A revision must never fall
/// back to the working copy, even if the path has since been deleted.
#[derive(Clone)]
pub enum CopySource {
	Worktree(PathBuf),
	Revision(RepoPath, TreeFile),
}

impl CopySource {
	fn copy_with(
		&self,
		write: impl FnOnce(&str) -> Result<()>,
	) -> Result<usize> {
		let text = match self {
			Self::Worktree(path) => read_utf8(File::open(path)?)?,
			Self::Revision(repo, file) => {
				tree_file_content(repo, file)?
			}
		};
		write(&text)?;
		Ok(text.lines().count())
	}
}

/// Check UTF-8 incrementally so a large binary asset can fail early
/// without reserving memory for its entire size. Keep split codepoints
/// for the next chunk and preserve the input's original line endings.
fn read_utf8(mut file: impl Read) -> Result<String> {
	const CHUNK: u64 = 64 * 1024;
	let mut bytes = Vec::new();
	let mut checked = 0;
	while file.by_ref().take(CHUNK).read_to_end(&mut bytes)? != 0 {
		match std::str::from_utf8(&bytes[checked..]) {
			Ok(_) => checked = bytes.len(),
			Err(e) if e.error_len().is_none() => {
				checked += e.valid_up_to();
			}
			Err(e) => return Err(e.into()),
		}
	}
	Ok(String::from_utf8(bytes)?)
}

#[derive(Clone)]
struct ContentJob {
	source: CopySource,
	result: Option<Result<usize, String>>,
}

impl AsyncJob for ContentJob {
	type Notification = AsyncAppNotification;
	type Progress = ();

	fn run(
		&mut self,
		_: RunParams<Self::Notification, ()>,
	) -> asyncgit::Result<Self::Notification> {
		self.result = Some(
			self.source
				.copy_with(crate::clipboard::copy_string)
				.map_err(|error| error.to_string()),
		);
		Ok(AsyncAppNotification::CopyFileContent)
	}
}

pub struct CopyFileContent {
	source: CopySource,
	filename: String,
	job: AsyncSingleJob<ContentJob>,
}

impl CopyFileContent {
	pub(super) fn new(
		source: CopySource,
		filename: String,
		sender: Sender<AsyncAppNotification>,
	) -> Self {
		Self {
			source,
			filename,
			job: AsyncSingleJob::new(sender),
		}
	}

	pub fn start(&self) {
		self.job.spawn_io(ContentJob {
			source: self.source.clone(),
			result: None,
		});
	}

	pub fn finish(&self, queue: &Queue) -> bool {
		let Some(result) =
			self.job.take_last().and_then(|job| job.result)
		else {
			return false;
		};
		let name = &self.filename;
		queue.push(match result {
			Ok(lines) => InternalEvent::ShowInfoLabeledMsg(
				strings::popup_success_copy().to_owned(),
				format!(
					"{name} ({lines} {})",
					crate::i18n::tr(
						if lines == 1 { "line" } else { "lines" },
						"行"
					)
				),
			),
			Err(error) => InternalEvent::ShowErrorMsg(format!(
				"{}\n{name}\n{error}",
				strings::popup_fail_copy()
			)),
		});
		true
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn invalid_utf8_stops_at_the_first_chunk() {
		let data = vec![0xff; 2 * 64 * 1024];
		let mut bytes = data.as_slice();
		assert!(read_utf8(&mut bytes).is_err());
		assert_eq!(bytes.len(), 64 * 1024);
		assert!(read_utf8(&[0xe4, 0xb8][..]).is_err());
	}

	#[test]
	fn text_crossing_the_chunk_boundary_keeps_original_bytes() {
		let text = format!("{}中\r\n文\n", "x".repeat(64 * 1024 - 1));
		assert_eq!(read_utf8(text.as_bytes()).unwrap(), text);
	}

	#[test]
	fn working_and_historical_content_use_their_own_sources() {
		let (dir, repo) = git2_testing::repo_init();
		let path = dir.path().join("file.txt");
		std::fs::write(&path, "worktree\r\n").unwrap();
		let mut builder = repo.treebuilder(None).unwrap();
		builder
			.insert(
				"file.txt",
				repo.blob(b"old\nversion\n").unwrap(),
				0o100_644,
			)
			.unwrap();
		let tree = repo.find_tree(builder.write().unwrap()).unwrap();
		let sig = repo.signature().unwrap();
		let id =
			repo.commit(None, &sig, &sig, "old", &tree, &[]).unwrap();
		let repo_path = RepoPath::from(dir.path().to_path_buf());
		let file = asyncgit::sync::tree_files(&repo_path, id.into())
			.unwrap()
			.pop()
			.unwrap();
		let worktree = CopySource::Worktree(path);
		let history = CopySource::Revision(repo_path, file);
		for (source, expected, lines) in [
			(worktree, "worktree\r\n", 1),
			(history, "old\nversion\n", 2),
		] {
			let copied = source
				.copy_with(|text| {
					assert_eq!(text, expected);
					Ok(())
				})
				.unwrap();
			assert_eq!(copied, lines);
		}
	}
}
