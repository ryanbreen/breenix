//! kbd_mode(1). Mode values and authority per console contract §9.3.
use bu_keyboard::*;
use std::{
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

fn run(args: Args) -> io::Result<()> {
    let device = if let Some(path) = &args.console {
        Console::open(path)?
    } else {
        Console::stdin()?
    };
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
