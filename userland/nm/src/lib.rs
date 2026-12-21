#![forbid(unsafe_code)]
use bu_elf::{cli::*, Elf};
use std::{ffi::OsString, io::Write, process::ExitCode};
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    run(
        "nm",
        env!("CARGO_PKG_VERSION"),
        argv,
        &[
            Spec::new("print-file-name", Some('A'), Arg::Flag),
            Spec::short_only("print-file-name", 'o'),
            Spec::new("debug-syms", Some('a'), Arg::Flag),
            Spec::short_only("bsd", 'B'),
            Spec::new("demangle", Some('C'), Arg::Optional),
            Spec::new("no-demangle", None, Arg::Flag),
            Spec::new("dynamic", Some('D'), Arg::Flag),
            Spec::new("format", Some('f'), Arg::Required),
            Spec::new("extern-only", Some('g'), Arg::Flag),
            Spec::new("help", Some('h'), Arg::Flag),
            Spec::short_only("names", 'j'),
            Spec::new("numeric-sort", Some('n'), Arg::Flag),
            Spec::short_only("numeric-sort", 'v'),
            Spec::new("no-sort", Some('p'), Arg::Flag),
            Spec::new("portability", Some('P'), Arg::Flag),
            Spec::new("reverse-sort", Some('r'), Arg::Flag),
            Spec::new("print-armap", Some('s'), Arg::Flag),
            Spec::new("with-symbol-versions", None, Arg::Flag),
            Spec::new("without-symbol-versions", None, Arg::Flag),
            Spec::new("print-size", Some('S'), Arg::Flag),
            Spec::new("radix", Some('t'), Arg::Required),
            Spec::new("undefined-only", Some('u'), Arg::Flag),
            Spec::new("defined-only", Some('U'), Arg::Flag),
            Spec::new("version", Some('V'), Arg::Flag),
            Spec::new("no-weak", Some('W'), Arg::Flag),
            Spec::new("special-syms", None, Arg::Flag),
            Spec::new("size-sort", None, Arg::Flag),
            Spec::new("ifunc-chars", None, Arg::Required),
            Spec::new("compat", Some('X'), Arg::Required),
            Spec::new("target", None, Arg::Required),
        ],
        r#"Usage: nm [OPTIONS] [FILE ...]
  -D             show dynamic names and symbol versions
  -s             print the stored archive index before its members
  --without-symbol-versions   omit version suffixes
  -g, -u, -U     external, undefined, or defined symbols
  -C             decode C++ names
  -n, -r, -p     sort by value, reverse, or preserve file order
  -S, -A         include size or file name
  -P, -j         portable columns or names only
  -t d|o|x       select number base"#,
        execute,
    )
}

