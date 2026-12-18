use bu_sys::{
    isatty,
    screen::{self, ECHO, ECHOCTL, ECHOE, ECHONL, ICANON, ICRNL, ISIG, ONLCR, OPOST, VMIN, VTIME},
    set_terminal_attributes,
    signal::*,
    terminal::{cc, window_size, Termios, TCSANOW},
    terminal_attributes,
};
use std::{
    fs::File,
    io,
    os::fd::{AsFd, AsRawFd, BorrowedFd},
    sync::{
        atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU8, Ordering},
        OnceLock,
    },
    time::{Duration, Instant},
};

static RESIZED: AtomicBool = AtomicBool::new(false);
static SUSPEND: AtomicBool = AtomicBool::new(false);
static STOP: AtomicI32 = AtomicI32::new(0);
// Single owner. Publish a complete TCGETS snapshot before entering raw
// mode. No locks, allocation or borrowed Rust pointers in signal context.
static OWNED: AtomicBool = AtomicBool::new(false);
static FD: AtomicI32 = AtomicI32::new(-1);
static FLAGS: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
static SPEEDS: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
static LINE: AtomicU8 = AtomicU8::new(0);
static CC: [AtomicU8; cc::NCCS] = [const { AtomicU8::new(0) }; cc::NCCS];
static EXIT: OnceLock<bool> = OnceLock::new();

fn publish(fd: BorrowedFd<'_>, t: Termios) {
    SPEEDS[0].store(t.c_ispeed, Ordering::Relaxed);
    SPEEDS[1].store(t.c_ospeed, Ordering::Relaxed);
    for (word, value) in FLAGS
        .iter()
        .zip([t.c_iflag, t.c_oflag, t.c_cflag, t.c_lflag])
    {
        word.store(value, Ordering::Relaxed);
    }
    LINE.store(t.c_line, Ordering::Relaxed);
    for (slot, c) in CC.iter().zip(t.c_cc) {
        slot.store(c, Ordering::Relaxed);
    }
    FD.store(fd.as_raw_fd(), Ordering::Release);
}

extern "C" fn restore() {
    let fd = FD.load(Ordering::Acquire);
    if fd < 0 {
        return;
    }
    let [c_iflag, c_oflag, c_cflag, c_lflag] = FLAGS.each_ref().map(|a| a.load(Ordering::Relaxed));
    let t = Termios {
        c_iflag,
        c_oflag,
        c_cflag,
        c_lflag,
        c_line: LINE.load(Ordering::Relaxed),
        c_cc: CC.each_ref().map(|a| a.load(Ordering::Relaxed)),
        c_ispeed: SPEEDS[0].load(Ordering::Relaxed),
        c_ospeed: SPEEDS[1].load(Ordering::Relaxed),
    };
    screen::restore_foreground(fd, &t);
}

