//! The texts that are our own, so no captured case holds them.
use std::process::Command;

fn run(option: &str) -> String {
    let done = Command::new(env!("CARGO_BIN_EXE_nm"))
        .arg(option)
        .output()
        .unwrap();
    assert!(done.status.success() && done.stderr.is_empty(), "{option}");
    String::from_utf8(done.stdout).unwrap()
}

#[test]
fn help_and_version() {
    for option in ["--help", "-h"] {
        assert!(run(option).starts_with("Usage: nm "), "{option}");
    }
    let first = concat!("nm (Wonderland) ", env!("CARGO_PKG_VERSION"), "\n");
    for option in ["--version", "-V"] {
        assert!(run(option).starts_with(first), "{option}");
    }
}
