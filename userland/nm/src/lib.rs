#![forbid(unsafe_code)]
use bu_elf::{
    cli::*,
    names::{self, Names},
    versions::Versions,
    Elf, Section, Symbol,
};
use std::{borrow::Cow, ffi::OsString, io::Write, process::ExitCode};

const OPTIONS: &[Spec] = &[
    Spec::new("print-file-name", Some('A'), Arg::Flag),
    Spec::short_only("print-file-name", 'o'),
    Spec::new("debug-syms", Some('a'), Arg::Flag),
    Spec::short_only("bsd", 'B'),
    Spec::new("dynamic", Some('D'), Arg::Flag),
    Spec::short_only("ignored", 'e'),
    Spec::new("format", Some('f'), Arg::Required),
    Spec::new("extern-only", Some('g'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("just-symbols", Some('j'), Arg::Flag),
    Spec::new("line-numbers", Some('l'), Arg::Flag),
    Spec::new("numeric-sort", Some('n'), Arg::Flag),
    Spec::short_only("numeric-sort", 'v'),
    Spec::new("no-sort", Some('p'), Arg::Flag),
    Spec::new("portability", Some('P'), Arg::Flag),
    Spec::new("quiet", None, Arg::Flag),
    Spec::new("reverse-sort", Some('r'), Arg::Flag),
    Spec::new("print-armap", Some('s'), Arg::Flag),
    Spec::new("with-symbol-versions", None, Arg::Flag),
    Spec::new("without-symbol-versions", None, Arg::Flag),
    Spec::new("print-size", Some('S'), Arg::Flag),
    Spec::new("radix", Some('t'), Arg::Required),
    Spec::new("undefined-only", Some('u'), Arg::Flag),
    Spec::new("defined-only", Some('U'), Arg::Flag),
    Spec::new("unicode", None, Arg::Required),
    Spec::new("version", Some('V'), Arg::Flag),
    Spec::new("no-weak", Some('W'), Arg::Flag),
    Spec::new("special-syms", None, Arg::Flag),
    Spec::new("synthetic", None, Arg::Flag),
    Spec::new("size-sort", None, Arg::Flag),
    Spec::new("ifunc-chars", None, Arg::Required),
    Spec::short_value("compat", 'X'),
    Spec::new("target", None, Arg::Required),
];
const HELP: &str = "Usage: nm [OPTIONS] [FILE ...]
List the symbols of each FILE, or of a.out.
  -a, --debug-syms            include section and file symbols
      --special-syms          include the target's marker symbols, such as $x
      --synthetic             include names for the procedure linkage table
  -D, --dynamic               list the dynamic symbols
  -g, --extern-only           list external symbols only
  -u, --undefined-only        list undefined symbols only
  -U, --defined-only          list defined symbols only
  -W, --no-weak               leave out weak symbols
  -s, --print-armap           print the archive index before the members
      --with-symbol-versions, --without-symbol-versions
                              show versions (the default), or leave them out
  -n, -v, --numeric-sort      sort by value
      --size-sort             sort by size, and print it in place of the value
  -r, --reverse-sort          reverse the order
  -p, --no-sort               keep the order of the symbol table
  -f, --format=FORMAT         print bsd, sysv, posix, or just-symbols
  -B                          the same as -f bsd
  -P, --portability           the same as -f posix
  -j, --just-symbols          the same as -f just-symbols
  -A, -o, --print-file-name   start each line with the file name
  -S, --print-size            print sizes too
  -l, --line-numbers          add the source file and line, from DWARF
  -t, --radix=d|o|x           print numbers in decimal, octal, or hexadecimal
      --ifunc-chars=CHARS     class letters for global and local indirect functions
  -C, --demangle[=STYLE]      decode C++ names (auto, gnu-v3, or none)
      --no-demangle           keep names as they are (the default)
      --recurse-limit, --recursion-limit
                              limit how deeply -C decodes (the default)
      --no-recurse-limit, --no-recursion-limit
                              raise that limit
      --unicode=METHOD        print other than ASCII characters as default, locale,
                              escape, hex, highlight, or invalid
      --target=NAME           name the object format
      --quiet                 do not report files without symbols
  -e, -X VALUE                accepted, and ignored
  @FILE                       read options from FILE
  -h, --help                  print this help
  -V, --version               print the version";

#[test]
fn help_names_every_option() {
    let options = [OPTIONS, &names::SPECS].concat();
    assert_eq!(unlisted(&options, HELP), [""; 0]);
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let options = [OPTIONS, &names::SPECS].concat();
    run(
        "nm",
        env!("CARGO_PKG_VERSION"),
        argv,
        &options,
        HELP,
        execute,
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Bsd,
    Sysv,
    Posix,
    Just,
}

/// One line of the listing.
struct Row<'a> {
    name: Cow<'a, [u8]>,
    symbol: Symbol<'a>,
    class: u8,
    /// The index in the symbol table. None marks a name for a PLT entry.
    index: Option<usize>,
}

/// SHN_COMMON, whose st_value is an alignment. nm prints the size in its place.
const COMMON: u16 = 0xfff2;

fn section_class(s: &Section) -> u8 {
    let debugging = [&b".debug"[..], b".zdebug", b".gnu.debug"];
    if debugging.iter().any(|n| s.name.starts_with(n)) {
        b'N'
    } else if s.kind == 8 {
        b'b'
    } else if s.flags & 4 != 0 {
        b't'
    } else if s.flags & 2 == 0 {
        if s.flags & 1 == 0 {
            b'n'
        } else {
            b'?'
        }
    } else if s.flags & 1 != 0 {
        b'd'
    } else {
        b'r'
    }
}

fn class(elf: &Elf, s: &Symbol, ifunc: &[u8]) -> u8 {
    let object = s.kind() == 1;
    let c = match (s.bind(), s.shndx) {
        (_, COMMON) => return b'C',
        (2, 0) => return if object { b'v' } else { b'w' },
        (_, 0) => return b'U',
        _ if s.kind() == 10 => {
            let i = usize::from(s.bind() == 0);
            return ifunc.get(i).copied().unwrap_or(b'i');
        }
        (2, _) => return if object { b'V' } else { b'W' },
        (10, _) => return b'u',
        (_, 0xfff1) => b'a',
        (_, i) => elf.sections.get(i as usize).map_or(b'?', section_class),
    };
    if s.bind() == 0 {
        c
    } else {
        c.to_ascii_uppercase()
    }
}

struct Listing<'a> {
    a: &'a Args<'a>,
    names: Names,
    format: Format,
    radix: u8,
}

impl Listing<'_> {
    fn number(&self, value: u64, wide: bool) -> String {
        let width = if wide { 16 } else { 0 };
        match self.radix {
            b'd' => format!("{value:0width$}"),
            b'o' => format!("{value:0width$o}"),
            _ => format!("{value:0width$x}"),
        }
    }

    fn rows<'a>(&self, elf: &Elf<'a>, table: &Section<'a>) -> Result<Vec<Row<'a>>> {
        let a = self.a;
        let ifunc = a.get("ifunc-chars").unwrap_or_default();
        // The generic format has no marker symbols of its own to hide.
        let markers = a.has("special-syms") || a.get("target") == Some(b"elf64-little");
        let mut rows = Vec::new();
        for (index, symbol) in elf
            .symbols(table)
            .map_err(bad)?
            .into_iter()
            .enumerate()
            .skip(1)
        {
            let section = symbol.kind() == 3;
            let raw = if section {
                elf.section_name(symbol.shndx)
            } else {
                symbol.name
            };
            if raw.is_empty() && symbol.kind() != 4
                || !a.has("debug-syms") && matches!(symbol.kind(), 3 | 4)
                || !markers && elf.machine == 183 && symbol.mapping()
            {
                continue;
            }
            let mut symbol = symbol;
            if symbol.shndx == COMMON {
                symbol.value = symbol.size;
            }
            rows.push(Row {
                name: Cow::Borrowed(raw),
                class: class(elf, &symbol, ifunc),
                symbol,
                index: Some(index),
            });
        }
        if a.has("synthetic") {
            for s in elf.synthetic().map_err(bad)? {
                rows.push(Row {
                    name: Cow::Owned(s.name),
                    class: if s.weak { b'W' } else { b'T' },
                    symbol: Symbol {
                        name: b"",
                        value: s.value,
                        size: 0,
                        info: 0x10,
                        other: 0,
                        shndx: s.shndx,
                    },
                    index: None,
                });
            }
        }
        rows.retain(|Row { symbol: s, .. }| {
            (!a.has("extern-only") || s.bind() != 0)
                && (!a.has("no-weak") || s.bind() != 2)
                && (!a.has("undefined-only") || s.shndx == 0)
                && (!a.has("defined-only") || s.shndx != 0)
                && (!a.has("size-sort") || s.size != 0 && s.shndx != 0)
        });
        if a.has("size-sort") {
            rows.sort_by(|a, b| (a.symbol.size, &a.name).cmp(&(b.symbol.size, &b.name)));
        } else if a.has("no-sort") {
            return Ok(rows);
        } else if a.has("numeric-sort") {
            let key = |s: &Symbol| (s.shndx != 0, s.value);
            rows.sort_by(|a, b| (key(&a.symbol), &a.name).cmp(&(key(&b.symbol), &b.name)));
        } else {
            rows.sort_by(|a, b| a.name.cmp(&b.name));
        }
        if a.has("reverse-sort") {
            rows.reverse()
        }
        Ok(rows)
    }

    fn heading(&self, file: &[u8], archive: Option<&[u8]>, w: &mut dyn Write) -> Result {
        let path = match archive {
            Some(archive) => [archive, b"[", file, b"]"].concat(),
            None => file.to_vec(),
        };
        match self.format {
            Format::Sysv => {
                let what = if self.a.has("undefined-only") {
                    "Undefined symbols"
                } else {
                    "Symbols"
                };
                write!(w, "\n\n{what} from ")?;
                w.write_all(&path)?;
                writeln!(
                    w,
                    ":\n\nName                  Value           Class        Type         \
                     Size             Line  Section\n"
                )
            }
            _ if self.a.has("print-file-name")
                || archive.is_none() && self.a.0.operands.len() < 2 =>
            {
                Ok(())
            }
            Format::Posix => {
                w.write_all(&path)?;
                writeln!(w, ":")
            }
            _ => {
                writeln!(w)?;
                w.write_all(file)?;
                writeln!(w, ":")
            }
        }
    }

    fn columns(&self, elf: &Elf, row: &Row, name: &[u8], w: &mut dyn Write) -> Result {
        let s = &row.symbol;
        let class = row.class as char;
        match self.format {
            Format::Just => w.write_all(name),
            Format::Posix => {
                w.write_all(name)?;
                write!(w, " {class} ")?;
                if s.shndx == 0 {
                    return write!(w, "        ");
                }
                write!(w, "{} ", self.number(s.value, false))?;
                if s.size != 0 {
                    write!(w, "{}", self.number(s.size, false))?
                }
                Ok(())
            }
            Format::Sysv => {
                field(w, name, 20)?;
                let blank = " ".repeat(16);
                let value = if s.shndx == 0 {
                    blank.clone()
                } else {
                    self.number(s.value, true)
                };
                write!(w, "|{value}|   {class}  |")?;
                // Sections and PLT entries have no symbol of their own to describe.
                let described = s.kind() != 3 && row.index.is_some();
                let kind: Cow<str> = match s.kind() {
                    _ if !described => "".into(),
                    0 => "NOTYPE".into(),
                    1 => "OBJECT".into(),
                    2 => "FUNC".into(),
                    4 => "FILE".into(),
                    5 => "COMMON".into(),
                    6 => "TLS".into(),
                    n @ 10..=12 => format!("<OS specific>: {n}").into(),
                    n @ 13.. => format!("<processor specific>: {n}").into(),
                    n => format!("<unknown>: {n}").into(),
                };
                let size = if s.size == 0 {
                    blank
                } else {
                    self.number(s.size, true)
                };
                write!(w, "{kind:>18}|{size}|     |")?;
                if described {
                    w.write_all(elf.section_name(s.shndx))?
                }
                Ok(())
            }
            Format::Bsd => {
                let a = self.a;
                if s.shndx == 0 {
                    write!(w, "{:16}", "")?
                } else if a.has("size-sort") && !a.has("print-size") {
                    write!(w, "{}", self.number(s.size, true))?
                } else {
                    write!(w, "{}", self.number(s.value, true))?
                }
                if a.has("print-size") && s.size > 0 {
                    write!(w, " {}", self.number(s.size, true))?
                }
                write!(w, " {class} ")?;
                w.write_all(name)
            }
        }
    }

    fn file(&self, elf: &Elf, file: &[u8], archive: Option<&[u8]>, w: &mut dyn Write) -> Result {
        let a = self.a;
        let kind = if a.has("dynamic") { 11 } else { 2 };
        let table = elf.sections.iter().find(|s| s.kind == kind);
        if table.is_some() || self.format != Format::Sysv {
            self.heading(file, archive, w)?;
        }
        let Some(table) = table else {
            if !a.has("quiet") {
                w.flush()?;
                let line = [b"nm: ", file, b": no symbols\n"].concat();
                std::io::stderr().lock().write_all(&line)?;
            }
            return Ok(());
        };
        let versions = if table.kind == 11
            && a.last(&["with-symbol-versions", "without-symbol-versions"])
                != Some("without-symbol-versions")
        {
            elf.versions().map_err(bad)?
        } else {
            Versions::default()
        };
        let sections = a.has("line-numbers").then(|| elf.debugging());
        let lines = sections.as_ref().map(|d| Lines {
            elf,
            debug: bu_dwarf::Debug::parse(|name| d.get(name)),
        });
        for row in self.rows(elf, table)? {
            if a.has("print-file-name") {
                if let Some(path) = archive {
                    w.write_all(path)?;
                    let (open, close) = if self.format == Format::Posix {
                        ("[", "]: ")
                    } else {
                        (":", ":")
                    };
                    write!(w, "{open}")?;
                    w.write_all(file)?;
                    write!(w, "{close}")?;
                } else {
                    w.write_all(file)?;
                    write!(
                        w,
                        "{}",
                        if self.format == Format::Posix {
                            ": "
                        } else {
                            ":"
                        }
                    )?;
                }
            }
            let mut name = self.names.show(&row.name).into_owned();
            if let Some(v) = row.index.and_then(|i| versions.symbol(table, i)) {
                if row.symbol.shndx != 0xfff1 || v.name != &*row.name {
                    v.suffix(&mut name, false)
                }
            }
            self.columns(elf, &row, &name, w)?;
            if let Some((path, line)) = lines.as_ref().and_then(|l| l.find(&row)) {
                write!(w, "\t")?;
                w.write_all(&path)?;
                write!(w, ":{line}")?;
            }
            writeln!(w)?;
        }
        Ok(())
    }
}

