use libbreenix::termios::{cc, iflag, lflag, oflag, tcgetattr, tcsetattr, Termios, TCSANOW};
use libbreenix::types::Fd;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::fd::AsRawFd;

pub const RIS: &[u8] = b"\x1bc";

fn sane_termios(mut attrs: Termios) -> Termios {
    // Restore the Breenix line discipline defaults, preserving serial settings.
    attrs.c_iflag = iflag::ICRNL;
    attrs.c_oflag = oflag::OPOST | oflag::ONLCR;
    attrs.c_lflag =
        lflag::ISIG | lflag::ICANON | lflag::ECHO | lflag::ECHOE | lflag::ECHOK | lflag::IEXTEN;
    attrs.c_cc = [0; cc::NCCS];
    attrs.c_cc[cc::VINTR] = b'\x03'; // Ctrl-C
    attrs.c_cc[cc::VQUIT] = b'\x1c'; // Ctrl-backslash
    attrs.c_cc[cc::VERASE] = b'\x7f'; // DEL
    attrs.c_cc[cc::VKILL] = b'\x15'; // Ctrl-U
    attrs.c_cc[cc::VEOF] = b'\x04'; // Ctrl-D
    attrs.c_cc[cc::VMIN] = 1;
    attrs.c_cc[cc::VSTART] = b'\x11'; // Ctrl-Q
    attrs.c_cc[cc::VSTOP] = b'\x13'; // Ctrl-S
    attrs.c_cc[cc::VSUSP] = b'\x1a'; // Ctrl-Z
    attrs.c_cc[cc::VWERASE] = b'\x17'; // Ctrl-W
    attrs.c_cc[cc::VLNEXT] = b'\x16'; // Ctrl-V
    attrs
}

fn controlling_terminal() -> std::io::Result<std::fs::File> {
    OpenOptions::new().read(true).write(true).open("/dev/tty")
}

fn apply(fd: Fd, reset: bool) -> Result<(), String> {
    let mut attrs = Termios::default();
    tcgetattr(fd, &mut attrs).map_err(|error| format!("tcgetattr: {error}"))?;
    if reset {
        tcsetattr(fd, TCSANOW, &sane_termios(attrs))
            .map_err(|error| format!("tcsetattr: {error}"))?;
    }
    Ok(())
}

pub fn restore() -> Result<(), String> {
    let mut tty = controlling_terminal().map_err(|error| format!("/dev/tty: {error}"))?;
    apply(Fd::from_raw(tty.as_raw_fd() as u64), true)?;
    tty.write_all(RIS)
        .map_err(|error| format!("write: {error}"))
}

fn terminal_error(e: std::io::Error) -> (u8, String) {
    match e.raw_os_error() {
        Some(6) => (
            10,
            "terminal attributes: No such device or address\n".into(),
        ),
        _ => (1, format!("terminal attributes: {e}")),
    }
}

pub fn initialize(reset: bool) -> Result<(), (u8, String)> {
    // tput(1) probes stderr, stdout, stdin, then the controlling terminal.
    for fd in [2, 1, 0].map(Fd::from_raw) {
        if libbreenix::termios::isatty(fd) {
            return apply(fd, reset).map_err(|e| (1, e));
        }
    }
    let tty = controlling_terminal().map_err(terminal_error)?;
    apply(Fd::from_raw(tty.as_raw_fd() as u64), reset).map_err(|e| (1, e))
}

mod setup;
mod terminal;
pub use setup::tset;
pub use terminal::{dimensions, entry, Entry};
