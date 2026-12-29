use crate::{
	app::Environment,
	components::{Component, CredComponent},
	AsyncAppNotification,
};
use anyhow::Result;
use asyncgit::{
	asyncjob::{AsyncJob, AsyncSingleJob, RunParams},
	sync::{cred::BasicAuthCredential, RepoPath},
};

type Lookup = fn(&RepoPath) -> asyncgit::Result<BasicAuthCredential>;

#[derive(Clone)]
struct LoginJob {
	repo: RepoPath,
	lookup: Lookup,
	generation: u64,
	credential: BasicAuthCredential,
}

impl AsyncJob for LoginJob {
	type Notification = AsyncAppNotification;
	type Progress = ();

	fn run(
		&mut self,
		_: RunParams<Self::Notification, ()>,
	) -> asyncgit::Result<Self::Notification> {
		// A missing or failed helper falls back to the interactive prompt.
		self.credential =
			(self.lookup)(&self.repo).unwrap_or_default();
		Ok(AsyncAppNotification::RemoteLogin)
	}
}

pub(super) struct RemoteLogin {
	job: AsyncSingleJob<LoginJob>,
	generation: u64,
	pending: bool,
}

impl RemoteLogin {
	pub fn new(env: &Environment) -> Self {
		Self {
			job: AsyncSingleJob::new(env.sender_app.clone()),
			generation: 0,
			pending: false,
		}
	}

	pub const fn pending(&self) -> bool {
		self.pending
	}

	pub fn label() -> &'static str {
		crate::i18n::tr("Checking credentials", "正在检查凭据")
	}

	pub fn start(&mut self, repo: RepoPath, lookup: Lookup) {
		self.pending = true;
		self.generation = self.generation.wrapping_add(1);
		self.job.spawn_io(LoginJob {
			repo,
			lookup,
			generation: self.generation,
			credential: BasicAuthCredential::default(),
		});
	}

	pub fn cancel(&mut self) {
		self.pending = false;
		self.job.cancel();
		drop(self.job.take_last());
	}

	/// An already-running helper may finish after Escape or a retry.
	/// Consume its result without ever resuming a cancelled operation.
	pub fn finish(
		&mut self,
		input: &mut CredComponent,
	) -> Result<Option<BasicAuthCredential>> {
		let Some(job) = self.job.take_last() else {
			return Ok(None);
		};
		if !self.pending || self.generation != job.generation {
			return Ok(None);
		}
		self.pending = false;
		if job.credential.is_complete() {
			Ok(Some(job.credential))
		} else {
			input.set_cred(job.credential);
			input.show()?;
			Ok(None)
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crossbeam_channel::{bounded, Receiver, Sender};
	use std::{sync::LazyLock, time::Duration};

	const TIMEOUT: Duration = Duration::from_secs(10);

	#[test]
	fn cancelled_helper_cannot_resume_a_retry() {
		static STARTED: LazyLock<(Sender<()>, Receiver<()>)> =
			LazyLock::new(|| bounded(1));
		static RELEASE: LazyLock<(Sender<()>, Receiver<()>)> =
			LazyLock::new(|| bounded(1));

		let mut env = Environment::test_env();
		let (sender, events) = crossbeam_channel::unbounded();
		env.sender_app = sender;
		let mut login = RemoteLogin::new(&env);
		let mut input = CredComponent::new(&env);
		login.start(env.repo.borrow().clone(), |_| {
			STARTED.0.send(()).unwrap();
			RELEASE.1.recv_timeout(TIMEOUT).unwrap();
			Ok(BasicAuthCredential::new(
				Some("old".into()),
				Some("test".into()),
			))
		});
		STARTED.1.recv_timeout(TIMEOUT).unwrap();
		login.cancel();
		assert!(!login.pending());
		login.start(env.repo.borrow().clone(), |_| {
			RELEASE.1.recv_timeout(TIMEOUT).unwrap();
			Err(asyncgit::Error::UnknownRemote)
		});
		RELEASE.0.send(()).unwrap();
		assert_eq!(
			events.recv_timeout(TIMEOUT).unwrap(),
			AsyncAppNotification::RemoteLogin
		);
		assert!(login.finish(&mut input).unwrap().is_none());
		assert!(login.pending());
		assert!(!input.is_visible());
		RELEASE.0.send(()).unwrap();
		events.recv_timeout(TIMEOUT).unwrap();
		assert!(login.finish(&mut input).unwrap().is_none());
		assert!(!login.pending());
		assert!(input.is_visible());
	}

	#[test]
	fn complete_helper_result_is_consumed_once_without_prompting() {
		let mut env = Environment::test_env();
		let (sender, events) = crossbeam_channel::unbounded();
		env.sender_app = sender;
		let mut login = RemoteLogin::new(&env);
		let mut input = CredComponent::new(&env);
		login.start(env.repo.borrow().clone(), |_| {
			Ok(BasicAuthCredential::new(
				Some("example".into()),
				Some("test".into()),
			))
		});
		events.recv_timeout(TIMEOUT).unwrap();
		assert!(login.pending());
		assert!(login
			.finish(&mut input)
			.unwrap()
			.unwrap()
			.is_complete());
		assert!(login.finish(&mut input).unwrap().is_none());
		assert!(!login.pending());
		assert!(!input.is_visible());
	}
}
