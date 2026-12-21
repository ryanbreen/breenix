//! Shared by the guest supervisor and the static Linux bcapture driver.
use crate::screen::{self as display, screen, wait_matches};
use bu_case::{Script, Step, MAX_OUTPUT};
use bu_sys::{
    errno::EIO,
    shell::{foreground_group, session_of, wait},
    signal::{kill, sigprocmask, SIGCHLD, SIGCONT, SIGSTOP, SIG_BLOCK, SIG_SETMASK},
    terminal::{poll_any, set_window_size, window_size, Winsize, TCSANOW},
};
use libvt::TermEmu;
use std::{
    fs::File,
    io::{self, Read, Write},
    os::fd::{AsFd, AsRawFd},
    os::unix::process::ExitStatusExt,
    process::{Child, Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

// The TCGETS record holds the first 19 control characters (the Linux ioctl
// ABI, which Breenix's kernel shares).
const TCGETS_CONTROLS: usize = 19;

// Initial PTY attributes from the pinned Linux image (stty -g, termios(3)
// and the TCGETS layout). Keep host defaults out of comparisons.
fn initial() -> bu_sys::Termios {
    let mut t = bu_sys::Termios {
        c_iflag: 0x500,
        c_oflag: 5,
        c_cflag: 0xbf,
        c_lflag: 0x8a3b,
        ..bu_sys::Termios::default()
    };
    t.c_cc[..17].copy_from_slice(&[3, 28, 127, 21, 4, 0, 1, 0, 17, 19, 26, 0, 18, 15, 23, 22, 0]);
    t
}

fn settings(master: &File, out: &mut Vec<u8>, phase: &str) -> io::Result<()> {
    let t = bu_sys::terminal_attributes(master.as_fd())?;
    let w = window_size(master.as_fd())?;
    write!(
        out,
        "{phase} {}x{} {:x}:{:x}:{:x}:{:x}:{}",
        w.ws_row, w.ws_col, t.c_iflag, t.c_oflag, t.c_cflag, t.c_lflag, t.c_line
    )?;
    // The capture records only the TCGETS prefix of the POSIX array.
    for c in &t.c_cc[..TCGETS_CONTROLS] {
        write!(out, ":{c:x}")?;
    }
    writeln!(out)
}

#[test]
fn incremental_search_waits_for_the_complete_prompt() {
    let suite = bu_case::Suite::parse(include_str!("../../../less/suite/manifest.json")).unwrap();
    let case = suite.cases.iter().find(|c| c.id == "incremental").unwrap();
    let steps = &case.script.as_ref().unwrap().steps;
    let wait = steps
        .windows(3)
        .find_map(|steps| match steps {
            [Step::Send(keys), wait, Step::Screen { .. }] if keys == b"/bir" => Some(wait),
            _ => None,
        })
        .unwrap();
    let mut vt = TermEmu::new_wide(64, 6);
    // The result already matches after the first byte of the query (#3926).
    vt.feed(b"red bird\x1b[6;1H/b");
    let old = Script::parse(
        bu_case::json::Json::parse(r#"[{"wait":"red bird","row":1,"any_col":true},{"exit":true}]"#)
            .unwrap(),
    )
    .unwrap();
    assert!(wait_matches(&vt, &old.steps[0]));
    assert_eq!(vt.cursor(), (2, 5));
    assert!(!wait_matches(&vt, wait), "captured /b");
    vt.feed(b"\x1b[6;5H");
    assert!(!wait_matches(&vt, wait), "prompt still reads /b");
    vt.feed(b"\x1b[6;3Hir\x1b[6;3H");
    assert!(!wait_matches(&vt, wait), "cursor still at column 3");
    vt.feed(b"\x1b[6;5H");
    assert!(wait_matches(&vt, wait));
    vt.feed(b"\x1b[1;1Halpha\x1b[6;5H");
    assert!(!wait_matches(&vt, wait), "lost the result");
}

// setpgid(2): a session leader's group is orphaned. For a job-control
// script keep a parent in the session, just as an interactive shell does.
fn needs_job(script: &Script) -> bool {
    script.steps.iter().any(|step| {
        matches!(
            step,
            Step::Stopped
                | Step::Exit {
                    expect_signal: Some(_),
                    ..
                }
        )
    })
}

pub fn command(program: &std::ffi::OsStr, script: Option<&Script>) -> io::Result<Command> {
    if script.is_some_and(needs_job) {
        let mut cmd = Command::new(std::env::current_exe()?);
        cmd.arg("__pty-job").arg(program);
        Ok(cmd)
    } else {
        Ok(Command::new(program))
    }
}

/// Run the program and arguments that follow `__pty-job`.
pub fn job(mut args: impl Iterator<Item = std::ffi::OsString>) -> io::Result<()> {
    let mut cmd = Command::new(args.next().ok_or(io::ErrorKind::InvalidInput)?);
    cmd.args(args);
    let saved = bu_sys::terminal_attributes(io::stdout().as_fd())?;
    let restore = bu_sys::launch::monitor(&mut cmd, 0, false)?;
    let child = Session(cmd.spawn()?, None);
    let pid = child.0.id() as i32;
    loop {
        // A hanging wait returns a status or an error.
        let Some((_, status)) = wait(pid, true, true)? else {
            continue;
        };
        // The wait also reports the continue sent below. The job still runs.
        if status.continued() {
            continue;
        }
        if status.stopped_signal().is_none() {
            restore();
            drop(child);
            if let Some(signal) = status.signal() {
                // Like a shell, take back the tty on abnormal termination.
                // Normal exit and suspension must expose the job's own settings.
                bu_sys::set_terminal_attributes(io::stdout().as_fd(), TCSANOW, &saved)?;
                kill(std::process::id() as i32, signal)?;
            }
            std::process::exit(status.code().unwrap_or(125));
        }
        // Mirror the stop without touching the job's terminal settings.
        kill(std::process::id() as i32, SIGSTOP)?;
        kill(-pid, SIGCONT)?;
    }
}

// Keep the separate foreground job in the cleanup set on a missed step.
struct Session(Child, Option<u32>);

fn resize(master: &File, vt: &mut TermEmu, rows: u16, cols: u16) -> io::Result<()> {
    set_window_size(
        master.as_fd(),
        &Winsize {
            ws_row: rows,
            ws_col: cols,
            ..Winsize::default()
        },
    )?;
    vt.resize(cols.into(), rows.into());
    Ok(())
}

// waitpid(2) reports a job-control stop without consuming a later exit.
// Block SIGCHLD across the check and sigtimedwait(2) to avoid lost wakeups.
fn wait_stopped(pid: i32, deadline: Instant) -> io::Result<()> {
    let mask = 1u64 << (SIGCHLD - 1);
    let mut old = 0;
    sigprocmask(SIG_BLOCK, Some(&mask), Some(&mut old))?;
    let result = (|| loop {
        match wait(pid, false, true)? {
            // A continue from an earlier step is not the stop this step expects.
            Some((_, status)) if status.continued() => continue,
            Some((_, status)) if status.stopped_signal().is_some() => return Ok(()),
            Some(_) => return Err(io::Error::other("child exited before stopping")),
            None => (),
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || bu_sys::launch::wait_signal(mask, Some(left))?.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "child did not stop",
            ));
        }
    })();
    sigprocmask(SIG_SETMASK, Some(&old), None)?;
    result
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(job) = self.1 {
            if session_of(job as i32).is_ok_and(|sid| i64::from(sid) == i64::from(self.0.id())) {
                let _ = bu_sys::kill_process_group(job);
            }
        }
        let _ = bu_sys::kill_process_group(self.0.id());
        let _ = self.0.wait();
    }
}

