#![forbid(unsafe_code)]
use bu_elf::{
    cli::*,
    debug::{self, Request, Tool},
    names::{self, Names},
    string,
    versions::Versions,
    Elf, Section,
};
use std::{ffi::OsString, io::Write, os::unix::ffi::OsStrExt, process::ExitCode};
mod detail;
mod dumps;
mod histogram;
mod notes;
mod relocs;
mod relr;
mod sections;
mod symbols;
mod version;

const fn flag(name: &'static str, short: Option<char>) -> Spec {
    Spec::new(name, short, Arg::Flag)
}
const fn value(name: &'static str, short: Option<char>) -> Spec {
    Spec::new(name, short, Arg::Required)
}
const TABLE: [Spec; 41] = [
    flag("archive-index", Some('c')),
    flag("file-header", Some('h')),
    flag("program-headers", Some('l')),
    flag("segments", None),
    flag("section-headers", Some('S')),
    flag("sections", None),
    flag("section-details", Some('t')),
    flag("headers", Some('e')),
    flag("all", Some('a')),
    flag("symbols", Some('s')),
    flag("syms", None),
    flag("dyn-syms", None),
    flag("lto-syms", None),
    flag("relocs", Some('r')),
    flag("dynamic", Some('d')),
    flag("notes", Some('n')),
    flag("section-groups", Some('g')),
    flag("version-info", Some('V')),
    flag("arch-specific", Some('A')),
    flag("unwind", Some('u')),
    flag("histogram", Some('I')),
    flag("lint", Some('L')),
    flag("enable-checks", None),
    value("hex-dump", Some('x')),
    value("string-dump", Some('p')),
    value("relocated-dump", Some('R')),
    value("display-section", Some('j')),
    flag("decompress", Some('z')),
    Spec::new("debug-dump", None, Arg::Optional),
    Spec::short_optional("w", 'w'),
    Spec::short_only("process-links", 'P'),
    value("ctf", None),
    value("ctf-symbols", None),
    value("ctf-strings", None),
    flag("use-dynamic", Some('D')),
    flag("extra-sym-info", Some('X')),
    flag("no-extra-sym-info", None),
    flag("silent-truncation", Some('T')),
    value("sym-base", None),
    value("unicode", Some('U')),
    flag("wide", Some('W')),
];
/// The options that only change how others report. None of them is an operation.
const MODIFIERS: [&str; 15] = [
    "ctf-parent",
    "ctf-strings",
    "ctf-symbols",
    "debug-dump",
    "decompress",
    "dwarf-depth",
    "dwarf-start",
    "extra-sym-info",
    "no-extra-sym-info",
    "process-links",
    "silent-truncation",
    "sym-base",
    "unicode",
    "use-dynamic",
    "wide",
];

fn options() -> Vec<Spec> {
    let own = [flag("help", Some('H')), flag("version", Some('v'))];
    [&TABLE[..], &names::SPECS, &debug::SPECS, &own].concat()
}

