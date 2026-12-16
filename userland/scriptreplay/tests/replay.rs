//! Use a fresh PTY so the line discipline delivers the actual signal.
#![cfg(target_os = "linux")]
use std::{
    fs,
    io::{Read, Write},
    os::unix::process::ExitStatusExt,
    process::{Command, Output, Stdio},
};

fn replay_key(term: &str, key: &[u8]) -> Output {
    let dir = std::env::temp_dir().join(format!("key-{}-{}", key[0], std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("times"), b"0.000000 1\n1.000000 1\n").unwrap();
    fs::write(dir.join("log"), b"head\nAB").unwrap();
    let (mut master, slave) = bu_sys::process::terminal_pair().unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_scriptreplay"));
    cmd.current_dir(&dir)
        .env("TERM", term)
        .args(["times", "log"])
        .stdin(slave)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    bu_sys::launch::new_session(&mut cmd, true);
    let mut child = cmd.spawn().unwrap();
    let mut first = [0];
    child
        .stdout
        .as_mut()
        .unwrap()
        .read_exact(&mut first)
        .unwrap();
    assert_eq!(&first, b"A");
    master.write_all(key).unwrap();
    let result = child.wait_with_output().unwrap();
    fs::remove_dir_all(dir).unwrap();
    result
}

#[test]
fn interrupt_ends_replay_by_signal() {
    let result = replay_key("xterm", &[3]);
    assert_eq!(
        result.status.signal(),
        Some(bu_sys::signals::SIGINT),
        "{result:?}"
    );
    assert!(result.stdout.is_empty() && result.stderr.is_empty());
}

#[test]
fn suspend_in_an_orphaned_group_resumes_replay() {
    let result = replay_key("xterm", &[26]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"B\n");
    assert!(result.stderr.is_empty());
}

#[test]
fn replay_on_dumb_terminal_needs_no_cursor_addressing() {
    let result = replay_key("dumb", b"\x1b[C");
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"B\n");
    assert!(result.stderr.is_empty());
}

#[test]
fn corrupt_timing_reports_line_and_preserves_only_replayed_bytes() {
    let dir = std::env::temp_dir().join(format!("bad-time-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("log"), b"head\nA\xffB\r\n").unwrap();
    for bad in ["zz", "0.0 no-count"] {
        fs::write(dir.join("bad2"), format!("0.0 2\n{bad}\n0.0 1\n")).unwrap();
        let result = Command::new(env!("CARGO_BIN_EXE_scriptreplay"))
            .current_dir(&dir)
            .args(["-t", "bad2", "-s", "log"])
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(1), "{result:?}");
        assert_eq!(result.stdout, b"A\xff");
        assert!(result
            .stderr
            .starts_with(b"scriptreplay: bad2: line 2: timing file error: "));
    }
    fs::remove_dir_all(dir).unwrap();
}
