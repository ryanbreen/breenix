//! Coreutils 9.7-3, bcapture --linux, stty/suite/golden on a fresh PTY.
#![cfg(target_os = "linux")]
use std::{os::fd::AsFd, process::Command};

#[test]
fn rejected_control_modes() {
    let mut failures = Vec::new();
    for (mode, reason) in [
        ("parity", "Invalid argument"),
        ("evenp", "Invalid argument"),
        ("cs6", "Invalid argument"),
        ("cs7", "Invalid argument"),
        ("parenb", "Invalid argument"),
        ("-cread", "Invalid argument"),
        ("cs5", "unable to perform all requested operations"),
        ("oddp", "unable to perform all requested operations"),
    ] {
        let (_master, slave) = bu_sys::process::terminal_pair().unwrap();
        let before = bu_sys::terminal_attributes(slave.as_fd()).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_stty"))
            .arg(mode)
            .stdin(slave.try_clone().unwrap())
            .output()
            .unwrap();
        let after = bu_sys::terminal_attributes(slave.as_fd()).unwrap();
        assert_eq!(output.status.code(), Some(1), "{mode}");
        assert_eq!(before == after, mode != "oddp", "{mode}");
        if output.stderr != format!("stty: 'standard input': {reason}\n").as_bytes() {
            failures.push((mode, output));
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}
