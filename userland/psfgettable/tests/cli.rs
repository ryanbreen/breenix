//! Wonderland's own --help and --version, and the command lines the reference
//! answers with its usage text (suite/README.md).
use std::process::{Command, Output};

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_psfgettable"))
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
            text(&help.stdout).starts_with("Usage: psfgettable"),
            "{spelling}"
        );
        assert!(help.stderr.is_empty(), "{spelling}");
    }
    for spelling in ["--version", "-V"] {
        let version = run(&[spelling]);
        assert_eq!(version.status.code(), Some(0), "{spelling}");
        assert_eq!(
            text(&version.stdout),
            concat!("psfgettable (Wonderland) ", env!("CARGO_PKG_VERSION"), "\n"),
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
            "Usage: psfgettable infont [outtable]\n",
            "{args:?}"
        );
    }
}

#[test]
fn a_damaged_font_is_explained() {
    let directory = std::env::temp_dir().join(format!("psfgettable-{}", std::process::id()));
    std::fs::create_dir(&directory).unwrap();
    let font = directory.join("font");
    let name = font.to_str().unwrap();
    let short = [&b"\x36\x04\x02\x01"[..], &[0; 256]].concat();
    for (bytes, detail) in [
        (&b"\x36\x04\x06\x01"[..], "Unsupported psf file mode (6)"),
        (b"\x36\x04\x00\x01x", "Input file: bad input length (5)"),
        (&short, "short unicode table"),
    ] {
        std::fs::write(&font, bytes).unwrap();
        let out = run(&[name]);
        assert_eq!(out.status.code(), Some(65), "{detail}");
        assert!(out.stdout.is_empty(), "{detail}");
        assert_eq!(
            text(&out.stderr),
            format!("psfgettable: {detail}\npsfgettable: Bad magic number on {name}\n")
        );
    }
    std::fs::remove_dir_all(&directory).unwrap();
}
