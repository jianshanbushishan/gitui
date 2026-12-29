//! Release-only timing fixture. Invoke with --ignored --nocapture --test-threads=1.
use super::*;
use asyncgit::{sync::diff::Hunk, DiffLine};
use ratatui::{backend::TestBackend, Terminal};
use std::{
	hint::black_box,
	time::{Duration, Instant},
};

fn fixture(name: &str, n: usize) -> Arc<FileDiff> {
	let mut data = FileDiff::default();
	let mut source =
		include_str!("../../string_utils.rs").lines().cycle();
	let mut hunk = Hunk::default();
	for i in 1..=n {
		let num = u32::try_from(i).unwrap();
		let line = match name {
			"real.rs" => source.next().unwrap().to_owned(),
			"mixed.cpp" => format!(
				"  const auto v{i} = compute(item[{i}], 12); // cost"
			),
			"unicode.txt" => "中文👩‍💻a\u{301}日本語".repeat(4096),
			"min.json" => format!("[{}0]", "1234567,".repeat(8192)),
			"long.txt" => "abcdefghijklmnop".repeat(4096),
			"short.txt" => "abcdefghijklmnop".repeat(5),
			_ => format!("    let item_{i} = calc(input, {i}); // "),
		};
		if name == "mixed.cpp" {
			hunk.lines.push(DiffLine {
				content: line.replace("12);", "11);").into(),
				line_type: DiffLineType::Delete,
				position: DiffLinePosition {
					old_lineno: Some(num),
					new_lineno: None,
				},
			});
		}
		hunk.lines.push(DiffLine {
			content: line.into(),
			line_type: DiffLineType::Add,
			position: DiffLinePosition {
				new_lineno: Some(num),
				old_lineno: None,
			},
		});
		if name == "mixed.cpp" && i % 10 == 0 {
			data.hunks.push(std::mem::take(&mut hunk));
		}
	}
	if !hunk.lines.is_empty() {
		data.hunks.push(hunk);
	}
	data.lines = data.hunks.iter().map(|h| h.lines.len()).sum();
	Arc::new(data)
}

fn open(
	env: &Environment,
	data: &Arc<FileDiff>,
	path: &str,
) -> DiffComponent {
	let mut c = DiffComponent::new(env, false);
	c.focus(true);
	c.update(path.into(), false, Arc::clone(data), DiffType::WorkDir);
	let deadline = Instant::now() + Duration::from_secs(15);
	while c.max_line_number() == 0 {
		assert!(Instant::now() < deadline);
		std::thread::yield_now();
	}
	c
}

#[test]
#[ignore = "release comparison, emits per-sample nanoseconds"]
fn compare_diff() {
	let env = Environment::test_env();
	let mut t = Terminal::new(TestBackend::new(160, 32)).unwrap();
	let mut draw = |c: &DiffComponent| {
		t.draw(|f| c.draw(f, f.area()).unwrap()).unwrap();
		black_box(t.backend().buffer());
	};
	for (name, n) in [
		("code.rs", 4000),
		("real.rs", 200),
		("mixed.cpp", 100),
		("code.rs", 4001),
		("big.txt", 100_000),
	] {
		let data = fixture(name, n);
		for i in 0..=25 {
			let start = Instant::now();
			let c = open(&env, &data, name);
			draw(&c);
			println!(
				"SBS open-{name}-{n} {i} {}",
				start.elapsed().as_nanos()
			);
		}
	}
	for (path, offset) in [
		("short.txt", 0),
		("long.txt", 0),
		("long.txt", 60_000),
		("min.json", 60_000),
		("unicode.txt", 32_000),
		("mixed.cpp", 0),
	] {
		let data = fixture(path, 60);
		let mut c = open(&env, &data, path);
		draw(&c);
		// Let initial and adjacent visible rows finish coloring before scrolling.
		std::thread::sleep(Duration::from_millis(60));
		for _ in 0..offset {
			assert!(c
				.horizontal_scroll
				.move_right(HorizontalScrollType::Right));
		}
		for i in 0..=25 {
			let start = Instant::now();
			c.update_selection(if i % 2 == 0 { 0 } else { 30 });
			draw(&c);
			println!(
				"SBS frame-{path}-{offset} {i} {}",
				start.elapsed().as_nanos()
			);
		}
	}
	let data = fixture("big.txt", 100_000);
	let mut c = open(&env, &data, "big.txt");
	for i in 0..=25 {
		let start = Instant::now();
		for j in 0..100 {
			c.goto_line(black_box(
				(i * 100 + j) * 7919 % 100_000 + 1,
			));
			black_box(c.selection.get_end());
		}
		println!("SBS goto {i} {}", start.elapsed().as_nanos() / 100);
	}
}

#[test]
#[ignore = "release comparison, separate first viewport syntax timing"]
fn viewport_syntax() {
	let mut env = Environment::test_env();
	let (tx, rx) = crossbeam_channel::unbounded();
	env.sender_app = tx;
	let mut t = Terminal::new(TestBackend::new(160, 32)).unwrap();
	let data = fixture("code.rs", 4000);
	for i in 0..=100 {
		let c = open(&env, &data, "code.rs");
		t.draw(|f| c.draw(f, f.area()).unwrap()).unwrap();
		let start = Instant::now();
		while !c.model.as_ref().unwrap().has_color(29) {
			rx.recv_timeout(Duration::from_secs(10)).unwrap();
		}
		t.draw(|f| c.draw(f, f.area()).unwrap()).unwrap();
		println!("SBS syntax {i} {}", start.elapsed().as_nanos());
	}
}
