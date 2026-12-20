//! Terminal input for a program that has not authenticated anyone yet. Reads
//! are unbuffered, so what is typed behind a prompt stays for the next
//! program. The echo flag comes back on return, on error, and on a signal.
use bu_sys::{
    handlers::caught,
    signal::{self, Sigaction},
};
use libbreenix::{
    accounts::session::Secret,
    errno::Errno,
    error::Error,
    io::{self as raw, poll_events::POLLIN, PollFd},
    termios::{self, lflag, Termios},
    types::Fd,
};
use std::{
    io,
    os::fd::{AsRawFd, BorrowedFd},
    time::{Duration, Instant},
};

#[derive(Debug)]
pub enum Stop {
    /// End of input, or the line was hung up.
    End,
    Timeout,
    /// A signal from `Input::signals` arrived.
    Signal(i32),
    Failed(String),
}

pub struct Input<'a> {
    pub fd: Fd,
    pub deadline: Option<Instant>,
    /// Signals with a counting handler that end a wait.
    pub signals: &'a [i32],
}

/// Puts the terminal's modes back when dropped.
pub struct Modes(Fd, Termios);
impl Modes {
    pub fn change(fd: Fd, action: i32, edit: impl FnOnce(&mut Termios)) -> Result<Self, Stop> {
        let mut saved = Termios::default();
        let failed = |e| Stop::Failed(format!("terminal: {e}"));
        termios::tcgetattr(fd, &mut saved).map_err(failed)?;
        let mut next = saved;
        edit(&mut next);
        let guard = Self(fd, saved);
        termios::tcsetattr(fd, action, &next).map_err(failed)?;
        Ok(guard)
    }
}
impl Drop for Modes {
    fn drop(&mut self) {
        let _ = termios::tcsetattr(self.0, termios::TCSANOW, &self.1);
    }
}

/// Signal dispositions, put back when dropped.
pub struct Held(Vec<(i32, Sigaction)>);
impl Held {
    pub fn set(signals: &[i32], action: Sigaction) -> io::Result<Self> {
        let mut held = Self(Vec::new());
        for &sig in signals {
            let mut old = Sigaction::default();
            signal::sigaction(sig, Some(&action), Some(&mut old))?;
            held.0.push((sig, old));
        }
        Ok(held)
    }
}
impl Drop for Held {
    fn drop(&mut self) {
        for (sig, old) in &self.0 {
            let _ = signal::sigaction(*sig, Some(old), None);
        }
    }
}

/// The signals that can be blocked.
pub fn all_signals() -> bu_sys::SignalSet {
    let mut set = bu_sys::SignalSet::default();
    for signal in (1..=signal::LAST_NAMED).filter_map(bu_sys::Signal::from_number) {
        if !matches!(signal, bu_sys::Signal::KILL | bu_sys::Signal::STOP) {
            set.insert(signal);
        }
    }
    set
}

impl<'a> Input<'a> {
    pub fn new(fd: BorrowedFd<'a>, deadline: Option<Instant>, signals: &'a [i32]) -> Self {
        Self {
            fd: Fd::from_raw(fd.as_raw_fd() as u64),
            deadline,
            signals,
        }
    }
    /// Count these signals until the result is dropped, instead of letting
    /// them kill the process while the echo is off.
    pub fn catch(&self) -> io::Result<Held> {
        Held::set(self.signals, Sigaction::counted())
    }
    pub fn print(&self, mut text: &[u8]) {
        while !text.is_empty() {
            match raw::write(self.fd, text) {
                Ok(n) if n > 0 => text = &text[n.min(text.len())..],
                Err(Error::Os(Errno::EINTR)) => {}
                _ => return,
            }
        }
    }
    pub fn byte(&self) -> Result<u8, Stop> {
        // A signal can arrive between its check and the wait. Waking up ten
        // times a second bounds how long it goes unseen.
        const SLICE: Duration = Duration::from_millis(100);
        let mut byte = [0];
        loop {
            if let Some(&sig) = self.signals.iter().find(|&&sig| caught(sig) != 0) {
                return Err(Stop::Signal(sig));
            }
            let mut left = None;
            if let Some(deadline) = self.deadline {
                left = Some(deadline.saturating_duration_since(Instant::now()));
                if left == Some(Duration::ZERO) {
                    return Err(Stop::Timeout);
                }
            }
            if !self.signals.is_empty() {
                left = Some(left.map_or(SLICE, |left| left.min(SLICE)));
            }
            if let Some(left) = left {
                let mut fds = [PollFd::new(self.fd, POLLIN)];
                match raw::poll_ns(&mut fds, Some(left.as_nanos() as u64)) {
                    Ok(0) | Err(Error::Os(Errno::EINTR)) => continue,
                    Ok(_) => {}
                    Err(e) => return Err(Stop::Failed(format!("wait for input: {e}"))),
                }
            }
            match raw::read(self.fd, &mut byte) {
                Ok(0) | Err(Error::Os(Errno::EIO)) => return Err(Stop::End),
                Ok(_) => return Ok(byte[0]),
                Err(Error::Os(Errno::EINTR | Errno::EAGAIN)) => {}
                Err(e) => return Err(Stop::Failed(format!("read: {e}"))),
            }
        }
    }
    /// The bytes up to a line end. Longer input is refused, not truncated.
    fn collect(&self, line: &mut Vec<u8>, limit: usize) -> Result<(), Stop> {
        loop {
            match self.byte()? {
                b'\n' | b'\r' => return Ok(()),
                byte if line.len() < limit => line.push(byte),
                _ => return Err(Stop::Failed("input is too long".into())),
            }
        }
    }
    pub fn line(&self, limit: usize) -> Result<Vec<u8>, Stop> {
        let mut line = Vec::new();
        self.collect(&mut line, limit)?;
        Ok(line)
    }
    /// Read a password from a file or a pipe, whose end also ends the line.
    pub fn secret_line(&self) -> Result<Secret, Stop> {
        let mut secret = Secret(Vec::with_capacity(bu_crypt::MAX_PASSWORD));
        match self.collect(&mut secret.0, bu_crypt::MAX_PASSWORD) {
            Err(Stop::End) if !secret.0.is_empty() => Ok(secret),
            read => read.map(|()| secret),
        }
    }
    /// Print `prompt` and read a password with the echo off.
    pub fn secret(&self, prompt: &[u8]) -> Result<Secret, Stop> {
        // The whole buffer exists up front: growing it would leave a copy of
        // the password in freed memory.
        let mut secret = Secret(Vec::with_capacity(bu_crypt::MAX_PASSWORD));
        let modes = Modes::change(self.fd, termios::TCSAFLUSH, |t| {
            t.c_lflag &= !(lflag::ECHO | lflag::ECHONL);
        })?;
        self.print(prompt);
        let read = self.collect(&mut secret.0, bu_crypt::MAX_PASSWORD);
        drop(modes);
        self.print(b"\n");
        read.map(|()| secret)
    }
}

/// End the process by a signal it caught, as the caller's shell expects.
pub fn die(sig: i32) -> ! {
    let _ = signal::sigaction(sig, Some(&Sigaction::default_action()), None);
    let _ = bu_sys::SignalSet::default().restore();
    let _ = signal::kill(std::process::id() as i32, sig);
    std::process::exit(128 + sig)
}
