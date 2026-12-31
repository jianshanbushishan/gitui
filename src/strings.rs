use asyncgit::sync::CommitId;

use crate::{
	i18n::{current_language, tr, UiLanguage},
	keys::SharedKeyConfig,
};

pub mod order {
	pub const RARE_ACTION: i8 = 30;
	pub const NAV: i8 = 20;
	pub const AVERAGE: i8 = 10;
	pub const PRIORITY: i8 = 1;
}

pub fn push_popup_msg() -> &'static str {
	tr("Push", "推送")
}
pub fn force_push_popup_msg() -> &'static str {
	tr("Force Push", "强制推送")
}
pub fn pull_popup_msg() -> &'static str {
	tr("Pull", "拉取")
}
pub fn fetch_popup_msg() -> &'static str {
	tr("Fetch", "获取")
}
pub fn push_popup_progress_none() -> &'static str {
	tr("preparing...", "准备中…")
}
pub fn push_popup_states_adding() -> &'static str {
	tr("counting objects", "统计对象")
}
pub fn push_popup_states_deltas() -> &'static str {
	tr("compressing objects", "压缩对象")
}
pub fn push_popup_states_pushing() -> &'static str {
	tr("pushing", "正在推送")
}
pub fn push_popup_states_transfer() -> &'static str {
	tr("transfer", "传输中")
}
pub fn push_popup_states_done() -> &'static str {
	tr("done", "完成")
}

pub fn push_tags_popup_msg() -> &'static str {
	tr("Push Tags", "推送标签")
}
pub fn push_tags_states_fetching() -> &'static str {
	tr("fetching", "正在获取")
}
pub fn push_tags_states_pushing() -> &'static str {
	tr("pushing", "正在推送")
}
pub fn push_tags_states_done() -> &'static str {
	tr("done", "完成")
}

pub fn popup_title_fuzzy_find() -> &'static str {
	tr("Fuzzy Finder", "模糊查找")
}
pub fn popup_title_log_search() -> &'static str {
	tr("Search", "搜索")
}
pub fn popup_title_content_search() -> &'static str {
	tr("Search in File", "文件内搜索")
}

pub fn popup_fail_copy() -> &'static str {
	tr("Failed to copy text", "复制文本失败")
}
pub fn popup_success_copy() -> &'static str {
	tr("Copied Text", "已复制文本")
}
pub fn popup_title_copy_path() -> &'static str {
	tr("Copy Path", "复制路径")
}
pub fn popup_commit_sha_invalid() -> &'static str {
	tr("Invalid commit sha", "无效的提交哈希")
}

pub mod symbol {
	pub const CHECKMARK: &str = "\u{2713}"; //✓
	pub const SPACE: &str = "\u{02FD}"; //˽
	pub const EMPTY_SPACE: &str = " ";
	pub const FOLDER_ICON_COLLAPSED: &str = "\u{25b8}"; //▸
	pub const FOLDER_ICON_EXPANDED: &str = "\u{25be}"; //▾
	pub const EMPTY_STR: &str = "";
}

pub fn title_status(_key_config: &SharedKeyConfig) -> String {
	tr("Unstaged Changes", "未暂存变更").to_string()
}
pub fn title_diff(_key_config: &SharedKeyConfig) -> String {
	tr("Diff", "差异预览").to_string()
}
pub fn title_index(_key_config: &SharedKeyConfig) -> String {
	tr("Staged Changes", "已暂存变更").to_string()
}
pub fn tab_status(key_config: &SharedKeyConfig) -> String {
	format!(
		"{} [{}]",
		tr("Changes", "变更"),
		key_config.get_hint(key_config.keys.tab_status)
	)
}
pub fn tab_log(key_config: &SharedKeyConfig) -> String {
	format!(
		"{} [{}]",
		tr("History", "历史"),
		key_config.get_hint(key_config.keys.tab_log)
	)
}
pub fn tab_refs(key_config: &SharedKeyConfig) -> String {
	format!(
		"{} [{}]",
		tr("Refs", "分支"),
		key_config.get_hint(key_config.keys.tab_refs)
	)
}
pub fn tab_files(key_config: &SharedKeyConfig) -> String {
	format!(
		"{} [{}]",
		tr("Files", "文件"),
		key_config.get_hint(key_config.keys.tab_files)
	)
}
pub fn tab_stashes(key_config: &SharedKeyConfig) -> String {
	format!(
		"{} [{}]",
		tr("Stashes", "储藏"),
		key_config.get_hint(key_config.keys.tab_stashing)
	)
}
pub fn tab_lfs(key_config: &SharedKeyConfig) -> String {
	format!(
		"LFS [{}]",
		key_config.get_hint(key_config.keys.tab_lfs)
	)
}
pub fn tab_divider(_key_config: &SharedKeyConfig) -> String {
	" | ".to_string()
}
pub fn cmd_splitter(_key_config: &SharedKeyConfig) -> String {
	" · ".to_string()
}
pub fn msg_opening_editor(_key_config: &SharedKeyConfig) -> String {
	tr("opening editor...", "正在打开外部编辑器…").to_string()
}
pub fn msg_title_error(_key_config: &SharedKeyConfig) -> String {
	tr("Error", "操作失败").to_string()
}
pub fn commit_title() -> String {
	tr("Commit", "提交变更").to_string()
}
pub fn commit_reword_title() -> String {
	tr("Reword Commit", "修改提交说明").to_string()
}
pub fn commit_title_merge() -> String {
	tr("Commit (Merge)", "合并提交").to_string()
}
pub fn commit_title_revert() -> String {
	tr("Commit (Revert)", "回滚提交").to_string()
}
pub fn commit_title_amend() -> String {
	tr("Commit (Amend)", "修订上次提交").to_string()
}
pub fn commit_msg(_key_config: &SharedKeyConfig) -> String {
	tr(
		"Write a concise commit summary…",
		"输入简洁的提交摘要…",
	)
	.to_string()
}
pub fn commit_first_line_warning(count: usize) -> String {
	if current_language() == UiLanguage::Zh {
		format!("[标题长度: {count}/50]")
	} else {
		format!("[subject length: {count}/50]")
	}
}
pub fn branch_name_invalid() -> &'static str {
	tr("[invalid name]", "[分支名无效]")
}
pub fn commit_editor_msg(_key_config: &SharedKeyConfig) -> String {
	tr(
		"\n# Edit your commit message\n# Lines starting with '#' will be ignored",
		"\n# 编辑提交说明\n# 以 '#' 开头的行将被忽略",
	)
	.to_string()
}
pub fn stash_popup_title(_key_config: &SharedKeyConfig) -> String {
	tr("New Stash", "新建储藏").to_string()
}
pub fn stash_popup_msg(_key_config: &SharedKeyConfig) -> String {
	tr("Optional stash note…", "可选：输入储藏备注说明…")
		.to_string()
}
pub fn confirm_title_reset() -> String {
	tr("Discard Changes", "丢弃文件变更").to_string()
}
pub fn confirm_title_reset_all() -> String {
	tr("Reset All", "丢弃全部未暂存变更").to_string()
}
pub fn confirm_title_undo_commit() -> String {
	tr("Undo Last Commit", "撤销最近一次提交").to_string()
}
pub fn confirm_title_stashdrop(
	_key_config: &SharedKeyConfig,
	multiple: bool,
) -> String {
	if current_language() == UiLanguage::Zh {
		if multiple {
			"删除多个储藏".to_string()
		} else {
			"删除储藏".to_string()
		}
	} else {
		format!("Drop Stash{}", if multiple { "es" } else { "" })
	}
}
pub fn confirm_title_stashpop(
	_key_config: &SharedKeyConfig,
) -> String {
	tr("Pop", "弹出储藏").to_string()
}
pub fn confirm_title_stashapply(
	_key_config: &SharedKeyConfig,
) -> String {
	tr("Apply", "应用储藏").to_string()
}
pub fn confirm_title_merge(
	_key_config: &SharedKeyConfig,
	rebase: bool,
) -> String {
	if rebase {
		tr("Merge (via rebase)", "合并（变基）").to_string()
	} else {
		tr("Merge (via commit)", "合并（提交）").to_string()
	}
}
pub fn confirm_msg_merge(
	_key_config: &SharedKeyConfig,
	incoming: usize,
	rebase: bool,
) -> String {
	if current_language() == UiLanguage::Zh {
		if rebase {
			format!("确定变基到 {incoming} 个传入提交之上？")
		} else {
			format!("确定合并 {incoming} 个传入提交？")
		}
	} else if rebase {
		format!("Rebase onto {incoming} incoming commits?")
	} else {
		format!("Merge of {incoming} incoming commits?")
	}
}

