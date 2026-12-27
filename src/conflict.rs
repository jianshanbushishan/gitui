//! Pure Git merge/rebase conflict parser and atomic resolver.
//!
//! Recognizes standard 2-way conflict markers (`<<<<<<<`, `=======`,
//! `>>>>>>>`) as well as `merge.conflictStyle = diff3` / `zdiff3`
//! (`|||||||` base sections), while preserving original LF vs CRLF line
//! endings and trailing newline presence.

use anyhow::{Context, Result};
use std::{io::Write, path::Path};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictChoice {
	Ours,
	Theirs,
	Both,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConflictBlock {
	/// 1-based line number of the `<<<<<<<` marker.
	pub start_line: usize,
	/// 1-based line number of the `=======` marker.
	pub sep_line: usize,
	/// 1-based line number of the `>>>>>>>` marker.
	pub end_line: usize,
	/// Header label after `<<<<<<<` (e.g. `HEAD`).
	pub ours_label: String,
	/// Header label after `>>>>>>>` (e.g. `feature/foo`).
	pub theirs_label: String,
	/// Lines inside the `ours` section (without trailing `\r`/`\n`).
	pub ours_lines: Vec<String>,
	/// Optional `diff3`/`zdiff3` base section lines between `|||||||` and `=======`.
	pub base_lines: Option<Vec<String>>,
	/// Lines inside the `theirs` section (without trailing `\r`/`\n`).
	pub theirs_lines: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ParsePhase {
	Ours,
	Base,
	Theirs,
}

/// Split `content` into logical lines (without line endings) and detect
/// whether the file uses CRLF and ends with a newline.
fn split_lines_preserving_style(
	content: &str,
) -> (Vec<&str>, &'static str, bool) {
	let eol = if content.contains("\r\n") {
		"\r\n"
	} else {
		"\n"
	};
	let trailing_newline = content.ends_with('\n');
	let lines: Vec<&str> = content
		.split('\n')
		.map(|l| l.strip_suffix('\r').unwrap_or(l))
		.collect();
	// `"".split('\n')` yields `[""]`; if trailing_newline is true, drop the
	// phantom empty element after the final `\n`.
	let lines = if content.is_empty() {
		Vec::new()
	} else if trailing_newline && lines.last() == Some(&"") {
		lines[..lines.len() - 1].to_vec()
	} else {
		lines
	};
	(lines, eol, trailing_newline)
}

fn is_marker(line: &str, prefix: &str) -> bool {
	if !line.starts_with(prefix) {
		return false;
	}
	let rest = &line[prefix.len()..];
	rest.is_empty() || rest.starts_with(' ') || rest.starts_with('\t')
}

/// Detect any remaining Git conflict marker line — including unclosed,
/// nested, or custom `conflict-marker-size > 7` markers — so files with
/// residual markers are never falsely reported as resolved and staged.
pub fn has_unresolved_markers(content: &str) -> bool {
	for raw in content.lines() {
		let line = raw.strip_suffix('\r').unwrap_or(raw);
		let bytes = line.as_bytes();
		if bytes.len() < 7 {
			continue;
		}
		let first = bytes[0];
		if !matches!(first, b'<' | b'=' | b'>' | b'|') {
			continue;
		}
		let run = bytes.iter().take_while(|&&b| b == first).count();
		if run < 7 {
			continue;
		}
		let rest = &line[run..];
		if first == b'=' {
			if rest.is_empty() {
				return true;
			}
		} else if rest.is_empty()
			|| rest.starts_with(' ')
			|| rest.starts_with('\t')
		{
			return true;
		}
	}
	false
}

/// Parse all well-formed Git conflict blocks from `content`.
pub fn parse_conflicts(content: &str) -> Vec<ConflictBlock> {
	let (lines, _, _) = split_lines_preserving_style(content);
	let mut blocks = Vec::new();

	let mut i = 0;
	while i < lines.len() {
		if !is_marker(lines[i], "<<<<<<<") {
			i += 1;
			continue;
		}
		let start_idx = i;
		let ours_label =
			lines[i].strip_prefix("<<<<<<<").unwrap_or("").trim().to_owned();
		let mut phase = ParsePhase::Ours;
		let mut sep_idx: Option<usize> = None;
		let mut end_idx: Option<usize> = None;
		let mut ours_lines = Vec::new();
		let mut base_lines: Option<Vec<String>> = None;
		let mut theirs_lines = Vec::new();
		let mut theirs_label = String::new();

		let mut j = i + 1;
		while j < lines.len() {
			let line = lines[j];
			if is_marker(line, "<<<<<<<") {
				// Nested or unclosed conflict; restart scan from this marker.
				break;
			}
			match phase {
				ParsePhase::Ours => {
					if is_marker(line, "|||||||") {
						phase = ParsePhase::Base;
						base_lines = Some(Vec::new());
					} else if line == "=======" {
						sep_idx = Some(j);
						phase = ParsePhase::Theirs;
					} else {
						ours_lines.push(line.to_owned());
					}
				}
				ParsePhase::Base => {
					if line == "=======" {
						sep_idx = Some(j);
						phase = ParsePhase::Theirs;
					} else if let Some(base) = base_lines.as_mut() {
						base.push(line.to_owned());
					}
				}
				ParsePhase::Theirs => {
					if is_marker(line, ">>>>>>>") {
						end_idx = Some(j);
						line.strip_prefix(">>>>>>>")
							.unwrap_or("")
							.trim()
							.clone_into(&mut theirs_label);
						break;
					}
					theirs_lines.push(line.to_owned());
				}
			}
			j += 1;
		}

		if let (Some(sep), Some(end)) = (sep_idx, end_idx) {
			blocks.push(ConflictBlock {
				start_line: start_idx + 1,
				sep_line: sep + 1,
				end_line: end + 1,
				ours_label,
				theirs_label,
				ours_lines,
				base_lines,
				theirs_lines,
			});
			i = end + 1;
		} else {
			i = j.max(start_idx + 1);
		}
	}

	blocks
}

fn replacement_lines(
	block: &ConflictBlock,
	choice: ConflictChoice,
) -> Vec<&str> {
	match choice {
		ConflictChoice::Ours => {
			block.ours_lines.iter().map(String::as_str).collect()
		}
		ConflictChoice::Theirs => {
			block.theirs_lines.iter().map(String::as_str).collect()
		}
		ConflictChoice::Both => block
			.ours_lines
			.iter()
			.chain(block.theirs_lines.iter())
			.map(String::as_str)
			.collect(),
	}
}

fn join_lines(
	lines: &[&str],
	eol: &str,
	trailing_newline: bool,
) -> String {
	if lines.is_empty() {
		return String::new();
	}
	let mut out = lines.join(eol);
	if trailing_newline {
		out.push_str(eol);
	}
	out
}

/// Resolve a pre-parsed conflict block without re-scanning the entire file.
pub fn resolve_conflict_block(
	content: &str,
	block: &ConflictBlock,
	choice: ConflictChoice,
) -> Option<String> {
	let (lines, eol, trailing_newline) =
		split_lines_preserving_style(content);

	let start_zero = block.start_line.saturating_sub(1);
	let end_zero = block.end_line.saturating_sub(1);
	if end_zero >= lines.len() || start_zero > end_zero {
		return None;
	}

	let replacement = replacement_lines(block, choice);
	let mut out_lines =
		Vec::with_capacity(lines.len() + replacement.len());
	out_lines.extend_from_slice(&lines[..start_zero]);
	out_lines.extend(replacement);
	out_lines.extend_from_slice(&lines[end_zero + 1..]);

	Some(join_lines(&out_lines, eol, trailing_newline))
}

/// Resolve a single conflict block by 0-based index, preserving line endings.
#[cfg(test)]
pub fn resolve_conflict(
	content: &str,
	block_idx: usize,
	choice: ConflictChoice,
) -> Option<String> {
	let blocks = parse_conflicts(content);
	let block = blocks.get(block_idx)?;
	resolve_conflict_block(content, block, choice)
}

/// Resolve every parsed conflict block in `content` using `choice`.
pub fn resolve_all_conflicts(
	content: &str,
	choice: ConflictChoice,
) -> String {
	let blocks = parse_conflicts(content);
	if blocks.is_empty() {
		return content.to_owned();
	}
	let (lines, eol, trailing_newline) =
		split_lines_preserving_style(content);
	let mut out_lines = Vec::with_capacity(lines.len());
	let mut cursor = 0;

	for block in &blocks {
		let start_zero = block.start_line.saturating_sub(1);
		let end_zero = block.end_line.saturating_sub(1);
		if start_zero >= cursor && end_zero < lines.len() {
			out_lines.extend_from_slice(&lines[cursor..start_zero]);
			out_lines.extend(replacement_lines(block, choice));
			cursor = end_zero + 1;
		}
	}
	if cursor < lines.len() {
		out_lines.extend_from_slice(&lines[cursor..]);
	}

	join_lines(&out_lines, eol, trailing_newline)
}

/// Atomically write resolved conflict contents to `path` via a sibling
/// temporary file so a crash or I/O error never truncates the working copy,
/// preserving existing file permissions (e.g. executable `+x` bit on Unix).
pub fn write_file_atomic(path: &Path, content: &str) -> Result<()> {
	let parent = path
		.parent()
		.filter(|p| !p.as_os_str().is_empty())
		.unwrap_or_else(|| Path::new("."));
	let existing_perms = std::fs::metadata(path)
		.ok()
		.map(|meta| meta.permissions());
	let mut tmp = tempfile::NamedTempFile::new_in(parent)
		.with_context(|| {
			format!("failed to create temp file in {}", parent.display())
		})?;
	tmp.write_all(content.as_bytes()).with_context(|| {
		format!("failed to write temp file for {}", path.display())
	})?;
	if let Some(perms) = existing_perms {
		let _ = tmp.as_file().set_permissions(perms);
	}
	tmp.as_file().sync_all().ok();
	tmp.persist(path).map_err(|err| {
		anyhow::anyhow!(
			"failed to persist resolved file {}: {}",
			path.display(),
			err.error
		)
	})?;
	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;

	const SAMPLE: &str = "\
header
<<<<<<< HEAD
ours line 1
ours line 2
=======
theirs line 1
>>>>>>> feature/demo
middle
<<<<<<< HEAD
a
=======
b
>>>>>>> feature/demo
footer
";

	#[test]
	fn parses_multiple_standard_conflicts() {
		let blocks = parse_conflicts(SAMPLE);
		assert_eq!(blocks.len(), 2);
		assert_eq!(blocks[0].start_line, 2);
		assert_eq!(blocks[0].sep_line, 5);
		assert_eq!(blocks[0].end_line, 7);
		assert_eq!(blocks[0].ours_label, "HEAD");
		assert_eq!(blocks[0].theirs_label, "feature/demo");
		assert_eq!(
			blocks[0].ours_lines,
			vec!["ours line 1", "ours line 2"]
		);
		assert_eq!(blocks[0].theirs_lines, vec!["theirs line 1"]);
		assert_eq!(blocks[0].base_lines, None);
		assert_eq!(blocks[1].start_line, 9);
		assert_eq!(blocks[1].end_line, 13);
	}

	#[test]
	fn parses_diff3_conflict_with_base_section() {
		let src = "\
top
<<<<<<< HEAD
ours
||||||| merged common ancestors
base
=======
theirs
>>>>>>> branch
bottom
";
		let blocks = parse_conflicts(src);
		assert_eq!(blocks.len(), 1);
		assert_eq!(blocks[0].ours_lines, vec!["ours"]);
		assert_eq!(blocks[0].base_lines, Some(vec!["base".to_owned()]));
		assert_eq!(blocks[0].theirs_lines, vec!["theirs"]);

		let resolved =
			resolve_conflict(src, 0, ConflictChoice::Theirs).unwrap();
		assert_eq!(resolved, "top\ntheirs\nbottom\n");
	}

	#[test]
	fn resolves_ours_theirs_and_both_preserving_crlf() {
		let crlf = "a\r\n<<<<<<< HEAD\r\nfoo\r\n=======\r\nbar\r\n>>>>>>> topic\r\nz\r\n";
		assert_eq!(
			resolve_conflict(crlf, 0, ConflictChoice::Ours).unwrap(),
			"a\r\nfoo\r\nz\r\n"
		);
		assert_eq!(
			resolve_conflict(crlf, 0, ConflictChoice::Theirs)
				.unwrap(),
			"a\r\nbar\r\nz\r\n"
		);
		assert_eq!(
			resolve_conflict(crlf, 0, ConflictChoice::Both).unwrap(),
			"a\r\nfoo\r\nbar\r\nz\r\n"
		);
	}

	#[test]
	fn resolves_deletion_conflict_and_all_conflicts() {
		let deletion = "\
keep
<<<<<<< HEAD
=======
added
>>>>>>> topic
end
";
		assert_eq!(
			resolve_conflict(deletion, 0, ConflictChoice::Ours)
				.unwrap(),
			"keep\nend\n"
		);
		let all_theirs =
			resolve_all_conflicts(SAMPLE, ConflictChoice::Theirs);
		assert!(parse_conflicts(&all_theirs).is_empty());
		assert_eq!(
			all_theirs,
			"header\ntheirs line 1\nmiddle\nb\nfooter\n"
		);
	}

	#[test]
	fn atomic_write_roundtrips_file_safely() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("conflict.rs");
		write_file_atomic(&path, "fn main() {}\n").unwrap();
		assert_eq!(
			std::fs::read_to_string(&path).unwrap(),
			"fn main() {}\n"
		);
	}

	#[test]
	fn detects_unclosed_nested_and_long_conflict_markers() {
		assert!(!has_unresolved_markers("fn main() { let x = 1; }\n"));
		assert!(!has_unresolved_markers("  <<<<<<< indented\n"));
		assert!(has_unresolved_markers("<<<<<<< HEAD\nunclosed\n"));
		assert!(has_unresolved_markers(
			"<<<<<<<<<< HEAD\nours\n==========\ntheirs\n>>>>>>>>>> topic\n"
		));
		assert!(has_unresolved_markers(
			"<<<<<<< outer\n<<<<<<< inner\na\n=======\nb\n>>>>>>> inner\n=======\nc\n>>>>>>> outer\n"
		));
	}
}
