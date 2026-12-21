use std::{
    io::Write,
    process::{Command, Stdio},
};

// fd 1 is a pipe's read end, so a write fails with EBADF, as in the
// suite's `closed-stdout` case. Std's own handle would hide that error.
#[test]
fn closed_stdout_is_reported() {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(writer);
    let mut child = Command::new(env!("CARGO_BIN_EXE_ts"))
        .stdin(Stdio::piped())
        .stdout(reader)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"a\n").unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "Unable to flush stdout: Bad file descriptor\n"
    );
    assert_eq!(out.status.code(), Some(1));
}
