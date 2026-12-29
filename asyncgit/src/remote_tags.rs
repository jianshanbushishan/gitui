//!

use crate::{
	asyncjob::{AsyncJob, RunParams},
	error::Result,
	sync::cred::{
		extract_username_password, need_username_password,
		BasicAuthCredential,
	},
	sync::{
		remotes::{get_default_remote, tags_missing_remote},
		RepoPath,
	},
	AsyncGitNotification,
};

use std::sync::{Arc, Mutex};

enum JobState {
	Request(Option<BasicAuthCredential>),
	Response(Result<Vec<String>>),
}

///
#[derive(Clone)]
pub struct AsyncRemoteTagsJob {
	state: Arc<Mutex<Option<JobState>>>,
	repo: RepoPath,
}

///
impl AsyncRemoteTagsJob {
	///
	pub fn new(
		repo: RepoPath,
		basic_credential: Option<BasicAuthCredential>,
	) -> Self {
		Self {
			repo,
			state: Arc::new(Mutex::new(Some(JobState::Request(
				basic_credential,
			)))),
		}
	}

	///
	pub fn result(&self) -> Option<Result<Vec<String>>> {
		if let Ok(mut state) = self.state.lock() {
			if let Some(state) = state.take() {
				return match state {
					JobState::Request(_) => None,
					JobState::Response(result) => Some(result),
				};
			}
		}

		None
	}
}

impl AsyncJob for AsyncRemoteTagsJob {
	type Notification = AsyncGitNotification;
	type Progress = ();

	fn run(
		&mut self,
		_params: RunParams<Self::Notification, Self::Progress>,
	) -> Result<Self::Notification> {
		let state =
			self.state.lock().ok().and_then(|mut guard| guard.take());
		let next_state = state.map(|state| match state {
			JobState::Request(basic_credential) => {
				// A credential helper may launch a process or wait for the user.
				let basic_credential =
					basic_credential.or_else(|| {
						if need_username_password(&self.repo)
							.unwrap_or(false)
						{
							extract_username_password(&self.repo)
								.ok()
								.filter(
									BasicAuthCredential::is_complete,
								)
						} else {
							None
						}
					});
				let result = get_default_remote(&self.repo).and_then(
					|remote| {
						tags_missing_remote(
							&self.repo,
							&remote,
							basic_credential,
						)
					},
				);

				JobState::Response(result)
			}
			JobState::Response(result) => JobState::Response(result),
		});
		if let Ok(mut guard) = self.state.lock() {
			*guard = next_state;
		}

		Ok(AsyncGitNotification::RemoteTags)
	}
}