use bu_elf::Symbol;
fn class(elf: &Elf, s: &Symbol) -> u8 {
    let weak = s.bind() == 2;
    let c = match (weak, s.shndx) {
        (true, _) => match (s.kind() == 1, s.shndx == 0) {
            (true, true) => b'v',
            (true, false) => b'V',
            (false, true) => b'w',
            _ => b'W',
        },
        (_, 0) => b'U',
        (_, 0xfff1) => b'A',
        (_, 0xfff2) => b'C',
        _ if s.kind() == 10 => b'i',
        _ if s.bind() == 10 => b'u',
        (_, i) => match elf.sections.get(i as usize) {
            Some(t) if t.kind == 8 => b'B',
            Some(t) if t.flags & 4 != 0 => b'T',
            Some(t) if t.flags & 2 == 0 => b'N',
            Some(t) if t.flags & 1 != 0 => b'D',
            Some(_) => b'R',
            None => b'?',
        },
    };
    if s.bind() == 0 {
        c.to_ascii_lowercase()
    } else {
        c
    }
}
fn execute(a: &Args, w: &mut dyn Write) -> Result {
    let mode = match a.last(&["format", "names", "portability", "bsd"]) {
        Some("format") => match a.get("format") {
            Some(b"posix") => "portability",
            Some(b"just-symbols") => "names",
            Some(b"bsd") => "bsd",
            _ => return Err(bad("unsupported format")),
        },
        Some(x) => x,
        None => "bsd",
    };
    let radix = a.get("radix").unwrap_or(b"x");
    let width = match radix {
        b"x" => 16,
        b"o" => 22,
        b"d" => 20,
        _ => return Err(bad("invalid radix")),
    };
    let num = |v: u64, width: usize| match radix {
        b"d" => format!("{v:0width$}"),
        b"o" => format!("{v:0width$o}"),
        _ => format!("{v:0width$x}"),
    };
    let report = if a.has("print-armap") {
        ArchiveReport::Map
    } else {
        ArchiveReport::None
    };
    objects(a, w, report, |elf, file, archive, w| {
        let prefix = a.has("print-file-name");
        if !prefix && (archive.is_some() || a.0.operands.len() > 1) {
            writeln!(w)?;
            w.write_all(file)?;
            writeln!(w, ":")?
        }
        let Some(table) = elf
            .sections
            .iter()
            .find(|s| s.kind == if a.has("dynamic") { 11 } else { 2 })
        else {
            let mut err = std::io::stderr().lock();
            err.write_all(b"nm: ")?;
            err.write_all(file)?;
            writeln!(err, ": no symbols")?;
            return Ok(());
        };
        let versions = if table.kind == 11
            && a.last(&["with-symbol-versions", "without-symbol-versions"])
                != Some("without-symbol-versions")
        {
            elf.versions().map_err(bad)?
        } else {
            Default::default()
        };
        let mut symbols: Vec<_> = elf
            .symbols(table)
            .map_err(bad)?
            .into_iter()
            .enumerate()
            .collect();
        symbols.retain(|(_, s)| {
            (!s.name.is_empty() || s.kind() == 3)
                && (a.has("debug-syms") || !matches!(s.kind(), 3 | 4))
                && (a.has("special-syms") || elf.machine != 183 || !s.mapping())
                && (!a.has("extern-only") || s.bind() != 0)
                && (!a.has("no-weak") || s.bind() != 2)
                && (!a.has("undefined-only") || s.shndx == 0)
                && (!a.has("defined-only") || s.shndx != 0)
                && (!a.has("size-sort") || s.size != 0)
        });
        if !a.has("no-sort") {
            symbols.sort_by_key(|(_, s)| {
                if a.has("size-sort") {
                    (false, s.size, s.name)
                } else if a.has("numeric-sort") {
                    (s.shndx != 0, s.value, s.name)
                } else {
                    (false, 0, s.name)
                }
            });
            if a.has("reverse-sort") {
                symbols.reverse()
            }
        }
        for (i, s) in symbols {
            if prefix {
                if let Some((path, _)) = &archive {
                    w.write_all(path)?;
                    if mode == "portability" {
                        write!(w, "[")?;
                        w.write_all(file)?;
                        write!(w, "]: ")?;
                    } else {
                        write!(w, ":")?;
                        w.write_all(file)?;
                        write!(w, ":")?;
                    }
                } else {
                    w.write_all(file)?;
                    write!(w, "{}", if mode == "portability" { ": " } else { ":" })?
                }
            }
            let raw = if s.kind() == 3 {
                elf.section_name(s.shndx)
            } else {
                s.name
            };
            let mut name = if a.last(&["demangle", "no-demangle"]) == Some("demangle") {
                bu_demangle::demangle(raw, true)
            } else {
                raw.to_vec()
            };
            if let Some(v) = versions.symbol(table, i) {
                if s.shndx != 0xfff1 || v.name != raw {
                    v.suffix(&mut name, false)
                }
            }
            let mut c = class(elf, &s);
            if s.kind() == 10 {
                if let Some(chars) = a.get("ifunc-chars") {
                    c = chars.get(usize::from(s.bind() == 0)).copied().unwrap_or(c)
                }
            }
            match mode {
                "names" => w.write_all(&name)?,
                "portability" => {
                    w.write_all(&name)?;
                    write!(w, " {} ", c as char)?;
                    if s.shndx == 0 {
                        write!(w, "        ")?
                    } else {
                        write!(w, "{} ", num(s.value, 0))?;
                        if s.size != 0 {
                            write!(w, "{}", num(s.size, 0))?
                        }
                    }
                }
                _ => {
                    let value = if a.has("size-sort") && !a.has("print-size") {
                        s.size
                    } else {
                        s.value
                    };
                    if s.shndx == 0 {
                        field(w, b"", width)?
                    } else {
                        write!(w, "{}", num(value, width))?
                    }
                    if a.has("print-size") && s.size > 0 {
                        write!(w, " {}", num(s.size, width))?
                    }
                    write!(w, " {} ", c as char)?;
                    w.write_all(&name)?;
                }
            }
            writeln!(w)?;
        }
        Ok(())
    })
}
