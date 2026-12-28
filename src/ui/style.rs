use crate::{i18n::tr, ui::syntax_text::DEFAULT_SYNTAX_THEME};
use anyhow::Result;
use asyncgit::{DiffLineType, StatusItemType};
use ratatui::style::{Color, Modifier, Style};
use ron::ser::{to_string_pretty, PrettyConfig};
use serde::{Deserialize, Serialize};
use std::{cell::RefCell, fs::File, io::Write, path::Path, rc::Rc};
use struct_patch::Patch;

/// Interior-mutable shared theme handle enabling zero-restart live theme
/// switching across every component in the UI.
///
/// Every style getter borrows the underlying [`Theme`] transiently and
/// returns owned ratatui styles/colors, so `replace()` can swap the active
/// palette safely between frames without re-entrancy hazards.
#[derive(Clone, Debug, Default)]
pub struct SharedTheme(Rc<RefCell<Theme>>);

impl SharedTheme {
	pub fn new(theme: Theme) -> Self {
		Self(Rc::new(RefCell::new(theme)))
	}

	/// Swap the active palette in place; all components holding a clone of
	/// this `SharedTheme` automatically render with the new colors on the
	/// next frame.
	pub fn replace(&self, theme: Theme) {
		*self.0.borrow_mut() = theme;
	}

	/// Run a closure with a shared reference to the current [`Theme`].
	pub fn with<R>(&self, f: impl FnOnce(&Theme) -> R) -> R {
		f(&self.0.borrow())
	}

	pub fn scroll_bar_pos(&self) -> Style {
		self.0.borrow().scroll_bar_pos()
	}

	pub fn diff_add_bg(&self) -> Color {
		self.0.borrow().diff_add_bg()
	}

	pub fn diff_delete_bg(&self) -> Color {
		self.0.borrow().diff_delete_bg()
	}

	pub fn warning(&self) -> Style {
		self.0.borrow().warning()
	}

	pub fn block(&self, focus: bool) -> Style {
		self.0.borrow().block(focus)
	}

	pub fn title(&self, focused: bool) -> Style {
		self.0.borrow().title(focused)
	}

	pub fn branch(&self, selected: bool, head: bool) -> Style {
		self.0.borrow().branch(selected, head)
	}

	pub fn tab(&self, selected: bool) -> Style {
		self.0.borrow().tab(selected)
	}

	pub fn tags(&self, selected: bool) -> Style {
		self.0.borrow().tags(selected)
	}

	pub fn text(&self, enabled: bool, selected: bool) -> Style {
		self.0.borrow().text(enabled, selected)
	}

	pub fn item(&self, typ: StatusItemType, selected: bool) -> Style {
		self.0.borrow().item(typ, selected)
	}

	pub fn file_tree_item(
		&self,
		is_folder: bool,
		selected: bool,
	) -> Style {
		self.0.borrow().file_tree_item(is_folder, selected)
	}

	pub fn option(&self, on: bool) -> Style {
		self.0.borrow().option(on)
	}

	pub fn diff_line(
		&self,
		typ: DiffLineType,
		selected: bool,
	) -> Style {
		self.0.borrow().diff_line(typ, selected)
	}

	pub fn text_danger(&self) -> Style {
		self.0.borrow().text_danger()
	}

	pub fn primary_cta(&self) -> Style {
		self.0.borrow().primary_cta()
	}

	pub fn danger_header(&self) -> Style {
		self.0.borrow().danger_header()
	}

	pub fn commandbar_label(&self) -> Style {
		self.0.borrow().commandbar_label()
	}

	pub fn commandbar_key(&self) -> Style {
		self.0.borrow().commandbar_key()
	}

	pub fn commandbar_splitter(&self) -> Style {
		self.0.borrow().commandbar_splitter()
	}

	pub fn toast_info(&self) -> Style {
		self.0.borrow().toast_info()
	}