#[test]
fn help_names_every_option() {
    let help = include_str!("help.txt");
    assert_eq!(unlisted(&options(), help), [""; 0]);
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let table = options();
    run(
        "readelf",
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
    versions: Versions<'a>,
    wide: bool,
    /// The name of a file that another object's debugging link led to.
    linked: Option<String>,
}
impl View<'_, '_> {
    /// "this file", or the linked file that the report is about.
    fn file(&self) -> String {
        match &self.linked {
            Some(name) => format!("linked file '{name}'"),
            None => "this file".into(),
        }
    }
    /// How a table's title starts: "Symbol table", or "In linked file 'x' symbol section".
    fn title(&self, w: &mut dyn Write, own: &str, linked: &str) -> Result {
        match &self.linked {
            Some(name) => write!(w, "\nIn linked file '{name}' {linked} '"),
            None => write!(w, "\n{own} '"),
        }
    }
    fn has(&self, names: &[&str]) -> bool {
        self.a.last(names).is_some()
    }
}

fn execute(a: &Args, w: &mut dyn Write) -> Result {
    let mut request = Request::new(a, "debug-dump", "w", w)?;
    let names = Names::new(a)?;
    let lint = a.last(&["lint", "enable-checks"]).is_some();
    let reports = a.0.options.iter().any(|o| {
        !MODIFIERS.contains(&o.name)
            && !matches!(o.name, "w" | "lint" | "enable-checks")
            && !names::SPECS.iter().any(|spec| spec.name() == o.name)
    });
    if !reports && !request.any && !lint {
        return Err(bad("select an operation"));
    }
    if a.0.operands.is_empty() {
        return Err(bad("select an operation and a file"));
    }
    // The checks alone run every report but those on frames.
    let alone = lint && !reports && !request.any;
    if alone {
        request
            .options
            .letters(b"aAcgiklmoOprRst")
            .map_err(bad_text)?;
        request.any = true;
    }
    let all = a.has("all") || alone;
    let report = if a.has("archive-index") {
        ArchiveReport::Index
    } else {
        ArchiveReport::None
    };
    objects(a, w, report, |e, path, archive, w| {
        if archive.is_some() || a.0.operands.len() > 1 {
            write!(w, "\nFile: ")?;
            if let Some((outer, _)) = archive {
                w.write_all(outer)?;
                write!(w, "(")?;
                w.write_all(path)?;
                writeln!(w, ")")?
            } else {
                w.write_all(path)?;
                writeln!(w)?
            }
        }
        if a.has("archive-index") && archive.is_none() {
            w.flush()?;
            eprintln!(
                "readelf: Error: File {} is not an archive so its index cannot be displayed.",
                path.escape_ascii()
            );
        }
        if lint {
            sections::check(e, w)?;
        }
        object(a, &names, &request, all, e, path, w)
    })
}

fn bad_text(text: String) -> std::io::Error {
    std::io::Error::other(text)
}

fn view<'a, 'e>(
    a: &'e Args<'a>,
    names: &'e Names,
    all: bool,
    e: &'e Elf<'a>,
    linked: Option<String>,
) -> Result<View<'a, 'e>> {
    const VERSIONED: [&str; 5] = ["relocs", "syms", "symbols", "dyn-syms", "display-section"];
    let versions = if all || a.last(&VERSIONED).is_some() {
        // As with the symbols, the dynamic segment serves where no section does.
        let sections = !a.has("use-dynamic") || e.sections.iter().any(|s| s.kind == 11);
        let versions = if sections {
            e.versions()
        } else {
            e.dynamic_versions()
        };
        versions.map_err(bad)?
    } else {
        Default::default()
    };
    Ok(View {
        a,
        e,
        names,
        versions,
        wide: a.has("wide"),
        linked,
    })
}

fn object(
    a: &Args,
    names: &Names,
    request: &Request,
    all: bool,
    e: &Elf,
    path: &[u8],
    w: &mut dyn Write,
) -> Result {
    let main = view(a, names, all, e, None)?;
    tables(&main, all, w)?;
    let mut done = dumps::sections(&main, w)?;
    let links = if request.any || a.has("process-links") {
        debug::follow(request, e, path, "readelf", w)?
    } else {
        Vec::new()
    };
    let origin = (!links.is_empty()).then_some(path);
    debug::report(request, e, origin, Tool::Readelf, w)?;
    for link in &links {
        let linked = Elf::parse(&link.bytes).map_err(bad)?;
        if a.has("process-links") {
            let name = String::from_utf8_lossy(link.name()).into_owned();
            let view = view(a, names, all, &linked, Some(name))?;
            tables(&view, all, w)?;
            done &= dumps::sections(&view, w)?;
            if all || a.has("notes") {
                notes::report(&view, w)?;
            }
        }
        debug::report(request, &linked, Some(link.name()), Tool::Readelf, w)?;
    }
    if all || a.has("notes") {
        notes::report(&main, w)?;
    }
    if done {
        Ok(())
    } else {
        // The warning is the diagnostic.
        Err(bad(""))
    }
}

/// The reports on the object as a whole, in the reference's order.
fn tables(v: &View, all: bool, w: &mut dyn Write) -> Result {
    let e = v.e;
    let headers = all || v.has(&["headers"]);
    let header = headers || v.has(&["file-header"]);
    if header {
        file_header(v, w)?
    }
    if headers || v.has(&["section-headers", "sections", "section-details"]) {
        sections::report(v, header, w)?
    }
    if all || v.has(&["section-groups"]) {
        sections::groups(v, w)?
    }
    if headers || v.has(&["program-headers", "segments"]) {
        detail::segments(v, header, w)?
    }
    if all || v.has(&["dynamic"]) {
        detail::dynamic(v, w)?
    }
    if all || v.has(&["relocs"]) {
        relocs::report(v, w)?
    }
    if all || v.has(&["unwind"]) {
        writeln!(
            w,
            "\nThe decoding of unwind sections for machine type {} is not currently supported.",
            machine(e)
        )?
    }
    if all || v.has(&["symbols", "syms", "dyn-syms"]) {
        symbols::report(v, all || v.has(&["symbols", "syms"]), w)?
    }
    if v.has(&["lto-syms"]) {
        symbols::lto(v, w)?
    }
    if all || v.has(&["histogram"]) {
        histogram::report(e, w)?
    }
    if all || v.has(&["version-info"]) {
        version::report(v, w)?;
    }
    Ok(())
}

fn machine(e: &Elf) -> &'static str {
    match e.machine {
        183 => "AArch64",
        62 => "Advanced Micro Devices X86-64",
        _ => "<unknown>",
    }
}
fn file_kind(e: &Elf) -> &'static str {
    match e.kind {
        1 => "REL (Relocatable file)",
        2 => "EXEC (Executable file)",
        // A shared library can carry PT_INTERP too. DF_1_PIE identifies a PIE.
        3 if e.dynamic().is_ok_and(|entries| {
            entries
                .iter()
                .any(|&(t, v)| t == 0x6ffffffb && v & 0x08000000 != 0)
        }) =>
        {
            "DYN (Position-Independent Executable file)"
        }
        3 => "DYN (Shared object file)",
        4 => "CORE (Core file)",
        _ => "NONE (None)",
    }
}
fn file_header(v: &View, w: &mut dyn Write) -> Result {
    let e = v.e;
    write!(w, "ELF Header")?;
    if v.linked.is_some() {
        write!(w, " in {}", v.file())?
    }
    write!(w, ":\n  Magic:   ")?;
    for b in &e.bytes[..16] {
        write!(w, "{b:02x} ")?
    }
    let abi = match e.bytes[7] {
        0 => "UNIX - System V",
        3 => "UNIX - GNU",
        9 => "UNIX - FreeBSD",
        _ => "<unknown>",
    };
    writeln!(
        w,
        "
  Class:                             ELF64
  Data:                              2's complement, little endian
  Version:                           1 (current)
  OS/ABI:                            {abi}
  ABI Version:                       {}
  Type:                              {}
  Machine:                           {}
  Version:                           0x1
  Entry point address:               {:#x}
  Start of program headers:          {} (bytes into file)
  Start of section headers:          {} (bytes into file)
  Flags:                             {:#x}
  Size of this header:               64 (bytes)
  Size of program headers:           {} (bytes)
  Number of program headers:         {}
  Size of section headers:           {} (bytes)
  Number of section headers:         {}
  Section header string table index: {}",
        e.bytes[8],
        file_kind(e),
        machine(e),
        e.entry,
        e.phoff,
        e.shoff,
        u32::from_le_bytes(e.bytes[48..52].try_into().unwrap()),
        e.bytes[54],
        e.programs.len(),
        e.bytes[58],
        e.sections.len(),
        e.shstrndx
    )
}
