//! A verbose listing shows the time of day for a member changed within the
//! last half year and the year otherwise, as the reference does. The times
//! are relative to now, so no captured golden can hold them.
use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

/// A newc archive of empty regular files with these names and times.
fn archive(members: &[(&str, i64)]) -> Vec<u8> {
    let mut out = Vec::new();
    let trailer = [("TRAILER!!!", 0)];
    for (ino, (name, mtime)) in members.iter().chain(&trailer).enumerate() {
        let mode = if *name == "TRAILER!!!" { 0 } else { 0o100644 };
        let fields = [ino as i64, mode, 4242, 4243, 1, *mtime, 0, 0, 0, 0, 0];
        out.extend_from_slice(b"070701");
        for v in fields {
            out.extend_from_slice(format!("{v:08X}").as_bytes());
        }
        out.extend_from_slice(format!("{:08X}{:08X}", name.len() + 1, 0).as_bytes());
        out.extend_from_slice(name.as_bytes());
        out.push(0);
        out.resize(out.len().next_multiple_of(4), 0);
    }
    out.resize(out.len().next_multiple_of(512), 0);
    out
}

#[test]
fn recent_members_show_the_time_of_day() {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    let half = 31_556_952 / 2;
    let day = 86_400;
    let input = archive(&[
        ("day", now - day),
        ("inside", now - half + day),
        ("outside", now - half - day),
        ("future", now + day),
    ]);
    let mut child = Command::new(env!("CARGO_BIN_EXE_cpio"))
        .args(["-itv", "--quiet"])
        .env("TZ", "UTC")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&input).unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(result.status.success());
    let text = String::from_utf8(result.stdout).unwrap();
    let shows_clock: Vec<(&str, bool)> = text
        .lines()
        .map(|line| {
            let mut words = line.split_whitespace().rev();
            let name = words.next().unwrap();
            (name, words.next().unwrap().contains(':'))
        })
        .collect();
    assert_eq!(
        shows_clock,
        [
            ("day", true),
            ("inside", true),
            ("outside", false),
            ("future", false)
        ],
        "{text}"
    );
}