	pub fn search_match(&self, row_selected: bool) -> Style {
		self.0.borrow().search_match(row_selected)
	}

	pub fn commit_hash(&self, selected: bool) -> Style {
		self.0.borrow().commit_hash(selected)
	}

	pub fn commit_unhighlighted(&self, selected: bool) -> Style {
		self.0.borrow().commit_unhighlighted(selected)
	}

	pub fn log_marker(&self, selected: bool) -> Style {
		self.0.borrow().log_marker(selected)
	}

	pub fn commit_time(&self, selected: bool) -> Style {
		self.0.borrow().commit_time(selected)
	}

	pub fn commit_author(&self, selected: bool) -> Style {
		self.0.borrow().commit_author(selected)
	}

	pub fn commit_hash_in_blame(
		&self,
		is_blamed_commit: bool,
	) -> Style {
		self.0.borrow().commit_hash_in_blame(is_blamed_commit)
	}

	pub fn push_gauge(&self) -> Style {
		self.0.borrow().push_gauge()
	}

	pub fn get_syntax(&self) -> String {
		self.0.borrow().get_syntax()
	}
}

impl From<Theme> for SharedTheme {
	fn from(theme: Theme) -> Self {
		Self::new(theme)
	}
}

#[derive(
	Default, Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize,
)]
pub enum ThemePreset {
	#[default]
	Auto,
	Dark,
	Light,
	HighContrast,
	Custom,
}

impl ThemePreset {
	pub const ALL: [Self; 5] = [
		Self::Auto,
		Self::Dark,
		Self::Light,
		Self::HighContrast,
		Self::Custom,
	];

	pub fn label(self) -> &'static str {
		match self {
			Self::Auto => tr("Auto", "自动"),
			Self::Dark => tr("Dark", "深色"),
			Self::Light => tr("Light", "浅色"),
			Self::HighContrast => tr("High Contrast", "高对比度"),
			Self::Custom => tr("Custom", "自定义"),
		}
	}

	pub fn step(self, forward: bool) -> Self {
		let idx = Self::ALL
			.iter()
			.position(|p| *p == self)
			.unwrap_or(0);
		let len = Self::ALL.len();
		let next = if forward {
			(idx + 1) % len
		} else {
			(idx + len - 1) % len
		};
		Self::ALL[next]
	}
}

#[derive(Serialize, Deserialize, Debug, Clone, Patch)]
#[patch(attribute(derive(Serialize, Deserialize)))]
pub struct Theme {
	selected_tab: Color,
	command_fg: Color,
	selection_bg: Color,
	selection_fg: Color,
	use_selection_fg: bool,
	cmdbar_bg: Color,
	disabled_fg: Color,
	diff_line_add: Color,
	diff_line_delete: Color,
	diff_file_added: Color,
	diff_file_removed: Color,
	diff_file_moved: Color,
	diff_file_modified: Color,
	commit_hash: Color,
	commit_time: Color,
	commit_author: Color,
	danger_fg: Color,
	push_gauge_bg: Color,
	push_gauge_fg: Color,
	tag_fg: Color,
	branch_fg: Color,
	line_break: String,
	block_title_focused: Color,
	#[serde(default = "Theme::default_focused_border")]
	block_border_focused: Color,
	syntax: String,
}

impl Theme {
	const fn default_focused_border() -> Color {
		Color::Rgb(88, 166, 255)
	}

	pub fn scroll_bar_pos(&self) -> Style {
		Style::default().fg(self.selection_bg)
	}

	pub const fn selection_bg(&self) -> Color {
		self.selection_bg
	}

	pub const fn selection_fg(&self) -> Option<Color> {
		if self.use_selection_fg {
			Some(self.selection_fg)
		} else {
			None
		}
	}

