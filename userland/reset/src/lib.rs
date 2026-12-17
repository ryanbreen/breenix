use libbreenix::termios::{tcgetattr, tcsetattr, TCSANOW};
use libbreenix::types::Fd;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::fd::AsRawFd;

include!("sane.rs");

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
        Some(bu_sys::errno::ENXIO) => (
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
