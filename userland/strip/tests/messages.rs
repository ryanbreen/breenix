//! The texts that are our own, so no captured case holds them.
use std::process::Command;

fn run(option: &str) -> String {
    let done = Command::new(env!("CARGO_BIN_EXE_strip"))
        .arg(option)
        .output()
        .unwrap();
    assert!(done.status.success() && done.stderr.is_empty(), "{option}");
    String::from_utf8(done.stdout).unwrap()
}

#[test]
fn help_version_and_info() {
    for option in ["--help", "-h"] {
        assert!(run(option).starts_with("Usage: strip "), "{option}");
    }
    let first = concat!("strip (Wonderland) ", env!("CARGO_PKG_VERSION"), "\n");
    for option in ["--version", "-V"] {
        assert!(run(option).starts_with(first), "{option}");
    }
    assert!(run("--info").contains("elf64-littleaarch64"));
}
