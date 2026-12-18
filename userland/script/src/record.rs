//! script(1) on a private controlling PTY. The parent alone writes logs.
use crate::{log::Logs, options::Options, platform};
use bu_sys::{launch, signal::*, terminal::*};
use std::{
    ffi::OsString,
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::AsFd,
        unix::{
            ffi::{OsStrExt, OsStringExt},
            process::ExitStatusExt,
        },
    },
    process::{Child, Command, ExitCode, ExitStatus},
    sync::atomic::{AtomicBool, Ordering},
};

static RESIZE: AtomicBool = AtomicBool::new(false);
static FLUSH: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(false);
extern "C" fn notify(sig: i32) {
    match sig {
        SIGWINCH => &RESIZE,
        SIGUSR1 => &FLUSH,
        _ => &STOP,
    }
    .store(true, Ordering::Relaxed);
}

struct Raw(Termios);
impl Raw {
    fn enter(mut t: Termios) -> io::Result<Self> {
        let saved = Self(t);
        platform::raw(&mut t)?;
        bu_sys::set_terminal_attributes(io::stdin().as_fd(), TCSANOW, &t)?;
        Ok(saved)
    }
}
impl Drop for Raw {
    fn drop(&mut self) {
        let _ = bu_sys::set_terminal_attributes(io::stdin().as_fd(), TCSANOW, &self.0);
    }
}

fn shell() -> OsString {
    use bu_sys::identity::{parse::Passwd, session::real_uid};
    std::env::var_os("SHELL")
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let passwd = std::fs::read("/etc/passwd").ok()?;
            let uid = real_uid();
            passwd
                .split(|&b| b == b'\n')
                .filter_map(Passwd::parse)
                .find(|p| p.uid == uid)
                .map(|p| OsString::from_vec(p.fields[6].to_vec()))
        })
        .unwrap_or_else(|| "/bin/sh".into())
}
fn transient(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
    )
}

fn pump(
    master: &mut File,
    child: &mut Child,
    logs: &mut Logs,
    eof: u8,
) -> io::Result<Option<ExitStatus>> {
    let mut input = [0; 8192];
    let mut output = [0; 8192];
    let mut pending = 0..0;
    let mut exited = None;
    let mut ended = false;
    let mut stdout = io::stdout().lock();
    loop {
        if STOP.load(Ordering::Relaxed) || logs.exceeded() {
            return Ok(None);
        }
        if FLUSH.swap(false, Ordering::Relaxed) {
            logs.flush()?;
        }
        if RESIZE.swap(false, Ordering::Relaxed) {
            if let Ok(w) = window_size(io::stdin().as_fd()) {
                set_window_size(master.as_fd(), &w)?;
                logs.resize(w)?;
            }
        }
        // Service output even with input queued for a blocked reader.
        // Drain the master before reporting the shell's exit.
        match master.read(&mut output) {
            Ok(0) => return child.wait().map(Some),
            Ok(n) => {
                stdout.write_all(&output[..n])?;
                stdout.flush()?;
                logs.record(false, &output[..n])?;
                if logs.exceeded() {
                    return Ok(None);
                }
            }
            Err(e) if platform::hangup(&e) => return child.wait().map(Some),
            Err(e) if transient(&e) => {
                if exited.is_some() {
                    return Ok(exited);
                }
            }
            Err(e) => return Err(e),
        }
        // Bound signal latency across the check-to-poll race.
        let (readable, writable, input_ready) = match platform::poll(
            master.as_fd(),
            !ended && pending.is_empty(),
            !pending.is_empty(),
        ) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            other => other?,
        };
        if !readable && !writable {
            // The last write can race poll and wait. Drain through EAGAIN
            // even if another process inherited the slave.
            exited = child.try_wait()?;
            if exited.is_some() {
                continue;
            }
        }
        if input_ready {
            match platform::input(&mut input) {
                Ok(0) => {
                    ended = true;
                    // termios(3) VEOF is a line-discipline event, not recorded input.
                    input[0] = eof;
                    pending = 0..1;
                }
                Ok(n) => {
                    logs.record(true, &input[..n])?;
                    pending = 0..n;
                }
                Err(e) if transient(&e) => continue,
                Err(e) => return Err(e),
            }
        }
        if !pending.is_empty() && writable {
            match platform::send(master, &input[pending.clone()], ended) {
                Ok(n) => pending.start += n,
                Err(e) if transient(&e) => (),
                Err(e) if platform::hangup(&e) => ended = true,
                Err(e) => return Err(e),
            }
        }
    }
}

