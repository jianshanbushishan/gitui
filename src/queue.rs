use crate::{
	components::FuzzyFinderTarget,
	popups::{
		AppOption, BlameFileOpen, FileRevOpen, FileTreeOpen,
		InspectCommitOpen, StashingOptions,
	},
	repo_operation::RepoOperation,
};
use asyncgit::{
	sync::{
		BranchType, CommitId, LogFilterSearchOptions, PairedEdit,
	},
	PushType,
};
use bitflags::bitflags;
use std::{cell::RefCell, collections::VecDeque, rc::Rc};

bitflags! {
	/// flags defining what part of the app need to update
	pub struct NeedsUpdate: u32 {
		/// `app::update`
		const ALL = 0b001;
		/// diff may have changed (`app::update_diff`)
		const DIFF = 0b010;
		/// commands might need updating (`app::update_commands`)
		const COMMANDS = 0b100;
		/// branches have changed
		const BRANCHES = 0b1000;
		/// Remotes have changed
		const REMOTES = 0b1_0000;
	}
}

/// data of item that is supposed to be reset
pub struct ResetItem {
	/// path to the item (folder/file)
	pub path: String,
}

///
pub enum Action {
	Reset(ResetItem),
	ResetAll,
	ResetHunk(String, u64),
	ResetLines(String, PairedEdit),
	StashDrop(Vec<CommitId>),
	StashPop(CommitId),
	StashApply(CommitId),
	DeleteLocalBranch(String),
	DeleteRemoteBranch(String),
	MergeBranch(String, BranchType),
	RebaseBranch(String, BranchType),
	DeleteTag(String),
	DeleteRemoteTag(String, String),
	DeleteRemote(String),
	ForcePush(String, bool),
	PullMerge { incoming: usize, rebase: bool },
	AbortMerge,
	AbortRebase,
	AbortRevert,
	UndoCommit(CommitId),
	PushTags,
	LfsUntrack(String),
	LfsPrune,
}

#[derive(Debug)]
pub enum StackablePopupOpen {
	///
	BlameFile(BlameFileOpen),
	///
	FileRevlog(FileRevOpen),
	///
	FileTree(FileTreeOpen),
	///
	InspectCommit(InspectCommitOpen),
	///
	CompareCommits(InspectCommitOpen),
}

pub enum AppTabs {
	Status,
	Log,
	Refs,
	Files,
	Stashlist,
	Lfs,
}

///
pub enum InternalEvent {
	///
	StatusLastFileMoved,
	///
	RepoOperation(RepoOperation),
	///
	ConfirmAction(Action),
	///
	ConfirmedAction(Action),
	///
	ShowErrorMsg(String),
	/// Like `ShowInfoMsg` but with a green label line shown above the
	/// body. Used for copy-success popups so the "Copied Text:" label
	/// stands out from the copied content.
	ShowInfoLabeledMsg(String, String),
	/// Read and copy the file only after the user chooses Content.
	CopyFileContent(crate::popups::CopyFileContent),
	/// Non-blocking transient notification (auto-dismisses after ~2.5s).
	ShowToast(String),
	/// Non-blocking informational toast notification.
	ShowInfoToast(String),
	/// Non-blocking warning toast notification.
	ShowWarningToast(String),
	/// Pull the current branch (used by error recovery shortcuts).
	PullCurrentBranch,
	///
	Update(NeedsUpdate),
	/// open commit msg input
	OpenCommit,
	///
	PopupStashing(StashingOptions),
	///
	TabSwitchStatus,
	///
	TabSwitch(AppTabs),
	///
	SelectCommitInRevlog(CommitId),
	///
	TagCommit(CommitId),
	///
	Tags,
	///
	CreateBranch,
	/// Create a local branch at a specific commit without changing HEAD.
	CreateBranchAt(CommitId),
	/// Open the grouped Commit Actions popup for a commit in History.
	OpenCommitActions {
		id: CommitId,
		summary: String,
	},
	///
	RenameRemote(String),
	///
	UpdateRemoteUrl(String, String),
	///
	RenameBranch(String, String),
	///
	SelectBranch,
	/// Browse a branch's history without checking it out.
	ViewBranchLog {
		reference: String,
		name: String,
	},
	///
	OpenExternalEditor(Option<String>, Option<u32>),
	OpenExternalDiff(String, asyncgit::DiffType),
	///
	Push(String, PushType, bool, bool),
	///
	Pull(String),
	///
	OptionSwitched(AppOption),
	/// A diff component changed the shared display mode via its shortcut.
	DiffModeChanged,
	///
	OpenFuzzyFinder(Vec<String>, FuzzyFinderTarget),
	///
	OpenLogSearchPopup,
	/// Search commits in the open file or directory history.
	OpenFileHistorySearchPopup,
	///
	OpenContentSearch(Vec<String>),
	OpenDiffSearch(std::sync::Arc<crate::components::DiffModel>),
	///
	ContentSearchSelected(String, usize, Vec<usize>),
	///
	FuzzyFinderChanged(usize, String, FuzzyFinderTarget),
	///
	FetchRemotes,
	///
	OpenPopup(StackablePopupOpen),
	///
	PopupStackPop,
	///
	PopupStackPush(StackablePopupOpen),
	///
	CreateRemote,
	///
	OpenResetPopup(CommitId),
	///
	RewordCommit(CommitId),
	/// Open lightweight interactive rebase editor starting at `CommitId` up to HEAD.
	OpenInteractiveRebase(CommitId),
	///
	CommitSearch(LogFilterSearchOptions),
	FileHistorySearch(LogFilterSearchOptions),
	///
	OpenGotoLinePopup(usize),
	///
	GotoLine(usize),
	/// Open the interactive merge/rebase conflict resolver for a repo-relative file path.
	OpenConflictResolver(String),
}

/// single threaded simple queue for components to communicate with each other
#[derive(Clone, Default)]
pub struct Queue {
	data: Rc<RefCell<VecDeque<InternalEvent>>>,
}

impl Queue {
	pub fn new() -> Self {
		Self {
			data: Rc::new(RefCell::new(VecDeque::new())),
		}
	}

	pub fn push(&self, ev: InternalEvent) {
		self.data.borrow_mut().push_back(ev);
	}

	pub fn pop(&self) -> Option<InternalEvent> {
		self.data.borrow_mut().pop_front()
	}

	pub fn clear(&self) {
		self.data.borrow_mut().clear();
	}
}

#[cfg(test)]
mod tests {
	use super::NeedsUpdate;

	#[test]
	fn needs_update_flags_are_disjoint() {
		assert!(!NeedsUpdate::REMOTES.contains(NeedsUpdate::ALL));
		assert!(!NeedsUpdate::REMOTES.contains(NeedsUpdate::BRANCHES));
		assert!(
			!(NeedsUpdate::ALL | NeedsUpdate::BRANCHES)
				.contains(NeedsUpdate::REMOTES)
		);
	}
}
