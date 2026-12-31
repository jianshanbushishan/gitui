//! Regression coverage for literal paths and index-based LFS restoration.

use asyncgit::sync::{
	checkout_branch,
	diff::{get_staged_line_stats, get_unstaged_line_stats},
	reset_stage, reset_workdir, stage_add_all, stage_add_file,
	status::get_status_split,
	RepoPath, ShowUntrackedFilesConfig,
};
use std::{fs, path::Path, process::Command};

fn git(root: &Path, args: &[&str]) -> Vec<u8> {
	let output = Command::new("git")
		.current_dir(root)
		.args(args)
		.output()
		.unwrap();
	assert!(
		output.status.success(),
		"git {args:?}: {}",
		String::from_utf8_lossy(&output.stderr)
	);
	output.stdout
}

fn fixture() -> Option<(tempfile::TempDir, RepoPath)> {
	if !Command::new("git")
		.args(["lfs", "version"])
		.output()
		.is_ok_and(|output| output.status.success())
	{
		assert!(std::env::var_os("GITUI_REQUIRE_LFS_TESTS").is_none());
		return None;
	}
	let temp = tempfile::tempdir().unwrap();
	let root = temp.path();
	git(root, &["init", "-b", "main"]);
	git(root, &["config", "user.name", "GitUI test"]);
	git(root, &["config", "user.email", "test@example.invalid"]);
	git(root, &["config", "commit.gpgSign", "false"]);
	git(root, &["config", "core.autocrlf", "false"]);
	git(root, &["config", "core.hooksPath", ".git/hooks"]);
	git(root, &["lfs", "install", "--local"]);
	let path = root.to_path_buf().into();
	Some((temp, path))
}

#[test]
fn branch_switch_only_restores_changed_lfs_pointers() {
	let Some((temp, repo)) = fixture() else {
		return;
	};
	let root = temp.path();
	let changed = root.join("asset [1].bin");
	let skipped = root.join("asset 1.bin");
	fs::write(
		root.join(".gitattributes"),
		"*.bin filter=lfs -text\n",
	)
	.unwrap();
	fs::write(&changed, b"first\0version").unwrap();
	fs::write(&skipped, b"unchanged\0asset").unwrap();
	git(root, &["add", "."]);
	git(root, &["commit", "-m", "initial"]);
	git(root, &["branch", "dev"]);
	fs::write(&changed, b"second\0version").unwrap();
	git(root, &["commit", "-am", "change one asset"]);

	// A clean pointer deliberately left unexpanded on both branches.
	let pointer = git(root, &["show", ":asset 1.bin"]);
	fs::remove_file(&skipped).unwrap();
	git(
		root,
		&[
			"-c",
			"filter.lfs.process=git-lfs filter-process --skip",
			"checkout",
			"HEAD",
			"--",
			"asset 1.bin",
		],
	);
	assert_eq!(fs::read(&skipped).unwrap(), pointer);
	assert!(git(root, &["status", "--porcelain"]).is_empty());
	checkout_branch(&repo, "dev").unwrap();
	assert_eq!(fs::read(&changed).unwrap(), b"first\0version");
	assert_eq!(fs::read(&skipped).unwrap(), pointer);
	assert!(git(root, &["status", "--porcelain"]).is_empty());

	checkout_branch(&repo, "main").unwrap();
	assert_eq!(fs::read(&changed).unwrap(), b"second\0version");
	assert_eq!(fs::read(&skipped).unwrap(), pointer);
}

#[test]
fn nested_untracked_attributes_stage_pointers_and_preserve_literal_paths(
) {
	let Some((temp, repo)) = fixture() else {
		return;
	};
	let root = temp.path();
	fs::create_dir(root.join("assets [1]")).unwrap();
	fs::create_dir(root.join("assets 1")).unwrap();
	fs::write(
		root.join("assets [1]/.gitattributes"),
		"*.bin filter=lfs diff=lfs merge=lfs -text\n",
	)
	.unwrap();
	let name = "assets [1]/data.bin";
	fs::write(root.join(name), b"asset\0one").unwrap();
	fs::write(root.join("assets 1/unrelated.txt"), "keep").unwrap();
	stage_add_all(
		&repo,
		"assets [1]",
		Some(ShowUntrackedFilesConfig::All),
	)
	.unwrap();
	assert!(git(root, &["show", &format!(":{name}")]).starts_with(
		b"version https://git-lfs.github.com/spec/v1\n"
	));
	assert_eq!(git(root, &["ls-files", "--", "assets 1"]), b"");
	// Unstage in an unborn repository must leave both working files intact.
	reset_stage(&repo, "assets [1]").unwrap();
	assert_eq!(git(root, &["ls-files"]), b"");
	assert_eq!(fs::read(root.join(name)).unwrap(), b"asset\0one");
}

