//! The built command against real processes, which the suite cannot name:
//! each target here is a child of the test, not of waitpid.
use std::process::{Child, Command, Output, Stdio};
use std::thread;

fn sleeper(seconds: &str) -> Child {
    Command::new("sleep").arg(seconds).stdin(Stdio::null()).spawn().unwrap()
}

/// Reap the child once it exits, as its parent must before kill(2) stops
/// finding it on hosts without process descriptors.
fn reap(child: Child) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut child = child;
        child.wait().unwrap();
    })
}

fn waitpid(args: &[String]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_waitpid")).args(args).output().unwrap()
}

#[test]
fn waits_for_processes_that_are_not_its_children() {
    let short = sleeper("0.3");
    let long = sleeper("30");
    let (short_pid, long_pid) = (short.id(), long.id());
    let reaper = reap(short);
    let output = waitpid(&["-v".into(), "-c".into(), "1".into(), long_pid.to_string(), short_pid.to_string()]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&output.stdout), format!("PID {short_pid} finished\n"));
    reaper.join().unwrap();

    let output = waitpid(&["-v".into(), "-t".into(), "0.2".into(), long_pid.to_string()]);
    assert_eq!(output.status.code(), Some(3));
    assert_eq!(String::from_utf8_lossy(&output.stdout), "Timeout expired\n");

    let mut long = long;
    long.kill().unwrap();
    long.wait().unwrap();
    let output = waitpid(&["-e".into(), "-v".into(), long_pid.to_string()]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        format!("waitpid: PID {long_pid} has exited, skipping\n")
    );
}