/// Source positions, by the addresses that `Elf::spread` keeps apart.
struct Lines<'a> {
    elf: &'a Elf<'a>,
    debug: bu_dwarf::Debug<'a>,
}
impl Lines<'_> {
    fn code(&self, address: u64) -> Option<(Vec<u8>, u64)> {
        let frame = self.debug.frames(address).into_iter().next()?;
        (frame.line != 0).then_some((frame.file, frame.line))
    }

    /// Where a symbol is declared. For an undefined one, where a relocation first uses it.
    fn find(&self, row: &Row) -> Option<(Vec<u8>, u64)> {
        let s = &row.symbol;
        let index = row.index?;
        if s.shndx == 0 {
            return self.elf.sections.iter().find_map(|table| {
                if !matches!(table.kind, 4 | 9) || table.flags & 2 != 0 {
                    return None;
                }
                let base = self.elf.spread(table.info as usize);
                let rows = self.elf.relocations(table).ok()?;
                rows.iter()
                    .filter(|r| (r.info >> 32) as usize == index)
                    .find_map(|r| self.code(base.wrapping_add(r.offset)))
            });
        }
        if s.shndx >= 0xff00 || matches!(s.kind(), 3 | 4) {
            return None;
        }
        let address = self.elf.spread(s.shndx.into()).wrapping_add(s.value);
        self.debug
            .declaration(address, s.kind() == 2)
            .or_else(|| self.code(address))
    }
}

