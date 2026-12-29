use super::Status;
use crate::AsyncAppNotification;
use asyncgit::{
	asyncjob::{AsyncJob, RunParams},
	sync::{RepoPath, RepoState},
	RepoContext,
};
use std::sync::Arc;

#[derive(Clone)]
pub(super) struct ContextJob {
	pub repo: RepoPath,
	pub generation: u64,
	pub context: Option<Arc<RepoContext>>,
	pub state_text: String,
}

impl AsyncJob for ContextJob {
	type Notification = AsyncAppNotification;
	type Progress = ();

	fn run(
		&mut self,
		_: RunParams<Self::Notification, ()>,
	) -> asyncgit::Result<Self::Notification> {
		match RepoContext::read(&self.repo) {
			Ok(context) => {
				if context.state != RepoState::Clean {
					self.state_text = Status::repo_state_text(
						&self.repo,
						&context.state,
					);
				}
				self.context = Some(Arc::new(context));
			}
			Err(error) => {
				log::warn!("Repository context unavailable: {error}");
			}
		}
		Ok(AsyncAppNotification::RepoContext)
	}
}