fn run(o: Options<'_>, mut logs: Logs) -> io::Result<u8> {
    let (mut master, slave) = bu_sys::process::terminal_pair()?;
    bu_sys::nonblocking(master.as_fd())?;
    let outer = bu_sys::terminal_attributes(io::stdin().as_fd()).ok();
    let size = window_size(io::stdin().as_fd()).ok();
    if let Some(w) = size {
        set_window_size(master.as_fd(), &w)?;
    }
    let mut attrs = match outer {
        Some(t) => t,
        None => bu_sys::terminal_attributes(slave.as_fd())?,
    };
    if o.echo.unwrap_or(true) {
        attrs.c_lflag |= lflag::ECHO;
    } else {
        attrs.c_lflag &= !lflag::ECHO;
    }
    bu_sys::set_terminal_attributes(slave.as_fd(), TCSANOW, &attrs)?;
    let shell = shell();
    let mut command = if let Some((prog, args)) = o.program.split_first() {
        let mut cmd = Command::new(prog);
        cmd.args(args);
        cmd
    } else {
        let mut cmd = Command::new(&shell);
        if let Some(text) = o.command {
            cmd.arg("-c").arg(text);
        } else {
            cmd.arg("-i");
        }
        cmd
    };
    command
        .stdin(slave.try_clone()?)
        .stdout(slave.try_clone()?)
        .stderr(slave);
    launch::new_session(&mut command, false);
    launch::controlling_stdout(&mut command);
    for sig in [SIGUSR1, SIGWINCH, SIGINT, SIGTERM, SIGHUP, SIGQUIT] {
        sigaction(sig, Some(&Sigaction::new(notify)), None)?;
    }
    logs.begin(&o, &shell, size)?;
    let raw = outer.map(Raw::enter).transpose()?;
    let mut child = command.spawn()?;
    drop(command);
    let outcome = pump(&mut master, &mut child, &mut logs, attrs.c_cc[cc::VEOF]);
    drop(raw);
    drop(master);
    let code = match outcome {
        Ok(Some(status)) => status
            .code()
            .unwrap_or_else(|| 128 + status.signal().unwrap_or_default()),
        other => {
            // setsid made our unreaped child the leader of this private group.
            if child.try_wait()?.is_none() {
                let _ = bu_sys::kill_process_group(child.id());
            }
            child.wait()?;
            other?;
            // The recorder ended the session. Reaping the shell after closing
            // the master does not give us a command exit code.
            if !logs.exceeded() {
                writeln!(
                    io::stderr(),
                    "\nSession terminated, killing shell... ...killed."
                )?;
            }
            0
        }
    };
    logs.finish(code)?;
    if !o.quiet {
        if let Some(limit) = o.limit.filter(|_| logs.exceeded()) {
            writeln!(
                io::stdout(),
                "Script terminated, max output files size {limit} exceeded."
            )?;
        }
        writeln!(io::stdout(), "Script done.")?;
    }
    Ok(if logs.exceeded() {
        1
    } else if o.status {
        code as u8
    } else {
        0
    })
}
fn start(argv: impl Iterator<Item = std::ffi::OsString>) -> Result<u8, OsString> {
    let args = argv.skip(1).collect::<Vec<_>>();
    let Some(opts) = crate::options::parse(&args)? else {
        return Ok(0);
    };
    let logs = Logs::open(&opts)?;
    run(opts, logs).map_err(|e| e.to_string().into())
}
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    match start(argv) {
        Ok(code) => code.into(),
        Err(e) => {
            let _ = io::stderr().write_all(&[b"script: ", e.as_bytes(), b"\n"].concat());
            ExitCode::FAILURE
        }
    }
}
