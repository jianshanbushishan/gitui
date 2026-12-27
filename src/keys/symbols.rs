use std::{fs::File, path::Path};

use serde::Deserialize;
use struct_patch::traits::Patch as PatchTrait;
use struct_patch::Patch;

#[derive(Debug, Clone, Patch)]
#[patch(attribute(derive(Deserialize, Debug)))]
pub struct KeySymbols {
	pub enter: String,
	pub left: String,
	pub right: String,
	pub up: String,
	pub down: String,
	pub backspace: String,
	pub home: String,
	pub end: String,
	pub page_up: String,
	pub page_down: String,
	pub tab: String,
	pub back_tab: String,
	pub delete: String,
	pub insert: String,
	pub esc: String,
	pub control: String,
	pub shift: String,
	pub alt: String,
}

#[rustfmt::skip]
impl Default for KeySymbols {
	fn default() -> Self {
		Self {
			enter: "\u{23ce}".into(),     //⏎
			left: "\u{2190}".into(),      //←
			right: "\u{2192}".into(),     //→
			up: "\u{2191}".into(),        //↑
			down: "\u{2193}".into(),      //↓
			backspace: "\u{232b}".into(), //⌫
			home: "\u{2912}".into(),      //⤒
			end: "\u{2913}".into(),       //⤓
			page_up: "\u{21de}".into(),   //⇞
			page_down: "\u{21df}".into(), //⇟
			tab: "\u{21e5}".into(),       //⇥
			back_tab: "\u{21e4}".into(),  //⇤
			delete: "\u{2326}".into(),    //⌦
			insert: "\u{2380}".into(),    //⎀
			esc: "\u{238b}".into(),       //⎋
			control: "^".into(),
			shift: "\u{21e7}".into(),     //⇧
			alt: "\u{2325}".into(),       //⌥
		}
	}
}

impl KeySymbols {
	pub fn init(file: &Path) -> Self {
		let mut symbols = Self::default();
		if let Ok(f) = File::open(file) {
			match ron::de::from_reader(f) {
				Ok(patch) => symbols.apply(patch),
				Err(e) => {
					log::error!(
						"KeySymbols parse error ({}): {e}",
						file.display()
					);
				}
			}
		}
		symbols
	}
}
