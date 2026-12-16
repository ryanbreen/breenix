//! Exercise artifacts the screen comparison cannot observe.
// The host PTY backend in bu-sys uses the Linux openpty(3) ABI.
#![cfg(target_os = "linux")]
use std::{
    fs,
    io::Write,
    process::{Command, Stdio},
};

#[test]
fn append_keeps_old_bytes_and_times_only_new_data() {
    let dir = std::env::temp_dir().join(format!("record-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("log"), b"previous\n").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_script"))
        .current_dir(&dir)
        .env("SHELL", "/bin/sh")
        .args(["-qa", "-T", "times", "-c", "echo abc", "log"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"abc\r\n");
    let log = fs::read(dir.join("log")).unwrap();
    assert!(log.starts_with(b"previous\nScript started on "));
    assert!(log
        .windows(result.stdout.len())
        .any(|bytes| bytes == result.stdout));
    let times = fs::read_to_string(dir.join("times")).unwrap();
    let count: usize = times
        .lines()
        .map(|line| line.split_once(' ').unwrap().1.parse::<usize>().unwrap())
        .sum();
    assert_eq!(count, 5);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn hidden_input_and_output_share_one_timeline() {
    let dir = std::env::temp_dir().join(format!("streams-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_script"))
        .current_dir(&dir)
        .env("SHELL", "/bin/sh")
        .args([
            "-q",
            "-B",
            "both",
            "-T",
            "times",
            "-E",
            "never",
            "-c",
            "read line; echo ok",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"x\xff\n").unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"ok\r\n");
    let log = fs::read(dir.join("both")).unwrap();
    let mut body = log.splitn(2, |b| *b == b'\n').nth(1).unwrap();
    let mut input = Vec::new();
    let mut output = Vec::new();
    for line in fs::read_to_string(dir.join("times")).unwrap().lines() {
        let mut words = line.split_whitespace();
        let dest = match words.next() {
            Some("I") => &mut input,
            Some("O") => &mut output,
            _ => continue,
        };
        let n = words.nth(1).unwrap().parse::<usize>().unwrap();
        dest.extend_from_slice(&body[..n]);
        body = &body[n..];
    }
    assert_eq!(input, b"x\xff\n");
    assert_eq!(output, b"ok\r\n");
    assert!(body.starts_with(b"\nScript done on "));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn output_limit_reports_why_recording_ended() {
    let dir = std::env::temp_dir().join(format!("limit-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_script"))
        .current_dir(&dir)
        .env("SHELL", "/bin/sh")
        .args(["-o", "2", "-c", "echo over", "out"])
        .output()
        .unwrap();
    let log = fs::read_to_string(dir.join("out")).unwrap();
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert!(result.stdout.ends_with(
        b"over\r\nScript terminated, max output files size 2 exceeded.\nScript done.\n"
    ));
    assert!(log.ends_with(" [<max output size exceeded>]\n"));
}

#[test]
fn terminating_recorder_does_not_report_cleanup_as_shell_exit() {
    use std::io::Read;
    let dir = std::env::temp_dir().join(format!("signal-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_script"))
        .current_dir(&dir)
        .env("SHELL", "/bin/sh")
        .args(["-qe", "-c", "printf ready; exec sleep 5", "out"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut ready = [0; 5];
    child
        .stdout
        .as_mut()
        .unwrap()
        .read_exact(&mut ready)
        .unwrap();
    assert_eq!(&ready, b"ready");
    bu_sys::process::kill(child.id() as i32, bu_sys::signals::SIGTERM).unwrap();
    let result = child.wait_with_output().unwrap();
    let log = fs::read_to_string(dir.join("out")).unwrap();
    fs::remove_dir_all(dir).unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stderr,
        b"\nSession terminated, killing shell... ...killed.\n"
    );
    assert!(log.ends_with(" [COMMAND_EXIT_CODE=\"0\"]\n"));
}

#[test]
fn input_only_timing_identifies_the_stream() {
    let dir = std::env::temp_dir().join(format!("input-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_script"))
        .current_dir(&dir)
        .env("SHELL", "/bin/sh")
        .args(["-q", "-I", "in", "-T", "times", "-c", "read line"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"x\n").unwrap();
    assert!(child.wait().unwrap().success());
    let times = fs::read_to_string(dir.join("times")).unwrap();
    fs::remove_dir_all(dir).unwrap();
    assert!(times.contains("H 0.000000 INPUT_LOG in\n"), "{times}");
    assert!(times
        .lines()
        .any(|s| s.starts_with("I ") && s.ends_with(" 2")));
    assert!(times.ends_with("H 0.000000 EXIT_CODE 0\n"));
}
