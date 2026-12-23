//! Wonderland's own --help and --version, and the command lines the reference
//! answers with its usage text (suite/README.md).
use std::process::{Command, Output};

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_psfstriptable"))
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
            text(&help.stdout).starts_with("Usage: psfstriptable"),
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
                "psfstriptable (Wonderland) ",
                env!("CARGO_PKG_VERSION"),
                "\n"
            ),
            "{spelling}"
        );
        assert!(version.stderr.is_empty(), "{spelling}");
    }
}

#[test]
fn a_usage_error_gives_the_usage_line() {
    for args in [&[][..], &["a", "b", "c"], &["a", "b", "c", "d"]] {
        let out = run(args);
        assert_eq!(out.status.code(), Some(64), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        assert_eq!(
            text(&out.stderr),
            "Usage: psfstriptable infont outfont\n",
            "{args:?}"
        );
    }
}

#[test]
fn a_font_on_standard_input_is_not_emptied() {
    let path = std::env::temp_dir().join(format!("psfstriptable-{}", std::process::id()));
    let font = [&b"\x36\x04\x00\x01"[..], &[0; 256]].concat();
    std::fs::write(&path, &font).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_psfstriptable"))
        .arg("-")
        .arg(&path)
        .stdin(std::fs::File::open(&path).unwrap())
        .output()
        .unwrap();
    let kept = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    assert_eq!(out.status.code(), Some(73));
    let name = path.display();
    let message =
        format!("psfstriptable: Unable to open file: {name}: Same file as standard input\n");
    assert_eq!(text(&out.stderr), message);
    assert_eq!(kept, font);
}