	/// Heuristic distinguishing light terminal palettes from dark palettes
	/// so native diff row tints stay readable across Auto/Dark/Light/HighContrast/Custom.
	pub fn is_light_palette(&self) -> bool {
		if self.syntax.eq_ignore_ascii_case("InspiredGitHub") {
			return true;
		}
		match self.disabled_fg {
			Color::Rgb(r, g, b) => {
				u16::from(r) + u16::from(g) + u16::from(b) < 360
			}
			_ => false,
		}
	}

	pub fn diff_add_bg(&self) -> Color {
		if self.is_light_palette() {
			Color::Rgb(220, 252, 231)
		} else {
			Color::Rgb(20, 52, 30)
		}
	}

	pub fn diff_delete_bg(&self) -> Color {
		if self.is_light_palette() {
			Color::Rgb(254, 226, 226)
		} else {
			Color::Rgb(62, 24, 28)
		}
	}

	pub fn diff_add_word_bg(&self) -> Color {
		if self.is_light_palette() {
			Color::Rgb(134, 239, 172)
		} else {
			Color::Rgb(34, 96, 52)
		}
	}

	pub fn diff_delete_word_bg(&self) -> Color {
		if self.is_light_palette() {
			Color::Rgb(252, 165, 165)
		} else {
			Color::Rgb(112, 38, 44)
		}
	}

	pub fn diff_empty_bg(&self) -> Color {
		if self.is_light_palette() {
			Color::Rgb(241, 245, 249)
		} else {
			Color::Rgb(26, 31, 38)
		}
	}

	pub fn warning(&self) -> Style {
		Style::default().fg(self.diff_file_modified)
	}

	pub fn block(&self, focus: bool) -> Style {
		if focus {
			Style::default().fg(self.block_border_focused)
		} else {
			Style::default().fg(self.disabled_fg)
		}
	}

	pub fn title(&self, focused: bool) -> Style {
		if focused {
			Style::default()
				.fg(self.block_title_focused)
				.add_modifier(Modifier::BOLD)
		} else {
			Style::default().fg(self.disabled_fg)
		}
	}

	pub fn branch(&self, selected: bool, head: bool) -> Style {
		let branch = if head {
			Style::default().add_modifier(Modifier::BOLD)
		} else {
			Style::default()
		}
		.fg(self.branch_fg);

		self.apply_select(branch, selected)
	}

	pub fn tab(&self, selected: bool) -> Style {
		if selected {
			self.text(true, false)
				.fg(self.selected_tab)
				.add_modifier(Modifier::UNDERLINED)
		} else {
			self.text(false, false)
		}
	}

	pub fn tags(&self, selected: bool) -> Style {
		self.apply_select(
			Style::default()
				.fg(self.tag_fg)
				.add_modifier(Modifier::BOLD),
			selected,
		)
	}

	pub fn text(&self, enabled: bool, selected: bool) -> Style {
		let style = if enabled {
			Style::default()
		} else {
			Style::default().fg(self.disabled_fg)
		};
		self.apply_select(style, selected)
	}

	pub fn item(&self, typ: StatusItemType, selected: bool) -> Style {
		let style = match typ {
			StatusItemType::New => {
				Style::default().fg(self.diff_file_added)
			}
			StatusItemType::Modified => {
				Style::default().fg(self.diff_file_modified)
			}
			StatusItemType::Deleted => {
				Style::default().fg(self.diff_file_removed)
			}
			StatusItemType::Renamed => {
				Style::default().fg(self.diff_file_moved)
			}
			StatusItemType::Conflicted => Style::default()
				.fg(self.danger_fg)
				.add_modifier(Modifier::BOLD),
			StatusItemType::Typechange => Style::default(),
		};

		self.apply_select(style, selected)
	}

	pub fn file_tree_item(
		&self,
		is_folder: bool,
		selected: bool,
	) -> Style {
		let style = if is_folder {
			Style::default()
		} else {
			Style::default().fg(self.diff_file_modified)
		};

		self.apply_select(style, selected)
	}

