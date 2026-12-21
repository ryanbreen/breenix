#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Parsed, Spec};
use std::{
    ffi::OsString,
    io::{self, Error, Result, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::ExitCode,
};
const HELP: &str = "Usage: mkfs.fat [-F BITS] [-n LABEL] [-s SECTORS] IMAGE [KIB]
Format a regular file with two FAT copies and 512-byte sectors.
  -F BITS     Select FAT12, FAT16, or FAT32 using 12, 16, or 32
  -n LABEL    Set the volume name (up to 11 bytes)
  -s SECTORS  Use a power of two from 1 through 128 per cluster
  -i HEX      Supply the 32-bit volume identifier
  --help      Show this guide
  --version   Show the package version
";
const OPTIONS: &[Spec] = &[
    Spec::new("F", Some('F'), Arg::Required),
    Spec::new("n", Some('n'), Arg::Required),
    Spec::new("s", Some('s'), Arg::Required),
    Spec::new("i", Some('i'), Arg::Required),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    run_with_args(env!("CARGO_PKG_VERSION"), argv)
}

pub fn run_with_args(version: &str, mut argv: impl Iterator<Item = OsString>) -> ExitCode {
    let prog = argv.next().unwrap_or_default();
    let name = Path::new(&prog)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("mkfs-fat");
    let diag = Diagnostics(name);
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    if parsed.options.iter().any(|o| o.name == "version") {
        return diag.version(version, 0);
    }
    if parsed.options.iter().any(|o| o.name == "help") {
        return diag.help(HELP, 0);
    }
    let mut out = io::stdout().lock();
    match run(&parsed, &mut out, name).and_then(|code| {
        out.flush()?;
        Ok(code)
    }) {
        Ok(code) => ExitCode::from(code),
        Err(e) => diag.error(e, 1),
    }
}

fn run(p: &Parsed<'_>, out: &mut impl Write, name: &str) -> Result<u8> {
    let (mut bits, mut spc, mut label, mut id) = (None, None, &[][..], None);
    for o in &p.options {
        let arg = o.value.unwrap();
        let text = arg.to_str().unwrap_or_default();
        match o.name {
            "F" => {
                bits = text.parse().ok();
                if !matches!(bits, Some(12 | 16 | 32)) {
                    return Err(Error::other("FAT width must be 12, 16, or 32"));
                }
            }
            "s" => {
                spc = text.parse::<usize>().ok();
                if !spc.is_some_and(|s| s.is_power_of_two() && s <= 128) {
                    return Err(Error::other(
                        "sectors per cluster must be a power of two from 1 to 128",
                    ));
                }
            }
            "n" => label = arg.as_bytes(),
            "i" => {
                id = Some(
                    u32::from_str_radix(text.trim_start_matches("0x"), 16)
                        .map_err(|_| Error::other("invalid volume ID"))?,
                )
            }
            _ => unreachable!(),
        }
    }
    // Compatibility banner of the pinned dosfstools interface.
    writeln!(out, "mkfs.fat 4.2 (2021-01-31)")?;
    // FAT stores one OEM byte per character. The default code page is 850.
    const HIGH:&str="ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜø£Ø×ƒáíóúñÑªº¿®¬½¼¡«»░▒▓│┤ÁÂÀ©╣║╗╝¢¥┐└┴┬├─┼ãÃ╚╔╩╦╠═╬¤ðÐÊËÈıÍÎÏ┘┌█▄¦Ì▀ÓßÔÒõÕµþÞÚÛÙýÝ¯´\u{ad}±‗¾¶§÷¸°¨·¹³²■\u{a0}";
    let invalid_label = || Error::other("label cannot be encoded in CP850");
    let mut encoded = [0; 11];
    let mut len = 0;
    for ch in std::str::from_utf8(label)
        .map_err(|_| invalid_label())?
        .chars()
    {
        if len == 11 {
            return Err(Error::other("Label can be no longer than 11 characters"));
        }
        encoded[len] = if ch.is_ascii() {
            ch as u8
        } else {
            128 + HIGH
                .chars()
                .position(|v| v == ch)
                .ok_or_else(invalid_label)? as u8
        };
        len += 1;
    }
    let label = &encoded[..len];
    if label.iter().any(u8::is_ascii_lowercase) {
        writeln!(
            io::stderr(),
            "{name}: Warning: lowercase labels might not work properly on some systems"
        )?
    }
    let [path, rest @ ..] = p.operands.as_slice() else {
        return Err(Error::other("missing image"));
    };
    let mut file = match bu_probe::image(Path::new(path), true) {
        Ok(file) => file,
        // The reference's line, with the name's bytes (mkfs-msdos cases
        // missing and missing-bytes).
        Err(e) if e.raw_os_error().is_some() => {
            let reason = bu_diag::file_error(&e);
            let line = [
                name.as_bytes(),
                b": unable to open ",
                path.as_bytes(),
                b": ",
                reason.as_bytes(),
                b"\n",
            ];
            io::stderr().write_all(&line.concat())?;
            return Ok(1);
        }
        Err(e) => return Err(e),
    };
    let total = match rest {
        [] => file.metadata()?.len() as usize / 512,
        [n] => n
            .to_str()
            .and_then(|s| s.parse::<usize>().ok())
            .and_then(|v| v.checked_mul(2))
            .ok_or_else(|| Error::other("invalid block count"))?,
        _ => return Err(Error::other("extra operand")),
    };
    let serial = match id {
        Some(v) => v,
        None => {
            let mut b = [0; 4];
            if bu_sys::random_bytes(&mut b)? != 4 {
                return Err(Error::other("short random read"));
            }
            u32::from_le_bytes(b)
        }
    };
    let v = bu_fat::format(&mut file, total, bits, spc, label, serial)?;
    if v.bits == 32 && v.clusters < 65525 {
        writeln!(
            io::stderr(),
            "WARNING: Number of clusters for 32 bit FAT is less then suggested minimum."
        )?
    }
    Ok(0)
}
