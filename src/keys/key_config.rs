use anyhow::Result;
use crossterm::event::{KeyCode, KeyModifiers};
use std::{fs::canonicalize, path::PathBuf, rc::Rc};

use crate::{args::get_app_config_path, strings::symbol};

use super::{
	key_list::{GituiKeyEvent, KeysList},
	symbols::KeySymbols,
};

pub type SharedKeyConfig = Rc<KeyConfig>;
const KEY_LIST_FILENAME: &str = "key_bindings.ron";
const KEY_SYMBOLS_FILENAME: &str = "key_symbols.ron";

#[derive(Default, Clone)]
pub struct KeyConfig {
	pub keys: KeysList,
	symbols: KeySymbols,
}

impl KeyConfig {
	fn get_config_file() -> Result<PathBuf> {
		let app_home = get_app_config_path()?;
		let config_file = app_home.join(KEY_LIST_FILENAME);
		canonicalize(&config_file)
			.map_or_else(|_| Ok(config_file), Ok)
	}

	fn get_symbols_file() -> Result<PathBuf> {
		let app_home = get_app_config_path()?;
		let symbols_file = app_home.join(KEY_SYMBOLS_FILENAME);
		canonicalize(&symbols_file)
			.map_or_else(|_| Ok(symbols_file), Ok)
	}

	pub fn init(
		key_bindings_path: Option<&PathBuf>,
		key_symbols_path: Option<&PathBuf>,
	) -> Result<Self> {
		let resolve = |explicit: Option<&PathBuf>,
		               default_fn: fn() -> Result<PathBuf>|
		 -> Result<PathBuf> {
			explicit.map_or_else(default_fn, |p| {
				Ok(canonicalize(p).unwrap_or_else(|_| p.clone()))
			})
		};

		let keys = KeysList::init(resolve(
			key_bindings_path,
			Self::get_config_file,
		)?);
		let symbols = KeySymbols::init(&resolve(
			key_symbols_path,
			Self::get_symbols_file,
		)?);

		Ok(Self { keys, symbols })
	}

	fn get_key_symbol(&self, k: KeyCode) -> &str {
		match k {
			KeyCode::Enter => &self.symbols.enter,
			KeyCode::Left => &self.symbols.left,
			KeyCode::Right => &self.symbols.right,
			KeyCode::Up => &self.symbols.up,
			KeyCode::Down => &self.symbols.down,
			KeyCode::Backspace => &self.symbols.backspace,
			KeyCode::Home => &self.symbols.home,
			KeyCode::End => &self.symbols.end,
			KeyCode::PageUp => &self.symbols.page_up,
			KeyCode::PageDown => &self.symbols.page_down,
			KeyCode::Tab => &self.symbols.tab,
			KeyCode::BackTab => &self.symbols.back_tab,
			KeyCode::Delete => &self.symbols.delete,
			KeyCode::Insert => &self.symbols.insert,
			KeyCode::Esc => &self.symbols.esc,
			_ => "?",
		}
	}

	pub fn get_hint(&self, ev: GituiKeyEvent) -> String {
		let mods = self.get_modifier_hint(ev.modifiers);
		match ev.code {
			KeyCode::Down
			| KeyCode::Up
			| KeyCode::Right
			| KeyCode::Left
			| KeyCode::Enter
			| KeyCode::Backspace
			| KeyCode::Home
			| KeyCode::End
			| KeyCode::PageUp
			| KeyCode::PageDown
			| KeyCode::Tab
			| KeyCode::BackTab
			| KeyCode::Delete
			| KeyCode::Insert
			| KeyCode::Esc => {
				format!("{mods}{}", self.get_key_symbol(ev.code))
			}
			KeyCode::Char(' ') => format!("{mods}{}", symbol::SPACE),
			KeyCode::Char(c) => format!("{mods}{c}"),
			KeyCode::F(u) => format!("{mods}F{u}"),
			KeyCode::Null => mods,
			_ => String::new(),
		}
	}

	fn get_modifier_hint(&self, modifier: KeyModifiers) -> String {
		let mut out = String::new();
		if modifier.contains(KeyModifiers::CONTROL) {
			out.push_str(&self.symbols.control);
		}
		if modifier.contains(KeyModifiers::ALT) {
			out.push_str(&self.symbols.alt);
		}
		if modifier.contains(KeyModifiers::SHIFT) {
			out.push_str(&self.symbols.shift);
		}
		out
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use std::io::Write;
	use tempfile::{NamedTempFile, TempDir};

	#[test]
	fn test_get_hint() {
		let config = KeyConfig::default();
		let h = config.get_hint(GituiKeyEvent::new(
			KeyCode::Char('c'),
			KeyModifiers::CONTROL,
		));
		assert_eq!(h, "^c");

		// Multi-modifier and Ctrl+Space hints format cleanly.
		let multi = config.get_hint(GituiKeyEvent::new(
			KeyCode::Char(' '),
			KeyModifiers::CONTROL,
		));
		assert_eq!(multi, format!("^{}", symbol::SPACE));

		let ctrl_shift = config.get_hint(GituiKeyEvent::new(
			KeyCode::Enter,
			KeyModifiers::CONTROL | KeyModifiers::SHIFT,
		));
		assert_eq!(
			ctrl_shift,
			format!("^{}{}", config.symbols.shift, config.symbols.enter)
		);
	}

	#[test]
	fn test_symbolic_links() {
		// Isolated temp directory — never modifies the user's real config dir.
		let dir = TempDir::new().unwrap();
		let mut target_key_list =
			NamedTempFile::new_in(dir.path()).unwrap();
		writeln!(
			target_key_list,
			r#"( move_down: Some(( code: Char('j'), modifiers: "CONTROL")), )"#
		)
		.unwrap();

		let mut target_key_symbols =
			NamedTempFile::new_in(dir.path()).unwrap();
		writeln!(target_key_symbols, r#"( esc: Some("Esc"), )"#)
			.unwrap();

		let link_key_list = dir.path().join(KEY_LIST_FILENAME);
		let link_key_symbols = dir.path().join(KEY_SYMBOLS_FILENAME);

		// Creating symlinks on Windows may require elevated privileges or
		// Developer Mode; skip gracefully if OS denies symlink creation.
		if create_symlink(target_key_list.path(), &link_key_list)
			.is_err()
			|| create_symlink(
				target_key_symbols.path(),
				&link_key_symbols,
			)
			.is_err()
		{
			return;
		}

		let loaded = KeyConfig::init(
			Some(&link_key_list),
			Some(&link_key_symbols),
		)
		.unwrap();
		assert_eq!(
			loaded.keys.move_down,
			GituiKeyEvent::new(
				KeyCode::Char('j'),
				KeyModifiers::CONTROL
			)
		);
		assert_eq!(loaded.symbols.esc, "Esc");
	}

	#[cfg(not(target_os = "windows"))]
	fn create_symlink<
		P: AsRef<std::path::Path>,
		Q: AsRef<std::path::Path>,
	>(
		original: P,
		link: Q,
	) -> Result<(), std::io::Error> {
		std::os::unix::fs::symlink(original, link)
	}

	#[cfg(target_os = "windows")]
	fn create_symlink<
		P: AsRef<std::path::Path>,
		Q: AsRef<std::path::Path>,
	>(
		original: P,
		link: Q,
	) -> Result<(), std::io::Error> {
		std::os::windows::fs::symlink_file(original, link)
	}
}
