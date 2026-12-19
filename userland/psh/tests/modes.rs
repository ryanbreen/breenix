//! A terminal whose modes do not change. modes.c makes the calls of the
//! shell fail.
#![cfg(target_os = "macos")]
use bu_sys::{process::terminal_pair, terminal_attributes};
use std::{
    io::{Read, Write},
    os::fd::AsFd,
    path::Path,
    process::{Command, Stdio},
};

/// `read -s` must not ask for a secret that the terminal would show.
#[test]
fn a_silent_read_needs_the_modes() {
    let library = Path::new(env!("CARGO_TARGET_TMPDIR")).join("modes.dylib");
    let built = Command::new("cc")
        .args(["-Wall", "-Werror", "-dynamiclib", "-o"])
        .arg(&library)
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/modes.c"))
        .status()
        .unwrap();
    assert!(built.success());
    let script = "x=old; read -sp 'secret> ' x; echo \"$? [$x]\"; read y; echo \"$? [$y]\"";
    for (fail, silent, prompt, reason) in [
        ("nothing", "0 [first]\n0 [second]\n", "secret> ", ""),
        ("set", "", "", "Input/output error"),
        ("ignore", "", "", "the terminal kept its modes"),
        ("get", "", "", "Input/output error"),
    ] {
        let (mut master, slave) = terminal_pair().unwrap();
        let before = terminal_attributes(slave.as_fd()).unwrap();
        // The lines are there before the shell looks, so it can wait for
        // neither of them.
        master.write_all(b"first\nsecond\n").unwrap();
        // A change of modes waits until somebody reads this echo.
        let mut echo = [0; 15];
        master.read_exact(&mut echo).unwrap();
        assert_eq!(&echo, b"first\r\nsecond\r\n");
        let output = Command::new(env!("CARGO_BIN_EXE_psh"))
            .args(["-c", script, "psh"])
            .env("DYLD_INSERT_LIBRARIES", &library)
            .env("FAIL", fail)
            .stdin(slave.try_clone().unwrap())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap();
        let text = |bytes| String::from_utf8(bytes).unwrap();
        let (out, err) = (text(output.stdout), text(output.stderr));
        if reason.is_empty() {
            assert_eq!((&out[..], &err[..]), (silent, prompt), "{fail}");
        } else {
            assert_eq!(out, "1 [old]\n0 [first]\n", "{fail}: {err}");
            let expected =
                format!("psh: line 1: read: cannot set the terminal's modes: {reason}\n");
            assert_eq!(err, expected, "{fail}");
        }
        assert_eq!(terminal_attributes(slave.as_fd()).unwrap(), before);
    }
}
