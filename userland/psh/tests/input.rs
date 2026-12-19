//! Input that the battery cannot give: text that arrives while the shell
//! runs, and a limit on memory.
use bu_sys::signal::{kill, SIGALRM};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::process::ExitStatusExt,
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver, RecvTimeoutError},
    time::Duration,
};

fn psh(args: &[&str]) -> (Child, ChildStdin, Receiver<String>) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_psh"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let (input, output) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    let (sender, lines) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(output).lines() {
            let _ = sender.send(line.unwrap());
        }
    });
    (child, input, lines)
}

/// A command runs before the rest of its file is there, also when it wants
/// the number that the shell reads the file on.
#[test]
fn a_file_runs_as_it_arrives() {
    let wait = Duration::from_secs(20);
    for args in [&["/dev/stdin"][..], &["-c", ". /dev/stdin"]] {
        let (mut child, mut input, lines) = psh(args);
        input.write_all(b"echo ready\n").unwrap();
        assert_eq!(lines.recv_timeout(wait).as_deref(), Ok("ready"), "{args:?}");
        input
            .write_all(b"{ true <&10; } 2>/dev/null || echo hidden\nexec 10</dev/null\n")
            .unwrap();
        assert_eq!(lines.recv_timeout(wait).as_deref(), Ok("hidden"));
        input
            .write_all(b"read x <&10; echo \"read $?\"\nexit 3\n")
            .unwrap();
        assert_eq!(lines.recv_timeout(wait).as_deref(), Ok("read 1"));
        // The file is still open, so only `exit` can end the shell.
        assert_eq!(child.wait().unwrap().code(), Some(3), "{args:?}");
        drop(input);
    }
}

/// A substitution that does not fit is an error, not a shorter value.
#[cfg(target_os = "linux")]
#[test]
fn a_substitution_needs_memory() {
    let script =
        "ulimit -v 65536; x=$(while :; do echo 0123456789abcdef; done); echo \"got ${#x}\"";
    let output = Command::new(env!("CARGO_BIN_EXE_psh"))
        .args(["-c", script])
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(output.status.code(), Some(1), "{error}");
    assert!(output.stdout.is_empty());
    assert!(error.contains("command substitution: "), "{error}");
}

/// `read` stops at its time, also while there is more input.
#[test]
fn a_timeout_ends_a_read_with_more_to_come() {
    let (input, mut full) = std::io::pipe().unwrap();
    let mut line = vec![b'a'; 8191];
    line.push(b'\n');
    full.write_all(&line).unwrap();
    drop(full);
    let output = Command::new(env!("CARGO_BIN_EXE_psh"))
        .args(["-c", "read -t 0.001 x; echo \"$? $((${#x} < 8191))\""])
        .stdin(input)
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&output.stdout), "142 1\n");
    assert!(output.stderr.is_empty());
}

/// The clock of `read -t` uses SIGALRM, and one from elsewhere still does what
/// the script wants.
#[test]
fn a_timeout_leaves_other_alarms() {
    let wait = Duration::from_secs(20);
    for (trap, line, code) in [
        (
            "trap 'echo caught; exit 3' ALRM; ",
            Ok("caught".into()),
            Some(3),
        ),
        ("", Err(RecvTimeoutError::Disconnected), None),
    ] {
        let script = format!("{trap}echo ready; read -t 60 x; echo \"late $?\"");
        let (mut shell, _input, lines) = psh(&["-c", &script]);
        assert_eq!(lines.recv_timeout(wait).as_deref(), Ok("ready"));
        // One of these comes while the shell reads.
        let next = loop {
            kill(shell.id() as i32, SIGALRM).unwrap();
            match lines.recv_timeout(Duration::from_millis(20)) {
                Err(RecvTimeoutError::Timeout) => {}
                next => break next,
            }
        };
        assert_eq!(next, line);
        let status = shell.wait().unwrap();
        assert_eq!(status.code(), code);
        assert_eq!(status.signal(), code.is_none().then_some(SIGALRM));
    }
}
