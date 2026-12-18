//! Keep a parent in the PTY session so the foreground group isn't orphaned.
//! The session leader reports waitpid events on a private socket. Close the
//! reporting descriptor on exec while passing the PTY and limits to the job.
use crate::{host, Operation};
use bu_case::{Case, Script, Step};
use bu_sys::{launch, signal};
use std::{
    env, io,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            net::UnixDatagram,
            process::{CommandExt, ExitStatusExt},
        },
    },
    path::Path,
    process::{Command, ExitStatus},
};

fn needed(script: &Script) -> bool {
    script
        .steps
        .iter()
        .any(|step| matches!(step, Step::Stopped))
}

pub fn command(program: &Path, case: &Case) -> io::Result<Command> {
    if !case.script.as_ref().is_some_and(needed) {
        return Ok(Command::new(program));
    }
    let mut cmd = Command::new(env::current_exe().op("locate PTY supervisor")?);
    cmd.arg("__pty-job").arg(program);
    Ok(cmd)
}

const CHANNEL: &str = "BREPLAY_JOB_FD";

pub struct Job {
    events: UnixDatagram,
    pid: Option<i32>,
    session: i32,
}

impl Job {
    pub fn attach(script: &Script, cmd: &mut Command) -> io::Result<Option<Self>> {
        if !needed(script) {
            return Ok(None);
        }
        let (events, reporter) = UnixDatagram::pair().op("create job channel")?;
        events
            .set_nonblocking(true)
            .op("set nonblocking job channel")?;
        cmd.env(CHANNEL, reporter.as_raw_fd().to_string());
        // SAFETY: only fcntl on the socket held by the closure until exec.
        unsafe {
            cmd.pre_exec(move || launch::inherit(reporter.as_raw_fd(), false));
        }
        Ok(Some(Self {
            events,
            pid: None,
            session: 0,
        }))
    }

    fn receive(&self) -> io::Result<Option<i32>> {
        let mut bytes = [0; 4];
        match self.events.recv(&mut bytes) {
            Ok(4) => Ok(Some(i32::from_ne_bytes(bytes))),
            Ok(_) => Err(io::Error::other("short job report")),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(None),
            Err(e) => Err(e).op("receive job report"),
        }
    }

    pub fn started(&mut self, session: u32) -> io::Result<()> {
        self.session = session as i32;
        if self.pid.is_none() {
            self.pid = self.receive()?;
        }
        Ok(())
    }

    pub fn stopped(&self) -> io::Result<bool> {
        if self.pid.is_none() {
            return Ok(false);
        }
        match self.receive()? {
            None => Ok(false),
            Some(word) if ExitStatus::from_raw(word).stopped_signal().is_some() => Ok(true),
            Some(_) => Err(io::Error::other("foreground job exited before stop")),
        }
    }

    fn owned(&self) -> Option<i32> {
        unsafe extern "C" {
            fn getsid(pid: i32) -> i32;
        }
        // SAFETY: POSIX getsid(2) takes a scalar PID. Only signal our session.
        self.pid
            .filter(|&pid| pid > 1 && self.session > 1 && unsafe { getsid(pid) } == self.session)
    }

    pub fn signal(&self, number: i32) -> io::Result<()> {
        let pid = self
            .owned()
            .ok_or_else(|| io::Error::other("no foreground job to signal"))?;
        // The script uses the Linux capture's SIGCONT number. Resume the
        // whole group, including the program watch is waiting for.
        if number == 18 {
            signal::kill(-pid, signal::SIGCONT).op("continue foreground group")
        } else {
            signal::kill(pid, number).op("signal foreground job")
        }
    }

    pub fn status(&mut self, supervisor: ExitStatus, stderr: &[u8]) -> io::Result<ExitStatus> {
        if !supervisor.success() {
            let detail = std::str::from_utf8(stderr).unwrap_or("non-UTF-8 diagnostic");
            return Err(io::Error::other(format!(
                "PTY supervisor {supervisor}: {detail}"
            )));
        }
        let word = self
            .receive()?
            .ok_or_else(|| io::Error::other("missing job exit status"))?;
        let status = ExitStatus::from_raw(word);
        if status.stopped_signal().is_some() {
            return Err(io::Error::other("unexpected foreground stop"));
        }
        self.pid = None;
        Ok(status)
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        if let Some(pid) = self.owned() {
            let _ = host::kill_process_group(pid as u32);
        }
    }
}

pub fn supervise() -> io::Result<()> {
    let fd = env::var(CHANNEL)
        .ok()
        .and_then(|s| s.parse::<i32>().ok())
        .filter(|&fd| fd > 2)
        .ok_or_else(|| io::Error::other("missing job channel descriptor"))?;
    launch::inherit(fd, true).op("close job channel on exec")?;
    // SAFETY: the re-exec transfers the sole child-side descriptor here.
    let events = unsafe { UnixDatagram::from_raw_fd(fd) };
    let mut args = env::args_os().skip(2);
    let mut cmd = Command::new(
        args.next()
            .ok_or_else(|| io::Error::other("missing foreground command"))?,
    );
    cmd.args(args).env_remove(CHANNEL);
    let restore = launch::monitor(&mut cmd, 0, false).op("set up foreground handoff")?;
    let child = cmd.spawn().op("spawn foreground command")?;
    let pid = child.id() as i32;
    let result = (|| {
        events
            .send(&pid.to_ne_bytes())
            .op("report foreground PID")?;
        loop {
            // macOS and FreeBSD waitpid(2), watch key-suspend. A private
            // SIGSTOP probe on each host returned stopped_signal() with 2.
            const WUNTRACED: i32 = 2;
            unsafe extern "C" {
                fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
                fn tcgetpgrp(fd: i32) -> i32;
            }
            let mut word = 0;
            // SAFETY: wait only for our child into one writable status word.
            if unsafe { waitpid(pid, &mut word, WUNTRACED) } < 0 {
                return Err(io::Error::last_os_error()).op("waitpid foreground job");
            }
            let stopped = ExitStatus::from_raw(word).stopped_signal().is_some();
            // SAFETY: POSIX tcgetpgrp(3) queries our controlling PTY on stdout.
            if stopped && unsafe { tcgetpgrp(1) } != pid {
                return Err(io::Error::other(
                    "stopped job does not own the foreground PTY",
                ));
            }
            events
                .send(&word.to_ne_bytes())
                .op("report foreground status")?;
            if !stopped {
                return Ok(());
            }
        }
    })();
    let cleanup = host::kill_process_group(child.id()).op("clean up foreground group");
    restore();
    result.and(cleanup)
}
