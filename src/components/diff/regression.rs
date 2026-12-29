use super::*;
use asyncgit::{
	sync::{self, RepoPath},
	DiffLine,
};
use ratatui::{backend::TestBackend, Terminal};
use std::path::Path;

fn draw(
	diff: &DiffComponent,
	width: u16,
) -> Result<Terminal<TestBackend>> {
	let mut t = Terminal::new(TestBackend::new(width, 10))?;
	t.draw(|f| diff.draw(f, f.area()).expect("draw"))?;
	Ok(t)
}
fn component(env: &Environment) -> DiffComponent {
	let mut diff = DiffComponent::new(env, false);
	let mut file = super::tests::sample_file_diff();
	file.hunks[0].lines.push(DiffLine {
		content: "extra".into(),
		line_type: DiffLineType::Add,
		position: DiffLinePosition {
			old_lineno: None,
			new_lineno: Some(3),
		},
	});
	file.lines += 1;
	diff.update(
		"sample.rs".into(),
		false,
		Arc::new(file),
		DiffType::WorkDir,
	);
	diff.focus(true);
	diff
}
fn press_stage(diff: &mut DiffComponent) -> Result<PairedEdit> {
	diff.event(&Event::Key(crossterm::event::KeyEvent::new(
		KeyCode::Char('s'),
		KeyModifiers::empty(),
	)))?;
	let Some(InternalEvent::RepoOperation(RepoOperation::Patch(
		_,
		PatchEdit::StageLines(edit),
	))) = diff.queue.pop()
	else {
		anyhow::bail!("missing paired stage");
	};
	Ok(edit)
}

#[test]
fn crossing_threshold_preserves_visible_source_and_edit() -> Result<()>
{
	let mut diff = component(&Environment::test_env());
	draw(&diff, 100)?;
	diff.goto_line(3);
	for w in [99, 100, 99] {
		let terminal = draw(&diff, w)?;
		let y = if w == 99 { 5 } else { 4 };
		let selected = diff.theme.with(|t| t.selection_bg());
		assert_eq!(terminal.backend().buffer()[(10, y)].bg, selected);
		assert_ne!(
			terminal.backend().buffer()[(10, y - 1)].bg,
			selected
		);
		assert_eq!(diff.copy_text(), ["extra"]);
		let edit = press_stage(&mut diff)?;
		assert_eq!(
			edit.rows
				.iter()
				.filter(|r| r.1)
				.map(|r| r.0.new_lineno)
				.collect::<Vec<_>>(),
			[Some(3)]
		);
	}
	Ok(())
}
#[test]
fn manual_toggle_and_resize_keep_ranges_and_single_side() -> Result<()>
{
	let mut diff = component(&Environment::test_env());
	draw(&diff, 120)?;
	diff.goto_line(2);
	diff.modify_selection(Direction::Down);
	let positions = diff.selected_lines();
	diff.toggle_diff_mode();
	assert_eq!(diff.selected_lines(), positions);
	assert_eq!(diff.projected(false).get_end(), 4);
	diff.update_selection(2);
	diff.toggle_diff_mode();
	draw(&diff, 120)?;
	let model = diff.model.as_ref().expect("model");
	assert_eq!(diff.selected_cells(model, 2, true), (true, false));
	assert_eq!(diff.selected_lines().len(), 1);
	assert_eq!(diff.copy_text(), ["let b = 2;"]);
	Ok(())
}

#[test]
fn mouse_and_search_copy_the_matching_side_and_keep_hits(
) -> Result<()> {
	let mut diff = component(&Environment::test_env());
	draw(&diff, 120)?;
	for (x, text) in [(10, "let b = 2;"), (90, "let b = 3;")] {
		let Event::Mouse(mouse) = crate::ui::mouse_event(
			crossterm::event::MouseEventKind::Down(
				crossterm::event::MouseButton::Left,
			),
			x,
			3,
		) else {
			unreachable!()
		};
		diff.click(Rect::new(0, 0, 120, 10), mouse);
		assert_eq!(diff.copy_text(), [text]);
		assert_eq!(diff.selected_lines().len(), 2);
	}
	diff.start_search();
	let Some(InternalEvent::OpenDiffSearch(model)) = diff.queue.pop()
	else {
		anyhow::bail!("missing search model")
	};
	assert!(model
		.unified
		.iter()
		.all(|r| !r.plain.contains("2; let b")));
	diff.content_search_selected("let b", 2, &[2, 3]);
	assert_eq!(diff.copy_text(), ["let b = 2;"]);
	draw(&diff, 99)?;
	diff.move_search_match(true);
	assert_eq!(diff.copy_text(), ["let b = 3;"]);
	draw(&diff, 120)?;
	diff.move_search_match(false);
	assert_eq!(diff.copy_text(), ["let b = 2;"]);
	Ok(())
}

