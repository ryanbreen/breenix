//! Wonderland's own --help and --version, and the command lines the reference
//! answers with its usage text (suite/README.md).
use std::process::{Command, Output};

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_psfxtable"))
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
            text(&help.stdout).starts_with("Usage: psfxtable"),
            "{spelling}"
        );
        assert!(help.stderr.is_empty(), "{spelling}");
    }
    for spelling in ["--version", "-V"] {
        let version = run(&[spelling]);
        assert_eq!(version.status.code(), Some(0), "{spelling}");
        assert_eq!(
            text(&version.stdout),
            concat!("psfxtable (Wonderland) ", env!("CARGO_PKG_VERSION"), "\n"),
            "{spelling}"
        );
        assert!(version.stderr.is_empty(), "{spelling}");
    }
}

#[test]
fn a_usage_error_gives_the_usage_line() {
    for args in [
        &["-i", "font", "-x"][..],
        &["-i", "font", "more"],
        &["-nt", "-i"],
    ] {
        let out = run(args);
        assert_eq!(out.status.code(), Some(64), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        assert_eq!(
            text(&out.stderr),
            "Usage: psfxtable [-i infont] [-o outfont] [-it intable] [-ot outtable] [-nt]\n",
            "{args:?}"
        );
    }
}

/// Under a mask that takes away the owner's own permissions, names that are one
/// file are still found to be, before either is made.
#[test]
fn names_are_compared_under_any_umask() {
    let dir = std::env::temp_dir().join(format!("psfxtable-umask-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for mask in ["0111", "0777"] {
        std::fs::create_dir(&dir).unwrap();
        let font = [&b"\x36\x04\x00\x01"[..], &[0; 256]].concat();
        std::fs::write(dir.join("font.psf"), font).unwrap();
        let one_case = dir.join("FONT.PSF").exists();
        let out = Command::new("/bin/sh")
            .args(["-c", "umask \"$0\" && exec \"$@\"", mask])
            .arg(env!("CARGO_BIN_EXE_psfxtable"))
            .args(["-i", "font.psf", "-o", "new.psf", "-ot", "NEW.PSF"])
            .current_dir(&dir)
            .output()
            .unwrap();
        let files = std::fs::read_dir(&dir).unwrap().count();
        std::fs::remove_dir_all(&dir).unwrap();
        let (status, message, count) = if one_case {
            let message = "psfxtable: Unable to open file: NEW.PSF: Same file as new.psf\n";
            (73, message, 1)
        } else {
            (0, "", 3)
        };
        assert_eq!(text(&out.stderr), message, "{mask}");
        assert_eq!(out.status.code(), Some(status), "{mask}");
        assert_eq!(files, count, "{mask}");
    }
}
