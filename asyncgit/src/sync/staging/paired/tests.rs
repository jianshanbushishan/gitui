use super::*;
use crate::sync::{
	commit, diff::get_diff, stage_add_file, status_file_bytes,
	tests::repo_init,
};

const FILE: &str = "pairs.txt";
const OPS: [Operation; 3] =
	[Operation::Stage, Operation::Unstage, Operation::Discard];

#[test]
fn eof_markers_follow_their_side_without_editable_numbers(
) -> Result<()> {
	let (_dir, _root, edit) =
		setup(b"A", b"a", Operation::Stage, vec![row(1, 1, true)])?;
	let lines = &edit.diff.hunks[0].lines;
	assert_eq!(lines.len(), 5);
	for i in [2, 4] {
		assert_eq!(lines[i].line_type, lines[i - 1].line_type);
		assert_eq!(lines[i].position, DiffLinePosition::default());
	}
	Ok(())
}

#[test]
fn ignored_whitespace_in_context_stays_on_the_target_side(
) -> Result<()> {
	for op in OPS {
		let (_dir, root, mut edit) = setup(
			b"A B\nC\nD\n",
			b"A   B\nc\nd\n",
			op,
			vec![row(2, 2, true), row(3, 3, false)],
		)?;
		edit.options.ignore_whitespace = true;
		edit.options.context = 4;
		edit.diff = Arc::new(get_diff(
			&root,
			FILE,
			op == Operation::Unstage,
			Some(edit.options),
		)?);
		edit.apply(&root, FILE, op)?;
		let content = status_file_bytes(
			&root,
			Path::new(FILE),
			op != Operation::Discard,
		)?;
		if op == Operation::Stage {
			assert_eq!(content, b"A B\nc\nD\n");
		} else {
			assert_eq!(content, b"A   B\nC\nd\n");
		}
	}
	Ok(())
}

#[test]
fn autocrlf_uses_worktree_endings_for_discard_and_git_endings_for_stage(
) -> Result<()> {
	let (dir, repo) = repo_init()?;
	repo.config()?.set_bool("core.autocrlf", true)?;
	let root = RepoPath::from(dir.path().to_path_buf());
	let file = dir.path().join(FILE);
	fs::write(&file, b"A\r\nB\r\n")?;
	stage_add_file(&root, Path::new(FILE))?;
	commit(&root, "base")?;
	fs::write(&file, b"a\r\nb\r\n")?;
	let mut edit = PairedEdit {
		diff: Arc::new(get_diff(&root, FILE, false, None)?),
		options: DiffOptions::default(),
		rows: vec![row(1, 1, true), row(2, 2, false)],
	};
	edit.discard(&root, FILE)?;
	assert_eq!(fs::read(&file)?, b"A\r\nb\r\n");
	edit.diff = Arc::new(get_diff(&root, FILE, false, None)?);
	edit.rows = vec![row(2, 2, true)];
	edit.stage(&root, FILE)?;
	assert_eq!(
		status_file_bytes(&root, Path::new(FILE), true)?,
		b"A\nb\n"
	);
	Ok(())
}

#[test]
fn deleted_file_can_be_restored_or_staged_by_row() -> Result<()> {
	for op in OPS {
		let (dir, _repo) = repo_init()?;
		let root = RepoPath::from(dir.path().to_path_buf());
		let file = dir.path().join(FILE);
		fs::write(&file, b"A\nB\n")?;
		stage_add_file(&root, Path::new(FILE))?;
		commit(&root, "base")?;
		fs::remove_file(&file)?;
		if op == Operation::Unstage {
			crate::sync::stage_addremoved(&root, Path::new(FILE))?;
		}
		let edit = PairedEdit {
			diff: Arc::new(get_diff(
				&root,
				FILE,
				op == Operation::Unstage,
				None,
			)?),
			options: DiffOptions::default(),
			rows: vec![row(1, 0, true), row(2, 0, false)],
		};
		edit.apply(&root, FILE, op)?;
		match op {
			Operation::Stage => assert_eq!(
				status_file_bytes(&root, Path::new(FILE), true)?,
				b"B\n"
			),
			Operation::Discard => {
				assert_eq!(fs::read(&file)?, b"A\n")
			}
			Operation::Unstage => assert_eq!(
				status_file_bytes(&root, Path::new(FILE), true)?,
				b"A\n"
			),
		}
	}
	Ok(())
}

fn row(
	old: u32,
	new: u32,
	selected: bool,
) -> (DiffLinePosition, bool) {
	(
		DiffLinePosition {
			old_lineno: (old != 0).then_some(old),
			new_lineno: (new != 0).then_some(new),
		},
		selected,
	)
}

fn setup(
	old: &[u8],
	new: &[u8],
	op: Operation,
	rows: Vec<(DiffLinePosition, bool)>,
) -> Result<(tempfile::TempDir, RepoPath, PairedEdit)> {
	let (dir, _repo) = repo_init()?;
	let root = RepoPath::from(dir.path().to_path_buf());
	let path = dir.path().join(FILE);
	fs::write(&path, old)?;
	stage_add_file(&root, Path::new(FILE))?;
	commit(&root, "base")?;
	fs::write(&path, new)?;
	let staged = op == Operation::Unstage;
	if staged {
		stage_add_file(&root, Path::new(FILE))?;
	}
	let options = DiffOptions {
		context: 0,
		..DiffOptions::default()
	};
	let diff =
		Arc::new(get_diff(&root, FILE, staged, Some(options))?);
	Ok((
		dir,
		root,
		PairedEdit {
			diff,
			options,
			rows,
		},
	))
}

