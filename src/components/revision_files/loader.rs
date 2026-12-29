use crate::ui::{self, style::Theme};
use anyhow::Result;
use asyncgit::{
	asyncjob::{AsyncJob, RunParams},
	sync::{self, CommitId, RepoPath, TreeFile},
	AsyncGitNotification,
};
use filetreelist::FileTree;
use std::{
	collections::{BTreeSet, HashMap},
	path::PathBuf,
	sync::{Arc, Mutex},
};

pub(super) struct LoadedTree {
	pub tree: FileTree,
	pub files: Arc<Vec<TreeFile>>,
	pub index: HashMap<PathBuf, usize>,
}

impl LoadedTree {
	pub fn new(files: Vec<TreeFile>) -> Result<Self> {
		let paths: Vec<_> =
			files.iter().map(|f| f.path.as_path()).collect();
		let mut tree = FileTree::new(&paths, &BTreeSet::new())?;
		tree.collapse_but_root();
		let index = files
			.iter()
			.enumerate()
			.map(|(idx, file)| (file.path.clone(), idx))
			.collect();
		Ok(Self {
			tree,
			files: Arc::new(files),
			index,
		})
	}
}

#[derive(Clone)]
pub(super) enum Request {
	Tree(RepoPath, CommitId),
	File(RepoPath, TreeFile),
	Directory(Arc<Vec<TreeFile>>, u8, Theme),
}

pub(super) enum Response {
	Tree(Result<LoadedTree>),
	File(asyncgit::Result<(Vec<u8>, u64)>),
	Directory(ui::SyntaxText),
}

#[derive(Clone)]
pub(super) struct LoadJob {
	pub generation: u64,
	pub path: String,
	request: Request,
	result: Arc<Mutex<Option<Response>>>,
}

impl LoadJob {
	pub fn new(
		generation: u64,
		path: String,
		request: Request,
	) -> Self {
		Self {
			generation,
			path,
			request,
			result: Arc::default(),
		}
	}

	pub fn result(&self) -> Option<Response> {
		self.result.lock().ok()?.take()
	}
}

impl AsyncJob for LoadJob {
	type Notification = AsyncGitNotification;
	type Progress = ();

	fn run(
		&mut self,
		_: RunParams<Self::Notification, ()>,
	) -> asyncgit::Result<Self::Notification> {
		let result = match &self.request {
			Request::Tree(repo, id) => Response::Tree(
				sync::tree_files(repo, *id)
					.map_err(Into::into)
					.and_then(LoadedTree::new),
			),
			Request::File(repo, item) => Response::File(
				sync::tree_file_bytes(repo, item).map(|bytes| {
					let hash = asyncgit::hash(&bytes);
					(bytes, hash)
				}),
			),
			Request::Directory(files, depth, theme) => {
				let paths: Vec<_> =
					files.iter().map(|f| f.path.as_path()).collect();
				let lines = ui::format_dir_listing(
					&paths, &self.path, *depth, theme,
				);
				Response::Directory(ui::SyntaxText::from_lines(
					lines,
					PathBuf::from(&self.path),
				))
			}
		};
		*self.result.lock()? = Some(result);
		Ok(AsyncGitNotification::TreeFiles)
	}
}
