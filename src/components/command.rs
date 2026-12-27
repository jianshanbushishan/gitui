use crate::strings::order;
use ratatui::{style::Style, text::Span};

/// Structured command descriptor rendered in the command bar, top bar, and Help.
#[derive(Clone, PartialEq, PartialOrd, Ord, Eq)]
pub struct CommandText {
	/// Formatted display string (`"<label> [<key>]"`).
	pub name: String,
	/// Byte boundary separating the action label from its trailing `[key]` badge
	/// (`None` when the command has no separate key badge).
	key_split: Option<usize>,
	/// Detailed description shown in Help.
	pub desc: &'static str,
	/// Semantic group header in Help.
	pub group: &'static str,
	/// When true, omitted from Help reference.
	pub hide_help: bool,
}

impl CommandText {
	/// Construct a command from a preformatted string, detecting a trailing `[...]`
	/// badge if present. Prefer [`Self::with_key`] for structured labels.
	pub fn new(
		name: String,
		desc: &'static str,
		group: &'static str,
	) -> Self {
		let key_split = detect_key_split(&name);
		Self {
			name,
			key_split,
			desc,
			group,
			hide_help: false,
		}
	}

	/// Construct a command with an explicit label and key hint so rendering never
	/// has to reverse-parse brackets out of formatted text.
	pub fn with_key(
		label: &str,
		key_hint: &str,
		desc: &'static str,
		group: &'static str,
	) -> Self {
		let mut name =
			String::with_capacity(label.len() + key_hint.len() + 3);
		name.push_str(label);
		if !label.is_empty() {
			name.push(' ');
		}
		let key_split = name.len();
		name.push('[');
		name.push_str(key_hint);
		name.push(']');
		Self {
			name,
			key_split: Some(key_split),
			desc,
			group,
			hide_help: false,
		}
	}

	/// Split into `(label, Some("[key]"))` when a key badge is present.
	pub fn split_label_key(&self) -> (&str, Option<&str>) {
		if let Some(idx) = self.key_split {
			if idx <= self.name.len() && self.name.is_char_boundary(idx)
			{
				let (label, key_part) = self.name.split_at(idx);
				return (label, Some(key_part));
			}
		}
		(self.name.as_str(), None)
	}

	/// Append styled spans for this command into `out`.
	pub fn push_styled_spans(
		&self,
		out: &mut Vec<Span<'static>>,
		label_style: Style,
		key_style: Style,
	) {
		match self.split_label_key() {
			(label, Some(key_part)) => {
				if !label.is_empty() {
					out.push(Span::styled(
						label.to_owned(),
						label_style,
					));
				}
				out.push(Span::styled(
					key_part.to_owned(),
					key_style,
				));
			}
			(full, None) => {
				out.push(Span::styled(full.to_owned(), label_style));
			}
		}
	}

	///
	pub const fn hide_help(self) -> Self {
		let mut tmp = self;
		tmp.hide_help = true;
		tmp
	}
}

/// Format an ad-hoc `"label [key]"` string (such as `"more [.]"`) into styled
/// spans using the same split logic as [`CommandText`].
pub fn format_command_spans(
	label: &str,
	key_hint: &str,
	label_style: Style,
	key_style: Style,
) -> Vec<Span<'static>> {
	let mut spans = Vec::with_capacity(2);
	if !label.is_empty() {
		spans.push(Span::styled(format!("{label} "), label_style));
	}
	spans.push(Span::styled(format!("[{key_hint}]"), key_style));
	spans
}

fn detect_key_split(text: &str) -> Option<usize> {
	if !text.ends_with(']') {
		return None;
	}
	// Walk backwards tracking bracket depth so hints like `[[ / ]]` don't
	// split on an inner bracket.
	let mut depth = 0_usize;
	for (idx, ch) in text.char_indices().rev() {
		match ch {
			']' => depth += 1,
			'[' => {
				depth = depth.saturating_sub(1);
				if depth == 0 {
					return Some(idx);
				}
			}
			_ => {}
		}
	}
	None
}

///
pub struct CommandInfo {
	///
	pub text: CommandText,
	/// available but not active in the context
	pub enabled: bool,
	/// will show up in the quick bar
	pub quick_bar: bool,

	/// available in current app state
	pub available: bool,
	/// used to order commands in quickbar
	pub order: i8,
}

impl CommandInfo {
	///
	pub const fn new(
		text: CommandText,
		enabled: bool,
		available: bool,
	) -> Self {
		Self {
			text,
			enabled,
			quick_bar: true,
			available,
			order: order::AVERAGE,
		}
	}

	///
	pub const fn order(self, order: i8) -> Self {
		let mut res = self;
		res.order = order;
		res
	}

	///
	pub const fn hidden(self) -> Self {
		let mut res = self;
		res.quick_bar = false;
		res
	}

	///
	pub const fn show_in_quickbar(&self) -> bool {
		self.quick_bar && self.available && self.enabled
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn with_key_splits_cleanly_including_brackets_in_hint() {
		let cmd = CommandText::with_key(
			"Files",
			"[ / ]",
			"switch files",
			"-- Diff --",
		);
		assert_eq!(cmd.name, "Files [[ / ]]");
		assert_eq!(cmd.split_label_key(), ("Files ", Some("[[ / ]]")));
	}

	#[test]
	fn new_detects_nested_brackets() {
		let cmd = CommandText::new(
			"Commit [c]".to_owned(),
			"commit",
			"-- General --",
		);
		assert_eq!(cmd.split_label_key(), ("Commit ", Some("[c]")));
	}
}