fn check(
	old: &[u8],
	new: &[u8],
	rows: &[(DiffLinePosition, bool)],
	forward: &[u8],
	backward: &[u8],
) -> Result<()> {
	for op in OPS {
		let (_dir, root, edit) = setup(old, new, op, rows.to_vec())?;
		edit.apply(&root, FILE, op)?;
		let (index, work) = match op {
			Operation::Stage => (forward, new),
			Operation::Unstage => (backward, new),
			Operation::Discard => (old, backward),
		};
		assert_eq!(
			status_file_bytes(&root, Path::new(FILE), true)?,
			index
		);
		assert_eq!(
			status_file_bytes(&root, Path::new(FILE), false)?,
			work
		);
	}
	Ok(())
}

#[test]
fn selecting_either_pair_keeps_the_other_in_place() -> Result<()> {
	check(
		b"A\nB\n",
		b"a\nb\n",
		&[row(1, 1, true), row(2, 2, false)],
		b"a\nB\n",
		b"A\nb\n",
	)?;
	check(
		b"A\nB\n",
		b"a\nb\n",
		&[row(1, 1, false), row(2, 2, true)],
		b"A\nb\n",
		b"a\nB\n",
	)
}

#[test]
fn middle_pair_keeps_tabs_crlf_non_utf8_and_unterminated_eof(
) -> Result<()> {
	check(
		b"A\r\n\tB\xff\r\nC",
		b"a\r\n\tb\xfe\r\nc",
		&[row(1, 1, false), row(2, 2, true), row(3, 3, false)],
		b"A\r\n\tb\xfe\r\nC",
		b"a\r\n\tB\xff\r\nc",
	)?;
	check(
		b"A\nB",
		b"a\nb\n",
		&[row(1, 1, false), row(2, 2, true)],
		b"A\nb\n",
		b"a\nB",
	)
}

#[test]
fn unequal_blocks_and_pure_insertions_and_deletions() -> Result<()> {
	check(
		b"A\nB\nsep\nC\nD\nsep2\nE\nend\n",
		b"x\na\nb\nsep\nc\nsep2\nend\ny\n",
		&[
			row(0, 1, true),
			row(1, 2, false),
			row(2, 3, true),
			row(4, 5, true),
			row(5, 0, false),
			row(7, 0, true),
			row(0, 8, true),
		],
		b"x\nA\nb\nsep\nc\nD\nsep2\nend\ny\n",
		b"a\nB\nsep\nC\nsep2\nE\nend\n",
	)?;
	check(
		b"A\nB\n",
		b"",
		&[row(1, 0, true), row(2, 0, true)],
		b"",
		b"A\nB\n",
	)?;
	check(
		b"",
		b"a\nb",
		&[row(0, 1, true), row(0, 2, true)],
		b"a\nb",
		b"",
	)
}

#[test]
fn stale_bytes_including_lossy_display_collisions_are_rejected(
) -> Result<()> {
	for op in OPS {
		let (dir, root, edit) =
			setup(b"A\n", b"\xfe\n", op, vec![row(1, 1, true)])?;
		fs::write(dir.path().join(FILE), b"\xff\n")?;
		if op == Operation::Unstage {
			stage_add_file(&root, Path::new(FILE))?;
		}
		assert!(edit.apply(&root, FILE, op).is_err());
		let indexed = if op == Operation::Unstage {
			b"\xff\n"
		} else {
			b"A\n"
		};
		assert_eq!(
			status_file_bytes(&root, Path::new(FILE), true)?,
			indexed
		);
		assert_eq!(fs::read(dir.path().join(FILE))?, b"\xff\n");
	}
	Ok(())
}

#[test]
fn invalid_path_options_or_row_order_cannot_write() -> Result<()> {
	let (dir, root, mut edit) = setup(
		b"A\nB\n",
		b"a\nb\n",
		Operation::Stage,
		vec![row(1, 1, true), row(2, 2, false)],
	)?;
	let other = dir.path().join("other.txt");
	fs::write(&other, b"A\nB\n")?;
	stage_add_file(&root, Path::new("other.txt"))?;
	fs::write(&other, b"a\nb\n")?;
	assert!(edit.discard(&root, "other.txt").is_err());
	assert_eq!(fs::read(other)?, b"a\nb\n");
	edit.options.context = 5;
	assert!(edit.stage(&root, FILE).is_err());
	edit.options.context = 0;
	edit.rows.reverse();
	assert!(edit.stage(&root, FILE).is_err());
	edit.rows.reverse();
	edit.rows.pop();
	assert!(edit.discard(&root, FILE).is_err());
	assert_eq!(
		status_file_bytes(&root, Path::new(FILE), true)?,
		b"A\nB\n"
	);
	assert_eq!(fs::read(dir.path().join(FILE))?, b"a\nb\n");
	Ok(())
}

#[test]
fn untracked_can_be_partially_staged_and_fully_unstaged() -> Result<()>
{
	let (dir, _repo) = repo_init()?;
	let root = RepoPath::from(dir.path().to_path_buf());
	fs::write(dir.path().join(FILE), b"a\nb")?;
	let mut edit = PairedEdit {
		diff: Arc::new(get_diff(&root, FILE, false, None)?),
		options: DiffOptions::default(),
		rows: vec![row(0, 1, false), row(0, 2, true)],
	};
	assert!(edit.discard(&root, FILE).is_err());
	edit.stage(&root, FILE)?;
	assert_eq!(
		status_file_bytes(&root, Path::new(FILE), true)?,
		b"b"
	);
	edit.diff = Arc::new(get_diff(&root, FILE, true, None)?);
	edit.rows = vec![row(0, 1, true)];
	edit.unstage(&root, FILE)?;
	assert!(repo(&root)?
		.index()?
		.get_path(Path::new(FILE), 0)
		.is_none());
	assert_eq!(fs::read(dir.path().join(FILE))?, b"a\nb");
	Ok(())
}
