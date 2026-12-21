//! zip -@ takes the archive from the operands wherever -@ stands, and adds
//! the names it reads before the names given as operands. The expected
//! names and order are the reference's, captured through bcapture. Our
//! archive bytes differ from the reference's for reasons outside -@, so this
//! test reads the member names back rather than comparing digests.
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("d")).unwrap();
    for f in ["a", "b", "c", "d/f"] {
        fs::write(dir.join(f), b"x\n").unwrap();
    }
    dir
}

fn zip(dir: &Path, args: &[&str], stdin: &[u8]) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_zip"))
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    assert!(child.wait().unwrap().success());
}

/// The member names in the central directory, in order.
fn members(archive: &Path) -> Vec<String> {
    let b = fs::read(archive).unwrap();
    let mut names = Vec::new();
    let mut p = 0;
    while let Some(at) = b[p..].windows(4).position(|w| w == b"PK\x01\x02") {
        let h = p + at;
        let u16_at = |o: usize| usize::from(u16::from_le_bytes([b[h + o], b[h + o + 1]]));
        let (n, x, c) = (u16_at(28), u16_at(30), u16_at(32));
        names.push(String::from_utf8(b[h + 46..h + 46 + n].to_vec()).unwrap());
        p = h + 46 + n + x + c;
    }
    names
}

#[test]
fn the_archive_operand_may_follow_dash_at() {
    let dir = scratch("names-before-archive");
    zip(&dir, &["-X", "-q", "-@", "z.zip"], b"d/f\nd\n");
    assert!(!dir.join("d/f.zip").exists());
    assert_eq!(members(&dir.join("z.zip")), ["d/f", "d/"]);
}

#[test]
fn names_read_come_before_operands_and_lose_carriage_returns() {
    let dir = scratch("names-then-operands");
    zip(&dir, &["-X", "-q", "z.zip", "c", "-@"], b"b\r\n\na");
    assert_eq!(members(&dir.join("z.zip")), ["b", "a", "c"]);
}
