//! Shared by the guest supervisor and the static Linux bcapture driver.
use bu_case::{Script, Step, MAX_OUTPUT};
use libbreenix::{
    error::Error,
    io::{
        poll_events::{POLLIN, POLLOUT},
        poll_ns, PollFd,
    },
    process::{getsid, waitpid, wifstopped, WNOHANG, WUNTRACED},
    signal::{kill, sigprocmask, SIGCHLD, SIGCONT, SIG_BLOCK, SIG_SETMASK},
    termios::*,
    Errno, Fd,
};
use libvt::TermEmu;
use std::{
    fs::File,
    io::{self, Read, Write},
    os::fd::{AsFd, AsRawFd},
    os::unix::process::ExitStatusExt,
    process::{Child, Command, ExitStatus, Stdio},
    time::Instant,
};

fn fd(file: &impl AsRawFd) -> Fd {
    Fd::from_raw(file.as_raw_fd() as u64)
}
fn os(Error::Os(e): Error) -> io::Error {
    io::Error::from_raw_os_error(e as i32)
}

// Initial PTY attributes from the pinned Linux image (stty -g, termios(3)
// and the libbreenix TCGETS layout). Keep host defaults out of comparisons.
fn initial() -> Termios {
    let mut t = Termios {
        c_iflag: 0x500,
        c_oflag: 5,
        c_cflag: 0xbf,
        c_lflag: 0x8a3b,
        ..Termios::default()
    };
    t.c_cc[..17].copy_from_slice(&[3, 28, 127, 21, 4, 0, 1, 0, 17, 19, 26, 0, 18, 15, 23, 22, 0]);
    t
}

fn settings(master: &File, out: &mut Vec<u8>, phase: &str) -> io::Result<()> {
    let t = bu_sys::tcgetattr(master.as_fd()).map_err(os)?;
    let w = get_winsize(fd(master)).map_err(os)?;
    write!(
        out,
        "{phase} {}x{} {:x}:{:x}:{:x}:{:x}:{}",
        w.ws_row, w.ws_col, t.c_iflag, t.c_oflag, t.c_cflag, t.c_lflag, t.c_line
    )?;
    for c in IoctlTermios::from(t).c_cc {
        write!(out, ":{c:x}")?;
    }
    writeln!(out)
}

fn text_end(vt: &TermEmu, row: usize, mut col: usize, text: &str) -> Option<usize> {
    let (cols, rows) = vt.size();
    for c in text.chars() {
        if row >= rows
            || col >= cols
            || vt.cell(col, row).raw_byte.is_some()
            || vt.cell(col, row).ch != c
        {
            return None;
        }
        col += bu_locale::wcwidth(c).max(1) as usize;
    }
    Some(col)
}

fn wait_matches(vt: &TermEmu, step: &Step) -> bool {
    let Step::Wait {
        row,
        col,
        text,
        prompt,
    } = step
    else {
        return false;
    };
    if let Some(prompt) = prompt {
        if vt.cursor() != (prompt.cursor_col, prompt.row) {
            return false;
        }
        let Some(end) = text_end(vt, prompt.row, 0, &prompt.text) else {
            return false;
        };
        for x in end..vt.size().0 {
            let cell = vt.cell(x, prompt.row);
            if cell.ch != ' ' || cell.raw_byte.is_some() {
                return false;
            }
        }
    }
    match col {
        Some(col) => text_end(vt, *row, *col, text).is_some(),
        None => (0..vt.size().0).any(|x| text_end(vt, *row, x, text).is_some()),
    }
}