pub fn run(
    command: &mut Command,
    script: &Script,
    deadline: Instant,
    input: Option<&[u8]>,
) -> io::Result<(ExitStatus, Vec<u8>, Vec<u8>)> {
    let (mut master, slave) = bu_sys::process::terminal_pair()?;
    bu_sys::set_terminal_attributes(slave.as_fd(), TCSANOW, &initial())?;
    bu_sys::nonblocking(master.as_fd())?;
    // The slave is open. Set its geometry before even a one-shot size
    // query can run, then record the actual launch state via TIOCGWINSZ.
    let mut vt = TermEmu::new_wide(80, 24);
    let mut index = 0;
    while let Step::Resize { rows, cols } = script.steps[index] {
        resize(&master, &mut vt, rows, cols)?;
        index += 1;
    }
    let launch = index;
    let mut out = Vec::new();
    settings(&master, &mut out, "before")?;
    let mut pipe = if let Some(bytes) = input {
        let (reader, writer) = io::pipe()?;
        bu_sys::nonblocking(writer.as_fd())?;
        command.stdin(reader);
        Some((writer, bytes))
    } else {
        command.stdin(slave.try_clone()?);
        None
    };
    if matches!(
        script.steps.last(),
        Some(Step::Exit {
            stdout_closed: true,
            ..
        })
    ) {
        // As in cases.rs, a pipe reader makes writes fail with EBADF.
        // Keep the PTY on stdin for the before/after settings comparison.
        if input.is_some() || script.steps.len() != 1 {
            return Err(io::Error::other(
                "closed stdout requires just a PTY stdin and exit",
            ));
        }
        drop(slave);
        command.stdout(io::pipe()?.0);
    } else {
        command.stdout(slave);
        bu_sys::launch::controlling_stdout(command);
    }
    command.stderr(Stdio::piped());
    let mut child = Session(command.spawn()?, None);
    let job_control = needs_job(script);
    command.stdin(Stdio::null()).stdout(Stdio::null());
    let mut stderr = child.0.stderr.take().unwrap();
    bu_sys::nonblocking(stderr.as_fd())?;
    let mut err = Vec::new();
    let mut count = 0;
    let mut received = Vec::new();
    let mut buffer = [0; 8192];
    let mut closed = false;
    let mut err_closed = false;
    let mut status = None;
    loop {
        let step = &script.steps[index];
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("timeout at {step:?}\n{}", screen(&vt, false)),
            ));
        }
        if !closed {
            match master.read(&mut buffer) {
                Ok(0) => closed = true,
                Ok(n) => {
                    if job_control && count == 0 {
                        let group = foreground_group(master.as_raw_fd());
                        if group < 0 {
                            return Err(io::Error::last_os_error());
                        }
                        if group <= 1 || i64::from(session_of(group)?) != i64::from(child.0.id()) {
                            return Err(io::Error::other("missing foreground job"));
                        }
                        child.1 = Some(group as u32);
                    }
                    count += n;
                    received.extend_from_slice(&buffer[..n]);
                    vt.feed(&buffer[..n]);
                }
                Err(e) if e.raw_os_error() == Some(EIO) => closed = true,
                Err(e) if transient(&e) => (),
                Err(e) => return Err(e),
            }
        }
        if !err_closed {
            match stderr.read(&mut buffer) {
                Ok(0) => err_closed = true,
                Ok(n) => err.extend_from_slice(&buffer[..n]),
                Err(e) if transient(&e) => (),
                Err(e) => return Err(e),
            }
        }
        if closed {
            vt.finish_utf8();
        }
        if count > MAX_OUTPUT || err.len() > MAX_OUTPUT || out.len() > MAX_OUTPUT {
            return Err(io::Error::other("terminal capture exceeds 1 MiB"));
        }
        if status.is_none() {
            status = child.0.try_wait()?;
        }
        if let Some((writer, bytes)) = &mut pipe {
            match writer.write(bytes) {
                Ok(n) => *bytes = &bytes[n..],
                Err(e) if e.kind() == io::ErrorKind::BrokenPipe => *bytes = &[],
                Err(e) if transient(&e) => (),
                Err(e) => return Err(e),
            }
            if bytes.is_empty() {
                pipe = None;
            }
        }
        if !closed && !vt.replies.is_empty() {
            match master.write(vt.replies.make_contiguous()) {
                Ok(n) => {
                    vt.replies.drain(..n);
                }
                Err(e) if transient(&e) => (),
                Err(e) => return Err(e),
            }
        }
        let done = closed && err_closed && status.is_some();
        if closed && !vt.replies.is_empty() {
            return Err(io::Error::other("terminal closed before input was sent"));
        }
        if vt.replies.is_empty() {
            match step {
                Step::Wait { prompt, .. } if wait_matches(&vt, step) => {
                    settings(&master, &mut out, "during")?;
                    index += 1;
                    // Capture the matched prompt before another PTY read can move it.
                    if let (Some(_), Step::Screen { colors }) = (prompt, &script.steps[index]) {
                        out.extend_from_slice(screen(&vt, *colors).as_bytes());
                        index += 1;
                    }
                    continue;
                }
                Step::Exit {
                    terminal_only,
                    output,
                    expect_signal,
                    ..
                } if done => {
                    let status = status.unwrap();
                    if expect_signal.is_some() && *expect_signal != status.signal() {
                        return Err(io::Error::other(format!(
                            "expected signal {expect_signal:?}, got {status}"
                        )));
                    }
                    settings(&master, &mut out, "after")?;
                    if *output {
                        out.extend(display::bytes(&received));
                    } else if !terminal_only {
                        out.extend_from_slice(screen(&vt, false).as_bytes());
                    }
                    if out.len() > MAX_OUTPUT {
                        return Err(io::Error::other("screen too large"));
                    }
                    return Ok((status, out, err));
                }
                Step::Wait { .. } if done => {
                    return Err(io::Error::other(format!(
                        "missed {step:?}\n{}",
                        screen(&vt, false)
                    )))
                }
                Step::Wait { .. } | Step::Exit { .. } => (),
                // exec alone doesn't mean the application installed handlers.
                Step::Signal(_) if index == launch && count == 0 && !closed => (),
                Step::Signal(_) if status.is_some() || closed => {
                    return Err(io::Error::other("child closed terminal before signal"));
                }
                action => {
                    match action {
                        Step::Send(keys) => vt.replies.extend(keys),
                        Step::Resize { rows, cols } => {
                            resize(&master, &mut vt, *rows, *cols)?;
                        }
                        Step::Stopped => {
                            wait_stopped(child.0.id() as i32, deadline)?;
                            settings(&master, &mut out, "stopped")?;
                        }
                        Step::Signal(n) => {
                            let pid = if *n == SIGCONT {
                                child.0.id()
                            } else {
                                child.1.unwrap_or(child.0.id())
                            };
                            kill(pid as i32, *n)?;
                        }
                        Step::Screen { colors } => {
                            out.extend_from_slice(screen(&vt, *colors).as_bytes())
                        }
                        _ => unreachable!(),
                    }
                    index += 1;
                    continue;
                }
            }
        }
        if closed && err_closed {
            status = child.0.try_wait()?;
            continue;
        }
        let (mut readers, mut writers) = (Vec::new(), Vec::new());
        if !closed {
            readers.push(master.as_fd());
            if !vt.replies.is_empty() {
                writers.push(master.as_fd());
            }
        }
        if !err_closed {
            readers.push(stderr.as_fd());
        }
        if let Some((writer, _)) = &pipe {
            writers.push(writer.as_fd());
        }
        let left = deadline.saturating_duration_since(Instant::now());
        match poll_any(&readers, &writers, milliseconds(left)) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => (),
            Err(e) => return Err(e),
        }
    }
}

// poll(2) counts whole milliseconds. Round up so that a wait does not end
// before the deadline.
fn milliseconds(left: Duration) -> i32 {
    i32::try_from(left.as_nanos().div_ceil(1_000_000)).unwrap_or(i32::MAX)
}

#[test]
fn poll_timeout_rounds_up_and_saturates() {
    assert_eq!(milliseconds(Duration::ZERO), 0);
    assert_eq!(milliseconds(Duration::from_nanos(1)), 1);
    assert_eq!(milliseconds(Duration::from_micros(2_500)), 3);
    assert_eq!(milliseconds(Duration::from_millis(7)), 7);
    assert_eq!(milliseconds(Duration::from_secs(u64::MAX)), i32::MAX);
}

fn transient(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    )
}