#[test]
fn discard_restores_index_content_in_unborn_repo() {
	check_discard_index_content(true);
}

#[test]
fn discard_restores_index_content_after_staging() {
	check_discard_index_content(false);
}

fn check_discard_index_content(unborn: bool) {
	let Some((temp, repo)) = fixture() else {
		return;
	};
	let root = temp.path();
	if !unborn {
		git(root, &["commit", "--allow-empty", "-m", "initial"]);
	}
	fs::write(
		root.join(".gitattributes"),
		"*.bin filter=lfs -text\n",
	)
	.unwrap();
	let name = "asset [1].bin";
	fs::write(root.join(name), b"first\0version").unwrap();
	stage_add_all(&repo, "*", None).unwrap();
	let pointer = git(root, &["show", &format!(":{name}")]);
	fs::write(root.join(name), &pointer).unwrap();
	asyncgit::sync::lfs::restore_local(&repo, None).unwrap();
	assert_eq!(fs::read(root.join(name)).unwrap(), b"first\0version");
	fs::write(root.join(name), b"unstaged\0version").unwrap();
	reset_workdir(&repo, name).unwrap();
	assert_eq!(fs::read(root.join(name)).unwrap(), b"first\0version");
	git(root, &["commit", "-m", "first"]);
	fs::write(root.join(name), b"staged\0version").unwrap();
	stage_add_file(&repo, Path::new(name)).unwrap();
	fs::write(root.join(name), b"unstaged\0version").unwrap();
	fs::write(root.join("asset 1.bin"), b"unrelated\0version")
		.unwrap();
	reset_workdir(&repo, name).unwrap();
	assert_eq!(
		fs::read(root.join(name)).unwrap(),
		b"staged\0version"
	);
	assert_eq!(
		fs::read(root.join("asset 1.bin")).unwrap(),
		b"unrelated\0version"
	);
	let (staged, workdir) = get_status_split(&repo, None).unwrap();
	assert_eq!(staged.len(), 1);
	assert_eq!(workdir.len(), 1);
	assert_eq!(workdir[0].path, "asset 1.bin");
}

#[test]
fn line_statistics_exclude_lfs_content_and_include_normal_text() {
	let Some((temp, repo)) = fixture() else {
		return;
	};
	let root = temp.path();
	fs::write(
		root.join(".gitattributes"),
		"*.bin filter=lfs -text\n",
	)
	.unwrap();
	fs::write(root.join("asset.bin"), "first\n").unwrap();
	fs::write(root.join("notes.txt"), "first\n").unwrap();
	stage_add_all(&repo, "*", None).unwrap();
	git(root, &["commit", "-m", "initial"]);
	fs::write(root.join("asset.bin"), "many\nnew\nlines\n").unwrap();
	fs::write(root.join("notes.txt"), "first\nsecond\n").unwrap();
	assert_eq!(get_unstaged_line_stats(&repo, None).unwrap(), (1, 0));
	stage_add_all(&repo, "*", None).unwrap();
	assert_eq!(get_staged_line_stats(&repo, None).unwrap(), (1, 0));
	assert_eq!(get_unstaged_line_stats(&repo, None).unwrap(), (0, 0));
}

