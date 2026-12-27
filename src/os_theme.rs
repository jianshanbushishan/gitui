//! Lightweight, bounded-time detection of the OS light/dark color scheme
//! used solely as the default palette when `ThemePreset::Auto` is active.
//! Never overrides an explicit user theme or external tool configuration.

use std::sync::OnceLock;

/// The OS color scheme as detected at launch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ColorScheme {
	Light,
	Dark,
	/// Detection is unavailable or timed out.
	#[default]
	Unknown,
}

static COLOR_SCHEME: OnceLock<ColorScheme> = OnceLock::new();

/// Pin the detected scheme once at startup.
pub fn set(scheme: ColorScheme) {
	let _ = COLOR_SCHEME.set(scheme);
}

/// The scheme detected at startup.
pub fn get() -> ColorScheme {
	COLOR_SCHEME.get().copied().unwrap_or_default()
}

/// Detect the OS color scheme with strict timeouts so headless/SSH machines
/// never stall on startup.
#[allow(clippy::missing_const_for_fn)]
pub fn detect_color_scheme() -> ColorScheme {
	#[cfg(windows)]
	{
		detect_windows_color_scheme()
	}

	#[cfg(target_os = "macos")]
	{
		detect_macos_color_scheme()
	}

	#[cfg(target_os = "linux")]
	{
		detect_linux_color_scheme()
	}

	#[cfg(not(any(
		windows,
		target_os = "macos",
		target_os = "linux"
	)))]
	{
		ColorScheme::Unknown
	}
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn run_with_timeout(
	program: &str,
	args: &[&str],
	timeout_ms: u64,
) -> Option<String> {
	use std::{
		process::{Command, Stdio},
		time::{Duration, Instant},
	};

	let mut cmd = Command::new(program);
	cmd.args(args)
		.stdin(Stdio::null())
		.stdout(Stdio::piped())
		.stderr(Stdio::null());
	#[cfg(windows)]
	{
		use std::os::windows::process::CommandExt;
		const CREATE_NO_WINDOW: u32 = 0x0800_0000;
		cmd.creation_flags(CREATE_NO_WINDOW);
	}
	let mut child = cmd.spawn().ok()?;
	let deadline = Instant::now() + Duration::from_millis(timeout_ms);
	loop {
		match child.try_wait() {
			Ok(Some(status)) if status.success() => {
				let output = child.wait_with_output().ok()?;
				return String::from_utf8(output.stdout).ok();
			}
			Ok(Some(_)) => return None,
			Ok(None) if Instant::now() < deadline => {
				std::thread::sleep(Duration::from_millis(5));
			}
			_ => {
				let _ = child.kill();
				let _ = child.wait();
				return None;
			}
		}
	}
}

#[cfg(windows)]
fn parse_windows_reg_scheme(output: &str) -> ColorScheme {
	for line in output.lines() {
		let tokens: Vec<_> = line.split_whitespace().collect();
		if tokens
			.first()
			.is_some_and(|k| k.eq_ignore_ascii_case("AppsUseLightTheme"))
		{
			if let Some(val) = tokens.last() {
				if val.eq_ignore_ascii_case("0x1") {
					return ColorScheme::Light;
				}
				if val.eq_ignore_ascii_case("0x0") {
					return ColorScheme::Dark;
				}
			}
		}
	}
	ColorScheme::Unknown
}

#[cfg(windows)]
fn detect_windows_color_scheme() -> ColorScheme {
	run_with_timeout(
		"reg",
		&[
			"query",
			"HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize",
			"/v",
			"AppsUseLightTheme",
		],
		150,
	)
	.map_or(ColorScheme::Unknown, |s| parse_windows_reg_scheme(&s))
}

#[cfg(target_os = "macos")]
fn detect_macos_color_scheme() -> ColorScheme {
	match run_with_timeout(
		"defaults",
		&["read", "-g", "AppleInterfaceStyle"],
		150,
	) {
		Some(out) if out.trim().eq_ignore_ascii_case("Dark") => {
			ColorScheme::Dark
		}
		// macOS removes AppleInterfaceStyle when set to Light.
		None => ColorScheme::Light,
		_ => ColorScheme::Unknown,
	}
}

#[cfg(target_os = "linux")]
fn parse_portal_scheme(output: &str) -> ColorScheme {
	let words: Vec<_> = output.split_whitespace().collect();
	match words.as_slice() {
		["v", "v", "u", "1"] | ["v", "u", "1"] => ColorScheme::Dark,
		["v", "v", "u", "2"] | ["v", "u", "2"] => ColorScheme::Light,
		_ => ColorScheme::Unknown,
	}
}

#[cfg(target_os = "linux")]
fn parse_gsettings_scheme(output: &str) -> ColorScheme {
	match output.trim() {
		"'prefer-light'" => ColorScheme::Light,
		"'prefer-dark'" => ColorScheme::Dark,
		_ => ColorScheme::Unknown,
	}
}

#[cfg(target_os = "linux")]
fn detect_linux_color_scheme() -> ColorScheme {
	// Skip desktop queries on headless / SSH sessions (0ms startup cost).
	if std::env::var_os("DISPLAY").is_none()
		&& std::env::var_os("WAYLAND_DISPLAY").is_none()
		&& std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none()
	{
		return ColorScheme::Unknown;
	}

	let portal = run_with_timeout(
		"busctl",
		&[
			"--user",
			"--timeout=1",
			"call",
			"org.freedesktop.portal.Desktop",
			"/org/freedesktop/portal/desktop",
			"org.freedesktop.portal.Settings",
			"Read",
			"ss",
			"org.freedesktop.appearance",
			"color-scheme",
		],
		150,
	)
	.map_or(ColorScheme::Unknown, |s| parse_portal_scheme(&s));
	if portal != ColorScheme::Unknown {
		return portal;
	}

	run_with_timeout(
		"gsettings",
		&["get", "org.gnome.desktop.interface", "color-scheme"],
		150,
	)
	.map_or(ColorScheme::Unknown, |s| parse_gsettings_scheme(&s))
}

#[cfg(test)]
mod tests {
	use super::ColorScheme;

	#[cfg(windows)]
	#[test]
	fn windows_reg_values() {
		use super::parse_windows_reg_scheme;
		assert_eq!(
			parse_windows_reg_scheme(
				"    AppsUseLightTheme    REG_DWORD    0x1\n"
			),
			ColorScheme::Light
		);
		assert_eq!(
			parse_windows_reg_scheme(
				"    AppsUseLightTheme    REG_DWORD    0x0\n"
			),
			ColorScheme::Dark
		);
		assert_eq!(
			parse_windows_reg_scheme("unrelated 0x1"),
			ColorScheme::Unknown
		);
	}

	#[cfg(target_os = "linux")]
	#[test]
	fn linux_settings_values() {
		use super::{parse_gsettings_scheme, parse_portal_scheme};
		assert_eq!(parse_portal_scheme("v v u 1"), ColorScheme::Dark);
		assert_eq!(
			parse_portal_scheme("v v u 2\n"),
			ColorScheme::Light
		);
		assert_eq!(
			parse_gsettings_scheme("'prefer-light'\n"),
			ColorScheme::Light
		);
		assert_eq!(
			parse_gsettings_scheme("'prefer-dark'"),
			ColorScheme::Dark
		);
	}
}
