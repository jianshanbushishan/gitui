use anyhow::Result;
use crossbeam_channel::bounded;
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use notify_debouncer_mini::{
	new_debouncer, DebounceEventResult, Debouncer,
};
use scopetime::scope_time;
use std::{
	path::{Path, PathBuf},
	time::Duration,
};

pub struct RepoWatcher {
	receiver: crossbeam_channel::Receiver<()>,
	_debouncer: Debouncer<RecommendedWatcher>,
}

impl RepoWatcher {
	/// Create a filesystem watcher for `workdir` (and `git_dir` when located
	/// outside `workdir`, e.g. linked worktrees or `--directory` overrides).
	/// Returns `Err` instead of panicking on OS watch limits (e.g. `ENOSPC`)
	/// so callers can gracefully fall back to periodic polling.
	pub fn new(workdir: &Path, git_dir: Option<&Path>) -> Result<Self> {
		log::trace!(
			"recommended watcher: {:?}",
			RecommendedWatcher::kind()
		);

		scope_time!("create_watcher");
		let (out_tx, out_rx) = bounded(1);
		let timeout = Duration::from_secs(2);
		let ignored_git_dir: Option<PathBuf> =
			git_dir.map(Path::to_path_buf);

		let mut debouncer = new_debouncer(
			timeout,
			move |result: DebounceEventResult| match result {
				Ok(events) => {
					if log::log_enabled!(log::Level::Debug) {
						log::debug!("notify events: {}", events.len());
						for (idx, event) in events.iter().enumerate() {
							log::debug!("notify [{idx}]: {event:?}");
						}
					}
					let has_relevant = events.iter().any(|ev| {
						!is_internal_gitui_noise(
							&ev.path,
							ignored_git_dir.as_deref(),
						)
					});
					if has_relevant {
						let _ = out_tx.try_send(());
					}
				}
				Err(error) => {
					log::error!("notify receive error: {error}");
				}
			},
		)?;
		debouncer
			.watcher()
			.watch(workdir, RecursiveMode::Recursive)?;

		if let Some(git_dir) = git_dir {
			if !git_dir.starts_with(workdir) {
				if let Err(err) = debouncer
					.watcher()
					.watch(git_dir, RecursiveMode::Recursive)
				{
					log::warn!(
						"watcher could not watch external git_dir {}: {err}",
						git_dir.display()
					);
				}
			}
		}

		Ok(Self {
			receiver: out_rx,
			_debouncer: debouncer,
		})
	}

	///
	pub fn receiver(&self) -> crossbeam_channel::Receiver<()> {
		self.receiver.clone()
	}
}

fn is_internal_gitui_noise(
	path: &Path,
	git_dir: Option<&Path>,
) -> bool {
	let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
		return false;
	};
	if name == "index.lock" {
		return true;
	}
	if name == "gitui" || name.starts_with(".tmp") {
		if let Some(parent) = path.parent() {
			if parent.file_name().and_then(|n| n.to_str())
				== Some(".git")
				|| git_dir.is_some_and(|dir| parent == dir)
			{
				return true;
			}
		}
	}
	false
}
