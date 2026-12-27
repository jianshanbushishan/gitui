use anyhow::{anyhow, Result};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use which::which;

fn exec_copy_bytes(
	command: &str,
	args: &[&str],
	bytes: &[u8],
	pipe_stderr: bool,
) -> Result<()> {
	let binary = which(command)
		.ok()
		.unwrap_or_else(|| PathBuf::from(command));

	let mut cmd = Command::new(binary);
	cmd.args(args)
		.stdin(Stdio::piped())
		.stdout(Stdio::null())
		.stderr(if pipe_stderr {
			Stdio::piped()
		} else {
			Stdio::null()
		});
	#[cfg(windows)]
	{
		use std::os::windows::process::CommandExt;
		const CREATE_NO_WINDOW: u32 = 0x0800_0000;
		cmd.creation_flags(CREATE_NO_WINDOW);
	}

	let mut process = cmd
		.spawn()
		.map_err(|e| anyhow!("`{command:?}`: {e:?}"))?;

	{
		let mut stdin = process
			.stdin
			.take()
			.ok_or_else(|| anyhow!("`{command:?}`"))?;
		stdin
			.write_all(bytes)
			.map_err(|e| anyhow!("`{command:?}`: {e:?}"))?;
	}

	let out = process
		.wait_with_output()
		.map_err(|e| anyhow!("`{command:?}`: {e:?}"))?;

	if out.status.success() {
		Ok(())
	} else {
		let msg = if out.stderr.is_empty() {
			format!("{}", out.status).into()
		} else {
			String::from_utf8_lossy(&out.stderr)
		};
		Err(anyhow!("`{command:?}`: {msg}"))
	}
}

#[cfg(unix)]
fn exec_copy_with_args(
	command: &str,
	args: &[&str],
	text: &str,
	pipe_stderr: bool,
) -> Result<()> {
	exec_copy_bytes(command, args, text.as_bytes(), pipe_stderr)
}

#[cfg(any(windows, all(target_family = "unix", not(target_os = "macos"))))]
fn encode_utf16le_bom(text: &str) -> Vec<u8> {
	let mut bytes = Vec::with_capacity(2 + text.len() * 2);
	bytes.extend_from_slice(&[0xFF, 0xFE]);
	for unit in text.encode_utf16() {
		bytes.extend_from_slice(&unit.to_le_bytes());
	}
	bytes
}

// Implementation taken from https://crates.io/crates/wsl.
// Using /proc/sys/kernel/osrelease as an authoritative source
// based on this comment: https://github.com/microsoft/WSL/issues/423#issuecomment-221627364
#[cfg(all(target_family = "unix", not(target_os = "macos")))]
fn is_wsl() -> bool {
	if let Ok(b) = std::fs::read("/proc/sys/kernel/osrelease") {
		if let Ok(s) = std::str::from_utf8(&b) {
			let a = s.to_ascii_lowercase();
			return a.contains("microsoft") || a.contains("wsl");
		}
	}
	false
}

// Copy text using escape sequence Ps = 5 2 (with tmux/screen passthrough and
// explicit flush so terminals receive the sequence immediately).
#[cfg(any(
	all(target_family = "unix", not(target_os = "macos")),
	test
))]
fn copy_string_osc52(text: &str, out: &mut impl Write) -> Result<()> {
	use base64::prelude::{Engine, BASE64_STANDARD};
	const OSC52_DESTINATION_CLIPBOARD: char = 'c';
	let encoded = BASE64_STANDARD.encode(text);
	if std::env::var_os("TMUX").is_some() {
		write!(
			out,
			"\x1bPtmux;\x1b\x1b]52;{OSC52_DESTINATION_CLIPBOARD};{encoded}\x07\x1b\\"
		)?;
	} else {
		write!(
			out,
			"\x1b]52;{OSC52_DESTINATION_CLIPBOARD};{encoded}\x07"
		)?;
	}
	out.flush()?;
	Ok(())
}

#[cfg(all(target_family = "unix", not(target_os = "macos")))]
fn copy_string_wayland(text: &str) -> Result<()> {
	if exec_copy_with_args("wl-copy", &[], text, false).is_ok() {
		return Ok(());
	}

	copy_string_osc52(text, &mut std::io::stdout())
}

#[cfg(all(target_family = "unix", not(target_os = "macos")))]
fn copy_string_x(text: &str) -> Result<()> {
	if exec_copy_with_args(
		"xclip",
		&["-selection", "clipboard"],
		text,
		false,
	)
	.is_ok()
	{
		return Ok(());
	}

	if exec_copy_with_args("xsel", &["--clipboard"], text, true)
		.is_ok()
	{
		return Ok(());
	}

	copy_string_osc52(text, &mut std::io::stdout())
}

#[cfg(all(target_family = "unix", not(target_os = "macos")))]
pub fn copy_string(text: &str) -> Result<()> {
	if std::env::var("WAYLAND_DISPLAY").is_ok() {
		return copy_string_wayland(text);
	}

	if is_wsl() {
		let bytes = encode_utf16le_bom(text);
		return exec_copy_bytes("clip.exe", &[], &bytes, false);
	}

	copy_string_x(text)
}

#[cfg(target_os = "macos")]
pub fn copy_string(text: &str) -> Result<()> {
	exec_copy_with_args("pbcopy", &[], text, true)
}

#[cfg(windows)]
pub fn copy_string(text: &str) -> Result<()> {
	// `clip.exe` decodes UTF-16LE with BOM cleanly regardless of the Windows
	// OEM/ANSI console codepage, preserving CJK and Unicode characters.
	let bytes = encode_utf16le_bom(text);
	exec_copy_bytes("clip", &[], &bytes, true)
}

#[cfg(test)]
mod tests {
	#[test]
	fn test_copy_string_osc52() {
		let mut buffer = Vec::<u8>::new();
		{
			let mut cursor = std::io::Cursor::new(&mut buffer);
			super::copy_string_osc52("foo", &mut cursor).unwrap();
		}
		let output = String::from_utf8(buffer).unwrap();
		if std::env::var_os("TMUX").is_some() {
			assert_eq!(output, "\x1bPtmux;\x1b\x1b]52;c;Zm9v\x07\x1b\\");
		} else {
			assert_eq!(output, "\x1b]52;c;Zm9v\x07");
		}
	}

	#[cfg(windows)]
	#[test]
	fn utf16le_bom_preserves_cjk() {
		let bytes = super::encode_utf16le_bom("中文测试");
		assert_eq!(&bytes[..2], &[0xFF, 0xFE]);
		let units: Vec<u16> = bytes[2..]
			.chunks_exact(2)
			.map(|c| u16::from_le_bytes([c[0], c[1]]))
			.collect();
		assert_eq!(String::from_utf16(&units).unwrap(), "中文测试");
	}
}
