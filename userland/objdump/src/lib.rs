#![forbid(unsafe_code)]
use bu_elf::{
    cli::*,
    debug::{self, Request, Tool},
    names::{self as spelling, Names},
    Elf, Section,
};
use std::{
    borrow::Cow, cell::RefCell, collections::HashSet, ffi::OsStr, ffi::OsString, fs, io::Write,
    os::unix::ffi::OsStrExt, process::ExitCode,
};
mod code;
mod headers;
mod jumps;
mod names;
mod source;
mod tables;

const fn flag(name: &'static str, short: Option<char>) -> Spec {
    Spec::new(name, short, Arg::Flag)
}
const fn value(name: &'static str, short: Option<char>) -> Spec {
    Spec::new(name, short, Arg::Required)
}
const fn choice(name: &'static str) -> Spec {
    Spec::new(name, None, Arg::Optional)
}
const TABLE: [Spec; 57] = [
    flag("archive-headers", Some('a')),
    flag("file-headers", Some('f')),
    flag("section-headers", Some('h')),
    flag("headers", None),
    flag("private-headers", Some('p')),
    value("private", Some('P')),
    flag("all-headers", Some('x')),
    flag("syms", Some('t')),
    flag("dynamic-syms", Some('T')),
    flag("reloc", Some('r')),
    flag("dynamic-reloc", Some('R')),
    flag("full-contents", Some('s')),
    flag("disassemble-all", Some('D')),
    flag("source", Some('S')),
    choice("source-comment"),
    flag("debugging", Some('g')),
    flag("debugging-tags", Some('e')),
    flag("stabs", Some('G')),
    choice("dwarf"),
    Spec::short_optional("W", 'W'),
    Spec::short_only("process-links", 'L'),
    choice("ctf"),
    flag("decompress", Some('Z')),
    value("section", Some('j')),
    value("target", Some('b')),
    value("architecture", Some('m')),
    value("disassembler-options", Some('M')),
    value("endian", None),
    Spec::short_value("E", 'E'),
    flag("file-start-context", None),
    value("include", Some('I')),
    flag("line-numbers", Some('l')),
    flag("inlines", None),
    flag("file-offsets", Some('F')),
    flag("disassemble-zeroes", Some('z')),
    value("start-address", None),
    value("stop-address", None),
    flag("no-addresses", None),
    flag("prefix-addresses", None),
    flag("show-raw-insn", None),
    flag("no-show-raw-insn", None),
    value("insn-width", None),
    value("adjust-vma", None),
    flag("show-all-symbols", None),
    flag("special-syms", None),
    value("prefix", None),
    value("prefix-strip", None),
    choice("visualize-jumps"),
    value("disassembler-color", None),
    value("unicode", Some('U')),
    flag("wide", Some('w')),
    flag("info", Some('i')),
    flag("help", Some('H')),
    flag("version", Some('V')),
    Spec::short_only("version", 'v'),
    Spec::short_only("disassemble", 'd'),
    choice("disassemble"),
];
/// The options that select a report.
const REPORTS: [&str; 23] = [
    "archive-headers",
    "file-headers",
    "section-headers",
    "headers",
    "private-headers",
    "private",
    "all-headers",
    "syms",
    "dynamic-syms",
    "reloc",
    "dynamic-reloc",
    "full-contents",
    "disassemble",
    "disassemble-all",
    "source",
    "source-comment",
    "debugging",
    "debugging-tags",
    "stabs",
    "dwarf",
    "W",
    "ctf",
    "sframe",
];
const INFO: &str = "Formats: elf64-littleaarch64 and elf64-x86-64, in ELF files and in ar archives.
Disassembly: aarch64 (the A64 instructions).";

fn options() -> Vec<Spec> {
    [&TABLE[..], &spelling::SPECS, &debug::SPECS].concat()
}

#[test]
fn help_names_every_option() {
    let help = include_str!("help.txt");
    // The help writes -E with its two values, -EB and -EL.
    assert_eq!(unlisted(&options(), help), ["-E"]);
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let table = options();
    run(
        "objdump",
        env!("CARGO_PKG_VERSION"),
        argv,
        &table,
        include_str!("help.txt").trim_end(),
        execute,
    )
}

