//! Our own version and help texts, which no reference can supply.
use std::process::Command;

fn ss(option: &str) -> (String, String, Option<i32>) {
    let out = Command::new(env!("CARGO_BIN_EXE_ss"))
        .arg(option)
        .output()
        .unwrap();
    let text = |b| String::from_utf8(b).unwrap();
    (text(out.stdout), text(out.stderr), out.status.code())
}

#[test]
fn the_version_is_our_own() {
    let line = concat!("ss (Wonderland) ", env!("CARGO_PKG_VERSION"), "\n");
    for option in ["-V", "--version"] {
        assert_eq!(
            ss(option),
            (line.into(), String::new(), Some(0)),
            "{option}"
        );
    }
}

#[test]
fn help_goes_to_standard_output() {
    for option in ["-h", "--help"] {
        let want = include_str!("help.txt");
        assert_eq!(
            ss(option),
            (want.into(), String::new(), Some(0)),
            "{option}"
        );
    }
}