pub fn confirm_title_abortmerge() -> String {
	tr("Abort merge?", "中止合并？").to_string()
}
pub fn confirm_title_abortrevert() -> String {
	tr("Abort revert?", "中止回滚？").to_string()
}
pub fn confirm_msg_revertchanges() -> String {
	tr(
		"This will revert all uncommitted changes. Are you sure?",
		"这将还原所有未提交的更改，确定继续？",
	)
	.to_string()
}
pub fn confirm_title_abortrebase() -> String {
	tr("Abort rebase?", "中止变基？").to_string()
}
pub fn confirm_msg_abortrebase() -> String {
	tr(
		"This will revert all uncommitted changes. Are you sure?",
		"这将还原所有未提交的更改，确定继续？",
	)
	.to_string()
}
pub fn confirm_msg_reset() -> String {
	tr(
		"Discard unstaged changes in this file?",
		"确定丢弃该文件的未暂存修改？",
	)
	.to_string()
}
pub fn confirm_msg_reset_all() -> String {
	tr(
		"Discard all unstaged changes and untracked files? Staged changes stay.",
		"确定丢弃全部未暂存变更与未追踪文件？已暂存内容会保留。",
	)
	.to_string()
}
pub fn confirm_msg_reset_lines(lines: usize) -> String {
	if current_language() == UiLanguage::Zh {
		format!("确定丢弃选中的 {lines} 行变更？")
	} else {
		format!("Discard {lines} selected lines?")
	}
}
pub fn confirm_msg_undo_commit(id: &CommitId) -> String {
	let short = id.get_short_string();
	match current_language() {
		UiLanguage::En => format!("Undo the latest commit {short}?"),
		UiLanguage::Zh => {
			format!("确定撤销最近一次提交 {short} 吗？")
		}
	}
}
pub fn confirm_msg_stashdrop(
	_key_config: &SharedKeyConfig,
	ids: &[CommitId],
) -> String {
	let list = ids
		.iter()
		.map(CommitId::get_short_string)
		.collect::<Vec<_>>()
		.join(", ");
	if current_language() == UiLanguage::Zh {
		if ids.len() > 1 {
			format!("确定删除以下 {} 个储藏？\n\n{list}", ids.len())
		} else {
			format!("确定删除以下储藏？\n\n{list}")
		}
	} else {
		format!(
			"Sure you want to drop following {}stash{}?\n\n{list}",
			if ids.len() > 1 {
				format!("{} ", ids.len())
			} else {
				String::default()
			},
			if ids.len() > 1 { "es" } else { "" },
		)
	}
}
pub fn confirm_msg_stashpop(_key_config: &SharedKeyConfig) -> String {
	tr(
		"The stash will be applied and removed from the stash list. Confirm stash pop?",
		"将应用该储藏并从储藏列表中移除，确认弹出？",
	)
	.to_string()
}
pub fn confirm_msg_stashapply(
	_key_config: &SharedKeyConfig,
) -> String {
	tr(
		"The stash will be applied to the working directory. Confirm stash apply?",
		"将该储藏应用到工作区，确认应用？",
	)
	.to_string()
}
pub fn confirm_msg_resethunk(
	_key_config: &SharedKeyConfig,
) -> String {
	tr(
		"Discard unstaged changes in this hunk?",
		"确定丢弃当前差异块的未暂存变更？",
	)
	.to_string()
}
pub fn confirm_title_delete_branch(
	_key_config: &SharedKeyConfig,
) -> String {
	tr("Delete Branch", "删除分支").to_string()
}
pub fn confirm_msg_delete_branch(
	_key_config: &SharedKeyConfig,
	branch_ref: &str,
) -> String {
	if current_language() == UiLanguage::Zh {
		format!("确定删除本地分支 '{branch_ref}'？")
	} else {
		format!("Confirm deleting branch: '{branch_ref}' ?")
	}
}
pub fn confirm_title_delete_remote_branch(
	_key_config: &SharedKeyConfig,
) -> String {
	tr("Delete Remote Branch", "删除远程分支").to_string()
}
pub fn confirm_title_delete_remote(
	_key_config: &SharedKeyConfig,
) -> String {
	tr("Delete Remote", "删除远程仓库").to_string()
}
pub fn confirm_msg_delete_remote(
	_key_config: &SharedKeyConfig,
	remote_name: &str,
) -> String {
	if current_language() == UiLanguage::Zh {
		format!("确定删除远程仓库 \"{remote_name}\"？")
	} else {
		format!("Confirm deleting remote \"{remote_name}\"")
	}
}
pub fn confirm_msg_delete_remote_branch(
	_key_config: &SharedKeyConfig,
	branch_ref: &str,
) -> String {
	if current_language() == UiLanguage::Zh {
		format!("确定删除远程分支 '{branch_ref}'？")
	} else {
		format!("Confirm deleting remote branch: '{branch_ref}' ?")
	}
}
pub fn confirm_title_delete_tag(
	_key_config: &SharedKeyConfig,
) -> String {
	tr("Delete Tag", "删除标签").to_string()
}
pub fn confirm_msg_delete_tag(
	_key_config: &SharedKeyConfig,
	tag_name: &str,
) -> String {
	if current_language() == UiLanguage::Zh {
		format!("确定删除标签 '{tag_name}'？")
	} else {
		format!("Confirm deleting Tag: '{tag_name}' ?")
	}
}
pub fn confirm_title_delete_tag_remote() -> String {
	tr("Delete Tag (remote)", "删除远程标签").to_string()
}
pub fn confirm_msg_delete_tag_remote(remote_name: &str) -> String {
	if current_language() == UiLanguage::Zh {
		format!("确定删除远程仓库 '{remote_name}' 上的该标签？")
	} else {
		format!("Confirm deleting tag on remote '{remote_name}'?")
	}
}
pub fn confirm_title_force_push(
	_key_config: &SharedKeyConfig,
) -> String {
	tr("Force Push", "强制推送").to_string()
}
pub fn confirm_msg_force_push(
	_key_config: &SharedKeyConfig,
	branch_ref: &str,
) -> String {
	if current_language() == UiLanguage::Zh {
		format!("确定强制推送到分支 '{branch_ref}'？这可能会改写远程历史。")
	} else {
		format!(
			"Confirm force push to branch '{branch_ref}' ?  This may rewrite history."
		)
	}
}
pub fn confirm_title_push_tags() -> String {
	tr("Push Tags", "推送标签").to_string()
}
pub fn confirm_msg_push_tags() -> String {
	tr(
		"Confirm pushing all tags to remote ?",
		"确定将所有标签推送到远程仓库？",
	)
	.to_string()
}
pub fn confirm_title_push() -> String {
	tr("Push", "推送").to_string()
}
pub fn confirm_msg_push(branch_ref: &str) -> String {
	if current_language() == UiLanguage::Zh {
		format!("确定推送到分支 '{branch_ref}'？")
	} else {
		format!("Confirm push to branch '{branch_ref}' ?")
	}
}
pub fn log_title(_key_config: &SharedKeyConfig) -> String {
	tr("Commit", "提交历史").to_string()
}
pub fn file_log_title(
	file_path: &str,
	selected: usize,
	revisions: usize,
) -> String {
	if current_language() == UiLanguage::Zh {
		format!("'{file_path}' 的修订历史 ({selected}/{revisions})")
	} else {
		format!("Revisions of '{file_path}' ({selected}/{revisions})")
	}
}
pub fn blame_title(_key_config: &SharedKeyConfig) -> String {
	tr("Blame", "逐行追溯").to_string()
}
pub fn tag_popup_name_title() -> String {
	tr("Tag", "新建标签").to_string()
}
pub fn tag_popup_name_msg() -> String {
	tr("type tag name", "输入标签名称").to_string()
}
pub fn tag_popup_annotation_title(name: &str) -> String {
	if current_language() == UiLanguage::Zh {
		format!("标签附注 ({name})")
	} else {
		format!("Tag Annotation ({name})")
	}
}
pub fn tag_popup_annotation_msg() -> String {
	tr("type tag annotation", "输入标签附注内容").to_string()
}
pub fn stashlist_title(_key_config: &SharedKeyConfig) -> String {
	tr("Stashes", "储藏列表").to_string()
}
pub fn loading_text(_key_config: &SharedKeyConfig) -> String {
	tr("Loading…", "正在加载…").to_string()
}
pub fn create_branch_popup_title(
	_key_config: &SharedKeyConfig,
) -> String {
	tr("Branch", "新建分支").to_string()
}
pub fn create_branch_popup_msg(
	_key_config: &SharedKeyConfig,
) -> String {
	tr("type branch name", "输入分支名称").to_string()
}
pub fn rename_remote_popup_title(
	_key_config: &SharedKeyConfig,
) -> String {
	tr("Rename remote", "重命名远程仓库").to_string()
}
pub fn rename_remote_popup_msg(
	_key_config: &SharedKeyConfig,
) -> String {
	tr("new remote name", "输入新的远程仓库名").to_string()
}
pub fn update_remote_url_popup_title(
	_key_config: &SharedKeyConfig,
) -> String {
	tr("Update url", "更新远程地址").to_string()
}
pub fn update_remote_url_popup_msg(
	_key_config: &SharedKeyConfig,
) -> String {
	tr("new remote url", "输入新的远程 URL").to_string()
}
pub fn create_remote_popup_title_name(
	_key_config: &SharedKeyConfig,
) -> String {
	tr("Remote name", "远程仓库名").to_string()
}
pub fn create_remote_popup_title_url(
	_key_config: &SharedKeyConfig,
) -> String {
	tr("Remote url", "远程仓库地址").to_string()
}
pub fn create_remote_popup_msg_name(
	_key_config: &SharedKeyConfig,
) -> String {
	tr("type remote name", "输入远程仓库名称").to_string()
}
pub fn create_remote_popup_msg_url(
	_key_config: &SharedKeyConfig,
) -> String {
	tr("type remote url", "输入远程仓库 URL").to_string()
}
pub fn remote_name_invalid() -> &'static str {
	tr("[invalid name]", "[名称无效]")
}
pub fn username_popup_title(_key_config: &SharedKeyConfig) -> String {
	tr("Username", "用户名").to_string()
}
pub fn username_popup_msg(_key_config: &SharedKeyConfig) -> String {
	tr("type username", "输入用户名").to_string()
}
pub fn password_popup_title(_key_config: &SharedKeyConfig) -> String {
	tr("Password", "密码").to_string()
}
pub fn password_popup_msg(_key_config: &SharedKeyConfig) -> String {
	tr("type password", "输入密码").to_string()
}
pub fn rename_branch_popup_title(
	_key_config: &SharedKeyConfig,
) -> String {
	tr("Rename Branch", "重命名分支").to_string()
}
pub fn rename_branch_popup_msg(
	_key_config: &SharedKeyConfig,
) -> String {
	tr("new branch name", "输入新分支名称").to_string()
}
pub fn copy_success(s: &str) -> String {
	s.to_string()
}

