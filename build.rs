use chrono::Local;
use std::path::Path;

fn main() {
	let version = env!("CARGO_PKG_VERSION");
	let built_at = Local::now().format("%Y-%m-%d %H:%M:%S %:z");
	println!("cargo:rustc-env=GITUI_BUILD_NAME={version} (built {built_at})");

	// Include local dependencies when building from the workspace.
	for path in [
		"build.rs",
		"Cargo.toml",
		"Cargo.lock",
		"src",
		"asyncgit",
		"filetreelist",
		"git2-hooks",
		"scopetime",
	] {
		if Path::new(path).exists() {
			println!("cargo:rerun-if-changed={path}");
		}
	}
}