	pub(crate) const fn apply_select(
		&self,
		style: Style,
		selected: bool,
	) -> Style {
		if selected {
			if let Some(fg) = self.selection_fg() {
				style.bg(self.selection_bg).fg(fg)
			} else {
				style.bg(self.selection_bg)
			}
		} else {
			style
		}
	}

	pub fn option(&self, on: bool) -> Style {
		if on {
			Style::default().fg(self.diff_line_add)
		} else {
			Style::default().fg(self.diff_line_delete)
		}
	}

	pub fn diff_hunk_marker(&self, selected: bool) -> Style {
		self.text(false, selected)
	}

	pub fn diff_line(
		&self,
		typ: DiffLineType,
		selected: bool,
	) -> Style {
		let style = match typ {
			DiffLineType::Add => {
				Style::default().fg(self.diff_line_add)
			}
			DiffLineType::Delete => {
				Style::default().fg(self.diff_line_delete)
			}
			DiffLineType::Header => Style::default()
				.fg(self.disabled_fg)
				.add_modifier(Modifier::BOLD),
			DiffLineType::None => Style::default().fg(Color::Reset),
		};

		self.apply_select(style, selected)
	}

	pub fn text_danger(&self) -> Style {
		Style::default().fg(self.danger_fg)
	}

	/// Elevated primary call-to-action pill (e.g. `▶ Commit N staged [c]`).
	pub fn primary_cta(&self) -> Style {
		Style::default()
			.fg(self.command_fg)
			.bg(self.cmdbar_bg)
			.add_modifier(Modifier::BOLD)
	}

	/// High-visibility danger header / badge (never used for long paragraphs).
	pub fn danger_header(&self) -> Style {
		Style::default()
			.fg(self.danger_fg)
			.add_modifier(Modifier::BOLD)
	}

	/// High-contrast accessibility preset (WCAG AAA >= 7:1 on black).
	pub fn high_contrast() -> Self {
		Self {
			selected_tab: Color::Rgb(255, 212, 59),
			command_fg: Color::Rgb(0, 0, 0),
			selection_bg: Color::Rgb(255, 255, 255),
			selection_fg: Color::Rgb(0, 0, 0),
			use_selection_fg: true,
			cmdbar_bg: Color::Rgb(255, 212, 59),
			disabled_fg: Color::Rgb(203, 213, 225),
			diff_line_add: Color::Rgb(105, 219, 124),
			diff_line_delete: Color::Rgb(255, 135, 135),
			diff_file_added: Color::Rgb(105, 219, 124),
			diff_file_removed: Color::Rgb(255, 135, 135),
			diff_file_moved: Color::Rgb(229, 153, 247),
			diff_file_modified: Color::Rgb(255, 212, 59),
			commit_hash: Color::Rgb(229, 153, 247),
			commit_time: Color::Rgb(116, 192, 252),
			commit_author: Color::Rgb(105, 219, 124),
			danger_fg: Color::Rgb(255, 135, 135),
			push_gauge_bg: Color::Rgb(255, 212, 59),
			push_gauge_fg: Color::Rgb(0, 0, 0),
			tag_fg: Color::Rgb(229, 153, 247),
			branch_fg: Color::Rgb(255, 212, 59),
			line_break: "¶".to_string(),
			block_title_focused: Color::Rgb(255, 212, 59),
			block_border_focused: Color::Rgb(255, 212, 59),
			syntax: DEFAULT_SYNTAX_THEME.to_string(),
		}
	}

	pub fn line_break(&self) -> String {
		self.line_break.clone()
	}

	/// Action label style in the command bar (regular foreground so
	/// labels stay readable while keycaps carry the accent highlight).
	#[allow(clippy::unused_self)]
	pub fn commandbar_label(&self) -> Style {
		Style::default()
	}

	/// Highlighted key-hint badge in the command bar.
	pub fn commandbar_key(&self) -> Style {
		Style::default()
			.fg(self.block_title_focused)
			.add_modifier(Modifier::BOLD)
	}