fn execute(a: &Args, w: &mut dyn Write) -> Result {
    let names = Names::new(a)?;
    let format = match a.last(&["format", "just-symbols", "portability", "bsd"]) {
        // The reference looks at the first letter only.
        Some("format") => match a.get("format").and_then(|f| f.first()) {
            Some(b'b' | b'B') => Format::Bsd,
            Some(b's' | b'S') => Format::Sysv,
            Some(b'p' | b'P' | b'0') => Format::Posix,
            Some(b'j' | b'J') => Format::Just,
            _ => return Err(refused(a, "format", "invalid output format")),
        },
        Some("just-symbols") => Format::Just,
        Some("portability") => Format::Posix,
        _ => Format::Bsd,
    };
    let radix = match a.get("radix") {
        None => b'x',
        Some([radix @ (b'd' | b'o' | b'x')]) => *radix,
        _ => return Err(refused(a, "radix", "invalid radix")),
    };
    let listing = Listing {
        a,
        names,
        format,
        radix,
    };
    let report = if a.has("print-armap") {
        ArchiveReport::Map
    } else {
        ArchiveReport::None
    };
    objects(a, w, report, |elf, file, archive, w| {
        target(a)?;
        listing.file(elf, file, archive.map(|(path, _)| path), w)
    })
}

fn refused(a: &Args, option: &str, message: &str) -> std::io::Error {
    let value = String::from_utf8_lossy(a.get(option).unwrap_or_default()).into_owned();
    std::io::Error::other(format!("{value}: {message}"))
}
