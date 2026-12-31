//! Cancellable LFS scans and object fetches. Never interrupt a worktree write.

use super::{check_cancelled, git_cli, Error, Result};
use git2::Repository;
use process_wrap::std::CommandWrap;
use std::{
	ffi::OsStr,
	io::{self, Read},
	process::{Command, Output, Stdio},
	sync::atomic::{AtomicBool, Ordering},
	thread,
	time::Duration,
};

pub(super) fn git(
	repo: &Repository,
	args: impl IntoIterator<Item = impl AsRef<OsStr>>,
	cancelled: Option<&AtomicBool>,
) -> Result<Vec<u8>> {
	let Some(cancelled) = cancelled else {
		return super::git(repo, args, false);
	};
	let mut cmd = git_cli::command(repo);
	cmd.args(args);
	git_cli::checked(output(cmd, cancelled, || {})?)
}

fn read_pipe(mut pipe: impl Read) -> io::Result<Vec<u8>> {
	let mut data = Vec::new();
	pipe.read_to_end(&mut data)?;
	Ok(data)
}

pub(super) fn output(
	mut cmd: Command,
	cancelled: &AtomicBool,
	mut poll: impl FnMut(),
) -> Result<Output> {
	check_cancelled(cancelled)?;
	cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
	let mut wrapped = CommandWrap::from(cmd);
	// JobObject suspends Git until assignment, so even short-lived
	// launchers cannot start git-lfs outside the job.
	#[cfg(windows)]
	{
		use process_wrap::std::{CreationFlags, JobObject};
		use windows::Win32::System::Threading::CREATE_NO_WINDOW;
		wrapped
			.wrap(CreationFlags(CREATE_NO_WINDOW))
			.wrap(JobObject);
	}
	#[cfg(unix)]
	wrapped.wrap(process_wrap::std::ProcessGroup::leader());

	let mut child = wrapped.spawn()?;
	let stdout = child
		.stdout()
		.take()
		.ok_or_else(|| io::Error::other("missing Git stdout"))?;
	let stderr = child
		.stderr()
		.take()
		.ok_or_else(|| io::Error::other("missing Git stderr"))?;
	// Drain both pipes concurrently, including large ls-files output. Keep
	// the group leader unreaped while any descendant still owns a pipe.
	thread::scope(|scope| {
		let out = scope.spawn(move || read_pipe(stdout));
		let err = scope.spawn(move || read_pipe(stderr));
		loop {
			if cancelled.load(Ordering::Relaxed) {
				child.kill()?;
				return Err(Error::LfsCancelled);
			}
			poll();
			if out.is_finished() && err.is_finished() {
				if let Some(status) = child.try_wait()? {
					let failed = |_| {
						io::Error::other("Git output reader failed")
					};
					return Ok(Output {
						status,
						stdout: out.join().map_err(failed)??,
						stderr: err.join().map_err(failed)??,
					});
				}
			}
			thread::sleep(Duration::from_millis(10));
		}
	})
}

#[cfg(test)]
mod tests {
	use super::*;
	use std::{io::Write, time::Instant};

	#[test]
	fn cancelling_scan_terminates_descendants_but_not_another_git() {
		let dir = tempfile::tempdir().unwrap();
		let repo = Repository::init(dir.path()).unwrap();
		let started = dir.path().join("started");
		// A separate Git in the same worktree blocks until we close stdin.
		let mut other = git_cli::command(&repo)
			.args(["hash-object", "--stdin"])
			.stdin(Stdio::piped())
			.stdout(Stdio::piped())
			.spawn()
			.unwrap();
		// The shell and sleep inherit Git's output pipes. Terminating
		// only the Git launcher would leave the readers blocked.
		let mut cmd = git_cli::command(&repo);
		cmd.args([
			"-c",
			"alias.hold=!echo ready >started; sleep 8; echo finished",
			"hold",
		]);
		let cancelled = AtomicBool::new(false);
		thread::scope(|scope| {
			let worker =
				scope.spawn(|| output(cmd, &cancelled, || {}));
			let deadline = Instant::now() + Duration::from_secs(5);
			while !started.exists()
				&& Instant::now() < deadline
				&& !worker.is_finished()
			{
				thread::sleep(Duration::from_millis(10));
			}
			let now = Instant::now();
			cancelled.store(true, Ordering::Relaxed);
			let result = worker.join().unwrap();
			assert!(
				started.exists(),
				"Git alias did not start: {result:?}"
			);
			assert!(result
				.unwrap_err()
				.to_string()
				.contains("cancelled"));
			assert!(now.elapsed() < Duration::from_secs(3));
		});
		assert!(other.try_wait().unwrap().is_none());
		other
			.stdin
			.take()
			.unwrap()
			.write_all(b"independent")
			.unwrap();
		let result = other.wait_with_output().unwrap();
		assert!(result.status.success());
		assert!(!result.stdout.is_empty());
	}
}
