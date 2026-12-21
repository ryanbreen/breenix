//! loadkeys(1). Parse the input before changing the keyboard.
#![forbid(unsafe_code)]
use bu_keyboard::{
    map::{builtin, Map},
    *,
};
use std::{
    io::{self, Read, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::ExitCode,
};

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    command(
        "loadkeys",
        env!("CARGO_PKG_VERSION"),
        argv,
        "Usage: loadkeys [-C DEVICE] [-cspqt] [-d | MAP ...]
Load us, uk, de, fr, dvorak or a keymaps(5) file. Read stdin for - or no name.
  -d  restore the PC US layout        -p  check syntax only
  -c  clear previous compose pairs    -s  clear previous function strings
  -t  write text instead of loading   -q  suppress progress
XKB conversion needs libxkbcommon. BusyBox binary output is unsupported.",
        &[
            ("default", b'd'),
            ("clearcompose", b'c'),
            ("clearstrings", b's'),
            ("parse", b'p'),
            ("quiet", b'q'),
            ("tkeymap", b't'),
            ("bkeymap", b'b'),
        ],
        run,
    )
}
fn run(mut args: Args) -> io::Result<()> {
    let mut map = Map::default();
    if args.has(b'd') {
        if !args.operands.is_empty() {
            return Err(error("unexpected map with -d"));
        }
        args.operands.push("us".into());
    } else if args.operands.is_empty() {
        args.operands.push("-".into())
    }
    if args.has(b'c') {
        map.accents = Some(Vec::new())
    }
    if args.has(b's') {
        map.strings.extend((0..=255).map(|i| (i, Vec::new())))
    }
    for name in &args.operands {
        if name == "-" {
            let mut bytes = Vec::new();
            io::stdin().read_to_end(&mut bytes)?;
            map.parse(&bytes)?;
        } else if let Some(bytes) = builtin(name.as_bytes()) {
            map.parse(bytes)?;
        } else {
            let path = Path::new(name);
            let bytes = std::fs::read(path).inspect_err(|_| {
                let mut err = io::stderr().lock();
                let _ = err.write_all(name.as_bytes());
                let _ = err.write_all(b": ");
            })?;
            map.read(&bytes, path.parent().unwrap_or(Path::new(".")))?;
        }
    }
    if args.has(b'p') {
        return Ok(());
    }
    if args.has(b't') {
        return map.write(&mut io::stdout().lock(), false, false);
    }
    map.install(&args.device()?)
}
