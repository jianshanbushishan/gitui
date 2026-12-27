use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Trim characters from the **left** of `s` until its terminal display width
/// fits within `max_width` columns (grapheme- and CJK-width safe).
pub fn trim_length_left(s: &str, max_width: usize) -> &str {
	let total = s.width();
	if total <= max_width {
		return s;
	}
	let mut excess = total - max_width;
	let mut byte_start = 0;
	for g in UnicodeSegmentation::graphemes(s, true) {
		let w = g.width();
		byte_start += g.len();
		if w >= excess {
			break;
		}
		excess -= w;
	}
	&s[byte_start..]
}

pub fn tabs_to_spaces(input: String) -> String {
	if input.contains('\t') {
		input.replace('\t', "  ")
	} else {
		input
	}
}

/// Return a slice starting at display-column `offset` (grapheme-safe).
pub fn trim_offset(src: &str, mut offset: usize) -> &str {
	if offset == 0 {
		return src;
	}
	let mut start = 0;
	for c in UnicodeSegmentation::graphemes(src, true) {
		let w = c.width();
		if w <= offset {
			offset -= w;
			start += c.len();
		} else {
			break;
		}
	}
	&src[start..]
}

#[cfg(test)]
mod test {
	use pretty_assertions::assert_eq;
	use unicode_width::UnicodeWidthStr;

	use crate::string_utils::trim_length_left;

	#[test]
	fn test_trim() {
		assert_eq!(trim_length_left("👍foo", 3), "foo");
		assert_eq!(trim_length_left("👍foo", 4), "foo");
		assert_eq!(trim_length_left("👍foo", 5), "👍foo");
		let cjk = "中文路径/示例.rs";
		let trimmed = trim_length_left(cjk, 8);
		assert!(trimmed.width() <= 8);
		assert_eq!(trimmed, "/示例.rs");
	}
}
