use std::ffi::OsStr;
use std::os::unix::{ffi::OsStrExt, process::CommandExt};
use std::process::Command;

fn bu() -> Command {
    Command::new(env!("CARGO_BIN_EXE_bu"))
}

#[test]
fn basename_selects_command_and_preserves_status() {
    let out = bu()
        .arg0("/bin/grep")
        .arg("needle")
        .arg("/dev/null")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stderr.is_empty());
}

#[test]
fn subcommand_becomes_argv_zero_and_keeps_bytes() {
    let out = bu()
        .args(["awk", "BEGIN { print ARGV[0], ARGV[1] }"])
        .arg(OsStr::from_bytes(b"x\xff"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(out.stdout, b"awk x\xff\n");
    assert!(out.stderr.is_empty());
}

#[test]
fn unknown_name_is_reported_verbatim() {
    let out = bu().arg(OsStr::from_bytes(b"bad\xff")).output().unwrap();
    assert_eq!(out.status.code(), Some(127));
    assert_eq!(out.stderr, b"bu: unknown command: bad\xff\n");
    assert!(out.stdout.is_empty());
}
