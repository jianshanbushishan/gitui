/*!
The tabs module contains a struct for each of the primary workspaces visible
in the UI:

- [`Status`]: Changes workspace (unstaged/staged, diff/preview/LFS, push/pull)
- [`Revlog`]: History workspace (commit log, search, commit details)
- [`FilesTab`]: Files workspace (HEAD tree browser, preview, blame)
- [`StashList`]: Unified Stashes workspace (list, inspect, apply/pop/drop, and create stash)

Many of the tabs can expand to show more details. This is done via
Enter or right-arrow. To close again, press ESC.
*/

mod files;
mod revlog;
mod stashing;
mod stashlist;
mod status;

pub use files::FilesTab;
pub use revlog::Revlog;
pub use stashing::StashingOptions;
pub use stashlist::StashList;
pub use status::Status;
