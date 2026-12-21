#![forbid(unsafe_code)]
use bu_sys::{
    set_terminal_attributes,
    terminal::{cc, iflag, lflag, oflag, Termios, TCSANOW},
    terminal_attributes,
};
use std::fs::OpenOptions;
use std::io;
use std::io::Write;
use std::os::fd::{AsFd, BorrowedFd};

include!("sane.rs");

fn controlling_terminal() -> std::io::Result<std::fs::File> {
    OpenOptions::new().read(true).write(true).open("/dev/tty")
}

fn attribute_error(error: &io::Error) -> String {
    if error.raw_os_error() == Some(bu_sys::errno::ENOTTY) {
        "ENOTTY".into()
    } else {
        bu_sys::errno_name(error)
    }
}

fn apply(fd: BorrowedFd<'_>, reset: bool) -> Result<(), String> {
    let attrs =
        terminal_attributes(fd).map_err(|e| format!("tcgetattr: {}", attribute_error(&e)))?;
    if reset {
        let sane = sane_termios(attrs);
        #[cfg(target_os = "macos")]
        let sane = {
            let mut t = sane;
            // NUL is a real character on macOS. VTIME is a number.
            for (slot, c) in t.c_cc.iter_mut().enumerate() {
                if slot != cc::VTIME && *c == 0 {
                    *c = bu_sys::terminal::DISABLED;
                }
            }
            t
        };
        set_terminal_attributes(fd, TCSANOW, &sane)
            .map_err(|e| format!("tcsetattr: {}", attribute_error(&e)))?;
    }
    Ok(())
}

pub fn restore() -> Result<(), String> {
    let mut tty = controlling_terminal().map_err(|error| {
        // The no-terminal capture uses the guest's spelling for ENXIO.
        if error.raw_os_error() == Some(bu_sys::errno::ENXIO) {
            format!(
                "/dev/tty: The device or address is unavailable (os error {})",
                bu_sys::errno::ENXIO
            )
        } else {
            format!("/dev/tty: {error}")
        }
    })?;
    apply(tty.as_fd(), true)?;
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
    for fd in [
        io::stderr().as_fd(),
        io::stdout().as_fd(),
        io::stdin().as_fd(),
    ] {
        if bu_sys::isatty(fd) {
            return apply(fd, reset).map_err(|e| (1, e));
        }
    }
    let tty = controlling_terminal().map_err(terminal_error)?;
    apply(tty.as_fd(), reset).map_err(|e| (1, e))
}

mod setup;
mod terminal;
pub use setup::tset_with_args;
pub use terminal::{dimensions, entry, Entry};

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn symbolic_attribute_error() {
    // The original terminal API displayed the symbolic errno.
    let (reader, _writer) = io::pipe().unwrap();
    assert_eq!(
        apply(reader.as_fd(), true).unwrap_err(),
        "tcgetattr: ENOTTY"
    );
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    let mut args = argv.skip(1).peekable();
    let explicit = args.peek().is_some();
    if args.any(|s| s == "-V" || s == "--version") {
        return bu_diag::Diagnostics("reset").version(env!("CARGO_PKG_VERSION"), 0);
    }
    // An explicit terminal type uses the same descriptor probing as tput reset.
    if explicit {
        if let Err((status, reason)) = initialize(true) {
            return bu_diag::Diagnostics("reset").error(reason, status);
        }
        return bu_diag::Diagnostics("reset").finish(bu_io::stdout(|out| out.write_all(RIS)), 0);
    }
    if let Err(error) = restore() {
        return bu_diag::Diagnostics("reset").error(error, 1);
    }
    std::process::ExitCode::SUCCESS
}