/// One object, and how to report it.
struct View<'a, 'e> {
    a: &'e Args<'a>,
    e: &'e Elf<'a>,
    names: &'e Names,
    adjust: u64,
    lo: u64,
    hi: u64,
    /// The names given to -j that a section has had.
    found: &'e RefCell<HashSet<Vec<u8>>>,
}
impl<'a> View<'a, '_> {
    /// What --adjust-vma adds to the addresses in a section.
    fn shift(&self, s: &Section) -> u64 {
        if headers::debugging(s) {
            0
        } else {
            self.adjust
        }
    }
    fn base(&self, s: &Section) -> u64 {
        s.addr.wrapping_add(self.shift(s))
    }
    fn selected(&self, name: &[u8]) -> bool {
        let mut wanted = self.a.0.options.iter().filter(|o| o.name == "section");
        if !self.a.has("section") {
            return true;
        }
        let chosen = wanted.any(|o| o.value.is_some_and(|v| v.as_bytes() == name));
        if chosen {
            self.found.borrow_mut().insert(name.to_vec());
        }
        chosen
    }
    /// A section's bytes, expanded if --decompress asks for that.
    fn contents(&self, index: usize) -> Result<Cow<'a, [u8]>> {
        if self.a.has("decompress") {
            self.e.contents(index).map_err(bad)
        } else {
            Ok(Cow::Borrowed(self.e.sections[index].data))
        }
    }
}

/// The sections that the reports are about, which leave out the file's own tables.
fn shown(s: &Section) -> bool {
    s.visible() || s.kind == 17
}

fn refused(a: &Args, option: &str, message: &str) -> std::io::Error {
    let value = String::from_utf8_lossy(a.get(option).unwrap_or_default()).into_owned();
    std::io::Error::other(format!("--{option}: {message}: {value}"))
}

/// An address, which may be negative.
fn address(a: &Args, option: &str, default: u64) -> Result<u64> {
    let Some(text) = a.get(option) else {
        return Ok(default);
    };
    let text = std::str::from_utf8(text).map_err(|_| refused(a, option, "bad number"))?;
    let (sign, digits) = text.strip_prefix('-').map_or((false, text), |n| (true, n));
    let n = match digits.strip_prefix("0x").or(digits.strip_prefix("0X")) {
        Some(digits) => u64::from_str_radix(digits, 16),
        None if digits.len() > 1 && digits.starts_with('0') => u64::from_str_radix(digits, 8),
        None => digits.parse(),
    }
    .map_err(|_| refused(a, option, "bad number"))?;
    Ok(if sign { n.wrapping_neg() } else { n })
}

/// The bounds, the shift, and the checks that need no file.
struct Setup {
    names: Names,
    request: Request,
    lo: u64,
    hi: u64,
    adjust: u64,
    found: RefCell<HashSet<Vec<u8>>>,
}
impl Setup {
    fn view<'a, 'e>(&'e self, a: &'e Args<'a>, e: &'e Elf<'a>) -> View<'a, 'e> {
        View {
            a,
            e,
            names: &self.names,
            adjust: self.adjust,
            lo: self.lo,
            hi: self.hi,
            found: &self.found,
        }
    }
}

