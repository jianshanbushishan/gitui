use serde::{Deserialize, Serialize};
use std::{
	cell::Cell,
	sync::atomic::{AtomicU8, Ordering},
};

/// Runtime UI display language (`English` / `简体中文`).
#[derive(
	Default, Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize,
)]
pub enum UiLanguage {
	#[default]
	En,
	Zh,
}

impl UiLanguage {
	pub const fn label(self) -> &'static str {
		match self {
			Self::En => "English",
			Self::Zh => "简体中文",
		}
	}

	pub const fn toggled(self) -> Self {
		match self {
			Self::En => Self::Zh,
			Self::Zh => Self::En,
		}
	}

	#[cfg(not(test))]
	const fn to_u8(self) -> u8 {
		match self {
			Self::En => 0,
			Self::Zh => 1,
		}
	}

	const fn from_u8(raw: u8) -> Self {
		match raw {
			1 => Self::Zh,
			_ => Self::En,
		}
	}
}

static CURRENT_LANGUAGE: AtomicU8 = AtomicU8::new(0);

// Thread-local language cache prevents parallel unit tests from racing over
// process-global language state, while still allowing worker threads to fall
// back to `CURRENT_LANGUAGE` when no thread-local value has been set.
thread_local! {
	static THREAD_LANGUAGE: Cell<Option<UiLanguage>> = const { Cell::new(None) };
}

/// Return the active UI display language.
pub fn current_language() -> UiLanguage {
	THREAD_LANGUAGE.with(|cell| {
		cell.get().unwrap_or_else(|| {
			UiLanguage::from_u8(
				CURRENT_LANGUAGE.load(Ordering::Relaxed),
			)
		})
	})
}

/// Update the active UI display language at runtime.
pub fn set_current_language(language: UiLanguage) {
	THREAD_LANGUAGE.with(|cell| cell.set(Some(language)));
	#[cfg(not(test))]
	CURRENT_LANGUAGE.store(language.to_u8(), Ordering::Relaxed);
}

/// Select the localized static string for the current UI language.
#[inline]
pub fn tr(en: &'static str, zh: &'static str) -> &'static str {
	match current_language() {
		UiLanguage::En => en,
		UiLanguage::Zh => zh,
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn tr_switches_between_en_and_zh() {
		let prev = current_language();
		set_current_language(UiLanguage::En);
		assert_eq!(tr("Changes", "变更"), "Changes");
		set_current_language(UiLanguage::Zh);
		assert_eq!(tr("Changes", "变更"), "变更");
		set_current_language(prev);
	}
}