#[test]
fn discard_all_restores_changed_paths_without_touching_unchanged_pointers(
) {
	let Some((temp, repo)) = fixture() else {
		return;
	};
	let root = temp.path();
	let asset = "asset [1].bin";
	let pending = "pending.bin";
	fs::write(
		root.join(".gitattributes"),
		"*.bin filter=lfs -text\n",
	)
	.unwrap();
	fs::write(root.join(".gitignore"), "ignored/\n").unwrap();
	fs::write(root.join(asset), b"committed\0asset").unwrap();
	fs::write(root.join(pending), b"unchanged\0asset").unwrap();
	fs::write(root.join("notes.txt"), "keep tracked").unwrap();
	stage_add_all(&repo, "*", None).unwrap();
	git(root, &["commit", "-m", "initial"]);

	// A clean, already skipped LFS file must remain a pointer even when
	// the object is in the cache.
	fs::remove_file(root.join(pending)).unwrap();
	git(
		root,
		&[
			"-c",
			"filter.lfs.process=git-lfs filter-process --skip",
			"checkout",
			"HEAD",
			"--",
			pending,
		],
	);
	let pending_pointer = git(root, &["show", ":pending.bin"]);
	assert_eq!(
		fs::read(root.join(pending)).unwrap(),
		pending_pointer
	);
	assert!(git(root, &["status", "--porcelain"]).is_empty());

	fs::write(root.join(asset), b"staged\0asset").unwrap();
	stage_add_file(&repo, Path::new(asset)).unwrap();
	let staged = git(root, &["diff", "--cached", "--binary"]);
	fs::write(root.join(asset), b"unstaged\0asset").unwrap();
	fs::remove_file(root.join("notes.txt")).unwrap();
	fs::create_dir(root.join("temp [1]")).unwrap();
	fs::write(root.join("temp [1]/crash.log"), "remove untracked")
		.unwrap();
	fs::write(root.join(".gitignore"), "ignored/\nlocal-only/\n")
		.unwrap();
	fs::create_dir(root.join("local-only")).unwrap();
	fs::write(
		root.join("local-only/keep.txt"),
		"ignored before reset",
	)
	.unwrap();
	fs::create_dir(root.join("ignored")).unwrap();
	fs::write(root.join("ignored/keep.txt"), "keep ignored").unwrap();

	reset_workdir(&repo, "*").unwrap();
	assert_eq!(fs::read(root.join(asset)).unwrap(), b"staged\0asset");
	assert_eq!(
		fs::read(root.join(pending)).unwrap(),
		pending_pointer
	);
	assert_eq!(
		fs::read(root.join("notes.txt")).unwrap(),
		b"keep tracked"
	);
	assert_eq!(git(root, &["diff", "--cached", "--binary"]), staged);
	assert!(!root.join("temp [1]").exists());
	assert!(root.join("ignored/keep.txt").exists());
	assert_eq!(
		fs::read(root.join(".gitignore")).unwrap(),
		b"ignored/\n"
	);
	assert!(root.join("local-only/keep.txt").exists());
}

#[test]
fn discard_directory_only_restores_changed_files_in_literal_scope() {
	let Some((temp, repo)) = fixture() else {
		return;
	};
	let root = temp.path();
	let selected = root.join("assets [1]");
	let other = root.join("assets 1");
	fs::create_dir(&selected).unwrap();
	fs::create_dir(&other).unwrap();
	fs::write(
		root.join(".gitattributes"),
		"*.bin filter=lfs -text\n",
	)
	.unwrap();
	fs::write(selected.join(".gitignore"), "ignored/\n").unwrap();
	fs::write(selected.join("skipped.bin"), b"cached\0asset")
		.unwrap();
	fs::write(selected.join("changed.bin"), b"original\0asset")
		.unwrap();
	fs::write(other.join("notes.txt"), "original").unwrap();
	git(root, &["add", "."]);
	git(root, &["commit", "-m", "initial"]);

	let pointer = git(root, &["show", ":assets [1]/skipped.bin"]);
	fs::remove_file(selected.join("skipped.bin")).unwrap();
	git(
		root,
		&[
			"-c",
			"filter.lfs.process=git-lfs filter-process --skip",
			"--literal-pathspecs",
			"checkout",
			"HEAD",
			"--",
			"assets [1]/skipped.bin",
		],
	);
	assert_eq!(
		fs::read(selected.join("skipped.bin")).unwrap(),
		pointer
	);
	assert!(git(root, &["status", "--porcelain"]).is_empty());
	fs::write(selected.join("changed.bin"), b"staged\0asset")
		.unwrap();
	stage_add_file(&repo, Path::new("assets [1]/changed.bin"))
		.unwrap();
	let staged = git(root, &["diff", "--cached", "--binary"]);
	fs::write(selected.join("changed.bin"), b"local\0asset").unwrap();
	fs::write(selected.join(".gitignore"), "private.txt\n").unwrap();
	fs::write(selected.join("private.txt"), "ignored locally")
		.unwrap();
	fs::write(selected.join("temp.txt"), "discard").unwrap();
	fs::write(other.join("notes.txt"), "local edits").unwrap();
	fs::write(other.join("temp.txt"), "keep").unwrap();

	reset_workdir(&repo, "assets [1]").unwrap();
	assert_eq!(
		fs::read(selected.join("skipped.bin")).unwrap(),
		pointer
	);
	assert_eq!(
		fs::read(selected.join("changed.bin")).unwrap(),
		b"staged\0asset"
	);
	assert_eq!(git(root, &["diff", "--cached", "--binary"]), staged);
	assert_eq!(
		fs::read(selected.join(".gitignore")).unwrap(),
		b"ignored/\n"
	);
	assert_eq!(
		fs::read(selected.join("private.txt")).unwrap(),
		b"ignored locally"
	);
	assert!(!selected.join("temp.txt").exists());
	assert_eq!(
		fs::read(other.join("notes.txt")).unwrap(),
		b"local edits"
	);
	assert!(other.join("temp.txt").exists());
}

