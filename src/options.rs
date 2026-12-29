#[cfg(not(test))]
use crate::args::get_app_config_path;
use crate::{
	components::DiffMode,
	i18n::UiLanguage,
	ui::{style::ThemePreset, SplitSlot},
};
use anyhow::{bail, Result};
use asyncgit::sync::{
	diff::DiffOptions, repo_dir, RepoPathRef,
	ShowUntrackedFilesConfig,
};
use ron::{
	de::from_bytes,
	ser::{to_string_pretty, PrettyConfig},
};
use serde::{Deserialize, Serialize};
use std::{
	cell::RefCell,
	collections::BTreeMap,
	fs::{self, File},
	io::{Read, Write},
	path::{Path, PathBuf},
	rc::Rc,
};

/// External viewer used for the currently displayed file comparison.
#[derive(
	Default, Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize,
)]
pub enum ExternalDiffTool {
	#[default]
	BeyondCompare,
	Nvim,
	Vscode,
}

impl ExternalDiffTool {
	pub const ALL: [Self; 3] =
		[Self::BeyondCompare, Self::Nvim, Self::Vscode];

	pub const fn label(self) -> &'static str {
		match self {
			Self::BeyondCompare => "Beyond Compare",
			Self::Nvim => "Neovim",
			Self::Vscode => "VS Code",
		}
	}

	fn default_command(self) -> ExternalDiffCommand {
		let (command, args) = match self {
			Self::BeyondCompare => (
				if cfg!(windows) { "BComp.exe" } else { "bcomp" },
				vec!["{left}", "{right}"],
			),
			Self::Nvim => {
				("nvim", vec!["-d", "-R", "{left}", "{right}"])
			}
			Self::Vscode => (
				"code",
				vec!["--wait", "--diff", "{left}", "{right}"],
			),
		};
		ExternalDiffCommand {
			command: command.to_owned(),
			args: args.into_iter().map(str::to_owned).collect(),
			terminal: (self == Self::Nvim).then_some(true),
		}
	}
}

/// Arguments are passed directly to the executable, without a shell.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalDiffCommand {
	pub command: String,
	pub args: Vec<String>,
	/// Set `Some(true)` for terminal/TUI viewers (e.g. `nvim`, `vimdiff`) that
	/// need raw mode released; defaults to `true` only for `ExternalDiffTool::Nvim`.
	#[serde(default)]
	pub terminal: Option<bool>,
}

impl ExternalDiffCommand {
	pub fn is_terminal(&self, tool: ExternalDiffTool) -> bool {
		self.terminal.unwrap_or(tool == ExternalDiffTool::Nvim)
	}
}

/// Command used to generate a commit message from history and a staged diff on stdin.
/// Arguments are passed directly to the executable, without a shell.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiCommitCommand {
	pub command: String,
	pub args: Vec<String>,
}

#[derive(
	Default, Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize,
)]
pub enum AiCommitBackend {
	#[default]
	Disabled,
	Pi,
	Command,
}

impl AiCommitBackend {
	pub const ALL: [Self; 3] =
		[Self::Disabled, Self::Pi, Self::Command];

	pub fn label(self) -> &'static str {
		match self {
			Self::Disabled => crate::i18n::tr("Disabled", "已禁用"),
			Self::Pi => {
				crate::i18n::tr("Pi coding agent", "Pi 编程助手")
			}
			Self::Command => {
				crate::i18n::tr("Custom command", "自定义命令")
			}
		}
	}
}

#[derive(Default, Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
struct ExternalDiffTools {
	pub beyondcompare: Option<ExternalDiffCommand>,
	pub nvim: Option<ExternalDiffCommand>,
	pub vscode: Option<ExternalDiffCommand>,
}

/// Unified global configuration stored in `~/.config/gitui/config.ron`.
#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default)]
#[allow(clippy::struct_field_names)]
struct GlobalConfig {
	pub external_diff_tool: Option<ExternalDiffTool>,
	pub external_diff_tools: Option<ExternalDiffTools>,
	pub ai_commit_backend: Option<AiCommitBackend>,
	pub ai_commit_command: Option<AiCommitCommand>,
	pub diff: DiffOptions,
	pub status_show_untracked: Option<ShowUntrackedFilesConfig>,
	pub diff_mode: DiffMode,
	pub mouse_support: bool,
	pub ui_language: Option<UiLanguage>,
	pub theme_preset: ThemePreset,
	pub status_left_ratio: Option<u16>,
	pub log_left_ratio: Option<u16>,
	pub refs_left_ratio: Option<u16>,
	pub files_left_ratio: Option<u16>,
	pub stashes_left_ratio: Option<u16>,
	pub lfs_left_ratio: Option<u16>,
	pub detail_left_ratio: Option<u16>,
	/// Max recursion depth of the directory tree shown in the Files
	/// preview when a folder is focused. Defaults to 2; clamped to `[1, 10]`.
	pub preview_tree_depth: Option<u16>,
}

impl GlobalConfig {
	fn split_ratio(&self, slot: SplitSlot) -> u16 {
		let log = self.log_left_ratio.unwrap_or(60);
		let detail = self.detail_left_ratio.unwrap_or(50);
		clamp_ratio(match slot {
			SplitSlot::Status => self.status_left_ratio.unwrap_or(50),
			SplitSlot::Log => log,
			SplitSlot::Refs => self.refs_left_ratio.unwrap_or(log),
			SplitSlot::Files => {
				self.files_left_ratio.unwrap_or(detail)
			}
			SplitSlot::Stashes => {
				self.stashes_left_ratio.unwrap_or(log)
			}
			SplitSlot::Lfs => self.lfs_left_ratio.unwrap_or(log),
			SplitSlot::Detail => detail,
		})
	}

