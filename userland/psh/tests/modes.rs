//! Calls that fail, and input that goes to another reader. modes.c replaces
//! the calls of the shell.
#![cfg(target_os = "macos")]
use bu_sys::{process::terminal_pair, terminal_attributes};
use std::{
    io::{BufRead, BufReader, Read, Write},
    os::fd::AsFd,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    time::Duration,
};

/// Build modes.c. The tests run at once, so each has a library of its own.
fn library(test: &str) -> PathBuf {
    let library = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{test}.dylib"));
    let built = Command::new("cc")
        .args(["-Wall", "-Werror", "-dynamiclib", "-o"])
        .arg(&library)
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/modes.c"))
        .status()
        .unwrap();
    assert!(built.success());
    library
}

fn psh(library: &Path, fail: &str, script: &str) -> Command {
    let mut shell = Command::new(env!("CARGO_BIN_EXE_psh"));
    shell
        .args(["-c", script, "psh"])
        .env("DYLD_INSERT_LIBRARIES", library)
        .env("FAIL", fail)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    shell
}

/// `read -s` must not ask for a secret that the terminal would show.
#[test]
fn a_silent_read_needs_the_modes() {
    let library = library("modes");
    let script = "x=old; read -sp 'secret> ' x; echo \"$? [$x]\"; read y; echo \"$? [$y]\"";
    for (fail, silent, prompt, reason) in [
        ("nothing", "0 [first]\n0 [second]\n", "secret> ", ""),
        ("set", "", "", "Input/output error"),
        ("ignore", "", "", "the terminal kept its modes"),
        ("EIO", "", "", "Input/output error"),
        ("ENODEV", "", "", "No such device"),
        ("ENOTTY", "", "", "Inappropriate ioctl for device"),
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
        let input = slave.try_clone().unwrap();
        let output = psh(&library, fail, script).stdin(input).output().unwrap();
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

#[test]
fn a_timed_read_at_proc_eof_returns_file_status() {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join("mounts");
    std::fs::write(&path, b"first\nsecond\n").unwrap();
    let script = "read -t 1 a; read -t 1 b; read -t 0.1 c; echo \"$? [$a] [$b] [$c]\"";
    let output = psh(&library("proc"), "proc", script)
        .stdin(std::fs::File::open(path).unwrap())
        .output()
        .unwrap();
    assert_eq!(output.stdout, b"1 [first] [second] []\n");
}

#[test]
fn a_trap_does_not_split_a_ready_line() {
    let (input, mut writer) = std::io::pipe().unwrap();
    writer.write_all(b"hello\nnext\n").unwrap();
    drop(writer);
    let script = r#"trap 'echo trap' USR1; read -t 5 x; echo "$? [$x]"; read y; echo "[$y]""#;
    let output = psh(&library("trap"), "trap", script)
        .stdin(input)
        .output()
        .unwrap();
    assert_eq!(output.stdout, b"trap\n0 [hello]\n[next]\n");
}

/// A pipe has no echo, so its password needs no terminal.
#[test]
fn a_silent_read_takes_a_pipe() {
    let library = library("pipe");
    let script = "read -sp 'secret> ' x; echo \"$? [$x]\"";
    for fail in ["nothing", "EIO", "ENODEV", "ENOTTY"] {
        let (input, mut full) = std::io::pipe().unwrap();
        full.write_all(b"first\n").unwrap();
        let output = psh(&library, fail, script).stdin(input).output().unwrap();
        assert_eq!(output.stdout, b"0 [first]\n", "{fail}");
        assert!(output.stderr.is_empty(), "{fail}");
    }
}

/// `read` must stop at its time also when another process took the input that
/// it saw, and what comes later is not for it.
#[test]
fn a_timeout_ends_a_read_without_input() {
    let (mut input, mut full) = std::io::pipe().unwrap();
    full.write_all(b"A").unwrap();
    let script = "read -t 0.2 -n 1 x; echo \"$? [$x]\"";
    let mut shell = psh(&library("taken"), "taken", script)
        .stdin(input.try_clone().unwrap())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(shell.stdout.take().unwrap());
    let (sender, line) = mpsc::channel();
    std::thread::spawn(move || {
        let mut text = String::new();
        output.read_line(&mut text).unwrap();
        let _ = sender.send(text);
    });
    let line = line.recv_timeout(Duration::from_secs(10));
    // This also ends a shell that still reads.
    full.write_all(b"B").unwrap();
    drop(full);
    assert!(shell.wait().unwrap().success());
    assert_eq!(line.as_deref(), Ok("142 []\n"));
    let mut rest = Vec::new();
    input.read_to_end(&mut rest).unwrap();
    assert_eq!(rest, b"B");
}

/// A byte that comes just after the deadline is for the next read, also when
/// another process took the input that the shell saw, and the alarm runs
/// before the shell's read(2) begins.
#[test]
fn a_byte_after_the_deadline_belongs_to_the_next_read() {
    let library = library("late");
    let script = "read -t 0.2 -n 1 x; echo \"$? [$x]\"";
    for (fail, first) in [("late", &b""[..]), ("taken-late", b"A")] {
        let (mut input, mut writer) = std::io::pipe().unwrap();
        writer.write_all(first).unwrap();
        let output = psh(&library, fail, script)
            .stdin(input.try_clone().unwrap())
            .stderr(writer)
            .output()
            .unwrap();
        assert!(output.status.success(), "{fail}");
        assert_eq!(output.stdout, b"142 []\n", "{fail}");
        let mut next = Vec::new();
        input.read_to_end(&mut next).unwrap();
        assert_eq!(next, b"B", "{fail}");
    }
}
