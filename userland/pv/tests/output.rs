#![forbid(unsafe_code)]
use std::process::Command;

#[test]
fn forced_rate_for_empty_input() {
    let output = Command::new(env!("CARGO_BIN_EXE_pv"))
        .arg("-fr")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stderr, b"[   0  B/s]\r\n");
}