	fn set_split_ratio(&mut self, slot: SplitSlot, ratio: u16) {
		// Preserve inherited widths before changing a formerly shared setting.
		match slot {
			SplitSlot::Status => self.status_left_ratio = Some(ratio),
			SplitSlot::Log => {
				let old = self.split_ratio(slot);
				self.refs_left_ratio.get_or_insert(old);
				self.stashes_left_ratio.get_or_insert(old);
				self.lfs_left_ratio.get_or_insert(old);
				self.log_left_ratio = Some(ratio);
			}
			SplitSlot::Refs => self.refs_left_ratio = Some(ratio),
			SplitSlot::Files => self.files_left_ratio = Some(ratio),
			SplitSlot::Stashes => {
				self.stashes_left_ratio = Some(ratio);
			}
			SplitSlot::Lfs => self.lfs_left_ratio = Some(ratio),
			SplitSlot::Detail => {
				let old = self.split_ratio(slot);
				self.files_left_ratio.get_or_insert(old);
				self.detail_left_ratio = Some(ratio);
			}
		}
	}
}

/// Legacy schema for `~/.config/gitui/options.ron`, read once during automatic
/// migration into `config.ron` and then backed up to `options.ron.bak`.
#[derive(Default, Clone, Deserialize)]
#[serde(default)]
struct LegacyOptionsFile {
	external_diff_tool: Option<ExternalDiffTool>,
	ai_commit_backend: Option<AiCommitBackend>,
	diff: Option<DiffOptions>,
	status_show_untracked: Option<ShowUntrackedFilesConfig>,
	diff_mode: Option<DiffMode>,
	mouse_support: Option<bool>,
	ui_language: Option<UiLanguage>,
	status_left_ratio: Option<u16>,
	log_left_ratio: Option<u16>,
	detail_left_ratio: Option<u16>,
}

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default)]
struct RepoLocalState {
	pub tab: usize,
	pub commit_msgs: Vec<String>,
	pub commit_draft: Option<String>,
	pub commit_draft_cursor: Option<(u16, u16)>,
}

const COMMIT_MSG_HISTORY_LENGTH: usize = 20;
const MIN_SPLIT_RATIO: u16 = 15;
const MAX_SPLIT_RATIO: u16 = 75;

const fn clamp_ratio(ratio: u16) -> u16 {
	if ratio < MIN_SPLIT_RATIO {
		MIN_SPLIT_RATIO
	} else if ratio > MAX_SPLIT_RATIO {
		MAX_SPLIT_RATIO
	} else {
		ratio
	}
}

const fn adjust_ratio(current: u16, delta: i16) -> u16 {
	clamp_ratio(current.saturating_add_signed(delta))
}

#[derive(Clone)]
pub struct Options {
	repo: RepoPathRef,
	data: RepoLocalState,
	config: GlobalConfig,
	config_dir: Option<PathBuf>,
	config_corrupt: bool,
	startup_warning: Option<String>,
	pending_ratios: BTreeMap<SplitSlot, u16>,
	#[cfg(test)]
	_test_dir: Option<Rc<tempfile::TempDir>>,
}

#[cfg(test)]
impl Options {
	pub fn test_env() -> Self {
		let (dir, _repo) = git2_testing::repo_init();
		let dir = Rc::new(dir);
		Self {
			repo: RefCell::new(dir.path().to_path_buf().into()),
			data: Default::default(),
			config: GlobalConfig::default(),
			config_dir: Some(dir.path().join("config")),
			config_corrupt: false,
			startup_warning: None,
			pending_ratios: BTreeMap::new(),
			_test_dir: Some(dir),
		}
	}
}

pub type SharedOptions = Rc<RefCell<Options>>;

impl Options {
	pub fn new(repo: RepoPathRef) -> SharedOptions {
		#[cfg(test)]
		let config_dir = None;
		#[cfg(not(test))]
		let config_dir = get_app_config_path().ok();
		Self::with_config_dir(repo, config_dir)
	}

	fn with_config_dir(
		repo: RepoPathRef,
		config_dir: Option<PathBuf>,
	) -> SharedOptions {
		let mut options = Self {
			data: Self::read_repo_state(&repo).unwrap_or_default(),
			repo,
			config: GlobalConfig::default(),
			config_dir,
			config_corrupt: false,
			startup_warning: None,
			pending_ratios: BTreeMap::new(),
			#[cfg(test)]
			_test_dir: None,
		};

		if let Err(err) = options.migrate_legacy_options_if_needed() {
			log::warn!("legacy options.ron migration failed: {err}");
		}

		match options.read_config() {
			Ok(cfg) => options.config = cfg,
			Err(error) => {
				log::error!("global config.ron read error: {error}");
				options.config_corrupt = true;
				options.startup_warning = Some(format!(
					"{}: {error}",
					crate::i18n::tr(
						"config.ron parse error (using defaults)",
						"config.ron 解析失败（已回退默认配置）"
					)
				));
			}
		}

		Rc::new(RefCell::new(options))
	}

	pub const fn take_startup_warning(&mut self) -> Option<String> {
		self.startup_warning.take()
	}

	pub fn external_diff_tool(&self) -> ExternalDiffTool {
		self.config.external_diff_tool.unwrap_or_default()
	}

	pub fn set_external_diff_tool(&mut self, tool: ExternalDiffTool) {
		self.update_config(|cfg| {
			cfg.external_diff_tool = Some(tool);
		});
	}

	pub fn external_diff_command(
		&self,
	) -> Result<ExternalDiffCommand> {
		let global = match self.read_config() {
			Ok(cfg) => cfg,
			Err(err) => {
				if self.config_corrupt {
					return Err(err);
				}
				self.config.clone()
			}
		};
		let tool = self
			.config
			.external_diff_tool
			.or(global.external_diff_tool)
			.unwrap_or_default();
		let configured =
			global.external_diff_tools.and_then(|tools| match tool {
				ExternalDiffTool::BeyondCompare => {
					tools.beyondcompare
				}
				ExternalDiffTool::Nvim => tools.nvim,
				ExternalDiffTool::Vscode => tools.vscode,
			});
		Ok(configured.unwrap_or_else(|| tool.default_command()))
	}

	pub fn ai_commit_backend(&self) -> AiCommitBackend {
		self.config.ai_commit_backend.unwrap_or_default()
	}

	pub fn set_ai_commit_backend(
		&mut self,
		backend: AiCommitBackend,
	) {
		self.update_config(|cfg| {
			cfg.ai_commit_backend = Some(backend);
		});
	}

