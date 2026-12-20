#![cfg(target_os = "linux")]

use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn default_batch_boundary() {
    // "echo\0" plus two terminated arguments fills 128 KiB exactly.
    let a = "a".repeat(65532);
    let b = "b".repeat(65533);
    let mut child = Command::new(env!("CARGO_BIN_EXE_xargs"))
        .args(["-0", "echo"])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    write!(child.stdin.take().unwrap(), "{a}\0{b}\0c\0").unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    assert!(output.stdout == format!("{a} {b}\nc\n").as_bytes());
}
