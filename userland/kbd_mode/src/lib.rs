//! kbd_mode(1). Mode values and authority per console contract §9.3.
#![forbid(unsafe_code)]
use bu_keyboard::*;
use std::{
    ffi::OsStr,
    io::{self, Write},
    process::ExitCode,
};

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    command(
        "kbd_mode",
        env!("CARGO_PKG_VERSION"),
        argv,
        "Usage: kbd_mode [-C DEVICE] [-f] [-a|-u|-k|-s|-d]
Report the current keyboard mode, or choose single-byte (-a), UTF-8 (-u),
keycodes (-k), scan bytes (-s), or disabled (-d). Use -f for raw or disabled input.",
        &[
            ("ascii", b'a'),
            ("unicode", b'u'),
            ("keycode", b'k'),
            ("scancode", b's'),
            ("disable", b'd'),
            ("force", b'f'),
        ],
        run,
    )
}

/// The -C device, or else standard input alone. Raw or disabled input
/// leaves a console unusable, so without -C kbd_mode does not fall back to
/// the controlling terminal or the foreground console as the other
/// keyboard commands do.
fn keyboard<T>(
    console: Option<&OsStr>,
    stdin: impl FnOnce() -> io::Result<T>,
    open: impl Fn(&OsStr) -> io::Result<T>,
) -> io::Result<T> {
    match console {
        Some(path) => open(path),
        None => stdin(),
    }
}

fn run(args: Args) -> io::Result<()> {
    let device = keyboard(args.console.as_deref(), keyboard_stdin, keyboard_at)?;
    let current = device.mode()?;
    let modes = [
        (b's', K_RAW, "RAW"),
        (b'a', K_XLATE, "XLATE"),
        (b'k', K_MEDIUMRAW, "MEDIUMRAW"),
        (b'u', K_UNICODE, "UNICODE"),
        (b'd', K_OFF, "OFF"),
    ];
    let Some(flag) = args.single(b"sakud")? else {
        return writeln!(io::stdout(), "{}", modes[current as usize].2);
    };
    let target = modes.iter().find(|m| m.0 == flag).unwrap().1;
    if target == current {
        return Ok(());
    }
    if !args.has(b'f') && !matches!(target, K_XLATE | K_UNICODE) {
        return Err(error("use -f to leave text input"));
    }
    device.set_mode(target)
}

#[test]
fn redirected_stdin_reaches_no_other_terminal() {
    // `kbd_mode -f -s </dev/null` must fail, not change the keyboard of
    // the controlling terminal or of the foreground console.
    let tried = std::cell::RefCell::new(Vec::new());
    let open = |path: &OsStr| {
        tried.borrow_mut().push(path.to_owned());
        Ok(path.to_owned())
    };
    let none = keyboard(None, || Err(error("not a keyboard")), open);
    assert_eq!(none.unwrap_err().to_string(), "not a keyboard");
    assert!(tried.borrow().is_empty());
    let named = keyboard(Some(OsStr::new("/dev/tty3")), || Err(error("unused")), open);
    assert_eq!(named.unwrap(), "/dev/tty3");
    assert_eq!(*tried.borrow(), ["/dev/tty3"]);
}
