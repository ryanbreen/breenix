//! setkeycodes(8), E0 encoding and fixed positions per console contract §9.3.
#![forbid(unsafe_code)]
use bu_keyboard::*;
use std::{io, process::ExitCode};

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    command(
        "setkeycodes",
        env!("CARGO_PKG_VERSION"),
        argv,
        "Usage: setkeycodes [-C DEVICE] SCANCODE KEYCODE ...
Give each scan position in hex (including an optional E0 prefix) and
its keycode in decimal. A keycode of zero removes the assignment.",
        &[],
        run,
    )
}
fn run(args: Args) -> io::Result<()> {
    if args.operands.is_empty() || args.operands.len() % 2 != 0 {
        return Err(error("expected scancode and keycode pairs"));
    }
    let mut changes = Vec::new();
    for pair in args.operands.chunks_exact(2) {
        let raw = pair[0].to_str().unwrap_or("");
        let hex = raw
            .strip_prefix("0x")
            .or_else(|| raw.strip_prefix("0X"))
            .unwrap_or(raw);
        let scan = match u16::from_str_radix(hex, 16) {
            Ok(1..=88) => return Err(error("fixed scancode")),
            Ok(s @ 89..=127) => s as u8,
            Ok(s @ 0xe000..=0xe07f) => s as u8 | 128,
            _ => return Err(error("invalid scancode")),
        };
        let code = pair[1]
            .to_str()
            .and_then(|s| s.parse::<u8>().ok())
            .ok_or_else(|| error("invalid keycode"))?;
        changes.push((scan, code));
    }
    let dev = args.device()?;
    for (scan, code) in changes {
        dev.assign(scan, code)?
    }
    Ok(())
}