	pub fn ai_commit_command(&self) -> Result<AiCommitCommand> {
		match self.ai_commit_backend() {
			AiCommitBackend::Disabled => {
				bail!("AI commit message generation is disabled")
			}
			// Prompt + recent history + staged diff are supplied via stdin by
			// `ai_commit::build_input`; do not duplicate PROMPT in CLI args.
			AiCommitBackend::Pi => Ok(AiCommitCommand {
				command: "pi".to_owned(),
				args: [
					"--print",
					"--no-session",
					"--no-tools",
					"--no-extensions",
					"--no-skills",
					"--no-prompt-templates",
					"--no-context-files",
					"--no-approve",
				]
				.into_iter()
				.map(str::to_owned)
				.collect(),
			}),
			AiCommitBackend::Command => {
				let global = self.read_config()?;
				let command = global
					.ai_commit_command
					.ok_or_else(|| anyhow::anyhow!(
						"AI commit command is not configured; set ai_commit_command in config.ron"
					))?;
				if command.command.trim().is_empty() {
					bail!("ai_commit_command.command in config.ron must not be empty");
				}
				Ok(command)
			}
		}
	}

	pub fn set_current_tab(&mut self, tab: usize) {
		if self.data.tab == tab {
			return;
		}
		self.data.tab = tab;
		self.save_repo_state();
	}

	pub const fn current_tab(&self) -> usize {
		self.data.tab
	}

	pub const fn diff_options(&self) -> DiffOptions {
		self.config.diff
	}

	pub const fn status_show_untracked(
		&self,
	) -> Option<ShowUntrackedFilesConfig> {
		self.config.status_show_untracked
	}

	pub fn set_status_show_untracked(
		&mut self,
		value: Option<ShowUntrackedFilesConfig>,
	) {
		self.update_config(|cfg| {
			cfg.status_show_untracked = value;
		});
	}

	pub fn diff_context_change(&mut self, increase: bool) {
		self.update_config(|cfg| {
			cfg.diff.context = if increase {
				cfg.diff.context.saturating_add(1)
			} else {
				cfg.diff.context.saturating_sub(1)
			};
		});
	}

	pub fn diff_hunk_lines_change(&mut self, increase: bool) {
		self.update_config(|cfg| {
			cfg.diff.interhunk_lines = if increase {
				cfg.diff.interhunk_lines.saturating_add(1)
			} else {
				cfg.diff.interhunk_lines.saturating_sub(1)
			};
		});
	}

	pub fn diff_toggle_whitespace(&mut self) {
		self.update_config(|cfg| {
			cfg.diff.ignore_whitespace = !cfg.diff.ignore_whitespace;
		});
	}

	pub const fn diff_mode(&self) -> DiffMode {
		self.config.diff_mode
	}

	pub fn set_diff_mode(&mut self, mode: DiffMode) {
		self.update_config(|cfg| {
			cfg.diff_mode = mode;
		});
	}

	pub const fn mouse_support(&self) -> bool {
		self.config.mouse_support
	}

	pub fn toggle_mouse_support(&mut self) -> bool {
		let next = !self.config.mouse_support;
		self.update_config(|cfg| {
			cfg.mouse_support = next;
		});
		next
	}

	pub fn ui_language(&self) -> UiLanguage {
		self.config.ui_language.unwrap_or_default()
	}

	pub fn set_ui_language(&mut self, language: UiLanguage) {
		self.update_config(|cfg| {
			cfg.ui_language = Some(language);
		});
		crate::i18n::set_current_language(language);
	}

	pub fn toggle_ui_language(&mut self) -> UiLanguage {
		let next = self.ui_language().toggled();
		self.set_ui_language(next);
		next
	}

	pub const fn theme_preset(&self) -> ThemePreset {
		self.config.theme_preset
	}

	pub fn set_theme_preset(&mut self, preset: ThemePreset) {
		self.update_config(|cfg| {
			cfg.theme_preset = preset;
		});
	}

	pub fn split_ratio(&self, slot: SplitSlot) -> u16 {
		self.pending_ratios
			.get(&slot)
			.copied()
			.unwrap_or_else(|| self.config.split_ratio(slot))
	}

	pub fn adjust_split_ratio(
		&mut self,
		slot: SplitSlot,
		delta: i16,
	) -> u16 {
		let next = adjust_ratio(self.split_ratio(slot), delta);
		self.pending_ratios.remove(&slot);
		self.update_config(|cfg| cfg.set_split_ratio(slot, next));
		next
	}

	/// Preview a drag without writing to disk on every pointer event.
	pub fn preview_split_ratio(
		&mut self,
		slot: SplitSlot,
		ratio: u16,
	) {
		self.pending_ratios.insert(slot, clamp_ratio(ratio));
	}

	/// Merge only dragged widths with the latest config on mouse release.
	pub fn save_preferences_now(&mut self) {
		if self.pending_ratios.is_empty() {
			return;
		}
		let pending = std::mem::take(&mut self.pending_ratios);
		self.update_config(|cfg| {
			for (&slot, &ratio) in &pending {
				cfg.set_split_ratio(slot, ratio);
			}
		});
	}

	/// Recursion depth for the directory tree shown in the Files preview
	/// when a folder is focused. Defaults to 2; clamped to `[1, 10]`.
	pub fn preview_tree_depth(&self) -> u8 {
		let depth = self
			.config
			.preview_tree_depth
			.map_or(2_u16, |d| d.clamp(1, 10));
		u8::try_from(depth).unwrap_or(2)
	}

	pub fn add_commit_msg(&mut self, msg: &str) {
		self.data.commit_msgs.push(msg.to_owned());
		while self.data.commit_msgs.len() > COMMIT_MSG_HISTORY_LENGTH
		{
			self.data.commit_msgs.remove(0);
		}
		self.save_repo_state();
	}

	pub const fn has_commit_msg_history(&self) -> bool {
		!self.data.commit_msgs.is_empty()
	}

	pub fn commit_msg(&self, idx: usize) -> Option<String> {
		if self.data.commit_msgs.is_empty() {
			None
		} else {
			let entries = self.data.commit_msgs.len();
			let mut index = idx;

			while index >= entries {
				index -= entries;
			}

			index = entries.saturating_sub(1) - index;

			Some(self.data.commit_msgs[index].clone())
		}
	}