#[test]
fn discard_untracked_file_only_cleans_the_literal_selection() {
	let Some((temp, repo)) = fixture() else {
		return;
	};
	let root = temp.path();
	fs::write(
		root.join(".gitattributes"),
		"*.bin filter=lfs -text\n",
	)
	.unwrap();
	fs::write(root.join("asset [1].bin"), "discard").unwrap();
	fs::write(root.join("asset 1.bin"), "keep").unwrap();
	reset_workdir(&repo, "asset [1].bin").unwrap();
	assert!(!root.join("asset [1].bin").exists());
	assert_eq!(fs::read(root.join("asset 1.bin")).unwrap(), b"keep");
}

#[test]
fn discard_preserves_ignored_files_in_the_way_of_tracked_paths() {
	let Some((temp, repo)) = fixture() else {
		return;
	};
	let root = temp.path();
	fs::write(
		root.join(".gitattributes"),
		"*.bin filter=lfs -text\n",
	)
	.unwrap();
	fs::write(root.join(".gitignore"), "ignored.log\n").unwrap();
	fs::write(root.join("asset.bin"), b"tracked\0asset").unwrap();
	stage_add_all(&repo, "*", None).unwrap();
	git(root, &["commit", "-m", "initial"]);

	fs::remove_file(root.join("asset.bin")).unwrap();
	fs::create_dir(root.join("asset.bin")).unwrap();
	fs::write(root.join("asset.bin/ignored.log"), "local content")
		.unwrap();
	for path in ["asset.bin", "*"] {
		let error =
			reset_workdir(&repo, path).unwrap_err().to_string();
		assert!(
			error.contains("stopped to protect files"),
			"{error}"
		);
		assert_eq!(
			fs::read(root.join("asset.bin/ignored.log")).unwrap(),
			b"local content"
		);
	}
	assert!(git(root, &["diff", "--cached"]).is_empty());
}

#[test]
fn discard_all_with_missing_object_cleans_untracked_and_keeps_pointer(
) {
	check_discard_with_missing_object(true);
}

#[test]
fn discard_with_missing_object_leaves_pointer_without_fetching() {
	check_discard_with_missing_object(false);
}

fn check_discard_with_missing_object(all: bool) {
	let Some((temp, repo)) = fixture() else {
		return;
	};
	let root = temp.path();
	fs::write(
		root.join(".gitattributes"),
		"*.bin filter=lfs -text\n",
	)
	.unwrap();
	fs::write(root.join("asset.bin"), b"first\0version").unwrap();
	stage_add_all(&repo, "*", None).unwrap();
	git(root, &["commit", "-m", "initial"]);
	let pointer = git(root, &["show", ":asset.bin"]);
	let oid =
		asyncgit::sync::lfs::parse_pointer(&pointer).unwrap().oid;
	let object = root
		.join(".git/lfs/objects")
		.join(&oid[..2])
		.join(&oid[2..4])
		.join(&oid);
	fs::remove_file(object).unwrap();
	// Any attempted smudge download would fail with a Git command error.
	git(
		root,
		&["config", "lfs.url", "file:///gitui-missing-lfs-remote"],
	);
	fs::write(root.join("asset.bin"), b"unstaged\0version").unwrap();
	fs::write(root.join("untracked.log"), "new").unwrap();
	let path = if all { "*" } else { "asset.bin" };
	let error = reset_workdir(&repo, path).unwrap_err();
	assert_eq!(root.join("untracked.log").exists(), !all);
	assert!(error.to_string().contains("still pointers"), "{error}");
	assert_eq!(fs::read(root.join("asset.bin")).unwrap(), pointer);
}
