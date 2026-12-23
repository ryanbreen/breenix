//! unicode_start(1) and unicode_stop(1): the terminal check they share and
//! the changes both make. The keyboard's UTF-8 mode is KDSKBMODE's K_UNICODE,
//! and the console's is chosen with ESC % G and ESC % @ (console_codes(4)).
use crate::{Console, K_UNICODE, K_XLATE};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::{fd::AsFd, unix::ffi::OsStrExt},
};

/// Standard input's terminal, as a path under /dev.
pub fn terminal() -> Option<OsString> {
    let name = bu_sys::identity::session::terminal_name(0)?;
    let mut path = OsString::from("/dev/");
    path.push(name);
    Some(path)
}

/// Whether a terminal has the name of a virtual console: /dev/console,
/// /dev/ttyN, or /dev/vc/N.
pub fn is_console(terminal: &OsStr) -> bool {
    let name = terminal.as_bytes();
    let numbered = |rest: &[u8]| !rest.is_empty() && rest.iter().all(u8::is_ascii_digit);
    name == b"/dev/console"
        || name.strip_prefix(b"/dev/tty").is_some_and(numbered)
        || name.strip_prefix(b"/dev/vc/").is_some_and(numbered)
}

/// What a command says when it leaves `terminal` alone.
pub fn skipped(command: &str, terminal: Option<&OsStr>) -> String {
    let name = terminal.map_or("not a tty".into(), OsStr::to_string_lossy);
    format!("{command} skipped on {name}")
}

/// Turn UTF-8 on or off: the keyboard, the line discipline's erasing
/// (stty's iutf8), and the console's output.
pub fn switch(console: &Console, on: bool) -> io::Result<()> {
    console.set_mode(if on { K_UNICODE } else { K_XLATE })?;
    bu_sys::set_utf8_input(io::stdin().as_fd(), on)?;
    bu_diag::stdout(|out| out.write_all(if on { b"\x1b%G" } else { b"\x1b%@" }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_virtual_consoles_are_changed() {
        for name in ["/dev/tty1", "/dev/tty12", "/dev/console", "/dev/vc/3"] {
            assert!(is_console(OsStr::new(name)), "{name}");
        }
        for name in [
            "/dev/tty",
            "/dev/ttyS0",
            "/dev/ttyp0",
            "/dev/pts/1",
            "/dev/vc/",
            "tty1",
        ] {
            assert!(!is_console(OsStr::new(name)), "{name}");
        }
    }

    #[test]
    fn a_skip_names_the_terminal() {
        let pts = Some(OsStr::new("/dev/pts/0"));
        assert_eq!(
            skipped("unicode_start", pts),
            "unicode_start skipped on /dev/pts/0"
        );
        assert_eq!(
            skipped("unicode_stop", None),
            "unicode_stop skipped on not a tty"
        );
    }
}