#[test]
fn incremental_search_waits_for_the_complete_prompt() {
    let suite = bu_case::Suite::parse(include_str!("../../less/suite/manifest.json")).unwrap();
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

fn screen(vt: &TermEmu, colors: bool) -> String {
    use std::fmt::Write;
    let (cols, rows) = vt.size();
    let (x, y) = vt.cursor();
    let mut result = format!(
        "screen {rows}x{cols} cursor {} {} visible {}\n",
        y + 1,
        x + 1,
        vt.cursor_visible()
    );
    for row in 0..rows {
        let mut line = String::new();
        for col in 0..cols {
            let cell = vt.cell(col, row);
            if let Some(b) = cell.raw_byte {
                let _ = writeln!(result, "byte {} {} {b:02x}", row + 1, col + 1);
                line.push(' ');
            } else {
                line.push(cell.ch);
            }
        }
        if !line.trim_end_matches(' ').is_empty() {
            let _ = writeln!(result, "{}|{}", row + 1, line.trim_end_matches(' '));
        }
        if colors {
            let mut prev = None;
            for col in 0..cols {
                let c = vt.cell(col, row);
                let style = (c.fg, c.bg, c.bold, c.underline, c.inverse);
                if prev != Some(style) {
                    let _ = writeln!(result, "style {} {} {style:?}", row + 1, col + 1);
                    prev = Some(style);
                }
            }
        }
    }
    result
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

pub fn job() -> io::Result<()> {
    let mut args = std::env::args_os().skip(2);
    let mut cmd = Command::new(args.next().ok_or(io::ErrorKind::InvalidInput)?);
    cmd.args(args);
    let mut saved = Termios::default();
    tcgetattr(Fd::STDOUT, &mut saved).map_err(os)?;
    let restore = bu_sys::launch::monitor(&mut cmd, 0, false)?;
    let child = Session(cmd.spawn()?, None);
    let pid = child.0.id() as i32;
    loop {
        let mut status = 0;
        waitpid(pid, &mut status, WUNTRACED).map_err(os)?;
        if !wifstopped(status) {
            restore();
            drop(child);
            let status = ExitStatus::from_raw(status);
            if let Some(signal) = status.signal() {
                // Like a shell, take back the tty on abnormal termination.
                // Normal exit and suspension must expose the job's own settings.
                tcsetattr(Fd::STDOUT, TCSANOW, &saved).map_err(os)?;
                kill(std::process::id() as i32, signal).map_err(os)?;
            }
            std::process::exit(status.code().unwrap_or(125));
        }
        // Mirror the stop without touching the job's terminal settings.
        kill(std::process::id() as i32, libbreenix::signal::SIGSTOP).map_err(os)?;
        kill(-pid, SIGCONT).map_err(os)?;
    }
}

// Keep the separate foreground job in the cleanup set on a missed step.
struct Session(Child, Option<u32>);

fn resize(master: &File, vt: &mut TermEmu, rows: u16, cols: u16) -> io::Result<()> {
    set_winsize(
        fd(master),
        &Winsize {
            ws_row: rows,
            ws_col: cols,
            ..Winsize::default()
        },
    )
    .map_err(os)?;
    vt.resize(cols.into(), rows.into());
    Ok(())
}

// waitpid(2) reports a job-control stop without consuming a later exit.
// Block SIGCHLD across the check and sigtimedwait(2) to avoid lost wakeups.
fn wait_stopped(pid: i32, deadline: Instant) -> io::Result<()> {
    let mask = 1u64 << (SIGCHLD - 1);
    let mut old = 0;
    sigprocmask(SIG_BLOCK, Some(&mask), Some(&mut old)).map_err(os)?;
    let result = (|| loop {
        let mut status = 0;
        if waitpid(pid, &mut status, WUNTRACED | WNOHANG)
            .map_err(os)?
            .raw()
            != 0
        {
            return if wifstopped(status) {
                Ok(())
            } else {
                Err(io::Error::other("child exited before stopping"))
            };
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || bu_sys::launch::wait_signal(mask, Some(left))?.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "child did not stop",
            ));
        }
    })();
    sigprocmask(SIG_SETMASK, Some(&old), None).map_err(os)?;
    result
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(job) = self.1 {
            if getsid(job as i32).is_ok_and(|sid| sid.raw() == u64::from(self.0.id())) {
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
    bu_sys::tcsetattr(slave.as_fd(), TCSANOW, &initial()).map_err(os)?;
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
                        let group = tcgetpgrp(fd(&master)).map_err(os)?;
                        if group <= 1 || getsid(group).map_err(os)?.raw() != u64::from(child.0.id())
                        {
                            return Err(io::Error::other("missing foreground job"));
                        }
                        child.1 = Some(group as u32);
                    }
                    count += n;
                    vt.feed(&buffer[..n]);
                }
                Err(e) if e.raw_os_error() == Some(Errno::EIO as i32) => closed = true,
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
                    if !terminal_only {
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
                            kill(pid as i32, *n).map_err(os)?;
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
        let mut fds = Vec::new();
        if !closed {
            let events = if vt.replies.is_empty() {
                POLLIN
            } else {
                POLLIN | POLLOUT
            };
            fds.push(PollFd::new(fd(&master), events));
        }
        if !err_closed {
            fds.push(PollFd::new(fd(&stderr), POLLIN));
        }
        if let Some((writer, _)) = &pipe {
            fds.push(PollFd::new(fd(writer), POLLOUT));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        match poll_ns(&mut fds, Some(left.as_nanos() as u64)) {
            Ok(_) | Err(Error::Os(Errno::EINTR)) => (),
            Err(e) => return Err(os(e)),
        }
    }
}
fn transient(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    )
}
