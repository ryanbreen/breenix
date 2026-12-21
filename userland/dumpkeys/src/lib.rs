//! dumpkeys(1). The action ranges and dimensions are the Breenix ABI (§9.3).
#![forbid(unsafe_code)]
use bu_keyboard::{
    map::{self, Map},
    *,
};
use std::{
    io::{self, Write},
    process::ExitCode,
};

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    command(
        "dumpkeys",
        env!("CARGO_PKG_VERSION"),
        argv,
        "Usage: dumpkeys [-C DEVICE] [-ilnf] [-k|-t|-d]
Write keymaps(5) text for the console. Use -i for limits or -l for symbols.
  -n  hexadecimal actions    -f  expand each modifier column
  -k  keys only              -t  strings only       -d  compose pairs only",
        &[
            ("short-info", b'i'),
            ("long-info", b'l'),
            ("long-info", b's'),
            ("numeric", b'n'),
            ("full-table", b'f'),
            ("funcs-only", b't'),
            ("keys-only", b'k'),
            ("compose-only", b'd'),
        ],
        run,
    )
}

fn info(out: &mut impl Write, long: bool) -> io::Result<()> {
    writeln!(out,"Keycodes: 0-255\nActions per key: 256\nAction ranges: 0000-D7FF D800-D808 D810-D812 D820-D823 D830-D837 D900-DEFF E000-FFFF\nFunction keys: 256\nCompose entries: 256 maximum")?;
    if long {
        for &(code, symbol) in map::NAMES {
            writeln!(out, "0x{code:04x} {symbol}")?
        }
        for code in (CONSOLE_1..CONSOLE_1 + 8)
            .chain(F1..DEAD)
            .chain(META_F1..META_F1 + 256)
            .chain(65..=90)
            .chain(97..=122)
        {
            writeln!(out, "0x{code:04x} {}", map::symbol(code))?;
        }
        writeln!(out,"0xdb00 + byte: +symbol\n0xdc00 + byte: Meta_symbol\n0x0001..0x001a: Control_a..Control_z")?;
    }
    Ok(())
}

fn run(args: Args) -> io::Result<()> {
    let dev = args.device()?;
    let mut out = io::BufWriter::new(io::stdout().lock());
    if args.has(b'i') || args.has(b'l') || args.has(b's') {
        dev.mode()?;
        info(&mut out, args.has(b'l') || args.has(b's'))?;
    } else {
        let only = args.single(b"ktd")?;
        let mut map = Map::default();
        if only.is_none() || only == Some(b'k') {
            for t in 0..=255 {
                for k in 0..=255 {
                    map.keys.insert((t, k), dev.entry(t, k)?);
                }
            }
        }
        if only.is_none() || only == Some(b't') {
            for i in 0..=255 {
                map.strings.insert(i, dev.string(i)?);
            }
        }
        if only.is_none() || only == Some(b'd') {
            map.accents = Some(dev.accents()?)
        }
        map.write(&mut out, args.has(b'n'), args.has(b'f'))?;
    }
    out.flush()
}
