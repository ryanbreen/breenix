use std::{
    io::Write,
    process::{Command, Stdio},
};

#[test]
fn loose_status_continues_after_an_error() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_ed"))
        .args(["-l", "-s"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"a\none\n.\ns/zip/x/\n1s/one/X/p\nQ\n")
        .unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(result.status.success());
    assert_eq!(result.stdout, b"?\nX\n");
}
