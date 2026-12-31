use std::process::Command;

fn output(flag: &str) -> String {
	let result = Command::new(env!("CARGO_BIN_EXE_gitui"))
		.arg(flag)
		.output()
		.unwrap();
	assert!(result.status.success(), "{flag} failed");
	String::from_utf8(result.stdout).unwrap()
}

#[test]
fn version_is_consistent_across_commands() {
	let version = output("--version");
	let version = version.trim();
	let timestamp = version
		.strip_prefix(concat!(
			"gitui ",
			env!("CARGO_PKG_VERSION"),
			" (built "
		))
		.and_then(|s| s.strip_suffix(')'))
		.expect("expected a version and build timestamp");
	chrono::DateTime::parse_from_str(
		timestamp,
		"%Y-%m-%d %H:%M:%S %:z",
	)
	.unwrap();

	assert_eq!(output("-V").trim(), version);
	assert_eq!(output("--help").lines().next(), Some(version));
	assert!(output("--bugreport")
		.lines()
		.any(|line| line == version));
}