	/// Low-contrast separator between command bar entries.
	pub fn commandbar_splitter(&self) -> Style {
		Style::default().fg(self.disabled_fg)
	}

	/// Style for non-blocking success toast notifications.
	pub fn toast(&self) -> Style {
		Style::default()
			.fg(self.diff_line_add)
			.add_modifier(Modifier::BOLD)
	}

	/// Style for non-blocking info toast notifications.
	pub fn toast_info(&self) -> Style {
		Style::default()
			.fg(self.block_title_focused)
			.add_modifier(Modifier::BOLD)
	}

	/// Highlight style for matched characters inside fuzzy/content search lists.
	pub fn search_match(&self, row_selected: bool) -> Style {
		let base = Style::default()
			.fg(self.branch_fg)
			.add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
		self.apply_select(base, row_selected)
	}

	pub fn commit_hash(&self, selected: bool) -> Style {
		self.apply_select(
			Style::default().fg(self.commit_hash),
			selected,
		)
	}

	pub fn commit_unhighlighted(&self, selected: bool) -> Style {
		self.apply_select(
			Style::default().fg(self.disabled_fg),
			selected,
		)
	}

	pub fn log_marker(&self, selected: bool) -> Style {
		let mut style = Style::default()
			.fg(self.commit_author)
			.add_modifier(Modifier::BOLD);

		style = self.apply_select(style, selected);

		style
	}

	pub fn commit_time(&self, selected: bool) -> Style {
		self.apply_select(
			Style::default().fg(self.commit_time),
			selected,
		)
	}

	pub fn commit_author(&self, selected: bool) -> Style {
		self.apply_select(
			Style::default().fg(self.commit_author),
			selected,
		)
	}

	pub fn commit_hash_in_blame(
		&self,
		is_blamed_commit: bool,
	) -> Style {
		if is_blamed_commit {
			Style::default()
				.fg(self.commit_hash)
				.add_modifier(Modifier::BOLD)
		} else {
			Style::default().fg(self.commit_hash)
		}
	}

	pub fn push_gauge(&self) -> Style {
		Style::default()
			.fg(self.push_gauge_fg)
			.bg(self.push_gauge_bg)
	}

	fn load_patch(theme_path: &Path) -> Result<ThemePatch> {
		let file = File::open(theme_path)?;

		Ok(ron::de::from_reader(file)?)
	}

	fn load_old_theme(theme_path: &Path) -> Result<Self> {
		let old_file = File::open(theme_path)?;

		Ok(ron::de::from_reader::<File, Self>(old_file)?)
	}

	// This is supposed to be called when theme.ron doesn't already exists.
	fn save_patch(&self, theme_path: &Path) -> Result<()> {
		let mut file = File::create(theme_path)?;
		let patch = self.clone().into_patch_by_diff(Self::default());
		let data = to_string_pretty(&patch, PrettyConfig::default())?;

		file.write_all(data.as_bytes())?;

		Ok(())
	}

	pub fn get_syntax(&self) -> String {
		self.syntax.clone()
	}

	/// Built-in WCAG AA high-contrast palette ("Paper") for light terminal
	/// backgrounds, selected automatically when no custom `theme.ron` is
	/// present and the OS color scheme is detected as Light.
	pub fn default_light() -> Self {
		Self {
			selected_tab: Color::Rgb(29, 78, 216),
			command_fg: Color::Rgb(255, 255, 255),
			selection_bg: Color::Rgb(219, 234, 254),
			selection_fg: Color::Rgb(15, 23, 42),
			use_selection_fg: true,
			cmdbar_bg: Color::Rgb(29, 78, 216),
			disabled_fg: Color::Rgb(100, 116, 139),
			diff_line_add: Color::Rgb(21, 128, 61),
			diff_line_delete: Color::Rgb(185, 28, 28),
			diff_file_added: Color::Rgb(21, 128, 61),
			diff_file_removed: Color::Rgb(185, 28, 28),
			diff_file_moved: Color::Rgb(109, 40, 217),
			diff_file_modified: Color::Rgb(161, 98, 7),
			commit_hash: Color::Rgb(109, 40, 217),
			commit_time: Color::Rgb(3, 105, 161),
			commit_author: Color::Rgb(21, 128, 61),
			danger_fg: Color::Rgb(185, 28, 28),
			push_gauge_bg: Color::Rgb(29, 78, 216),
			push_gauge_fg: Color::Rgb(255, 255, 255),
			tag_fg: Color::Rgb(109, 40, 217),
			branch_fg: Color::Rgb(29, 78, 216),
			line_break: "¶".to_string(),
			block_title_focused: Color::Rgb(29, 78, 216),
			block_border_focused: Color::Rgb(29, 78, 216),
			syntax: "InspiredGitHub".to_string(),
		}
	}

