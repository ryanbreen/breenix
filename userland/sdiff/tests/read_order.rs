use std::{
    fs::{self, File},
    io::Seek,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sdiff-{name}-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("mine"), b"1\n").unwrap();
    fs::write(dir.join("stdin"), b"stdin\n").unwrap();
    dir
}

/// Run sdiff with stdin on a regular file and return how far it read.
fn stdin_offset(dir: &Path, args: &[&str]) -> (u64, i32) {
    let mut input = File::open(dir.join("stdin")).unwrap();
    let status = Command::new(env!("CARGO_BIN_EXE_sdiff"))
        .current_dir(dir)
        .args(args)
        .stdin(Stdio::from(input.try_clone().unwrap()))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    (input.stream_position().unwrap(), status.code().unwrap())
}

// The reference reports a missing operand without reading standard input
// (black-box probe in the pinned bcapture image, diffutils 1:3.10-4).
#[test]
fn missing_operand_leaves_stdin_unread() {
    let dir = scratch("missing");
    let after = stdin_offset(&dir, &["absent", "-"]);
    let before = stdin_offset(&dir, &["-", "absent"]);
    let present = stdin_offset(&dir, &["mine", "-"]);
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(after, (0, 2));
    assert_eq!(before, (0, 2));
    assert_eq!(present, (6, 1));
}
