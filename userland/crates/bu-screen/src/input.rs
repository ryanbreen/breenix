use libbreenix::{
    error::Error,
    io::{poll_events::POLLIN, poll_ns, read, PollFd},
    signal::*,
    termios::*,
    Errno, Fd,
};
use std::{
    io,
    sync::atomic::{AtomicBool, AtomicI32, Ordering},
    time::{Duration, Instant},
};

static RESIZED: AtomicBool = AtomicBool::new(false);
static SUSPEND: AtomicBool = AtomicBool::new(false);
static STOP: AtomicI32 = AtomicI32::new(0);
extern "C" fn notify(sig: i32) {
    if sig == SIGWINCH {
        RESIZED.store(true, Ordering::Relaxed)
    } else if sig == SIGTSTP {
        SUSPEND.store(true, Ordering::Relaxed)
    } else {
        STOP.store(sig, Ordering::Relaxed)
    }
}
fn error(Error::Os(e): Error) -> io::Error {
    io::Error::from_raw_os_error(e as i32)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    Key(u8),
    Resize,
    Suspend,
    Timeout,
    Signal(i32),
    Eof,
}

pub struct Terminal {
    saved: Option<Termios>,
    actions: Vec<(i32, Sigaction)>,
    eof: bool,
}
impl Terminal {
    pub fn open() -> io::Result<Self> {
        let mut tty = Self {
            saved: None,
            actions: Vec::new(),
            eof: false,
        };
        RESIZED.store(false, Ordering::Relaxed);
        SUSPEND.store(false, Ordering::Relaxed);
        STOP.store(0, Ordering::Relaxed);
        for sig in [SIGWINCH, SIGTSTP, SIGINT, SIGTERM, SIGHUP, SIGQUIT] {
            let mut old = Sigaction::default();
            sigaction(sig, Some(&Sigaction::new(notify)), Some(&mut old)).map_err(error)?;
            tty.actions.push((sig, old));
        }
        // termios(3), noncanonical MIN > 0, TIME = 0. poll(2) owns the deadline.
        let mut attrs = Termios::default();
        if isatty(Fd::STDIN) {
            tcgetattr(Fd::STDIN, &mut attrs).map_err(error)?;
            tty.saved = Some(attrs);
        }
        tty.raw()?;
        Ok(tty)
    }
    fn raw(&self) -> io::Result<()> {
        if let Some(mut attrs) = self.saved {
            attrs.c_lflag &= !(lflag::ICANON | lflag::ECHO | lflag::ECHONL);
            attrs.c_cc[cc::VMIN] = 1;
            attrs.c_cc[cc::VTIME] = 0;
            tcsetattr(Fd::STDIN, TCSANOW, &attrs).map_err(error)?;
        }
        Ok(())
    }
    pub fn suspend_requested(&self) -> bool {
        SUSPEND.swap(false, Ordering::Relaxed)
    }
    pub(super) fn suspend(&self) -> io::Result<()> {
        if let Some(attrs) = self.saved {
            tcsetattr(Fd::STDIN, TCSANOW, &attrs).map_err(error)?;
        }
        // SIGCONT resumes execution here, outside the signal handler.
        kill(std::process::id() as i32, SIGSTOP).map_err(error)?;
        self.raw()
    }
    pub fn window(&self) -> (usize, usize) {
        let w = get_winsize(Fd::STDOUT).unwrap_or_default();
        (
            if w.ws_row == 0 { 24 } else { w.ws_row as usize },
            if w.ws_col == 0 { 80 } else { w.ws_col as usize },
        )
    }
    pub fn size(&self) -> (usize, usize) {
        let (height, width) = self.window();
        // watch(1) environment overrides. Default geometry follows btest's PTY.
        let dimension = |key: &str, fallback: usize| {
            std::env::var(key)
                .ok()
                .and_then(|s| s.parse::<u16>().ok())
                .filter(|v| *v > 0)
                .map(usize::from)
                .unwrap_or(fallback)
        };
        (dimension("LINES", height), dimension("COLUMNS", width))
    }
    pub fn stopping(&self) -> bool {
        STOP.load(Ordering::Relaxed) != 0
    }
    /// Keep signal handling responsive even when a child holds a silent pipe.
    pub fn readable(&self, pipe: &io::PipeReader) -> io::Result<bool> {
        use std::os::fd::AsRawFd;
        let fd = Fd::from_raw(pipe.as_raw_fd() as u64);
        match poll_ns(&mut [PollFd::new(fd, POLLIN)], Some(100_000_000)) {
            Ok(n) => Ok(n != 0),
            Err(Error::Os(Errno::EINTR)) => Ok(false),
            Err(e) => Err(error(e)),
        }
    }
    pub fn wait(&mut self, timeout: Duration) -> io::Result<Event> {
        // A prompt cannot receive a key once the input stream has ended.
        if self.eof && timeout == Duration::MAX {
            return Ok(Event::Eof);
        }
        let start = Instant::now();
        loop {
            let sig = STOP.swap(0, Ordering::Relaxed);
            if sig != 0 {
                return Ok(Event::Signal(sig));
            }
            if self.suspend_requested() {
                return Ok(Event::Suspend);
            }
            if RESIZED.swap(false, Ordering::Relaxed) {
                return Ok(Event::Resize);
            }
            let mut fds = [PollFd::new(Fd::STDIN, POLLIN)];
            let active = if self.eof {
                &mut fds[..0]
            } else {
                &mut fds[..]
            };
            // Bound signal latency if delivery races the transition into ppoll.
            let left = timeout
                .saturating_sub(start.elapsed())
                .min(Duration::from_millis(100));
            match poll_ns(active, Some(left.as_nanos() as u64)) {
                Ok(0) if start.elapsed() >= timeout => return Ok(Event::Timeout),
                Ok(0) | Err(Error::Os(Errno::EINTR)) => continue,
                Err(e) => return Err(error(e)),
                Ok(_) => {}
            }
            let mut byte = [0];
            match read(Fd::STDIN, &mut byte) {
                Ok(0) => {
                    self.eof = true;
                    return Ok(Event::Eof);
                }
                Ok(_) => return Ok(Event::Key(byte[0])),
                Err(Error::Os(Errno::EINTR)) => continue,
                Err(e) => return Err(error(e)),
            }
        }
    }
}
impl Drop for Terminal {
    fn drop(&mut self) {
        if let Some(attrs) = self.saved.take() {
            let _ = tcsetattr(Fd::STDIN, TCSANOW, &attrs);
        }
        for (sig, old) in &self.actions {
            let _ = sigaction(*sig, Some(old), None);
        }
    }
}