	pub const fn commit_draft(&self) -> Option<&String> {
		self.data.commit_draft.as_ref()
	}

	pub const fn commit_draft_cursor(&self) -> Option<(u16, u16)> {
		self.data.commit_draft_cursor
	}

	/// Atomically persist both draft text and cursor position in a single write.
	pub fn set_commit_draft_with_cursor(
		&mut self,
		msg: Option<String>,
		cursor: Option<(u16, u16)>,
	) {
		let msg = msg.filter(|s| !s.is_empty());
		self.data.commit_draft_cursor =
			if msg.is_some() { cursor } else { None };
		self.data.commit_draft = msg;
		self.save_repo_state();
	}

	/// Set the draft message. When `msg` is `None` or empty, both the
	/// draft text and its saved cursor are cleared.
	pub fn set_commit_draft(&mut self, msg: Option<String>) {
		let msg = msg.filter(|s| !s.is_empty());
		if msg.is_none() {
			self.data.commit_draft_cursor = None;
		}
		self.data.commit_draft = msg;
		self.save_repo_state();
	}

	/// Set the draft cursor. Clearing the draft text already clears the cursor.
	#[cfg(test)]
	pub fn set_commit_draft_cursor(
		&mut self,
		cursor: Option<(u16, u16)>,
	) {
		if self.data.commit_draft.is_none() {
			return;
		}
		self.data.commit_draft_cursor = cursor;
		self.save_repo_state();
	}

	fn save_repo_state(&self) {
		if let Err(e) = self.save_repo_state_failable() {
			log::error!("repo state save error: {e}");
		}
	}

	fn read_repo_state(repo: &RepoPathRef) -> Result<RepoLocalState> {
		let path = Self::repo_state_file(repo)?;
		let mut f = File::open(path)?;
		let mut buffer = Vec::new();
		f.read_to_end(&mut buffer)?;
		Ok(from_bytes(&buffer)?)
	}

	fn global_file(&self, name: &str) -> Result<PathBuf> {
		self.config_dir
			.as_ref()
			.map(|dir| dir.join(name))
			.ok_or_else(|| {
				anyhow::anyhow!("gitui config directory unavailable")
			})
	}

	fn read_config(&self) -> Result<GlobalConfig> {
		let Some(dir) = &self.config_dir else {
			return Ok(GlobalConfig::default());
		};
		match fs::read(dir.join("config.ron")) {
			Ok(buffer) => Ok(from_bytes(&buffer)?),
			Err(error)
				if error.kind() == std::io::ErrorKind::NotFound =>
			{
				Ok(GlobalConfig::default())
			}
			Err(error) => Err(error.into()),
		}
	}

	fn acquire_config_lock(dir: &Path) -> Result<File> {
		fs::create_dir_all(dir)?;
		let lock = fs::OpenOptions::new()
			.read(true)
			.write(true)
			.create(true)
			.truncate(false)
			.open(dir.join("config.lock"))?;
		fs2::FileExt::lock_exclusive(&lock)?;
		Ok(lock)
	}

	fn write_config_atomic(
		dir: &Path,
		path: &Path,
		config: &GlobalConfig,
	) -> Result<()> {
		let data =
			to_string_pretty(config, PrettyConfig::default())?;
		let mut file = tempfile::NamedTempFile::new_in(dir)?;
		file.write_all(data.as_bytes())?;
		file.as_file().sync_all()?;
		file.persist(path)?;
		Ok(())
	}

	/// One-time migration: merge legacy `options.ron` into `config.ron` and
	/// back up the old file to `options.ron.bak`.
	fn migrate_legacy_options_if_needed(&self) -> Result<()> {
		let Ok(legacy_path) = self.global_file("options.ron") else {
			return Ok(());
		};
		if !legacy_path.try_exists()? {
			return Ok(());
		}

		let config_path = self.global_file("config.ron")?;
		let dir = config_path
			.parent()
			.ok_or_else(|| anyhow::anyhow!("invalid config path"))?;
		let _lock = Self::acquire_config_lock(dir)?;

		// Re-check under the lock in case another instance migrated first.
		if !legacy_path.try_exists()? {
			return Ok(());
		}

		let legacy_bytes = fs::read(&legacy_path)?;
		let legacy: LegacyOptionsFile = ron::Options::default()
			.with_default_extension(
				ron::extensions::Extensions::IMPLICIT_SOME,
			)
			.from_bytes(&legacy_bytes)?;
		let mut merged = self.read_config()?;

		if legacy.external_diff_tool.is_some() {
			merged.external_diff_tool = legacy.external_diff_tool;
		}
		if legacy.ai_commit_backend.is_some() {
			merged.ai_commit_backend = legacy.ai_commit_backend;
		}
		if let Some(diff) = legacy.diff {
			merged.diff = diff;
		}
		if legacy.status_show_untracked.is_some() {
			merged.status_show_untracked =
				legacy.status_show_untracked;
		}
		if let Some(diff_mode) = legacy.diff_mode {
			merged.diff_mode = diff_mode;
		}
		if let Some(mouse_support) = legacy.mouse_support {
			merged.mouse_support = mouse_support;
		}
		if legacy.ui_language.is_some() {
			merged.ui_language = legacy.ui_language;
		}
		if legacy.status_left_ratio.is_some() {
			merged.status_left_ratio = legacy.status_left_ratio;
		}
		if legacy.log_left_ratio.is_some() {
			merged.log_left_ratio = legacy.log_left_ratio;
		}
		if legacy.detail_left_ratio.is_some() {
			merged.detail_left_ratio = legacy.detail_left_ratio;
		}

		Self::write_config_atomic(dir, &config_path, &merged)?;

		let backup_path = dir.join("options.ron.bak");
		if backup_path.try_exists()? {
			let _ = fs::remove_file(&backup_path);
		}
		fs::rename(&legacy_path, &backup_path)?;
		log::info!(
			"Migrated legacy options.ron into config.ron (backup at {})",
			backup_path.display()
		);
		Ok(())
	}

