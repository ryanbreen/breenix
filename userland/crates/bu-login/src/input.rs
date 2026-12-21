//! Terminal input for a program that has not authenticated anyone yet. Reads
//! are unbuffered, so what is typed behind a prompt stays for the next
//! program. The echo flag comes back on return, on error, and on a signal.
use bu_sys::{
    accounts::session::{wait_ready, Ready, Secret, MAX_PASSWORD},
    handlers::caught,
    signal::{self, Sigaction},
    terminal::{lflag, TCSANOW},
    Termios,
};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::fd::BorrowedFd,
    time::{Duration, Instant},
};

/// EIO(3): the line was hung up.
const EIO: i32 = 5;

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
    pub fd: BorrowedFd<'a>,
    /// A second descriptor for the same open file, for unbuffered reads and
    /// writes. Without one, every read fails.
    file: Option<File>,
    pub deadline: Option<Instant>,
    /// Signals with a counting handler that end a wait.
    pub signals: &'a [i32],
}

/// Puts the terminal's modes back when dropped.
pub struct Modes<'a>(BorrowedFd<'a>, Termios);
impl<'a> Modes<'a> {
    pub fn change(
        fd: BorrowedFd<'a>,
        action: i32,
        edit: impl FnOnce(&mut Termios),
    ) -> Result<Self, Stop> {
        let failed = |e| Stop::Failed(format!("terminal: {e}"));
        let saved = bu_sys::terminal_attributes(fd).map_err(failed)?;
        let mut next = saved;
        edit(&mut next);
        let guard = Self(fd, saved);
        bu_sys::set_terminal_attributes(fd, action, &next).map_err(failed)?;
        Ok(guard)
    }
}
impl Drop for Modes<'_> {
    fn drop(&mut self) {
        let _ = bu_sys::set_terminal_attributes(self.0, TCSANOW, &self.1);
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
            fd,
            file: fd.try_clone_to_owned().ok().map(File::from),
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
        let Some(mut file) = self.file.as_ref() else {
            return;
        };
        while !text.is_empty() {
            match file.write(text) {
                Ok(n) if n > 0 => text = &text[n.min(text.len())..],
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                _ => return,
            }
        }
    }
    pub fn byte(&self) -> Result<u8, Stop> {
        // A signal can arrive between its check and the wait. Waking up ten
        // times a second bounds how long it goes unseen.
        const SLICE: Duration = Duration::from_millis(100);
        let mut byte = [0];
        let mut file = self
            .file
            .as_ref()
            .ok_or_else(|| Stop::Failed("read: no descriptor".into()))?;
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
                let mut fds = [Ready::new(self.fd, true, false)];
                match wait_ready(&mut fds, Some(left)) {
                    Ok(0) => continue,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Ok(_) => {}
                    Err(e) => return Err(Stop::Failed(format!("wait for input: {e}"))),
                }
            }
            match file.read(&mut byte) {
                Ok(0) => return Err(Stop::End),
                Err(e) if e.raw_os_error() == Some(EIO) => return Err(Stop::End),
                Ok(_) => return Ok(byte[0]),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                    ) => {}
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
        let mut secret = Secret(Vec::with_capacity(MAX_PASSWORD));
        match self.collect(&mut secret.0, MAX_PASSWORD) {
            Err(Stop::End) if !secret.0.is_empty() => Ok(secret),
            read => read.map(|()| secret),
        }
    }
    /// Print `prompt` and read a password with the echo off.
    pub fn secret(&self, prompt: &[u8]) -> Result<Secret, Stop> {
        // The whole buffer exists up front: growing it would leave a copy of
        // the password in freed memory.
        let mut secret = Secret(Vec::with_capacity(MAX_PASSWORD));
        let modes = Modes::change(self.fd, bu_sys::terminal::TCSAFLUSH, |t| {
            t.c_lflag &= !(lflag::ECHO | lflag::ECHONL);
        })?;
        self.print(prompt);
        let read = self.collect(&mut secret.0, MAX_PASSWORD);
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
