mod key_config;
mod key_list;
mod symbols;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
pub use key_config::{KeyConfig, SharedKeyConfig};
pub use key_list::{
	key_match, key_match_punctuation, GituiKeyEvent,
};

/// Returns `true` when `key` is a control/navigation key rather than a plain
/// printable character that should be typed into an active text input.
/// Used by filterable search popups so Vim navigation bindings (`j`/`k`/`g`/`G`)
/// do not hijack typing.
pub const fn is_non_text_key(key: &KeyEvent) -> bool {
	!matches!(key.code, KeyCode::Char(_))
		|| key.modifiers.intersects(
			KeyModifiers::CONTROL.union(KeyModifiers::ALT),
		)
}