	pub fn for_preset(
		preset: ThemePreset,
		theme_path: &Path,
	) -> Self {
		match preset {
			ThemePreset::Dark => Self::default(),
			ThemePreset::Light => Self::default_light(),
			ThemePreset::HighContrast => Self::high_contrast(),
			ThemePreset::Auto => {
				let mut theme = if crate::os_theme::get()
					== crate::os_theme::ColorScheme::Light
				{
					Self::default_light()
				} else {
					Self::default()
				};
				Self::apply_file_override(&mut theme, theme_path);
				theme
			}
			ThemePreset::Custom => {
				let mut theme = Self::default();
				Self::apply_file_override(&mut theme, theme_path);
				theme
			}
		}
	}

	fn apply_file_override(theme: &mut Self, theme_path: &Path) {
		if let Ok(patch) =
			Self::load_patch(theme_path).map_err(|e| {
				log::debug!(
					"theme patch not loaded [{theme_path:?}]: {e}"
				);
				e
			}) {
			theme.apply(patch);
		} else if let Ok(old_theme) = Self::load_old_theme(theme_path)
		{
			*theme = old_theme;

			if theme.save_patch(theme_path).is_ok() {
				log::info!(
					"Converted old theme to new format. ({theme_path:?})"
				);
			} else {
				log::warn!(
					"Failed to save theme in new format. ({theme_path:?})"
				);
			}
		}
	}

	pub fn init(theme_path: &Path) -> Self {
		Self::for_preset(ThemePreset::Auto, theme_path)
	}
}

