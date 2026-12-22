//! Wonderland's own --help and --version, and the command lines the
//! reference answers with its usage text. bcapture does not record usage
//! text, and the version line is Wonderland's, so these are host tests
//! rather than suite cases (suite/README.md).
use std::process::{Command, Output};

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_kbdrate"))
        .args(args)
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap()
}

#[test]
fn help_and_version_go_to_standard_output() {
    let help = run(&["--help"]);
    assert_eq!(help.status.code(), Some(0));
    assert!(text(&help.stdout).starts_with("Usage: kbdrate "));
    assert!(help.stderr.is_empty());
    for spelling in ["--version"] {
        let version = run(&[spelling]);
        assert_eq!(version.status.code(), Some(0), "{spelling}");
        assert_eq!(
            text(&version.stdout),
            concat!("kbdrate (Wonderland) ", env!("CARGO_PKG_VERSION"), "\n"),
            "{spelling}"
        );
        assert!(version.stderr.is_empty(), "{spelling}");
    }
}

#[test]
fn usage_errors_give_the_help_on_standard_error() {
    let help = run(&["--help"]).stdout;
    for (args, first, status) in [
        (
            &["--bogus"][..],
            Some("kbdrate: unrecognized option '--bogus'"),
            64,
        ),
        (
            &["-r"][..],
            Some("kbdrate: option requires an argument -- 'r'"),
            64,
        ),
    ] {
        let out = run(args);
        assert_eq!(out.status.code(), Some(status), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        let expected = match first {
            Some(first) => format!("{first}\n{}", text(&help)),
            None => text(&help).to_owned(),
        };
        assert_eq!(text(&out.stderr), expected, "{args:?}");
    }
}