fn execute(a: &Args, w: &mut dyn Write) -> Result {
    if a.has("info") {
        return writeln!(w, "{INFO}");
    }
    let links = a.has("process-links");
    if a.last(&REPORTS).is_none() && !links {
        return Err(bad("select at least one operation"));
    }
    target(a)?;
    if a.has("endian") && !matches!(a.get("endian"), Some(b"big" | b"little")) {
        return Err(refused(a, "endian", "unrecognized type"));
    }
    if a.has("E") && !matches!(a.get("E"), Some(b"B" | b"L")) {
        return Err(refused(a, "E", "unrecognized type"));
    }
    // ELF names its own machine, so another one changes nothing.
    let foreign = a.get("architecture").filter(|m| !m.starts_with(b"aarch64"));
    if let Some(name) = foreign {
        let name = String::from_utf8_lossy(name);
        eprintln!("objdump: can't use supplied machine {name}")
    }
    if let Some(color) = a.get("disassembler-color") {
        code::colors(a, "disassembler-color", Some(color))?;
    }
    code::width(a)?;
    let mut request = Request::new(a, "dwarf", "W", w)?;
    if a.last(&["debugging", "debugging-tags"]).is_some() {
        request.options.all()
    }
    let setup = Setup {
        names: Names::new(a)?,
        request,
        lo: address(a, "start-address", 0)?,
        hi: address(a, "stop-address", u64::MAX)?,
        adjust: address(a, "adjust-vma", 0)?,
        found: RefCell::default(),
    };
    if a.has("stop-address") && setup.lo >= setup.hi {
        return Err(bad(
            "error: the stop address should be after the start address",
        ));
    }
    let result = objects(a, w, ArchiveReport::Members, |e, file, archive, w| {
        let followed = if setup.request.any || links {
            debug::follow(&setup.request, e, file, "objdump", w)?
        } else {
            Vec::new()
        };
        let mut failed = false;
        for link in &followed {
            let linked = Elf::parse(&link.bytes).map_err(bad)?;
            if links {
                let v = setup.view(a, &linked);
                failed |= !object(&v, &setup.request, link.name(), None, true, w)?
            } else {
                debug::report(&setup.request, &linked, Some(link.name()), Tool::Objdump, w)?
            }
        }
        let v = setup.view(a, e);
        let archive = archive.map(|(_, header)| header);
        let alone = followed.is_empty() && a.last(&["debugging", "debugging-tags"]).is_none();
        failed |= !object(&v, &setup.request, file, archive, !alone, w)?;
        if failed {
            Err(bad(""))
        } else {
            Ok(())
        }
    });
    let mut missing = false;
    let found = setup.found.into_inner();
    // The reference looks at the names only until one of them is found.
    let given = a.0.options.iter().filter(|o| o.name == "section");
    for name in given.filter_map(|o| o.value).filter(|_| found.is_empty()) {
        w.flush()?;
        eprintln!(
            "objdump: section '{}' mentioned in a -j option, but not found in any input file",
            name.display()
        );
        missing = true;
    }
    match result {
        Ok(()) if missing || foreign.is_some() => Err(bad("")),
        other => other,
    }
}