pub const fn normalize_branch_name_char(c: char) -> char {
	match c {
		' ' => '-',
		c => c,
	}
}

#[derive(PartialEq, Eq, Clone, Copy)]
pub enum CheckoutOptions {
	KeepLocalChanges,
	DiscardAllLocalChanges,
}

impl CheckoutOptions {
	pub const fn previous(self) -> Self {
		match self {
			Self::KeepLocalChanges => Self::DiscardAllLocalChanges,
			Self::DiscardAllLocalChanges => Self::KeepLocalChanges,
		}
	}

	pub const fn next(self) -> Self {
		match self {
			Self::KeepLocalChanges => Self::DiscardAllLocalChanges,
			Self::DiscardAllLocalChanges => Self::KeepLocalChanges,
		}
	}

	pub fn to_string_pair(self) -> (&'static str, &'static str) {
		match self {
			Self::KeepLocalChanges => (
				tr("Don't change", "保留修改"),
				tr(" 🟡 Keep local changes", " 🟡 保留本地未提交修改"),
			),
			Self::DiscardAllLocalChanges => (
				tr("Discard", "丢弃修改"),
				tr(
					" 🔴 Discard all local changes",
					" 🔴 丢弃所有本地未提交修改",
				),
			),
		}
	}
}

pub mod commit {
	use crate::{i18n::tr, keys::SharedKeyConfig};

	pub fn details_author() -> String {
		tr("Author: ", "作者：").to_string()
	}
	pub fn details_committer() -> String {
		tr("Committer: ", "提交者：").to_string()
	}
	pub fn details_sha() -> String {
		tr("Sha: ", "哈希：").to_string()
	}
	pub fn details_date() -> String {
		tr("Date: ", "日期：").to_string()
	}
	pub fn details_tags() -> String {
		tr("Tags: ", "标签：").to_string()
	}
	pub fn details_message() -> String {
		tr("Subject: ", "主题：").to_string()
	}
	pub fn details_info_title(
		_key_config: &SharedKeyConfig,
	) -> String {
		tr("Info", "提交信息").to_string()
	}
	pub fn compare_details_info_title(
		old: bool,
		hash: &str,
	) -> String {
		let label = if old {
			tr("Old", "旧提交")
		} else {
			tr("New", "新提交")
		};
		format!("{label}: {hash}")
	}
	pub fn details_message_title(
		_key_config: &SharedKeyConfig,
	) -> String {
		tr("Message", "提交说明").to_string()
	}
	pub fn details_files_title(
		_key_config: &SharedKeyConfig,
	) -> String {
		tr("Files:", "变更文件：").to_string()
	}
}

