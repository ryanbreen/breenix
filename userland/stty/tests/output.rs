//! bcapture --linux, coreutils 9.7, 40x120 PTY. The suite step runner
//! attaches stdout to the slave, so exercise redirected output here.
#![cfg(target_os = "linux")]

use std::{fs::File, process::Command};

#[test]
fn redirected_reports() {
    let (_master, slave) = bu_sys::process::terminal_pair().unwrap();
    let stty = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_stty"));
        cmd.env_remove("COLUMNS").stdin(slave.try_clone().unwrap());
        cmd
    };
    assert!(stty()
        .args(["rows", "40", "cols", "120"])
        .status()
        .unwrap()
        .success());
    let pipe = stty().arg("-a").output().unwrap();
    assert!(pipe.status.success());
    assert_eq!(pipe.stdout, include_bytes!("piped.txt").as_slice());
    let failed = stty()
        .arg("-a")
        .stdout(File::create("/dev/full").unwrap())
        .output()
        .unwrap();
    assert_eq!(failed.status.code(), Some(1));
    assert_eq!(
        failed.stderr,
        b"stty: write error: No space left on device\n"
    );
}

#[test]
fn later_help_preempts_settings() {
    let output = Command::new(env!("CARGO_BIN_EXE_stty"))
        .args(["-echo", "--help"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stdout.starts_with(b"Usage: stty "));
    assert!(output.stderr.is_empty());
}
