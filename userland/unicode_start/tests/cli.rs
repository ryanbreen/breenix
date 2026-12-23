//! Wonderland's own --help and --version (suite/README.md).
use std::process::{Command, Output};

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_unicode_start"))
        .args(args)
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap()
}

#[test]
fn help_and_version_go_to_standard_output() {
    for spelling in ["--help", "-h"] {
        let help = run(&[spelling]);
        assert_eq!(help.status.code(), Some(0), "{spelling}");
        assert!(
            text(&help.stdout).starts_with("Usage: unicode_start"),
            "{spelling}"
        );
        assert!(help.stderr.is_empty(), "{spelling}");
    }
    for spelling in ["--version", "-V"] {
        let version = run(&[spelling]);
        assert_eq!(version.status.code(), Some(0), "{spelling}");
        assert_eq!(
            text(&version.stdout),
            concat!(
                "unicode_start (Wonderland) ",
                env!("CARGO_PKG_VERSION"),
                "\n"
            ),
            "{spelling}"
        );
        assert!(version.stderr.is_empty(), "{spelling}");
    }
}