impl Default for Theme {
	fn default() -> Self {
		Self {
			selected_tab: Color::Rgb(88, 166, 255),
			command_fg: Color::Rgb(255, 255, 255),
			selection_bg: Color::Rgb(29, 59, 94),
			selection_fg: Color::Rgb(240, 246, 252),
			use_selection_fg: true,
			cmdbar_bg: Color::Rgb(29, 99, 216),
			disabled_fg: Color::Rgb(125, 143, 163),
			diff_line_add: Color::Rgb(63, 185, 80),
			diff_line_delete: Color::Rgb(255, 123, 114),
			diff_file_added: Color::Rgb(63, 185, 80),
			diff_file_removed: Color::Rgb(255, 123, 114),
			diff_file_moved: Color::Rgb(194, 151, 255),
			diff_file_modified: Color::Rgb(227, 179, 65),
			commit_hash: Color::Rgb(194, 151, 255),
			commit_time: Color::Rgb(121, 192, 255),
			commit_author: Color::Rgb(63, 185, 80),
			danger_fg: Color::Rgb(255, 123, 114),
			push_gauge_bg: Color::Rgb(29, 99, 216),
			push_gauge_fg: Color::Rgb(255, 255, 255),
			tag_fg: Color::Rgb(194, 151, 255),
			branch_fg: Color::Rgb(227, 179, 65),
			line_break: "¶".to_string(),
			block_title_focused: Color::Rgb(88, 166, 255),
			block_border_focused: Self::default_focused_border(),
			// Available themes can be found in:
			// [ThemeSet::load_defaults function](https://github.com/trishume/syntect/blob/7fe13c0fd53cdfa0f9fea1aa14c5ba37f81d8b71/src/dumps.rs#L215).
			syntax: DEFAULT_SYNTAX_THEME.to_string(),
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use pretty_assertions::assert_eq;
	use tempfile::NamedTempFile;

	#[test]
	fn test_smoke() {
		let _ = env_logger::builder()
			.is_test(true)
			.filter_level(log::LevelFilter::Trace)
			.try_init();

		let mut file = NamedTempFile::new().unwrap();

		writeln!(
			file,
			r##"
(
	selection_bg: Some("Black"),
	selection_fg: Some("#ffffff"),
	use_selection_fg: Some(false),
	syntax: Some("InspiredGitHub")
)
"##
		)
		.unwrap();

		let theme = Theme::init(&file.path().to_path_buf());

		assert_eq!(theme.selected_tab, Theme::default().selected_tab);

		assert_ne!(theme.selection_bg, Theme::default().selection_bg);
		assert_ne!(theme.syntax, Theme::default().syntax);
		assert_eq!(theme.selection_bg, Color::Black);
		assert_eq!(theme.selection_fg, Color::Rgb(255, 255, 255));
		assert_eq!(theme.syntax, "InspiredGitHub");
	}

	#[test]
	fn selected_text_uses_the_palette_for_every_builtin_theme() {
		for theme in [
			Theme::default_light(),
			Theme::default(),
			Theme::high_contrast(),
		] {
			for style in [
				theme.text(true, true),
				theme.text(false, true),
				theme.diff_hunk_marker(true),
				theme.diff_line(DiffLineType::None, true),
			] {
				assert_eq!(style.fg, Some(theme.selection_fg));
				assert_eq!(style.bg, Some(theme.selection_bg));
			}
			assert_eq!(
				theme.primary_cta().fg,
				Some(theme.command_fg)
			);
		}
	}

	#[test]
	fn test_light_theme_selected_styles_contrast() {
		let theme = Theme::default_light();
		assert_ne!(theme.branch_fg, theme.selection_fg);

		for head in [false, true] {
			let selected_branch = theme.branch(true, head);
			assert_eq!(selected_branch.bg, Some(theme.selection_bg));
			assert_eq!(selected_branch.fg, Some(theme.selection_fg));

			let unselected_branch = theme.branch(false, head);
			assert_eq!(unselected_branch.fg, Some(theme.branch_fg));
		}

		let selected_tag = theme.tags(true);
		assert_eq!(selected_tag.bg, Some(theme.selection_bg));
		assert_eq!(selected_tag.fg, Some(theme.selection_fg));

		let selected_match = theme.search_match(true);
		assert_eq!(selected_match.bg, Some(theme.selection_bg));
		assert_eq!(selected_match.fg, Some(theme.selection_fg));

		let mut custom = theme;
		custom.use_selection_fg = false;
		for enabled in [false, true] {
			let selected = custom.text(enabled, true);
			assert_eq!(selected.bg, Some(custom.selection_bg));
			assert_eq!(selected.fg, custom.text(enabled, false).fg);
		}
		assert_eq!(
			custom.diff_line(DiffLineType::None, true).fg,
			custom.diff_line(DiffLineType::None, false).fg
		);
		let custom_selected_branch = custom.branch(true, true);
		assert_eq!(custom_selected_branch.bg, Some(custom.selection_bg));
		assert_eq!(custom_selected_branch.fg, Some(custom.branch_fg));
	}

	fn srgb_luminance(c: Color) -> f64 {
		let Color::Rgb(r, g, b) = c else {
			panic!("expected RGB color for WCAG contrast check: {c:?}");
		};
		let lin = |v: u8| {
			let s = f64::from(v) / 255.0;
			if s <= 0.03928 {
				s / 12.92
			} else {
				((s + 0.055) / 1.055).powf(2.4)
			}
		};
		0.0722f64.mul_add(
			lin(b),
			0.2126f64.mul_add(lin(r), 0.7152 * lin(g)),
		)
	}

	fn contrast_ratio(a: Color, b: Color) -> f64 {
		let la = srgb_luminance(a);
		let lb = srgb_luminance(b);
		let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
		(hi + 0.05) / (lo + 0.05)
	}

	#[test]
	fn builtin_themes_satisfy_wcag_aa_and_aaa_contrast() {
		let dark = Theme::default();
		let dark_bg = Color::Rgb(15, 20, 27);
		for (name, fg) in [
			("disabled_fg", dark.disabled_fg),
			("danger_fg", dark.danger_fg),
			("diff_line_add", dark.diff_line_add),
			("diff_line_delete", dark.diff_line_delete),
			("diff_file_modified", dark.diff_file_modified),
			("commit_hash", dark.commit_hash),
			("commit_time", dark.commit_time),
			("branch_fg", dark.branch_fg),
			("block_title_focused", dark.block_title_focused),
		] {
			let ratio = contrast_ratio(fg, dark_bg);
			assert!(
				ratio >= 4.5,
				"dark {name} contrast {ratio:.2} < 4.5"
			);
		}
		assert!(
			contrast_ratio(dark.command_fg, dark.cmdbar_bg) >= 4.5
		);
		assert!(
			contrast_ratio(dark.selection_fg, dark.selection_bg)
				>= 7.0
		);

		let light = Theme::default_light();
		let light_bg = Color::Rgb(255, 255, 255);
		for (name, fg) in [
			("disabled_fg", light.disabled_fg),
			("danger_fg", light.danger_fg),
			("diff_line_add", light.diff_line_add),
			("diff_line_delete", light.diff_line_delete),
			("diff_file_modified", light.diff_file_modified),
			("commit_hash", light.commit_hash),
			("commit_time", light.commit_time),
			("branch_fg", light.branch_fg),
			("block_title_focused", light.block_title_focused),
		] {
			let ratio = contrast_ratio(fg, light_bg);
			assert!(
				ratio >= 4.5,
				"light {name} contrast {ratio:.2} < 4.5"
			);
		}
		assert!(
			contrast_ratio(light.command_fg, light.cmdbar_bg) >= 4.5
		);
		assert!(
			contrast_ratio(light.selection_fg, light.selection_bg)
				>= 7.0
		);

		let hc = Theme::high_contrast();
		let black = Color::Rgb(0, 0, 0);
		for fg in [
			hc.disabled_fg,
			hc.danger_fg,
			hc.diff_line_add,
			hc.branch_fg,
			hc.block_title_focused,
		] {
			assert!(contrast_ratio(fg, black) >= 7.0);
		}
		assert!(contrast_ratio(hc.command_fg, hc.cmdbar_bg) >= 7.0);
	}

	#[test]
	fn shared_theme_replace_updates_all_clones_live() {
		let shared = SharedTheme::new(Theme::default());
		let observer = shared.clone();
		assert_eq!(observer.get_syntax(), DEFAULT_SYNTAX_THEME);
		assert!(!observer.with(Theme::is_light_palette));

		shared.replace(Theme::default_light());
		assert_eq!(observer.get_syntax(), "InspiredGitHub");
		assert!(observer.with(Theme::is_light_palette));

		shared.replace(Theme::high_contrast());
		assert_eq!(
			observer.with(Theme::selection_bg),
			Color::Rgb(255, 255, 255)
		);
		assert!(!observer.with(Theme::is_light_palette));
	}

	#[test]
	fn theme_preset_cycles_forward_and_backward() {
		assert_eq!(ThemePreset::Auto.step(true), ThemePreset::Dark);
		assert_eq!(ThemePreset::Custom.step(true), ThemePreset::Auto);
		assert_eq!(ThemePreset::Auto.step(false), ThemePreset::Custom);
	}
}
