use std::{
    fs::{self, File},
    io::Seek,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("diff3-{name}-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    for (file, bytes) in [
        ("mine", &b"1\n"[..]),
        ("base", b"2\n"),
        ("theirs", b"3\n"),
        ("stdin", b"stdin\n"),
    ] {
        fs::write(dir.join(file), bytes).unwrap();
    }
    dir
}

/// Run diff3 with stdin on a regular file and return how far it read.
fn stdin_offset(dir: &Path, args: &[&str]) -> (u64, i32) {
    let mut input = File::open(dir.join("stdin")).unwrap();
    let status = Command::new(env!("CARGO_BIN_EXE_diff3"))
        .current_dir(dir)
        .args(args)
        .stdin(Stdio::from(input.try_clone().unwrap()))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    (input.stream_position().unwrap(), status.code().unwrap())
}

// The reference compares BASE with THEIRS, then MINE with THEIRS, and opens
// both files of a comparison before reading either (black-box probe in the
// pinned bcapture image, diffutils 1:3.10-4).
#[test]
fn comparisons_open_both_files_before_reading() {
    let dir = scratch("order");
    let results = [
        stdin_offset(&dir, &["-", "base", "absent"]),
        stdin_offset(&dir, &["mine", "-", "absent"]),
        stdin_offset(&dir, &["absent", "-", "theirs"]),
        stdin_offset(&dir, &["absent", "base", "-"]),
    ];
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(results, [(0, 2), (0, 2), (6, 2), (6, 2)]);
}