extern "C" fn notify(sig: i32) {
    if sig == SIGWINCH {
        RESIZED.store(true, Ordering::Relaxed)
    } else {
        restore();
        match sig {
            SIGTSTP | SIGTTIN => SUSPEND.store(true, Ordering::Relaxed),
            SIGINT | SIGQUIT => {
                // A later interrupt must not hide a pending hangup.
                let _ = STOP.compare_exchange(0, sig, Ordering::Relaxed, Ordering::Relaxed);
            }
            SIGTERM | SIGHUP => STOP.store(sig, Ordering::Relaxed),
            _ => {
                // A synchronous fault cannot safely return to the event loop.
                // The signal is blocked until sigreturn, then takes its default action.
                let _ = sigaction(sig, Some(&Sigaction::default_action()), None);
                screen::reraise(sig);
            }
        }
    }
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

#[derive(Clone, Copy)]
pub enum InputMode {
    /// Keep stdin and its line discipline, including when reading a script.
    Line { catch_term: bool },
    /// Deliver even the terminal's interrupt, quit and suspend bytes.
    Raw,
    /// Raw keystrokes with output processing but no newline expansion.
    Editor,
    /// Single keys, with signal generation and literal CR and LF.
    Cbreak,
    /// Single keys, with signal generation and normal line endings.
    Prompt,
}

pub struct Terminal {
    input: Option<File>,
    stdin: io::Stdin,
    change_mask: u64,
    mode: InputMode,
    saved: Termios,
    actions: Vec<(i32, Sigaction)>,
    eof: bool,
}
impl Terminal {
    pub fn open() -> io::Result<Self> {
        Self::open_in(InputMode::Raw)
    }
    pub fn open_in(mode: InputMode) -> io::Result<Self> {
        if std::env::var_os("TERM").is_some_and(|term| {
            term.to_str()
                .and_then(super::entry)
                .is_some_and(|entry| entry.init.is_empty())
        }) {
            return Err(io::Error::other(
                "dumb terminal: cursor addressing unavailable",
            ));
        }
        Self::open_input(mode)
    }

    /// Acquire keys and signal handling for a caller that draws no screen.
    pub fn open_input(mode: InputMode) -> io::Result<Self> {
        let stdin = io::stdin();
        let input = if matches!(mode, InputMode::Line { .. }) || isatty(stdin.as_fd()) {
            None
        } else {
            Some(File::options().read(true).write(true).open("/dev/tty")?)
        };
        let signals = screen::signal_mask()?;
        // FreeBSD signal(3) assigns 32 to SIGTHR. sigfillset includes it,
        // but sigaction rejects a handler for it (foreground_restore).
        #[cfg(target_os = "freebsd")]
        let signals = signals & !sigmask(32);
        if OWNED.swap(true, Ordering::AcqRel) {
            return Err(io::Error::other("terminal already in use"));
        }
        let mut tty = Self {
            input,
            stdin,
            // Let a background TCSETS stop the job (POSIX Terminal Access Control).
            change_mask: signals & !sigmask(SIGTTOU),
            mode,
            saved: Termios::default(),
            actions: Vec::new(),
            eof: false,
        };
        RESIZED.store(false, Ordering::Relaxed);
        SUSPEND.store(false, Ordering::Relaxed);
        STOP.store(0, Ordering::Relaxed);
        let action = Sigaction {
            mask: tty.change_mask,
            ..Sigaction::new(notify)
        };
        if let InputMode::Line { catch_term } = mode {
            // POSIX ed/ex Asynchronous Events. Keep the caller's settings
            // and leave the snapshot slot empty in canonical mode.
            tty.install(SIGINT, action)?;
            tty.install(SIGHUP, action)?;
            if catch_term {
                tty.install(SIGTERM, action)?;
            }
            tty.install(SIGQUIT, Sigaction::ignore())?;
            return Ok(tty);
        }
        tty.saved = terminal_attributes(tty.fd())?;
        if !*EXIT.get_or_init(|| bu_sys::launch::on_exit(restore).is_ok()) {
            return Err(io::Error::other("cannot register terminal cleanup"));
        }
        // Leave reserved signals, ignored notifications, and
        // continuation alone. No handler can catch SIGSTOP or SIGKILL.
        for sig in 1..=64 {
            if signals & sigmask(sig) == 0
                || matches!(sig, SIGKILL | SIGSTOP | SIGCONT | SIGCHLD | SIGURG)
            {
                continue;
            }
            // Let the kernel stop a background opener and restart TCSETS on fg.
            let handler = if sig == SIGTTOU {
                Sigaction::default_action()
            } else {
                action
            };
            tty.install(sig, handler)?;
        }
        publish(tty.fd(), tty.saved);
        tty.raw()?;
        Ok(tty)
    }
    fn install(&mut self, sig: i32, action: Sigaction) -> io::Result<()> {
        let mut old = Sigaction::default();
        sigaction(sig, Some(&action), Some(&mut old))?;
        self.actions.push((sig, old));
        Ok(())
    }
    fn fd(&self) -> BorrowedFd<'_> {
        self.input
            .as_ref()
            .map_or_else(|| self.stdin.as_fd(), AsFd::as_fd)
    }
    /// Give a foreground command the original settings, keeping the signal guards.
    pub fn restore(&self) -> io::Result<()> {
        if matches!(self.mode, InputMode::Line { .. }) {
            return Ok(());
        }
        set_terminal_attributes(self.fd(), TCSANOW, &self.saved)
    }
    /// Reapply the selected input settings after restoring the tty.
    pub fn raw(&self) -> io::Result<()> {
        let mut attrs = self.saved;
        // termios(3), TCGETS bits as in stty/src/modes.rs. The two
        // noncanonical profiles follow the watch and top key captures.
        match self.mode {
            InputMode::Line { .. } => return Ok(()),
            InputMode::Raw | InputMode::Editor => {
                screen::raw(&mut attrs)?;
                // termios(3), vi/suite Linux PTY captures. The editor
                // addresses the cursor itself and reads the signal keys.
                if matches!(self.mode, InputMode::Editor) {
                    attrs.c_lflag &= !ECHOE;
                    attrs.c_oflag = (self.saved.c_oflag | OPOST) & !ONLCR;
                }
            }
            InputMode::Cbreak | InputMode::Prompt => {
                attrs.c_lflag &= !(ICANON | ECHO | ECHONL);
                attrs.c_lflag |= ISIG;
                attrs.c_cc[VMIN] = 1;
                attrs.c_cc[VTIME] = 0;
                if matches!(self.mode, InputMode::Cbreak) {
                    attrs.c_iflag &= !ICRNL;
                    attrs.c_oflag &= !ONLCR;
                } else {
                    attrs.c_iflag |= screen::BRKINT;
                    attrs.c_lflag &= !(ECHOE | ECHOCTL);
                }
            }
        }
        // A stop between the last check and TCSETS must not re-arm raw
        // mode behind the handler's back.
        let mut mask = 0;
        sigprocmask(SIG_SETMASK, Some(&self.change_mask), Some(&mut mask))?;
        let result = if self.stopping() || SUSPEND.load(Ordering::Relaxed) {
            Ok(())
        } else {
            set_terminal_attributes(self.fd(), TCSANOW, &attrs)
        };
        sigprocmask(SIG_SETMASK, Some(&mask), None)?;
        result
    }
    pub fn suspend_requested(&self) -> bool {
        SUSPEND.swap(false, Ordering::Relaxed)
    }
    pub fn suspend(&self) -> io::Result<()> {
        // notify already restored the foreground terminal before requesting suspension.
        // SIGCONT resumes execution here, outside the signal handler.
        kill(std::process::id() as i32, SIGSTOP)?;
        self.raw()
    }
    pub fn window(&self) -> (usize, usize) {
        let w = window_size(io::stdout().as_fd())
            .or_else(|_| window_size(self.fd()))
            .unwrap_or_default();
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
    /// Consume the termination request while servicing a command's pipe.
    pub fn take_signal(&self) -> Option<i32> {
        let sig = STOP.swap(0, Ordering::Relaxed);
        (sig != 0).then_some(sig)
    }
    /// Keep signal handling responsive even when a child holds a silent pipe.
    pub fn readable(&self, pipe: &io::PipeReader) -> io::Result<bool> {
        Self::ready(pipe.as_fd())
    }
    fn ready(fd: BorrowedFd<'_>) -> io::Result<bool> {
        match screen::poll_input(Some(fd), Duration::from_millis(100)) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => Ok(false),
            result => result,
        }
    }
    /// A process-directed SIGINT does not flush the unfinished canonical
    /// input line as the terminal's interrupt key does (termios(3)).
    pub fn discard_input(&self) -> io::Result<()> {
        if isatty(self.fd()) {
            screen::discard_input(self.fd())?;
        }
        Ok(())
    }
    pub fn wait(&mut self, timeout: Duration) -> io::Result<Event> {
        // A prompt cannot receive a key once the input stream has ended.
        if self.eof && timeout == Duration::MAX {
            return Ok(Event::Eof);
        }
        let start = Instant::now();
        loop {
            if let Some(sig) = self.take_signal() {
                return Ok(Event::Signal(sig));
            }
            if self.suspend_requested() {
                return Ok(Event::Suspend);
            }
            if RESIZED.swap(false, Ordering::Relaxed) {
                return Ok(Event::Resize);
            }
            let active = (!self.eof).then(|| self.fd());
            // Bound signal latency if delivery races the transition into poll.
            let left = timeout
                .saturating_sub(start.elapsed())
                .min(Duration::from_millis(100));
            match screen::poll_input(active, left) {
                Ok(false) if start.elapsed() >= timeout => return Ok(Event::Timeout),
                Ok(false) => continue,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
                Ok(true) => {}
            }
            let mut byte = [0];
            match screen::read_input(self.fd(), &mut byte) {
                Ok(0) => {
                    self.eof = true;
                    return Ok(Event::Eof);
                }
                Ok(_) => return Ok(Event::Key(byte[0])),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
    }
}
// BufRead retries Interrupted. Return a distinct error to unwind nested
// commands, leaving the signal for the editor. The bounded poll closes
// the same check-to-wait race as wait().
impl io::Read for &Terminal {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        while !self.stopping() {
            if Terminal::ready(self.fd())? && !self.stopping() {
                match screen::read_input(self.fd(), bytes) {
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    result => return result,
                }
            }
        }
        Err(io::Error::other("input interrupted"))
    }
}
impl Drop for Terminal {
    fn drop(&mut self) {
        restore();
        FD.store(-1, Ordering::Release);
        for (sig, old) in &self.actions {
            let _ = sigaction(*sig, Some(old), None);
        }
        OWNED.store(false, Ordering::Release);
    }
}
