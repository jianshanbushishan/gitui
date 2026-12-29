//! Keep a completed overview until one of its inputs changes. The watcher
//! only sets a flag. It never queues work, including while the tab is hidden.

use anyhow::Result;
use asyncgit::sync::{lfs::LfsOverview, RepoPath, ResolvedRepo};
use notify::{
	event::ModifyKind, Config, Event, EventKind, RecommendedWatcher,
	RecursiveMode, Watcher,
};
use std::{
	collections::HashSet,
	path::{Path, PathBuf},
	sync::{
		atomic::{AtomicBool, Ordering},
		Arc, OnceLock,
	},
};

pub(super) struct OverviewCache {
	repo: RepoPath,
	changed: Arc<AtomicBool>,
	tracked: Arc<OnceLock<Tracked>>,
	_watcher: RecommendedWatcher,
}

#[derive(Default)]
struct Tracked {
	files: HashSet<PathBuf>,
	dirs: HashSet<PathBuf>,
}

fn path_key(path: &Path) -> PathBuf {
	let mut key = path.to_owned();
	if cfg!(windows) {
		key.as_mut_os_str().make_ascii_lowercase();
	}
	key
}

impl OverviewCache {
	pub(super) fn watch(
		repo: &RepoPath,
		media: Option<&Path>,
	) -> Result<Self> {
		let layout = repo.resolve()?;
		let mut roots =
			vec![layout.common_dir.clone(), layout.git_dir.clone()];
		roots.extend(layout.work_dir.iter().cloned());
		roots.extend(media.map(Path::to_path_buf));
		roots.sort();
		let changed = Arc::new(AtomicBool::new(false));
		let tracked = Arc::new(OnceLock::new());
		let inputs = Inputs {
			layout,
			media: media.map(Path::to_path_buf),
			tracked: tracked.clone(),
		};
		let dirty = changed.clone();
		let mut watcher = RecommendedWatcher::new(
			move |event: notify::Result<Event>| {
				if !dirty.load(Ordering::Relaxed)
					&& event.map_or(true, |e| inputs.changed(&e))
				{
					dirty.store(true, Ordering::Release);
				}
			},
			Config::default().with_follow_symlinks(false),
		)?;
		// A normal clone needs one recursive watch. Linked worktrees and
		// custom LFS storage can have additional roots outside the checkout.
		let mut registered: Vec<PathBuf> = Vec::new();
		for root in roots {
			if !registered.iter().any(|dir| root.starts_with(dir)) {
				watcher.watch(&root, RecursiveMode::Recursive)?;
				registered.push(root);
			}
		}
		Ok(Self {
			repo: repo.clone(),
			changed,
			tracked,
			_watcher: watcher,
		})
	}

	pub(super) fn finish(&self, overview: &LfsOverview) {
		let _ = self.tracked.set(Tracked::new(overview));
	}

	pub(super) fn valid(&self, repo: &RepoPath) -> bool {
		self.repo == *repo && !self.changed.load(Ordering::Acquire)
	}
}

impl Tracked {
	fn new(overview: &LfsOverview) -> Self {
		let mut tracked = Self::default();
		tracked.files.reserve(overview.files.len());
		for file in &overview.files {
			let key = path_key(Path::new(&file.path));
			for parent in key.ancestors().skip(1) {
				if parent.as_os_str().is_empty()
					|| !tracked.dirs.insert(parent.to_owned())
				{
					break;
				}
			}
			tracked.files.insert(key);
		}
		tracked
	}
}

struct Inputs {
	layout: ResolvedRepo,
	media: Option<PathBuf>,
	tracked: Arc<OnceLock<Tracked>>,
}

impl Inputs {
	fn changed(&self, event: &Event) -> bool {
		if event.need_rescan() {
			return true;
		}
		if event.kind.is_access() {
			return false;
		}
		let name_change = match event.kind {
			EventKind::Modify(kind) => {
				matches!(kind, ModifyKind::Name(_))
			}
			_ => true,
		};
		event.paths.is_empty()
			|| event
				.paths
				.iter()
				.any(|path| self.relevant(path, name_change))
	}

	fn relevant(&self, path: &Path, name_change: bool) -> bool {
		if self.media.as_ref().is_some_and(|dir| {
			path.starts_with(dir)
				|| (name_change && dir.starts_with(path))
		}) {
			return true;
		}
		for dir in [&self.layout.git_dir, &self.layout.common_dir] {
			if let Ok(rel) = path.strip_prefix(dir) {
				// Ignore GitUI state, temporary locks, logs, and Git object writes.
				return (name_change && rel.as_os_str().is_empty())
					|| matches!(
						rel.to_str(),
						Some(
							"index"
								| "HEAD"
								| "config"
								| "config.worktree"
								| "packed-refs"
						)
					)
					|| rel == Path::new("hooks/pre-push")
					|| rel == Path::new("info/attributes")
					|| rel.starts_with("refs/heads");
			}
		}
		let Some(rel) = self
			.layout
			.work_dir
			.as_ref()
			.and_then(|dir| path.strip_prefix(dir).ok())
		else {
			return false;
		};
		if matches!(
			rel.file_name().and_then(|name| name.to_str()),
			Some(".gitattributes" | ".lfsconfig")
		) {
			return true;
		}
		// Until the scan completes, conservatively invalidate on any worktree edit.
		let Some(tracked) = self.tracked.get() else {
			return true;
		};
		let key = path_key(rel);
		tracked.files.contains(&key)
			|| (name_change && tracked.dirs.contains(&key))
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::tabs::lfs::tests::sample_overview;

	#[test]
	fn watch_filters_ui_and_status_noise_but_keeps_lfs_inputs() {
		let root = PathBuf::from("repo");
		let git = root.join(".git");
		let inputs = Inputs {
			layout: ResolvedRepo {
				git_dir: git.clone(),
				common_dir: git,
				work_dir: Some(root.clone()),
				is_bare: false,
			},
			media: Some(PathBuf::from("external/store")),
			tracked: Arc::new(OnceLock::from(Tracked::new(
				&sample_overview(),
			))),
		};
		for name in [
			".git/gitui",
			".git/.tmp42",
			".git/index.lock",
			".git/lfs/tmp/123",
			".git/objects/aa/bb",
			"Saved/Logs/editor.log",
			"assets/audio/other.wav",
		] {
			assert!(
				!inputs.relevant(&root.join(name), true),
				"{name}"
			);
		}
		for name in [
			".git/index",
			".git/HEAD",
			".git/refs/heads/main",
			".git/config",
			".git/hooks/pre-push",
			".gitattributes",
			"assets/.gitattributes",
			".lfsconfig",
			"assets/audio/rain.wav",
			"assets/vfx",
			"assets",
		] {
			assert!(
				inputs.relevant(&root.join(name), true),
				"{name}"
			);
		}
		assert!(!inputs.relevant(&root.join("assets"), false));
		assert!(inputs
			.relevant(Path::new("external/store/aa/bb/oid"), false));
		assert!(!inputs.changed(
			&Event::new(EventKind::Access(
				notify::event::AccessKind::Read
			))
			.add_path(root.join("assets/audio/rain.wav"))
		));
	}
}
