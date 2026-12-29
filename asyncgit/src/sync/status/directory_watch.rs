//! Only cache a negative untracked-files result. Tracked files and the
//! index are checked by Git every time. Explicit sync checks never use this.
use super::{file_stat_sig, read_lfs_status, scan_status_pair};
use crate::{sync::ShowUntrackedFilesConfig, Result, StatusPair};
use git2::Repository;
use std::{
	path::{Component, Path, PathBuf, Prefix},
	time::{Duration, Instant, SystemTime},
};
use windows::{
	core::HSTRING,
	Win32::{
		Foundation::{HANDLE, WAIT_TIMEOUT},
		Storage::FileSystem::{
			FindCloseChangeNotification,
			FindFirstChangeNotificationW, GetDriveTypeW,
			FILE_NOTIFY_CHANGE_ATTRIBUTES,
			FILE_NOTIFY_CHANGE_DIR_NAME,
			FILE_NOTIFY_CHANGE_FILE_NAME,
			FILE_NOTIFY_CHANGE_LAST_WRITE,
			FILE_NOTIFY_CHANGE_SECURITY, FILE_NOTIFY_CHANGE_SIZE,
		},
		System::Threading::WaitForSingleObject,
	},
};

const MIN_INDEX_BYTES: u64 = 1024 * 1024;
const MAX_AGE: Duration = Duration::from_secs(20);

// Unlike a debounced event stream, a signalled handle stays signalled.
// Never rearm it: a new watch must be established *before* a full scan.
struct Watch(HANDLE);

// SAFETY: Change notification handles are process-wide. StatusScanner
// owns the handle and serializes scans with a mutex.
unsafe impl Send for Watch {}

impl Watch {
	fn new(root: &Path) -> Option<Self> {
		let Component::Prefix(prefix) = root.components().next()?
		else {
			return None;
		};
		let (Prefix::Disk(drive) | Prefix::VerbatimDisk(drive)) =
			prefix.kind()
		else {
			return None;
		};
		let volume =
			HSTRING::from(format!("{}:\\", char::from(drive)));
		// SAFETY: Both path arguments are NUL-terminated and live for each call.
		let handle = unsafe {
			const DRIVE_FIXED: u32 = 3;
			if GetDriveTypeW(&volume) != DRIVE_FIXED {
				return None;
			}
			FindFirstChangeNotificationW(
				&HSTRING::from(root.as_os_str()),
				true,
				FILE_NOTIFY_CHANGE_DIR_NAME
					| FILE_NOTIFY_CHANGE_FILE_NAME
					| FILE_NOTIFY_CHANGE_ATTRIBUTES
					| FILE_NOTIFY_CHANGE_SIZE
					| FILE_NOTIFY_CHANGE_LAST_WRITE
					| FILE_NOTIFY_CHANGE_SECURITY,
			)
			.ok()?
		};
		Some(Self(handle))
	}

	fn unchanged(&self) -> bool {
		// SAFETY: The owned watch remains open for the duration of this poll.
		unsafe { WaitForSingleObject(self.0, 0) == WAIT_TIMEOUT }
	}
}

impl Drop for Watch {
	fn drop(&mut self) {
		// SAFETY: This is the sole owner, created by FindFirstChangeNotificationW.
		unsafe {
			let _ = FindCloseChangeNotification(self.0);
		}
	}
}

type FileStat = (u64, Option<SystemTime>);

#[derive(PartialEq, Eq)]
struct Inputs {
	index: FileStat,
	ignore: PathBuf,
	ignore_stat: Option<FileStat>,
}

impl Inputs {
	fn read(repo: &Repository) -> Option<Self> {
		let root = repo.workdir()?;
		// Only accelerate ordinary checkouts covered by a single recursive watch.
		if repo.is_worktree() || repo.path() != root.join(".git") {
			return None;
		}
		let path = std::env::var_os("GIT_INDEX_FILE")
			.map_or_else(|| repo.path().join("index"), PathBuf::from);
		let index = file_stat_sig(&path)?;
		index.1?;
		let ignore =
			match repo.config().ok()?.get_path("core.excludesfile") {
				Ok(path) => root.join(path),
				Err(e) if e.code() == git2::ErrorCode::NotFound => {
					std::env::var_os("XDG_CONFIG_HOME")
						.filter(|s| !s.is_empty())
						.map(PathBuf::from)
						.or_else(|| {
							dirs::home_dir()
								.map(|p| p.join(".config"))
						})?
						.join("git/ignore")
				}
				Err(_) => return None,
			};
		let ignore_stat = file_stat_sig(&ignore);
		Some(Self {
			index,
			ignore,
			ignore_stat,
		})
	}
}

pub(super) struct CleanTree {
	watch: Watch,
	inputs: Inputs,
	start: Instant,
}

