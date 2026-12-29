/*!
The tabs module contains a struct for each of the primary workspaces visible
in the UI:

- [`Status`]: Changes workspace (unstaged/staged, diff/preview, push/pull)
- [`Revlog`]: History workspace (commit log, search, details, commit actions)
- [`RefsTab`]: Unified Refs workspace (local/remote branches, tags, remotes)
- [`FilesTab`]: Files workspace (HEAD tree browser, preview, blame)
- [`StashList`]: Unified Stashes workspace (list, inspect, apply/pop/drop, and create stash)
- [`LfsTab`]: Dynamic Git LFS Manager workspace (files/pointers, rules, env & cache)

Many of the tabs can expand to show more details. This is done via
Enter or right-arrow. To close again, press ESC.
*/

mod files;
mod lfs;
mod log_mouse;
mod refs;
mod revlog;
mod stashlist;
mod status;

pub use files::FilesTab;
pub use lfs::file_details as lfs_file_details;
pub use lfs::LfsTab;
pub use refs::{RefsSubTab, RefsTab};
pub use revlog::Revlog;
pub use stashlist::StashList;
pub use status::Status;