	fn update_config(
		&mut self,
		mut update: impl FnMut(&mut GlobalConfig),
	) {
		if self.config_corrupt {
			// Apply in memory for the current session without clobbering the
			// user's unparseable config.ron on disk.
			update(&mut self.config);
			return;
		}
		if let Err(error) = self.update_config_failable(&mut update) {
			log::error!("global config.ron save error: {error}");
			// Still apply in memory so the active session reflects the toggle.
			update(&mut self.config);
		}
	}

	fn update_config_failable(
		&mut self,
		mut update: impl FnMut(&mut GlobalConfig),
	) -> Result<()> {
		let path = self.global_file("config.ron")?;
		let dir = path
			.parent()
			.ok_or_else(|| anyhow::anyhow!("invalid config path"))?;
		// Lock a stable sidecar: config.ron itself is atomically replaced on save.
		let _lock = Self::acquire_config_lock(dir)?;
		let mut config = self.read_config()?;
		update(&mut config);
		Self::write_config_atomic(dir, &path, &config)?;
		self.config = config;
		Ok(())
	}

	fn save_repo_state_failable(&self) -> Result<()> {
		let path = Self::repo_state_file(&self.repo)?;
		let parent = path
			.parent()
			.ok_or_else(|| anyhow::anyhow!("invalid repo state path"))?;
		let data =
			to_string_pretty(&self.data, PrettyConfig::default())?;
		let mut file = tempfile::NamedTempFile::new_in(parent)?;
		file.write_all(data.as_bytes())?;
		file.persist(path)?;
		Ok(())
	}

	fn repo_state_file(repo: &RepoPathRef) -> Result<PathBuf> {
		let dir = repo_dir(&repo.borrow())?;
		Ok(dir.join("gitui"))
	}
}

#[cfg(test)]
mod tests {
	use super::{Options, RepoLocalState, SplitSlot};
	use crate::{app::Environment, ui::style::ThemePreset};
	use asyncgit::sync::RepoPath;
	use std::cell::RefCell;
	use tempfile::TempDir;

	#[test]
	fn external_diff_example_and_defaults() {
		use super::{ExternalDiffTool, GlobalConfig};
		let config: GlobalConfig =
			ron::from_str(include_str!("../external-diff.ron"))
				.unwrap();
		assert_eq!(
			config.external_diff_tool,
			Some(ExternalDiffTool::BeyondCompare)
		);
		let tools = config.external_diff_tools.unwrap();
		let beyondcompare = tools.beyondcompare.unwrap();
		assert_eq!(beyondcompare.command, "BComp.exe");
		assert_eq!(beyondcompare.args, vec!["{left}", "{right}"]);
		#[cfg(windows)]
		assert_eq!(
			beyondcompare,
			ExternalDiffTool::BeyondCompare.default_command()
		);
		let nvim = tools.nvim.unwrap();
		assert_eq!(
			nvim.command,
			ExternalDiffTool::Nvim.default_command().command
		);
		assert_eq!(
			nvim.args,
			ExternalDiffTool::Nvim.default_command().args
		);
		assert!(nvim.is_terminal(ExternalDiffTool::Nvim));
		assert_eq!(
			tools.vscode.unwrap(),
			ExternalDiffTool::Vscode.default_command()
		);
		let old: GlobalConfig =
			ron::from_str("(status_left_ratio: Some(40))").unwrap();
		assert_eq!(old.external_diff_tool, None);
		assert!(old.external_diff_tools.is_none());
	}

	#[test]
	fn external_diff_selection_persists() {
		use super::ExternalDiffTool;
		let td = TempDir::new().unwrap();
		init_repo(&td);
		let repo =
			RefCell::new(RepoPath::Path(td.path().to_path_buf()));
		let config_dir = Some(td.path().join("config"));
		let opts = Options::with_config_dir(
			repo.clone(),
			config_dir.clone(),
		);
		opts.borrow_mut()
			.set_external_diff_tool(ExternalDiffTool::Vscode);
		assert_eq!(
			Options::with_config_dir(repo, config_dir)
				.borrow()
				.external_diff_tool(),
			ExternalDiffTool::Vscode
		);
	}

	#[test]
	fn ai_commit_configuration_and_default_command() {
		use super::{
			AiCommitBackend, AiCommitCommand, GlobalConfig,
		};
		let config: GlobalConfig = ron::from_str(
			r#"(
				ai_commit_backend: Some(Command),
				ai_commit_command: Some((
					command: "my-agent",
					args: ["generate", "--quiet"],
				)),
			)"#,
		)
		.unwrap();
		assert_eq!(
			config.ai_commit_backend,
			Some(AiCommitBackend::Command)
		);
		assert_eq!(
			config.ai_commit_command,
			Some(AiCommitCommand {
				command: "my-agent".to_owned(),
				args: vec![
					"generate".to_owned(),
					"--quiet".to_owned()
				],
			})
		);

