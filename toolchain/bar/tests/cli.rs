//! bar's two routes into bu-ar: the shared front end with bar's version, and
//! the E25 encoder that `r`/`rc`/`rs`/`rcs` and a bare `s` keep.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn bar() -> Command {
    Command::new(env!("CARGO_BIN_EXE_bar"))
}

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create scratch directory");
    dir
}

#[test]
fn version_is_the_shared_line_with_bars_version() {
    let out = bar().arg("--version").output().expect("run bar");
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        String::from_utf8(out.stdout).expect("UTF-8 version line"),
        concat!("ar (Breenix Wonderland) ", env!("CARGO_PKG_VERSION"), "\n")
    );
}

#[test]
fn replace_keeps_the_e25_encoder_and_its_index() {
    let dir = scratch("replace-index");
    fs::write(dir.join("data.txt"), b"abc").expect("write member");
    let status = bar()
        .current_dir(&dir)
        .args(["rc", "out.a", "data.txt"])
        .status()
        .expect("run bar");
    assert!(status.success());
    let archive = fs::read(dir.join("out.a")).expect("read archive");
    assert!(archive.starts_with(b"!<arch>\n"), "{archive:?}");
    // The E25 encoder writes the symbol index even when it has no entries.
    // The PATH ar puts data.txt first here instead.
    assert_eq!(&archive[8..24], b"/               ", "{archive:?}");
    assert!(archive.windows(9).any(|w| w == b"data.txt/"), "{archive:?}");
}
