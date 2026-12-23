//! Wonderland's own --help and --version, and the command lines the reference
//! answers with its usage text (suite/README.md).
use std::process::{Command, Output};

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_psfaddtable"))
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
            text(&help.stdout).starts_with("Usage: psfaddtable"),
            "{spelling}"
        );
        assert!(help.stderr.is_empty(), "{spelling}");
    }
    for spelling in ["--version", "-V"] {
        let version = run(&[spelling]);
        assert_eq!(version.status.code(), Some(0), "{spelling}");
        assert_eq!(
            text(&version.stdout),
            concat!("psfaddtable (Wonderland) ", env!("CARGO_PKG_VERSION"), "\n"),
            "{spelling}"
        );
        assert!(version.stderr.is_empty(), "{spelling}");
    }
}

#[test]
fn a_usage_error_gives_the_usage_line() {
    for args in [&[][..], &["a", "b"], &["a", "b", "c", "d"]] {
        let out = run(args);
        assert_eq!(out.status.code(), Some(64), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        assert_eq!(
            text(&out.stderr),
            "Usage: psfaddtable infont intable outfont\n",
            "{args:?}"
        );
    }
}

#[test]
fn a_table_line_is_reported() {
    let directory = std::env::temp_dir().join(format!("psfaddtable-{}", std::process::id()));
    std::fs::create_dir(&directory).unwrap();
    let path = |name: &str| directory.join(name).to_str().unwrap().to_owned();
    let (font, table, out) = (path("font"), path("table"), path("out"));
    let glyphs = [&b"\x36\x04\x00\x01"[..], &[0; 256]].concat();
    std::fs::write(&font, glyphs).unwrap();
    for (line, message, status) in [
        ("1 U+0041 65 # c\n", "trailing junk (65 # c) ignored", 0),
        ("256 U+0041\n", "Glyph number (0x100) past end of font", 65),
        (
            "0-1\n",
            "Corresponding to a range of font positions, there should be a Unicode range",
            65,
        ),
    ] {
        std::fs::write(&table, line).unwrap();
        let run = run(&[&font, &table, &out]);
        assert_eq!(run.status.code(), Some(status), "{line}");
        assert_eq!(text(&run.stderr), format!("psfaddtable: {message}\n"));
        // A fault leaves the output empty; ignored text does not.
        let length = std::fs::metadata(&out).unwrap().len();
        assert_eq!(length > 0, status == 0, "{line}");
    }
    std::fs::remove_dir_all(&directory).unwrap();
}