pub mod commands {
	use crate::{
		components::CommandText, i18n::tr, keys::SharedKeyConfig,
	};

	fn group_general() -> &'static str {
		tr("-- General --", "-- 通用 --")
	}
	fn group_diff() -> &'static str {
		tr("-- Diff --", "-- 差异 --")
	}
	fn group_changes() -> &'static str {
		tr("-- Changes --", "-- 变更 --")
	}
	fn group_commit_popup() -> &'static str {
		tr("-- Commit Popup --", "-- 提交弹窗 --")
	}
	fn group_stashing() -> &'static str {
		tr("-- Stashing --", "-- 新建储藏 --")
	}
	fn group_stashes() -> &'static str {
		tr("-- Stashes --", "-- 储藏列表 --")
	}
	fn group_log() -> &'static str {
		tr("-- Log --", "-- 提交历史 --")
	}
	fn group_branches() -> &'static str {
		tr("-- Branches --", "-- 分支 --")
	}

	fn cmd(
		en: &'static str,
		zh: &'static str,
		key: &str,
		desc_en: &'static str,
		desc_zh: &'static str,
		group: &'static str,
	) -> CommandText {
		CommandText::with_key(
			tr(en, zh),
			key,
			tr(desc_en, desc_zh),
			group,
		)
	}

	pub fn retry_file_tree(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Retry",
			"重试",
			&key_config.get_hint(key_config.keys.enter),
			"retry loading the file tree",
			"重试加载文件树",
			group_general(),
		)
	}

	pub fn toggle_tabs(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"NextTab",
			"切换标签",
			&key_config.get_hint(key_config.keys.tab_toggle),
			"switch to next tab",
			"切换到下一个标签页",
			group_general(),
		)
	}
	pub fn inline_search(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Search",
			"搜索",
			&key_config.get_hint(key_config.keys.inline_filter),
			"search the current list",
			"搜索当前列表",
			group_general(),
		)
	}
	pub fn find_file(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"Find",
			"搜索",
			&key_config.get_hint(key_config.keys.file_find),
			"find file in tree",
			"在文件树中查找文件",
			group_general(),
		)
	}
	pub fn search_content(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"Search content",
			"搜索内容",
			&key_config.get_hint(key_config.keys.file_find),
			"search in the file preview",
			"搜索文件预览中的内容",
			group_general(),
		)
	}

	pub fn search_next(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"Next",
			"下一个",
			&key_config.get_hint(key_config.keys.diff_hunk_next),
			"next search match",
			"跳转到下一个搜索匹配",
			group_general(),
		)
	}
	pub fn search_prev(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"Prev",
			"上一个",
			&key_config.get_hint(key_config.keys.diff_hunk_prev),
			"previous search match",
			"跳转到上一个搜索匹配",
			group_general(),
		)
	}
	pub fn preview_return(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Return",
			"返回",
			&key_config.get_hint(key_config.keys.move_left),
			"return focus to file tree",
			"焦点返回文件树",
			group_general(),
		)
	}
	pub fn find_branch(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"Fuzzy Find",
			"模糊查找",
			&key_config.get_hint(key_config.keys.branch_find),
			"find branch in list",
			"在列表中查找分支",
			group_general(),
		)
	}
	pub fn toggle_tabs_direct(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		let keys = format!(
			"{}-{}",
			key_config.get_hint(key_config.keys.tab_status),
			key_config.get_hint(key_config.keys.tab_lfs),
		);
		cmd(
			"Tab",
			"标签页",
			&keys,
			"switch top level tabs directly",
			"直接切换顶层标签页",
			group_general(),
		)
	}
	pub fn options_popup(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Options",
			"设置",
			&key_config.get_hint(key_config.keys.open_options),
			"open options popup",
			"打开全局设置弹窗",
			group_general(),
		)
	}
	pub fn open_lfs(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"Git LFS",
			"Git LFS",
			&key_config.get_hint(key_config.keys.open_lfs),
			"open Git LFS manager tab",
			"打开 Git LFS 管理标签页",
			group_general(),
		)
	}
	pub fn log_commit_actions(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Actions",
			"提交操作",
			&key_config.get_hint(key_config.keys.log_commit_actions),
			"open commit actions menu (tag, branch, reword, revert, reset, rebase)",
			"打开提交操作菜单（标签/分支/改说明/回滚/重置/变基）",
			group_log(),
		)
	}
	pub fn diff_switch_file() -> CommandText {
		cmd(
			"Switch file",
			"切换文件",
			" / ",
			"switch to the previous or next file in the diff",
			"在差异预览中切换到上一个或下一个文件",
			group_diff(),
		)
	}
	pub fn refs_switch_subtab() -> CommandText {
		cmd(
			"Sub-tab",
			"切换子页",
			" / ",
			"switch between local, remote, tags, and remotes sub-tabs",
			"在本地分支/远程分支/标签/远程仓库间切换",
			group_branches(),
		)
	}
	pub fn lfs_download_selected() -> CommandText {
		cmd(
			"Download",
			"下载选中",
			"d",
			"download selected or marked LFS file(s)",
			"下载当前或已标记的 LFS 文件",
			group_general(),
		)
	}
	pub fn lfs_download_all() -> CommandText {
		cmd(
			"Download All",
			"下载全部",
			"⇧D",
			"download all pending LFS objects for HEAD",
			"下载当前 HEAD 全部待拉取的 LFS 对象",
			group_general(),
		)
	}
	pub fn lfs_restore() -> CommandText {
		cmd(
			"Restore",
			"缓存还原",
			"r",
			"restore selected or marked LFS files from cache",
			"从本地缓存还原当前或已标记的 LFS 文件",
			group_general(),
		)
	}
	pub fn lfs_restore_all() -> CommandText {
		cmd(
			"Restore All",
			"全部还原",
			"Alt+r",
			"restore all LFS pointers from the local cache",
			"从本地缓存还原全部 LFS 指针",
			group_general(),
		)
	}
	pub fn lfs_filter_status() -> CommandText {
		cmd(
			"Filter",
			"筛选状态",
			"u",
			"cycle LFS file status filter",
			"切换 LFS 文件状态筛选",
			group_general(),
		)
	}
	pub fn lfs_mark() -> CommandText {
		cmd(
			"Mark",
			"多选",
			"˽",
			"toggle mark on selected LFS file",
			"标记/取消标记当前 LFS 文件",
			group_general(),
		)
	}
	pub fn lfs_add_rule() -> CommandText {
		cmd(
			"Add Rule",
			"添加规则",
			"a",
			"add a Git LFS tracking pattern to .gitattributes",
			"向 .gitattributes 添加 LFS 追踪规则",
			group_general(),
		)
	}
	pub fn lfs_remove_rule() -> CommandText {
		cmd(
			"Remove Rule",
			"移除规则",
			"⇧D",
			"remove the selected Git LFS tracking pattern",
			"移除选中的 LFS 追踪规则",
			group_general(),
		)
	}
	pub fn lfs_prune() -> CommandText {
		cmd(
			"Prune Cache",
			"清理缓存",
			"⇧P",
			"prune old unreferenced LFS objects from local cache",
			"清理本地过期未引用的 LFS 缓存对象",
			group_general(),
		)
	}
	pub fn lfs_init() -> CommandText {
		cmd(
			"Init/Repair",
			"初始化/修复",
			"⇧I",
			"install or repair Git LFS filters and pre-push hook",
			"安装或修复 Git LFS 过滤器与 pre-push 钩子",
			group_general(),
		)
	}
	pub fn lfs_refresh() -> CommandText {
		cmd(
			"Refresh",
			"刷新",
			"R",
			"refresh Git LFS overview",
			"刷新 Git LFS 状态概览",
			group_general(),
		)
	}
	pub fn navigate_commit_message(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		let keys = format!(
			"{}{}",
			key_config.get_hint(key_config.keys.move_up),
			key_config.get_hint(key_config.keys.move_down)
		);
		cmd(
			"Nav",
			"导航",
			&keys,
			"navigate commit message",
			"浏览提交说明",
			group_general(),
		)
	}
	pub fn navigate_tree(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		let keys = format!(
			"{}{}{}{}",
			key_config.get_hint(key_config.keys.move_up),
			key_config.get_hint(key_config.keys.move_down),
			key_config.get_hint(key_config.keys.move_right),
			key_config.get_hint(key_config.keys.move_left)
		);
		cmd(
			"Nav",
			"导航",
			&keys,
			"navigate tree view, collapse, expand",
			"导航文件树、折叠与展开目录",
			group_general(),
		)
	}
	pub fn scroll(key_config: &SharedKeyConfig) -> CommandText {
		let keys = format!(
			"{}{}",
			key_config.get_hint(key_config.keys.move_up),
			key_config.get_hint(key_config.keys.move_down)
		);
		cmd(
			"Scroll",
			"滚动",
			&keys,
			"scroll up or down in focused view",
			"在当前聚焦视图中上下滚动",
			group_general(),
		)
	}
	pub fn commit_list_mark(
		key_config: &SharedKeyConfig,
		marked: bool,
	) -> CommandText {
		cmd(
			if marked { "Unmark" } else { "Mark" },
			if marked { "取消标记" } else { "标记" },
			&key_config.get_hint(key_config.keys.log_mark_commit),
			"mark multiple commits",
			"多选标记提交",
			group_general(),
		)
	}
	pub fn copy(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"Copy",
			"复制",
			&key_config.get_hint(key_config.keys.copy),
			"copy selected lines to clipboard",
			"复制选中行到剪贴板",
			group_diff(),
		)
	}
	pub fn copy_hash(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"Copy Hash",
			"复制哈希",
			&key_config.get_hint(key_config.keys.copy),
			"copy selected commit hash to clipboard",
			"复制选中提交的哈希到剪贴板",
			group_log(),
		)
	}
	pub fn copy_message(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"Copy Message",
			"复制说明",
			&key_config.get_hint(key_config.keys.copy),
			"copy commit message to clipboard",
			"复制提交说明到剪贴板",
			group_log(),
		)
	}
	pub fn copy_info(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"Copy Info",
			"复制信息",
			&key_config.get_hint(key_config.keys.copy),
			"copy commit info (author/date/hash/tags) to clipboard",
			"复制提交信息（作者/日期/哈希/标签）",
			group_log(),
		)
	}
	pub fn copy_path(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"Copy Path",
			"复制路径",
			&key_config.get_hint(key_config.keys.copy),
			"copy selected file path to clipboard",
			"复制选中文件路径到剪贴板",
			group_log(),
		)
	}
	pub fn copy_path_confirm(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Confirm",
			"确认",
			&key_config.get_hint(key_config.keys.enter),
			"confirm copy path selection",
			"确认复制所选路径格式",
			group_general(),
		)
	}
	pub fn copy_path_type(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		let keys = format!(
			"{}/{}",
			key_config.get_hint(key_config.keys.move_up),
			key_config.get_hint(key_config.keys.move_down),
		);
		cmd(
			"Switch Type",
			"切换格式",
			&keys,
			"switch between relative and absolute path",
			"在相对路径与绝对路径之间切换",
			group_general(),
		)
	}
	pub fn push_tags(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"Push Tags",
			"推送标签",
			&key_config.get_hint(key_config.keys.push),
			"push tags to remote",
			"推送标签到远程仓库",
			group_log(),
		)
	}
	pub fn toggle_option(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Toggle Option",
			"切换选项",
			&key_config.get_hint(key_config.keys.log_mark_commit),
			"toggle search option selected",
			"切换当前选中的搜索选项",
			group_log(),
		)
	}
	pub fn diff_hunk_next(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Next hunk",
			"下一变更块",
			&key_config.get_hint(key_config.keys.diff_hunk_next),
			"move cursor to next hunk",
			"跳转到下一个差异块",
			group_diff(),
		)
	}
	pub fn diff_hunk_prev(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Prev hunk",
			"上一变更块",
			&key_config.get_hint(key_config.keys.diff_hunk_prev),
			"move cursor to prev hunk",
			"跳转到上一个差异块",
			group_diff(),
		)
	}
	pub fn diff_home_end(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		let keys = format!(
			"{},{},{},{}",
			key_config.get_hint(key_config.keys.home),
			key_config.get_hint(key_config.keys.end),
			key_config.get_hint(key_config.keys.move_up),
			key_config.get_hint(key_config.keys.move_down)
		);
		cmd(
			"Jump up/down",
			"上下跳转",
			&keys,
			"scroll to top or bottom of diff",
			"滚动到差异顶部或底部",
			group_diff(),
		)
	}
	pub fn diff_hunk_add(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Add hunk",
			"暂存块",
			&key_config.get_hint(key_config.keys.stage_unstage_item),
			"adds selected hunk to stage",
			"将选中的差异块加入暂存区",
			group_diff(),
		)
	}
	pub fn diff_hunk_revert(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Reset hunk",
			"还原块",
			&key_config.get_hint(key_config.keys.status_reset_item),
			"reverts selected hunk",
			"还原选中的差异块",
			group_diff(),
		)
	}
	pub fn diff_lines_revert(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Reset lines",
			"还原行",
			&key_config.get_hint(key_config.keys.diff_reset_lines),
			"resets selected lines",
			"还原选中的行",
			group_diff(),
		)
	}
	pub fn diff_lines_stage(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Stage lines",
			"暂存行",
			&key_config.get_hint(key_config.keys.diff_stage_lines),
			"stage selected lines",
			"暂存选中的行",
			group_diff(),
		)
	}
	pub fn diff_lines_unstage(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Unstage lines",
			"取消暂存行",
			&key_config.get_hint(key_config.keys.diff_stage_lines),
			"unstage selected lines",
			"取消暂存选中的行",
			group_diff(),
		)
	}
	pub fn diff_hunk_remove(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Remove hunk",
			"取消暂存块",
			&key_config.get_hint(key_config.keys.stage_unstage_item),
			"removes selected hunk from stage",
			"将选中的差异块移出暂存区",
			group_diff(),
		)
	}
	pub fn diff_toggle_mode(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Toggle Diff Mode",
			"切换差异视图",
			&key_config.get_hint(key_config.keys.diff_mode_toggle),
			"cycle between unified and side-by-side diff",
			"在单栏与双栏并排差异视图之间切换",
			group_diff(),
		)
	}
	pub fn close_fuzzy_finder(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		let keys = format!(
			"{}{}",
			key_config.get_hint(key_config.keys.exit_popup),
			key_config.get_hint(key_config.keys.enter),
		);
		cmd(
			"Close",
			"关闭",
			&keys,
			"close fuzzy finder",
			"关闭模糊查找弹窗",
			group_general(),
		)
	}
	pub fn close_popup(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"Close",
			"关闭",
			&key_config.get_hint(key_config.keys.exit_popup),
			"close overlay (e.g commit, help)",
			"关闭当前弹窗",
			group_general(),
		)
	}
	pub fn scroll_popup(key_config: &SharedKeyConfig) -> CommandText {
		let keys = format!(
			"{}{}",
			key_config.get_hint(key_config.keys.popup_down),
			key_config.get_hint(key_config.keys.popup_up),
		);
		cmd(
			"Scroll",
			"滚动",
			&keys,
			"scroll up or down in popup",
			"在弹窗中上下滚动",
			group_general(),
		)
	}
	pub fn close_msg(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"Close",
			"关闭",
			&key_config.get_hint(key_config.keys.enter),
			"close msg popup (e.g msg)",
			"关闭提示弹窗",
			group_general(),
		)
	}
	pub fn validate_msg(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"Validate",
			"确认",
			&key_config.get_hint(key_config.keys.enter),
			"validate msg",
			"确认输入",
			group_general(),
		)
	}
	pub fn abort_merge(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"Abort merge",
			"中止合并",
			&key_config.get_hint(key_config.keys.abort_merge),
			"abort ongoing merge",
			"中止当前合并操作",
			group_general(),
		)
	}
	pub fn abort_revert(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"Abort revert",
			"中止回滚",
			&key_config.get_hint(key_config.keys.abort_merge),
			"abort ongoing revert",
			"中止当前回滚操作",
			group_general(),
		)
	}
	pub fn update_remote_name(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Edit name",
			"改名",
			&key_config.get_hint(key_config.keys.update_remote_name),
			"updates a remote name",
			"重命名远程仓库",
			group_general(),
		)
	}
	pub fn update_remote_url(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Edit url",
			"改地址",
			&key_config.get_hint(key_config.keys.update_remote_url),
			"updates a remote url",
			"更新远程仓库 URL",
			group_general(),
		)
	}
	pub fn create_remote(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Add",
			"添加",
			&key_config.get_hint(key_config.keys.add_remote),
			"creates a new remote",
			"添加新的远程仓库",
			group_general(),
		)
	}
	pub fn delete_remote_popup(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Remove",
			"移除",
			&key_config.get_hint(key_config.keys.delete_remote),
			"remove a remote",
			"删除选中的远程仓库",
			group_branches(),
		)
	}
	pub fn remote_confirm_name_msg(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Confirm name",
			"确认名称",
			&key_config.get_hint(key_config.keys.enter),
			"confirm remote name",
			"确认远程仓库名称",
			group_branches(),
		)
	}
	pub fn remote_confirm_url_msg(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Confirm url",
			"确认地址",
			&key_config.get_hint(key_config.keys.enter),
			"confirm remote url",
			"确认远程仓库地址",
			group_branches(),
		)
	}
	pub fn resolve_conflicts() -> CommandText {
		CommandText::with_key(
			tr("Resolve conflicts", "解决冲突"),
			"R",
			"open interactive merge/rebase conflict resolver",
			group_changes(),
		)
	}

	pub fn continue_rebase(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Continue rebase",
			"继续变基",
			&key_config.get_hint(key_config.keys.rebase_branch),
			"continue ongoing rebase",
			"继续当前变基流程",
			group_general(),
		)
	}
	pub fn abort_rebase(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"Abort rebase",
			"中止变基",
			&key_config.get_hint(key_config.keys.abort_merge),
			"abort ongoing rebase",
			"中止当前变基流程",
			group_general(),
		)
	}
	pub fn select_staging(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"To stage",
			"切到暂存区",
			&key_config.get_hint(key_config.keys.toggle_workarea),
			"focus/select staging area",
			"切换焦点到已暂存区",
			group_general(),
		)
	}
	pub fn select_unstaged(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"To unstaged",
			"切到工作区",
			&key_config.get_hint(key_config.keys.toggle_workarea),
			"focus/select unstaged area",
			"切换焦点到未暂存区",
			group_general(),
		)
	}
	pub fn commit_open(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"Commit",
			"提交",
			&key_config.get_hint(key_config.keys.open_commit),
			"open commit popup (available in non-empty stage)",
			"打开提交弹窗（暂存区非空时可用）",
			group_general(),
		)
	}
	pub fn commit_open_editor(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Open editor",
			"外部编辑器",
			&key_config.get_hint(key_config.keys.open_commit_editor),
			"open commit editor (available in commit popup)",
			"用外部编辑器撰写提交说明",
			group_commit_popup(),
		)
	}
	pub fn commit_next_msg_from_history(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Previous Msg",
			"历史提交语",
			&key_config.get_hint(key_config.keys.commit_history_next),
			"use previous commit message from history",
			"复用历史提交说明",
			group_commit_popup(),
		)
	}
	pub fn commit_submit(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Do Commit",
			"执行提交",
			&key_config.get_hint(key_config.keys.commit),
			"commit (available when commit message is non-empty)",
			"执行提交（提交说明非空时可用）",
			group_commit_popup(),
		)
	}
	pub fn commit_generate(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Generate Msg",
			"AI 生成说明",
			&key_config
				.get_hint(key_config.keys.generate_commit_message),
			"generate a commit message from staged changes",
			"根据暂存变更自动生成提交说明",
			group_commit_popup(),
		)
	}
	pub fn newline(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"New line",
			"换行",
			&key_config.get_hint(key_config.keys.newline),
			"create line break",
			"插入换行",
			group_commit_popup(),
		)
	}
	pub fn toggle_verify(
		key_config: &SharedKeyConfig,
		current_verify: bool,
	) -> CommandText {
		cmd(
			if current_verify {
				"disable hooks"
			} else {
				"enable hooks"
			},
			if current_verify {
				"禁用钩子"
			} else {
				"启用钩子"
			},
			&key_config.get_hint(key_config.keys.toggle_verify),
			"toggle running on commit hooks (available in commit popup)",
			"切换是否运行提交钩子（提交弹窗内可用）",
			group_commit_popup(),
		)
	}
	pub fn commit_amend(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"Amend",
			"修订上次提交",
			&key_config.get_hint(key_config.keys.commit_amend),
			"amend last commit (available in commit popup)",
			"修订上一次提交（提交弹窗内可用）",
			group_commit_popup(),
		)
	}
	pub fn commit_signoff(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Sign-off",
			"署名 (-s)",
			&key_config.get_hint(key_config.keys.toggle_signoff),
			"sign-off commit (-s option)",
			"为提交添加 Signed-off-by 署名",
			group_commit_popup(),
		)
	}
	pub fn external_diff(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"ExternalDiff",
			"外部对比",
			&key_config.get_hint(key_config.keys.external_diff),
			"compare the current file in the configured external diff tool",
			"使用配置的外部工具对比当前文件",
			group_changes(),
		)
	}
	pub fn edit_item(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"Edit",
			"编辑",
			&key_config.get_hint(key_config.keys.edit_file),
			"edit the currently selected file in an external editor",
			"在外部编辑器中打开选中文件",
			group_changes(),
		)
	}
	pub fn stage_item(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"Stage",
			"暂存",
			&key_config.get_hint(key_config.keys.stage_unstage_item),
			"stage currently selected file or entire path",
			"暂存当前选中的文件或目录",
			group_changes(),
		)
	}
	pub fn stage_all(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"Stage All",
			"全部暂存",
			&key_config.get_hint(key_config.keys.status_stage_all),
			"stage all changes (in unstaged files)",
			"暂存全部未暂存更改",
			group_changes(),
		)
	}
	pub fn unstage_item(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"Unstage",
			"取消暂存",
			&key_config.get_hint(key_config.keys.stage_unstage_item),
			"unstage currently selected file or entire path",
			"取消暂存当前选中的文件或目录",
			group_changes(),
		)
	}
	pub fn unstage_all(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"Unstage all",
			"全部取消暂存",
			&key_config.get_hint(key_config.keys.status_stage_all),
			"unstage all files (in staged files)",
			"取消暂存全部已暂存文件",
			group_changes(),
		)
	}
	pub fn reset_item(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"Reset",
			"丢弃变更",
			&key_config.get_hint(key_config.keys.status_reset_item),
			"revert changes in selected file or entire path",
			"丢弃选中文件或目录的未暂存更改",
			group_changes(),
		)
	}
	pub fn reset_all(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"Reset All",
			"全部丢弃",
			&key_config.get_hint(key_config.keys.status_reset_all),
			"revert all unstaged changes and delete untracked files",
			"丢弃全部未暂存变更并删除未追踪文件",
			group_changes(),
		)
	}
	pub fn ignore_item(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"Ignore",
			"忽略",
			&key_config.get_hint(key_config.keys.status_ignore_file),
			"Add file or path to .gitignore",
			"将文件或目录加入 .gitignore",
			group_changes(),
		)
	}
	pub fn diff_focus_left(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Back",
			"返回",
			&key_config.get_hint(key_config.keys.move_left),
			"view and select changed files",
			"返回文件列表",
			group_general(),
		)
	}
	pub fn diff_focus_right(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Diff",
			"查看差异",
			&key_config.get_hint(key_config.keys.move_right),
			"inspect file diff",
			"聚焦右侧差异视图",
			group_general(),
		)
	}
	pub fn quit(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"Quit",
			"退出",
			&key_config.get_hint(key_config.keys.quit),
			"quit gitui application",
			"退出 gitui",
			group_general(),
		)
	}
	pub fn confirm_action(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Confirm",
			"确认",
			&key_config.get_hint(key_config.keys.enter),
			"confirm action",
			"确认操作",
			group_general(),
		)
	}
	pub fn stashing_save(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Save",
			"新建储藏",
			&key_config.get_hint(key_config.keys.stashing_save),
			"opens stash name input popup",
			"打开新建储藏弹窗",
			group_stashing(),
		)
	}
	pub fn stashing_confirm_msg(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Stash",
			"保存储藏",
			&key_config.get_hint(key_config.keys.enter),
			"save files to stash",
			"保存当前改动到储藏",
			group_stashing(),
		)
	}
	pub fn stashlist_apply(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Apply",
			"应用",
			&key_config.get_hint(key_config.keys.stash_apply),
			"apply selected stash",
			"应用选中的储藏",
			group_stashes(),
		)
	}
	pub fn stashlist_drop(
		key_config: &SharedKeyConfig,
		marked: usize,
	) -> CommandText {
		let label = if marked == 0 {
			tr("Drop", "删除").to_owned()
		} else {
			format!("{} {marked}", tr("Drop", "删除"))
		};
		CommandText::new(
			format!(
				"{label} [{}]",
				key_config.get_hint(key_config.keys.stash_drop),
			),
			tr("drop selected stash", "删除选中的储藏"),
			group_stashes(),
		)
	}
	pub fn stashlist_pop(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Pop",
			"弹出",
			&key_config.get_hint(key_config.keys.stash_pop),
			"pop selected stash",
			"弹出并应用选中的储藏",
			group_stashes(),
		)
	}
	pub fn stashlist_details_toggle(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Details",
			"详情",
			&key_config.get_hint(key_config.keys.enter),
			"open details of selected stash",
			"展开或收起选中储藏的详情",
			group_stashes(),
		)
	}
	pub fn stashlist_inspect(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Inspect",
			"检查",
			&key_config.get_hint(key_config.keys.move_right),
			"open stash commit details (allows to diff files)",
			"全屏检查储藏内容与文件差异",
			group_stashes(),
		)
	}
	pub fn log_details_toggle(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Details",
			"详情",
			&key_config.get_hint(key_config.keys.enter),
			"open details of selected commit",
			"展开或收起选中提交的详情",
			group_log(),
		)
	}
	pub fn commit_details_open(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Inspect",
			"检查",
			&key_config.get_hint(key_config.keys.move_right),
			"inspect selected commit in detail",
			"全屏检查选中提交的变更详情",
			group_general(),
		)
	}
	pub fn blame_file(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"Blame",
			"追溯",
			&key_config.get_hint(key_config.keys.blame),
			"open blame view of selected file",
			"打开选中文件的逐行追溯视图",
			group_general(),
		)
	}
	pub fn open_file_history(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"History",
			"历史",
			&key_config.get_hint(key_config.keys.file_history),
			"open history of selected file or directory",
			"查看选中文件或目录的提交历史",
			group_log(),
		)
	}
	pub fn open_line_number_popup(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Go to",
			"跳转行",
			&key_config.get_hint(key_config.keys.goto_line),
			"go to a given line number",
			"跳转到指定行号",
			group_general(),
		)
	}
	pub fn log_tag_commit(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Tag",
			"打标签",
			&key_config.get_hint(key_config.keys.log_tag_commit),
			"tag commit",
			"为当前提交创建标签",
			group_log(),
		)
	}
	pub fn log_checkout_commit(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Checkout",
			"检出",
			&key_config.get_hint(key_config.keys.log_checkout_commit),
			"checkout commit",
			"检出当前提交（分离头指针）",
			group_log(),
		)
	}
	pub fn inspect_file_tree(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Files",
			"文件树",
			&key_config.get_hint(key_config.keys.open_file_tree),
			"inspect file tree at specific revision",
			"浏览该提交时刻的完整文件树",
			group_log(),
		)
	}
	pub fn revert_commit(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Revert",
			"回滚",
			&key_config.get_hint(key_config.keys.status_reset_item),
			"revert commit",
			"回滚该提交引入的变更",
			group_log(),
		)
	}
	pub fn log_reset_commit(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Reset",
			"重置",
			&key_config.get_hint(key_config.keys.log_reset_commit),
			"reset to commit",
			"重置当前分支到该提交",
			group_log(),
		)
	}
	pub fn log_reword_commit(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Reword",
			"改说明",
			&key_config.get_hint(key_config.keys.log_reword_commit),
			"reword commit message",
			"修改该提交的提交说明",
			group_log(),
		)
	}
	pub fn log_interactive_rebase(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Rebase -i",
			"交互变基",
			&key_config
				.get_hint(key_config.keys.log_interactive_rebase),
			"interactive rebase from selected commit to HEAD",
			"从当前选中提交到 HEAD 执行轻量交互式变基",
			group_log(),
		)
	}
	pub fn log_find_commit(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Find",
			"搜索",
			&key_config.get_hint(key_config.keys.log_find),
			"start commit search",
			"搜索提交历史",
			group_log(),
		)
	}
	pub fn log_close_search(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Exit Search",
			"退出搜索",
			&key_config.get_hint(key_config.keys.exit_popup),
			"leave search mode",
			"退出搜索过滤模式",
			group_log(),
		)
	}
	pub fn log_return_head(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Back to HEAD",
			"返回 HEAD",
			&key_config.get_hint(key_config.keys.exit_popup),
			"return to the checked-out history",
			"返回当前检出分支的历史",
			group_log(),
		)
	}
	pub fn reset_commit(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"Confirm",
			"确认",
			&key_config.get_hint(key_config.keys.enter),
			"confirm reset",
			"确认执行重置",
			group_log(),
		)
	}
	pub fn reset_type(key_config: &SharedKeyConfig) -> CommandText {
		let keys = format!(
			"{}{}",
			key_config.get_hint(key_config.keys.move_up),
			key_config.get_hint(key_config.keys.move_down)
		);
		cmd(
			"Change Type",
			"切换模式",
			&keys,
			"change reset type",
			"切换重置模式（Soft/Mixed/Hard）",
			group_log(),
		)
	}
	pub fn tag_commit_confirm_msg(
		key_config: &SharedKeyConfig,
		is_annotation_mode: bool,
	) -> CommandText {
		cmd(
			"Tag",
			"打标签",
			&key_config.get_hint(if is_annotation_mode {
				key_config.keys.commit
			} else {
				key_config.keys.enter
			}),
			"tag commit",
			"确认创建标签",
			group_log(),
		)
	}
	pub fn tag_annotate_msg(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Annotate",
			"添加附注",
			&key_config.get_hint(key_config.keys.tag_annotate),
			"annotate tag",
			"为标签添加附注信息",
			group_log(),
		)
	}
	pub fn create_branch_confirm_msg(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Create Branch",
			"创建分支",
			&key_config.get_hint(key_config.keys.enter),
			"create branch",
			"确认创建分支",
			group_branches(),
		)
	}
	pub fn open_branch_create_popup(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Create",
			"新建",
			&key_config.get_hint(key_config.keys.create_branch),
			"open create branch popup",
			"打开新建分支弹窗",
			group_branches(),
		)
	}
	pub fn rename_branch_confirm_msg(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Rename Branch",
			"重命名分支",
			&key_config.get_hint(key_config.keys.enter),
			"rename branch",
			"确认重命名分支",
			group_branches(),
		)
	}
	pub fn rename_branch_popup(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Rename Branch",
			"重命名",
			&key_config.get_hint(key_config.keys.rename_branch),
			"rename branch",
			"重命名选中的分支",
			group_branches(),
		)
	}
	pub fn delete_branch_popup(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Delete",
			"删除",
			&key_config.get_hint(key_config.keys.delete_branch),
			"delete a branch",
			"删除选中的分支",
			group_branches(),
		)
	}
	pub fn merge_branch_popup(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Merge",
			"合并",
			&key_config.get_hint(key_config.keys.merge_branch),
			"merge a branch",
			"合并选中的分支到当前分支",
			group_branches(),
		)
	}
	pub fn branch_popup_rebase(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Rebase",
			"变基",
			&key_config.get_hint(key_config.keys.rebase_branch),
			"rebase a branch",
			"将当前分支变基到选中分支",
			group_branches(),
		)
	}
	pub fn compare_with_head(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Compare",
			"对比 HEAD",
			&key_config.get_hint(key_config.keys.compare_commits),
			"compare with head",
			"与当前 HEAD 对比差异",
			group_branches(),
		)
	}
	pub fn compare_commits(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Compare Commits",
			"对比提交",
			&key_config.get_hint(key_config.keys.compare_commits),
			"compare two marked commits",
			"对比两次标记的提交",
			group_log(),
		)
	}
	pub fn select_branch_popup(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Checkout",
			"切换分支",
			&key_config.get_hint(key_config.keys.enter),
			"checkout branch",
			"检出选中的分支",
			group_branches(),
		)
	}
	pub fn branch_view_log(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"View history",
			"查看历史",
			&key_config.get_hint(key_config.keys.branch_view_log),
			"view branch history without checking it out",
			"不切换工作区直接浏览该分支历史",
			group_branches(),
		)
	}
	pub fn open_branch_select_popup(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Branches",
			"分支",
			&key_config.get_hint(key_config.keys.select_branch),
			"open branch popup",
			"打开分支管理弹窗",
			group_branches(),
		)
	}
	pub fn delete_tag_popup(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Delete",
			"删除",
			&key_config.get_hint(key_config.keys.delete_tag),
			"delete a tag",
			"删除选中的标签",
			group_general(),
		)
	}
	pub fn select_tag(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"Select commit",
			"定位提交",
			&key_config.get_hint(key_config.keys.select_tag),
			"Select commit in revlog",
			"在提交历史中定位到该标签对应的提交",
			group_log(),
		)
	}
	pub fn status_push(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"Push",
			"推送",
			&key_config.get_hint(key_config.keys.push),
			"push to origin",
			"推送当前分支到远程",
			group_general(),
		)
	}
	pub fn status_force_push(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Force Push",
			"强制推送",
			&key_config.get_hint(key_config.keys.force_push),
			"force push to origin",
			"强制推送当前分支到远程",
			group_general(),
		)
	}
	pub fn status_fetch(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"Fetch",
			"获取",
			&key_config.get_hint(key_config.keys.fetch),
			"fetch",
			"从远程仓库获取更新",
			group_general(),
		)
	}
	pub fn status_pull(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"Pull",
			"拉取",
			&key_config.get_hint(key_config.keys.pull),
			"fetch/merge",
			"拉取并合并远程分支更新",
			group_general(),
		)
	}
	pub fn fetch_remotes(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Fetch",
			"获取",
			&key_config.get_hint(key_config.keys.fetch),
			"fetch/prune",
			"获取并清理远程分支引用",
			group_branches(),
		)
	}
	pub fn find_commit_sha(
		key_config: &SharedKeyConfig,
	) -> CommandText {
		cmd(
			"Search Hash",
			"按哈希查找",
			&key_config.get_hint(key_config.keys.find_commit_sha),
			"find commit from sha",
			"通过提交哈希快速定位提交",
			group_log(),
		)
	}
	pub fn goto_line(key_config: &SharedKeyConfig) -> CommandText {
		cmd(
			"Go To",
			"跳转",
			&key_config.get_hint(key_config.keys.enter),
			"Go to the given line",
			"跳转到指定行号",
			group_general(),
		)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn bracket_shortcuts_use_a_single_highlighted_pair() {
		use crate::i18n::set_current_language;
		let previous = current_language();
		set_current_language(UiLanguage::Zh);
		let files = commands::diff_switch_file();
		let tabs = commands::refs_switch_subtab();
		set_current_language(previous);
		assert_eq!(
			files.split_label_key(),
			("切换文件 ", Some("[ / ]"))
		);
		assert_eq!(
			tabs.split_label_key(),
			("切换子页 ", Some("[ / ]"))
		);
	}

	#[test]
	fn test_spaces_are_replaced_by_dashes_in_branch_name() {
		let input = "feature/auto replace spaces in branch name";
		let output: String =
			input.chars().map(normalize_branch_name_char).collect();
		assert_eq!(
			output,
			"feature/auto-replace-spaces-in-branch-name"
		);
	}
}