impl CleanTree {
	fn valid(&self, repo: &Repository) -> bool {
		self.start.elapsed() < MAX_AGE
			&& Inputs::read(repo).as_ref() == Some(&self.inputs)
			&& self.watch.unchanged()
	}

	fn begin(repo: &Repository, min_bytes: u64) -> Option<Self> {
		let inputs = Inputs::read(repo)?;
		if inputs.index.0 < min_bytes {
			return None;
		}
		Some(Self {
			watch: Watch::new(repo.workdir()?)?,
			inputs,
			start: Instant::now(),
		})
	}
}

pub(super) fn scan(
	repo: &Repository,
	config: Option<ShowUntrackedFilesConfig>,
	clean: &mut Option<CleanTree>,
) -> Result<StatusPair> {
	scan_with_limit(repo, config, clean, MIN_INDEX_BYTES)
}

fn scan_with_limit(
	repo: &Repository,
	config: Option<ShowUntrackedFilesConfig>,
	clean: &mut Option<CleanTree>,
	min_bytes: u64,
) -> Result<StatusPair> {
	if let Some(previous) = clean.take() {
		if previous.valid(repo) {
			let (staged, workdir) = read_lfs_status(
				repo,
				ShowUntrackedFilesConfig::No,
				true,
			)?;
			// A change while Git ran may have introduced an untracked file.
			// Fail closed and repeat the full query in the same refresh.
			if staged.is_empty()
				&& workdir.is_empty()
				&& repo.state() == git2::RepositoryState::Clean
				&& previous.valid(repo)
			{
				*clean = Some(previous);
				return Ok(StatusPair {
					can_sync: true,
					..StatusPair::default()
				});
			}
		}
	}
	let watch = CleanTree::begin(repo, min_bytes);
	let result = scan_status_pair(repo, config, |mode| {
		read_lfs_status(repo, mode, watch.is_some())
	})?;
	if result.can_sync {
		*clean = watch.filter(|guard| guard.valid(repo));
	}
	Ok(result)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::sync::tests::{repo_init, write_commit_file};
	use std::fs;

	#[test]
	fn changed_tree_and_expiry_invalidate_the_negative_result() {
		let (_dir, repo) = repo_init().unwrap();
		let root = repo.workdir().unwrap();
		write_commit_file(&repo, "file", "initial", "commit");
		let mut guard = None;
		let scan = |guard: &mut Option<CleanTree>| {
			scan_with_limit(&repo, None, guard, 0).unwrap()
		};
		// Windows may deliver a final filesystem notification from repo
		// setup during the first scan. Require two consecutive quiet scans.
		let quiet = |guard: &mut Option<CleanTree>| {
			for _ in 0..6 {
				let before = guard.as_ref().map(|g| g.start);
				assert!(scan(guard).can_sync);
				if before.is_some()
					&& before == guard.as_ref().map(|g| g.start)
				{
					return;
				}
			}
			panic!("could not establish a stable worktree watch");
		};
		quiet(&mut guard);
		guard.as_mut().unwrap().start -= MAX_AGE;
		let expired = guard.as_ref().unwrap().start;
		quiet(&mut guard);
		assert_ne!(guard.as_ref().unwrap().start, expired);

		// Hidden untracked files must still disable all sync operations.
		fs::write(root.join("asset.tmp"), "asset").unwrap();
		let hidden = scan_with_limit(
			&repo,
			Some(ShowUntrackedFilesConfig::No),
			&mut guard,
			0,
		)
		.unwrap();
		assert!(hidden.workdir.is_empty());
		assert!(!hidden.can_sync);
		assert!(guard.is_none());
		assert_eq!(scan(&mut guard).workdir[0].path, "asset.tmp");

		let exclude = repo.path().join("info/exclude");
		fs::create_dir_all(exclude.parent().unwrap()).unwrap();
		fs::write(&exclude, "asset.tmp\n").unwrap();
		quiet(&mut guard);
		fs::write(&exclude, "").unwrap();
		assert_eq!(scan(&mut guard).workdir[0].path, "asset.tmp");
		fs::remove_file(root.join("asset.tmp")).unwrap();

		quiet(&mut guard);
		fs::write(root.join("file"), "edited externally").unwrap();
		assert_eq!(scan(&mut guard).workdir[0].path, "file");
		fs::write(root.join("file"), "initial").unwrap();
		quiet(&mut guard);
		let mut index = repo.index().unwrap();
		index.remove_path(Path::new("file")).unwrap();
		index.write().unwrap();
		let result = scan(&mut guard);
		assert!(!result.can_sync);
		assert_eq!(result.staged[0].path, "file");
		assert_eq!(result.workdir[0].path, "file");
		assert!(guard.is_none());
	}
}