/// Write each report that was asked for, in the reference's order. False if one failed.
fn object(
    v: &View,
    request: &Request,
    file: &[u8],
    archive: Option<bu_ar::Header>,
    titled: bool,
    w: &mut dyn Write,
) -> Result<bool> {
    let (a, e) = (v.a, v.e);
    let all = a.has("all-headers");
    let mut done = true;
    let versioned = ["private-headers", "syms", "dynamic-syms", "dynamic-reloc"];
    let versions = if all || a.last(&versioned).is_some() {
        e.versions().map_err(bad)?
    } else {
        Default::default()
    };
    // Tags stand alone, so that a program can read them, and so does a part of the
    // DWARF tree.
    let part = request.options.start.is_some_and(|n| n > 0);
    let banner = !a.has("debugging-tags") && !part;
    if banner {
        writeln!(w)?;
        w.write_all(file)?;
        writeln!(w, ":     file format {}", headers::format(e).0)?;
    }
    if all || a.has("archive-headers") {
        match &archive {
            Some(header) => header.write(w)?,
            None => {
                w.write_all(file)?;
                writeln!(w)?
            }
        }
    }
    if all || a.has("file-headers") {
        headers::file(v, w)?
    }
    if all || a.has("private-headers") {
        headers::private(v, &versions, w)?
    }
    if a.has("private") {
        w.flush()?;
        eprintln!("objdump: option -P/--private not supported by this file")
    }
    if banner {
        writeln!(w)?
    }
    if all || a.last(&["section-headers", "headers"]).is_some() {
        headers::sections(v, w)?
    }
    if all || a.has("syms") {
        tables::symbols(v, false, &versions, w)?;
        writeln!(w, "\n")?
    }
    if a.has("dynamic-syms") {
        if !e.sections.iter().any(|s| s.kind == 11) {
            complain_about(file, "not a dynamic object", w)?;
            done = false
        }
        tables::symbols(v, true, &versions, w)?;
        writeln!(w, "\n")?
    }
    let origin = titled.then_some(file);
    debug::report(request, e, origin, Tool::Objdump, w)?;
    if a.has("ctf") {
        done &= section(v, file, a.get("ctf").unwrap_or(b".ctf"), Kind::Ctf, w)?
    }
    if a.has("sframe") {
        done &= section(
            v,
            file,
            a.get("sframe").unwrap_or(b".sframe"),
            Kind::Frames,
            w,
        )?
    }
    if a.has("stabs") {
        tables::stabs(e, w)?
    }
    // The debugging data that tells source lines comes from the object or the file it names.
    let path = std::path::Path::new(OsStr::from_bytes(file));
    let positions = ["line-numbers", "source", "source-comment"];
    let positions = a.last(&positions).is_some();
    let lines = [&b".debug_line"[..], b".zdebug_line"];
    let bare = positions && lines.iter().all(|name| e.section(name).is_none());
    let linked = if bare {
        debug::debuglink(e, path).0
    } else {
        None
    };
    let linked = linked
        .as_ref()
        .map(|l| Elf::parse(&l.bytes).map_err(bad))
        .transpose()?;
    let data = positions.then(|| linked.as_ref().unwrap_or(e).debugging());
    let age = if archive.is_some() {
        None
    } else {
        fs::metadata(path).and_then(|m| m.modified()).ok()
    };
    let source = || {
        let Some(data) = &data else {
            return Ok(None);
        };
        let debug = bu_dwarf::Debug::parse(|name| data.get(name));
        source::Source::new(a, debug, age).map(Some)
    };
    let disassembly = ["disassemble", "disassemble-all", "source", "source-comment"];
    let disassembly = a.last(&disassembly).is_some();
    if (all || a.has("reloc")) && !disassembly {
        tables::relocations(v, false, &versions, source()?, w)?
    }
    if a.has("dynamic-reloc") && !disassembly {
        if e.kind == 1 || !e.sections.iter().any(|s| s.kind == 6) {
            writeln!(w, "DYNAMIC RELOCATION RECORDS")?;
            complain_about(file, "not a dynamic object", w)?;
            eprintln!(
                "objdump: failed to read relocs in: {}\nobjdump: error message was: invalid operation",
                String::from_utf8_lossy(file)
            );
            done = false
        } else {
            tables::relocations(v, true, &versions, None, w)?
        }
    }
    if a.has("full-contents") {
        tables::contents(v, w)?
    }
    if disassembly {
        code::Code::new(v, source()?)?.run(w)?
    }
    Ok(done)
}

fn complain_about(file: &[u8], message: &str, w: &mut dyn Write) -> Result {
    w.flush()?;
    let mut err = std::io::stderr().lock();
    err.write_all(&[b"objdump: ", file, b": "].concat())?;
    writeln!(err, "{message}")
}

#[derive(PartialEq)]
enum Kind {
    Ctf,
    Frames,
}
/// The report of a section of type data or of unwind data.
fn section(v: &View, file: &[u8], name: &[u8], kind: Kind, w: &mut dyn Write) -> Result<bool> {
    let e = v.e;
    let find = |name: &[u8]| e.sections.iter().position(|s| s.name == name);
    let problem = match find(name) {
        None => {
            write!(w, "No ")?;
            w.write_all(name)?;
            writeln!(w, " section present\n")?;
            None
        }
        Some(index) => {
            let result = if kind == Kind::Ctf {
                let (symbols, strings) = match (find(b".dynsym"), find(b".dynstr")) {
                    (Some(symbols), Some(strings)) => (Some(symbols), Some(strings)),
                    _ => (find(b".symtab"), find(b".strtab")),
                };
                debug::ctf(v.a, e, index, symbols, strings, Tool::Objdump, w)?
            } else {
                debug::sframe(e, index, Tool::Objdump, w)?
            };
            match result {
                Ok(()) => return Ok(true),
                Err(text) => Some(text),
            }
        }
    };
    w.flush()?;
    if let Some(text) = problem.filter(|t| !t.is_empty()) {
        eprintln!("objdump: {text}")
    }
    complain_about(file, "file format not recognized", w)?;
    Ok(false)
}
