//! Wonderland's own --help and --version, and the command lines the reference
//! answers with its usage text (suite/README.md).
use std::process::{Command, Output};

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_showconsolefont"))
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
            text(&help.stdout).starts_with("Usage: showconsolefont"),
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
                "showconsolefont (Wonderland) ",
                env!("CARGO_PKG_VERSION"),
                "\n"
            ),
            "{spelling}"
        );
        assert!(version.stderr.is_empty(), "{spelling}");
    }
}

#[test]
fn usage_errors_give_the_help_on_standard_error() {
    let help = run(&["--help"]).stdout;
    let cases: &[(&[&str], &str)] = &[
        (&["-x"], "showconsolefont: invalid option -- 'x'\n"),
        (
            &["--bogus"],
            "showconsolefont: unrecognized option '--bogus'\n",
        ),
        (&["extra"], ""),
    ];
    for (args, first) in cases {
        let out = run(args);
        assert_eq!(out.status.code(), Some(64), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        let expected = format!("{first}{}", text(&help));
        assert_eq!(text(&out.stderr), expected, "{args:?}");
    }
}
