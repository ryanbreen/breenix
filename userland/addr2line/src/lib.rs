#![forbid(unsafe_code)]
use bu_demangle::Options;
use bu_elf::{
    cli::{
        self, bad,
        Arg::{Flag, Optional, Required},
        Args, Spec,
    },
    Elf, Symbol,
};
use std::{
    ffi::{OsStr, OsString},
    io::{self, BufRead, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};

const TABLE: &[Spec] = &[
    Spec::new("addresses", Some('a'), Flag),
    Spec::new("target", Some('b'), Required),
    Spec::new("demangle", None, Optional),
    Spec::short_only("demangle", 'C'),
    Spec::new("no-recurse-limit", Some('r'), Flag),
    Spec::new("no-recursion-limit", None, Flag),
    Spec::new("recurse-limit", Some('R'), Flag),
    Spec::new("recursion-limit", None, Flag),
    Spec::new("exe", Some('e'), Required),
    Spec::new("functions", Some('f'), Flag),
    Spec::new("basenames", Some('s'), Flag),
    Spec::new("inlines", Some('i'), Flag),
    Spec::new("pretty-print", Some('p'), Flag),
    Spec::new("section", Some('j'), Required),
    Spec::new("help", Some('H'), Flag),
    Spec::new("version", Some('V'), Flag),
];
const HELP: &str = "Usage: addr2line [-afCsip] [-e FILE] [-j SECTION] [ADDRESS ...]
Read hexadecimal addresses or symbol offsets from arguments or standard input.
  -e FILE     read ELF debug information from FILE (default a.out)
  -j SECTION  interpret addresses as offsets within SECTION
  -a          include the address
  -f          include the function name
  -C          decode C++ names
  -s          omit directories
  -p          put each location on one line
  -i          include inline callers";

fn number(word: &[u8]) -> Option<u64> {
    let digits = word
        .strip_prefix(b"0x")
        .or_else(|| word.strip_prefix(b"0X"))
        .unwrap_or(word);
    u64::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()
}
fn address(word: &[u8], symbols: &[Symbol<'_>], decoder: &Options) -> Option<u64> {
    let word = word.trim_ascii();
    if let Some(n) = number(word) {
        return Some(n);
    }
    let mut parts = word.splitn(2, |&b| b == b'+');
    let name = parts.next()?;
    let offset = number(parts.next().unwrap_or(b"0"))?;
    let symbol = symbols
        .iter()
        .find(|s| s.shndx != 0 && (s.name == name || decoder.decode(s.name) == name))?;
    symbol.value.checked_add(offset)
}

// Apply the absolute relocations used for .debug_line and .debug_info
// in ELF64 relocatable objects. The file itself stays read-only.
fn relocate(bytes: &mut [u8]) -> io::Result<()> {
    let elf = Elf::parse(bytes).map_err(bad)?;
    if elf.kind != 1 {
        return Ok(());
    }
    let mut changes = vec![];
    for rel in elf.sections.iter().filter(|s| s.kind == 4) {
        let Some(target) = elf
            .sections
            .get(rel.info as usize)
            .filter(|s| s.name.starts_with(b".debug_"))
        else {
            continue;
        };
        let symbols = elf
            .symbols(
                elf.sections
                    .get(rel.link as usize)
                    .ok_or_else(|| bad("bad relocation table"))?,
            )
            .map_err(bad)?;
        for entry in rel.data.chunks_exact(24) {
            let field = |i: usize| u64::from_le_bytes(entry[i..i + 8].try_into().unwrap());
            let info = field(8);
            let len = match (elf.machine, info as u32) {
                (183, 257) | (62, 1) => 8,
                (183, 258) | (62, 10 | 11) => 4,
                _ => continue,
            };
            let symbol = symbols
                .get((info >> 32) as usize)
                .ok_or_else(|| bad("bad relocation symbol"))?;
            let offset = field(0) as usize;
            if offset > target.data.len() || target.data.len() - offset < len {
                return Err(bad("invalid debug relocation"));
            }
            changes.push((
                target.offset as usize + offset,
                len,
                symbol.value.wrapping_add(field(16)),
            ));
        }
    }
    for (offset, len, value) in changes {
        bytes[offset..offset + len].copy_from_slice(&value.to_le_bytes()[..len])
    }
    Ok(())
}

fn run(a: &Args, out: &mut dyn Write) -> io::Result<()> {
    let path = OsStr::from_bytes(a.get("exe").unwrap_or(b"a.out"));
    let mut bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) => {
            let mut err = io::stderr().lock();
            err.write_all(b"addr2line: '")?;
            err.write_all(path.as_bytes())?;
            writeln!(
                err,
                "': {}",
                e.to_string().split(" (os error").next().unwrap_or_default()
            )?;
            return Err(bad(""));
        }
    };
    relocate(&mut bytes)?;
    let elf = Elf::parse(&bytes).map_err(bad)?;
    if let Some(target) = a.get("target") {
        if !matches!(
            (elf.machine, target),
            (_, b"elf64-little") | (183, b"elf64-littleaarch64") | (62, b"elf64-x86-64")
        ) {
            return Err(bad("invalid bfd target"));
        }
    }
    if let Some(style) = a.get("demangle") {
        if !matches!(style, b"auto" | b"gnu-v3") {
            return Err(bad("unsupported demangling style"));
        }
    }
    let section = a
        .get("section")
        .map(|name| elf.section(name).ok_or_else(|| bad("section not found")))
        .transpose()?;
    let mut symbols = vec![];
    for s in elf.sections.iter().filter(|s| matches!(s.kind, 2 | 11)) {
        symbols.extend(elf.symbols(s).map_err(bad)?)
    }
    let debug = bu_dwarf::Debug::parse(|name| elf.section(name).map_or(&[][..], |s| s.data));
    let pretty = a.has("pretty-print");
    let decoder = Options {
        extended: matches!(
            a.last(&[
                "no-recurse-limit",
                "no-recursion-limit",
                "recurse-limit",
                "recursion-limit"
            ]),
            Some("no-recurse-limit" | "no-recursion-limit")
        ),
        ..Options::default()
    };
    let mut show = |word: &[u8]| -> io::Result<()> {
        let n = address(word, &symbols, &decoder).unwrap_or(0);
        let pc = n.wrapping_add(section.map_or(0, |s| s.addr));
        if a.has("addresses") {
            write!(out, "0x{n:016x}")?;
            out.write_all(if pretty { b": " } else { b"\n" })?
        }
        let inside = section.is_none_or(|s| n < s.size);
        let mut frames = if inside { debug.frames(pc) } else { vec![] };
        if frames.is_empty() {
            frames.push(bu_dwarf::Frame {
                file: b"??".to_vec(),
                line: 0,
                function: b"",
                discriminator: 0,
            })
        }
        for (index, frame) in frames.into_iter().enumerate() {
            if index != 0 {
                if !a.has("inlines") {
                    break;
                }
                if pretty {
                    out.write_all(b" (inlined by) ")?
                }
            }
            if a.has("functions") {
                let mut name = frame.function;
                if name.is_empty() && inside {
                    name = symbols
                        .iter()
                        .filter(|s| {
                            s.shndx != 0
                                && s.info & 15 == 2
                                && pc >= s.value
                                && (s.size == 0 || pc - s.value < s.size)
                        })
                        .max_by_key(|s| s.value)
                        .map_or(b"".as_slice(), |s| s.name);
                }
                if name.is_empty() {
                    out.write_all(b"??")?
                } else if a.has("demangle") {
                    out.write_all(&decoder.decode(name))?
                } else {
                    out.write_all(name)?
                }
                out.write_all(if pretty { b" at " } else { b"\n" })?;
            }
            let mut file = frame.file.as_slice();
            if a.has("basenames") {
                file = file.rsplit(|&b| b == b'/').next().unwrap_or(file)
            }
            out.write_all(file)?;
            write!(out, ":{}", frame.line)?;
            if frame.discriminator != 0 {
                write!(out, " (discriminator {})", frame.discriminator)?
            }
            writeln!(out)?;
        }
        out.flush()
    };
    if a.0.operands.is_empty() {
        let mut line = vec![];
        let mut input = io::stdin().lock();
        while input.read_until(b'\n', &mut line)? != 0 {
            show(&line)?;
            line.clear()
        }
    } else {
        for addr in &a.0.operands {
            show(addr.as_bytes())?
        }
    }
    Ok(())
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    cli::run(
        "addr2line",
        env!("CARGO_PKG_VERSION"),
        argv,
        TABLE,
        HELP,
        run,
    )
}