		let mut opts = Options::test_env();
		opts.set_ai_commit_backend(AiCommitBackend::Pi);
		let command = opts.ai_commit_command().unwrap();
		assert_eq!(command.command, "pi");
		assert!(command.args.contains(&"--print".to_owned()));
		assert!(command.args.contains(&"--no-tools".to_owned()));
		// PROMPT is sent on stdin by ai_commit::build_input, never duplicated in args.
		assert!(!command
			.args
			.contains(&crate::ai_commit::PROMPT.to_owned()));
	}

	#[test]
	fn ai_commit_selection_persists() {
		use super::AiCommitBackend;
		let td = TempDir::new().unwrap();
		init_repo(&td);
		let repo =
			RefCell::new(RepoPath::Path(td.path().to_path_buf()));
		let config_dir = Some(td.path().join("config"));
		let opts = Options::with_config_dir(
			repo.clone(),
			config_dir.clone(),
		);
		opts.borrow_mut().set_ai_commit_backend(AiCommitBackend::Pi);
		assert_eq!(
			Options::with_config_dir(repo, config_dir)
				.borrow()
				.ai_commit_backend(),
			AiCommitBackend::Pi
		);
	}

	#[test]
	fn migrates_legacy_options_ron_into_config_ron_and_backs_up() {
		use super::{AiCommitBackend, ExternalDiffTool};
		use crate::components::DiffMode;

		let td = TempDir::new().unwrap();
		init_repo(&td);
		let config_dir = td.path().join("config");
		std::fs::create_dir_all(&config_dir).unwrap();

		std::fs::write(
			config_dir.join("config.ron"),
			"(preview_tree_depth: Some(4), ai_commit_command: Some((command: \"custom-ai\", args: [\"--fast\"])))",
		)
		.unwrap();
		std::fs::write(
			config_dir.join("options.ron"),
			"(external_diff_tool: Some(Vscode), ai_commit_backend: Some(Command), diff_mode: Unified, mouse_support: true, status_left_ratio: Some(38))",
		)
		.unwrap();

		let repo =
			RefCell::new(RepoPath::Path(td.path().to_path_buf()));
		let opts = Options::with_config_dir(
			repo.clone(),
			Some(config_dir.clone()),
		);
		{
			let o = opts.borrow();
			assert_eq!(
				o.external_diff_tool(),
				ExternalDiffTool::Vscode
			);
			assert_eq!(
				o.ai_commit_backend(),
				AiCommitBackend::Command
			);
			assert_eq!(o.ai_commit_command().unwrap().command, "custom-ai");
			assert_eq!(o.diff_mode(), DiffMode::Unified);
			assert!(o.mouse_support());
			assert_eq!(o.split_ratio(SplitSlot::Status), 38);
			assert_eq!(o.preview_tree_depth(), 4);
		}

		// Legacy file moved to .bak and config.ron is unified.
		assert!(!config_dir.join("options.ron").exists());
		assert!(config_dir.join("options.ron.bak").exists());

		// Second open is idempotent and reads directly from unified config.ron.
		let opts2 = Options::with_config_dir(repo, Some(config_dir));
		assert_eq!(
			opts2.borrow().external_diff_tool(),
			ExternalDiffTool::Vscode
		);
		assert_eq!(opts2.borrow().preview_tree_depth(), 4);
	}

	#[test]
	fn malformed_config_ron_records_warning_and_is_not_overwritten() {
		let td = TempDir::new().unwrap();
		init_repo(&td);
		let config_dir = td.path().join("config");
		std::fs::create_dir_all(&config_dir).unwrap();
		let broken = "(this is not valid ron :::";
		std::fs::write(config_dir.join("config.ron"), broken)
			.unwrap();

		let repo =
			RefCell::new(RepoPath::Path(td.path().to_path_buf()));
		let opts = Options::with_config_dir(
			repo,
			Some(config_dir.clone()),
		);
		assert!(opts.borrow_mut().take_startup_warning().is_some());
		// Updating in-memory preference must not overwrite the user's broken file.
		opts.borrow_mut().set_theme_preset(ThemePreset::HighContrast);
		assert_eq!(
			opts.borrow().theme_preset(),
			ThemePreset::HighContrast
		);
		assert_eq!(
			std::fs::read_to_string(config_dir.join("config.ron"))
				.unwrap(),
			broken
		);
	}

	#[test]
	fn popup_preferences_are_global_and_repository_state_stays_local()
	{
		use super::{AiCommitBackend, ExternalDiffTool};
		use crate::components::DiffMode;
		use asyncgit::sync::ShowUntrackedFilesConfig;

		let (first_dir, _first_repo) = git2_testing::repo_init();
		let (second_dir, _second_repo) = git2_testing::repo_init();
		let config_dir = TempDir::new().unwrap();
		let config = "(status_left_ratio: Some(41), ai_commit_command: Some((command: \"my-agent\", args: [])))";
		std::fs::write(config_dir.path().join("config.ron"), config)
			.unwrap();
		let legacy = "(tab: 1, commit_msgs: [\"old message\"], commit_draft: Some(\"second draft\"), ai_commit_backend: Some(Disabled), external_diff_tool: Some(BeyondCompare), diff_mode: DeltaSideBySide, diff: (context: 99, interhunk_lines: 8, ignore_whitespace: false), status_show_untracked: Some(All))";
		std::fs::write(second_dir.path().join(".git/gitui"), legacy)
			.unwrap();
		let first_repo =
			RefCell::new(first_dir.path().to_path_buf().into());
		let second_repo =
			RefCell::new(second_dir.path().to_path_buf().into());
		let config_path = Some(config_dir.path().to_path_buf());
		let first = Options::with_config_dir(
			first_repo.clone(),
			config_path.clone(),
		);
		let second = Options::with_config_dir(
			second_repo.clone(),
			config_path.clone(),
		);
		{
			let mut options = first.borrow_mut();
			options.set_ai_commit_backend(AiCommitBackend::Pi);
			options.set_external_diff_tool(ExternalDiffTool::Vscode);
			options.set_status_show_untracked(Some(
				ShowUntrackedFilesConfig::No,
			));
			options.set_diff_mode(DiffMode::Unified);
			options.diff_toggle_whitespace();
			options.diff_context_change(true);
			options.diff_hunk_lines_change(true);
		}
		assert!(!first_dir.path().join(".git/gitui").exists());
		assert_eq!(
			std::fs::read_to_string(
				second_dir.path().join(".git/gitui")
			)
			.unwrap(),
			legacy
		);
		// Saving state from an older instance must not overwrite global choices.
		second.borrow_mut().set_current_tab(2);
		second.borrow_mut().diff_context_change(true);
		for repo in [first_repo, second_repo] {
			let options =
				Options::with_config_dir(repo, config_path.clone());
			let options = options.borrow();
			assert_eq!(
				options.ai_commit_backend(),
				AiCommitBackend::Pi
			);
			assert_eq!(
				options.external_diff_tool(),
				ExternalDiffTool::Vscode
			);
			assert!(
				options.status_show_untracked()
					== Some(ShowUntrackedFilesConfig::No)
			);
			assert_eq!(options.diff_mode(), DiffMode::Unified);
			let diff = options.diff_options();
			assert!(diff.ignore_whitespace);
			assert_eq!(diff.context, 5);
			assert_eq!(diff.interhunk_lines, 1);
			assert_eq!(options.split_ratio(SplitSlot::Status), 41);
		}
		let first_state = Options::read_repo_state(&RefCell::new(
			first_dir.path().to_path_buf().into(),
		));
		assert!(first_state.is_err());
		let second_state = Options::read_repo_state(&RefCell::new(
			second_dir.path().to_path_buf().into(),
		))
		.unwrap();
		assert_eq!(second_state.tab, 2);
		assert_eq!(second_state.commit_msgs, ["old message"]);
		assert_eq!(
			second_state.commit_draft.as_deref(),
			Some("second draft")
		);
		let saved_state = std::fs::read_to_string(
			second_dir.path().join(".git/gitui"),
		)
		.unwrap();
		assert!(!saved_state.contains("ai_commit_backend"));
		assert!(!saved_state.contains("diff_mode"));

		// Unified config.ron preserves custom command alongside updated preferences.
		let saved_global = std::fs::read_to_string(
			config_dir.path().join("config.ron"),
		)
		.unwrap();
		assert!(saved_global.contains("my-agent"));
		assert!(saved_global.contains("Vscode"));
		assert!(!config_dir.path().join("options.ron").exists());
	}

	#[test]
	fn concurrent_global_preference_updates_preserve_both_changes() {
		use super::{AiCommitBackend, ExternalDiffTool};
		use std::{sync::mpsc, thread, time::Duration};

		let config_dir = TempDir::new().unwrap();
		let first_path = config_dir.path().to_path_buf();
		let second_path = first_path.clone();
		let (first_entered_tx, first_entered_rx) = mpsc::channel();
		let (release_tx, release_rx) = mpsc::channel();
		let (second_started_tx, second_started_rx) = mpsc::channel();
		let (second_entered_tx, second_entered_rx) = mpsc::channel();
		let first = thread::spawn(move || {
			let mut options = Options::test_env();
			options.config_dir = Some(first_path);
			options
				.update_config_failable(|cfg| {
					cfg.ai_commit_backend = Some(AiCommitBackend::Pi);
					first_entered_tx.send(()).unwrap();
					release_rx
						.recv_timeout(Duration::from_secs(5))
						.unwrap();
				})
				.unwrap();
		});
		first_entered_rx
			.recv_timeout(Duration::from_secs(5))
			.unwrap();
		let second = thread::spawn(move || {
			let mut options = Options::test_env();
			options.config_dir = Some(second_path);
			second_started_tx.send(()).unwrap();
			options
				.update_config_failable(|cfg| {
					cfg.external_diff_tool =
						Some(ExternalDiffTool::Vscode);
					second_entered_tx.send(()).unwrap();
				})
				.unwrap();
		});
		second_started_rx
			.recv_timeout(Duration::from_secs(5))
			.unwrap();
		let second_was_blocked = matches!(
			second_entered_rx
				.recv_timeout(Duration::from_millis(150)),
			Err(mpsc::RecvTimeoutError::Timeout)
		);
		release_tx.send(()).unwrap();
		first.join().unwrap();
		second.join().unwrap();
		assert!(second_was_blocked);
		let mut options = Options::test_env();
		options.config_dir = Some(config_dir.path().to_path_buf());
		let cfg = options.read_config().unwrap();
		assert_eq!(cfg.ai_commit_backend, Some(AiCommitBackend::Pi));
		assert_eq!(
			cfg.external_diff_tool,
			Some(ExternalDiffTool::Vscode)
		);
	}

	fn init_repo(td: &TempDir) {
		for args in [
			&["init", "-q"][..],
			&["config", "user.email", "t@t.t"][..],
			&["config", "user.name", "t"][..],
		] {
			let status = std::process::Command::new("git")
				.args(args)
				.current_dir(td.path())
				.status()
				.unwrap();
			assert!(status.success(), "git {:?}", args);
		}
	}

	#[test]
	fn set_commit_draft_normalizes_empty_to_none() {
		let mut opts = Options::test_env();
		opts.set_commit_draft(Some("wip: draft".to_string()));
		assert_eq!(
			opts.commit_draft(),
			Some(&"wip: draft".to_string())
		);

		opts.set_commit_draft(Some(String::new()));
		assert_eq!(opts.commit_draft(), None);

		opts.set_commit_draft(None);
		assert_eq!(opts.commit_draft(), None);
	}

	#[test]
	fn clearing_draft_clears_cursor() {
		let mut opts = Options::test_env();
		opts.set_commit_draft(Some("wip: draft".to_string()));
		opts.set_commit_draft_cursor(Some((2, 5)));
		assert_eq!(opts.commit_draft_cursor(), Some((2, 5)));

		opts.set_commit_draft(Some(String::new()));
		assert_eq!(opts.commit_draft(), None);
		assert_eq!(opts.commit_draft_cursor(), None);

		opts.set_commit_draft_cursor(Some((1, 1)));
		assert_eq!(opts.commit_draft_cursor(), None);
	}

	#[test]
	fn commit_draft_absent_in_old_options_file_defaults_to_none() {
		let old_ron = r#"(
            tab: 1,
            diff: (
                context: 3,
                interhunk_lines: 0,
                ignore_whitespace: false,
            ),
            status_show_untracked: None,
            commit_msgs: [],
            diff_mode: Unified,
        )"#;
		let data: RepoLocalState = ron::from_str(old_ron).unwrap();
		assert_eq!(data.commit_draft, None);
		assert_eq!(data.commit_draft_cursor, None);
		assert_eq!(data.tab, 1);
	}

	#[test]
	fn commit_draft_persists_to_disk() {
		let td = TempDir::new().unwrap();
		init_repo(&td);

		let repo =
			RefCell::new(RepoPath::Path(td.path().to_path_buf()));

		let opts1 = Options::new(repo);
		opts1.borrow_mut().set_commit_draft_with_cursor(
			Some("wip: from disk".to_string()),
			Some((1, 3)),
		);
		drop(opts1);

		let opts2 = Options::new(RefCell::new(RepoPath::Path(
			td.path().to_path_buf(),
		)));
		assert_eq!(
			opts2.borrow().commit_draft(),
			Some(&"wip: from disk".to_string()),
		);
		assert_eq!(
			opts2.borrow().commit_draft_cursor(),
			Some((1, 3))
		);

		opts2.borrow_mut().set_commit_draft(None);
		drop(opts2);

		let opts3 = Options::new(RefCell::new(RepoPath::Path(
			td.path().to_path_buf(),
		)));
		assert_eq!(opts3.borrow().commit_draft(), None);
		assert_eq!(opts3.borrow().commit_draft_cursor(), None);
	}

	#[test]
	fn commit_popup_open_restores_draft() {
		use crate::popups::CommitPopup;

		let td = TempDir::new().unwrap();
		init_repo(&td);

		let mut env = Environment::test_env();
		env.repo =
			RefCell::new(RepoPath::Path(td.path().to_path_buf()));

		env.options.borrow_mut().set_commit_draft_with_cursor(
			Some("wip: popup restore".to_string()),
			Some((0, 5)),
		);

		let mut popup = CommitPopup::new(&env);
		popup.open(None).unwrap();

		assert_eq!(
			popup.get_text(),
			"wip: popup restore",
			"open() should restore the persisted draft in Normal mode"
		);
		assert_eq!(
			popup.cursor(),
			Some((0, 5)),
			"open() should restore the saved cursor position"
		);
	}

	#[test]
	fn commit_popup_reopen_in_same_session_restores_cursor() {
		use crate::popups::CommitPopup;

		let td = TempDir::new().unwrap();
		init_repo(&td);

		let mut env = Environment::test_env();
		env.repo =
			RefCell::new(RepoPath::Path(td.path().to_path_buf()));

		let mut popup = CommitPopup::new(&env);
		popup.open(None).unwrap();
		popup.text_input_mut().set_text("wip".to_string());
		popup.text_input_mut().set_cursor(0, 3);
		assert_eq!(popup.cursor(), Some((0, 3)));

		popup.persist_draft();
		popup.hide_for_test();

		popup.open(None).unwrap();
		assert_eq!(popup.get_text(), "wip");
		assert_eq!(
			popup.cursor(),
			Some((0, 3)),
			"reopen in same session should restore cached cursor"
		);
	}

	#[test]
	fn old_split_widths_are_inherited_once() -> anyhow::Result<()> {
		let mut options = Options::test_env();
		let dir = options.config_dir.as_ref().expect("test config");
		std::fs::create_dir_all(dir)?;
		std::fs::write(
			dir.join("config.ron"),
			"(log_left_ratio: Some(37), detail_left_ratio: Some(46), refs_left_ratio: Some(22))",
		)?;
		options.config = options.read_config()?;

		options.preview_split_ratio(SplitSlot::Log, 32);
		assert_eq!(options.split_ratio(SplitSlot::Stashes), 37);
		assert_eq!(options.split_ratio(SplitSlot::Lfs), 37);
		assert_eq!(options.split_ratio(SplitSlot::Files), 46);
		assert_eq!(options.read_config()?.log_left_ratio, Some(37));
		options.save_preferences_now();
		options.adjust_split_ratio(SplitSlot::Detail, 5);

		let saved = options.read_config()?;
		assert_eq!(saved.log_left_ratio, Some(32));
		assert_eq!(saved.refs_left_ratio, Some(22));
		assert_eq!(saved.stashes_left_ratio, Some(37));
		assert_eq!(saved.lfs_left_ratio, Some(37));
		assert_eq!(saved.files_left_ratio, Some(46));
		assert_eq!(saved.detail_left_ratio, Some(51));
		Ok(())
	}

	#[test]
	fn split_ratios_clamp_and_persist_independently() {
		let mut options = Options::test_env();
		let widths = [
			(SplitSlot::Status, 30),
			(SplitSlot::Log, 35),
			(SplitSlot::Refs, 40),
			(SplitSlot::Files, 45),
			(SplitSlot::Stashes, 50),
			(SplitSlot::Lfs, 55),
			(SplitSlot::Detail, 60),
		];
		for (slot, width) in widths {
			assert_eq!(options.adjust_split_ratio(slot, -100), 15);
			options.preview_split_ratio(slot, 100);
			assert_eq!(options.split_ratio(slot), 75);
			options.preview_split_ratio(slot, width);
		}
		options.save_preferences_now();
		let reloaded = Options::with_config_dir(
			options.repo.clone(),
			options.config_dir.clone(),
		);
		for (slot, width) in widths {
			assert_eq!(reloaded.borrow().split_ratio(slot), width);
		}
	}

	#[test]
	fn save_preferences_now_persists_preview_ratios_without_clobbering_other_fields()
	{
		use super::ExternalDiffTool;

		let td = TempDir::new().unwrap();
		init_repo(&td);
		let repo =
			RefCell::new(RepoPath::Path(td.path().to_path_buf()));
		let config_dir = Some(td.path().join("config"));
		let opts1 = Options::with_config_dir(
			repo.clone(),
			config_dir.clone(),
		);
		let opts2 = Options::with_config_dir(
			repo.clone(),
			config_dir.clone(),
		);

		// Another instance changes external_diff_tool on disk after opts1 loaded.
		opts2
			.borrow_mut()
			.set_external_diff_tool(ExternalDiffTool::Vscode);

		// opts1 drags split ratios and saves: must NOT revert external_diff_tool!
		{
			let mut o = opts1.borrow_mut();
			o.preview_split_ratio(SplitSlot::Status, 35);
			o.preview_split_ratio(SplitSlot::Log, 42);
			o.preview_split_ratio(SplitSlot::Detail, 28);
			o.save_preferences_now();
			assert_eq!(o.split_ratio(SplitSlot::Status), 35);
			assert_eq!(o.split_ratio(SplitSlot::Log), 42);
			assert_eq!(o.split_ratio(SplitSlot::Detail), 28);
		}

		let reloaded = Options::with_config_dir(repo, config_dir);
		assert_eq!(
			reloaded.borrow().split_ratio(SplitSlot::Status),
			35
		);
		assert_eq!(reloaded.borrow().split_ratio(SplitSlot::Log), 42);
		assert_eq!(
			reloaded.borrow().split_ratio(SplitSlot::Detail),
			28
		);
		assert_eq!(
			reloaded.borrow().external_diff_tool(),
			ExternalDiffTool::Vscode
		);
	}
}