#[test]
fn staged_bytes_follow_the_selected_noncontiguous_pair() -> Result<()>
{
	let (dir, repo) = git2_testing::repo_init();
	let path = RepoPath::from(dir.path().to_path_buf());
	let file = dir.path().join("p.txt");
	std::fs::write(&file, "A\nB\n")?;
	sync::stage_add_file(&path, Path::new("p.txt"))?;
	sync::commit(&path, "old")?;
	std::fs::write(&file, "a\nb\n")?;
	let env = Environment::test_env();
	let mut c = DiffComponent::new(&env, false);
	let data = sync::diff::get_diff(
		&path,
		"p.txt",
		false,
		Some(env.options.borrow().diff_options()),
	)?;
	c.update(
		"p.txt".into(),
		false,
		Arc::new(data),
		DiffType::WorkDir,
	);
	c.focus(true);
	draw(&c, 120)?;
	c.goto_line(1);
	let t = draw(&c, 99)?;
	let bg = c.theme.with(|theme| theme.selection_bg());
	assert_eq!(t.backend().buffer()[(6, 2)].bg, bg);
	assert_ne!(t.backend().buffer()[(6, 3)].bg, bg);
	assert_eq!(t.backend().buffer()[(6, 4)].bg, bg);
	press_stage(&mut c)?.stage(&path, "p.txt")?;
	let mut index = repo.index()?;
	index.read(true)?;
	let id = index.get_path(Path::new("p.txt"), 0).expect("index").id;
	assert_eq!(repo.find_blob(id)?.content(), b"a\nB\n");
	assert_eq!(std::fs::read(file)?, b"a\nb\n");
	Ok(())
}

#[test]
fn smart_alignment_skips_leading_insertion_and_preserves_edit_order(
) -> Result<()> {
	let (dir, repo) = git2_testing::repo_init();
	let path = RepoPath::from(dir.path().to_path_buf());
	let file = dir.path().join("p.txt");
	std::fs::write(&file, "speed = 1\nheight = 2\n")?;
	sync::stage_add_file(&path, Path::new("p.txt"))?;
	sync::commit(&path, "old")?;
	std::fs::write(&file, "new header\nspeed = 5\nheight = 8\n")?;
	let env = Environment::test_env();
	let mut c = DiffComponent::new(&env, false);
	let data = sync::diff::get_diff(
		&path,
		"p.txt",
		false,
		Some(env.options.borrow().diff_options()),
	)?;
	c.update(
		"p.txt".into(),
		false,
		Arc::new(data),
		DiffType::WorkDir,
	);
	c.focus(true);
	draw(&c, 120)?;
	c.goto_line(2);
	let edit = press_stage(&mut c)?;
	assert_eq!(edit.rows[0].0.old_lineno, None);
	assert_eq!(
		edit.rows[1],
		(
			DiffLinePosition {
				old_lineno: Some(1),
				new_lineno: Some(2)
			},
			true
		)
	);
	edit.stage(&path, "p.txt")?;
	let mut index = repo.index()?;
	index.read(true)?;
	let id = index.get_path(Path::new("p.txt"), 0).expect("index").id;
	assert_eq!(
		repo.find_blob(id)?.content(),
		b"speed = 5\nheight = 2\n"
	);
	Ok(())
}

#[test]
fn edit_requires_visible_current_revision() -> Result<()> {
	let mut c = component(&Environment::test_env());
	let stage = Event::Key(crossterm::event::KeyEvent::new(
		KeyCode::Char('s'),
		KeyModifiers::empty(),
	));
	c.goto_line(2);
	c.event(&stage)?;
	assert!(c.queue.pop().is_none());
	draw(&c, 120)?;
	press_stage(&mut c)?;
	let mut other = super::tests::sample_file_diff();
	other.hunks[0].lines[3].content = "different".into();
	c.update(
		"sample.rs".into(),
		false,
		Arc::new(other),
		DiffType::WorkDir,
	);
	draw(&c, 120)?;
	c.event(&stage)?;
	assert!(c.queue.pop().is_none());
	c.goto_line(2);
	press_stage(&mut c)?;
	Ok(())
}
