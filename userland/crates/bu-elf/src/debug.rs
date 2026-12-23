//! The DWARF, CTF, and SFrame reports of objdump and readelf, and the separate
//! files that an object's debugging links name.
use crate::cli::{bad, Arg, Args, Result, Spec};
use crate::{string, Elf};
use bu_dwarfdump as dwarf;
pub use bu_dwarfdump::Tool;
use std::{
    ffi::OsStr,
    fs,
    io::Write,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

/// The options that objdump and readelf spell alike.
pub const SPECS: [Spec; 5] = [
    Spec::new("process-links", None, Arg::Flag),
    Spec::new("dwarf-depth", None, Arg::Required),
    Spec::new("dwarf-start", None, Arg::Required),
    Spec::new("ctf-parent", None, Arg::Required),
    Spec::new("sframe", None, Arg::Optional),
];

/// Write a warning after what standard output already holds.
pub fn warn(tool: &str, w: &mut dyn Write, text: impl std::fmt::Display) -> Result {
    w.flush()?;
    eprintln!("{tool}: Warning: {text}");
    Ok(())
}

/// Which reports to write, and whether to read the files that the object names.
pub struct Request {
    pub options: dwarf::Options,
    pub follow: bool,
    /// The options hold at least one valid report or link choice.
    pub any: bool,
}
impl Request {
    /// `long` is the option that takes names, and `short` the one that takes letters.
    pub fn new(a: &Args, long: &str, short: &str, w: &mut dyn Write) -> Result<Self> {
        let mut options = dwarf::Options::default();
        let (mut follow, mut any) = (true, false);
        for option in &a.0.options {
            let names = option.name == long;
            if !names && option.name != short {
                continue;
            }
            let value = option.value.map_or(b"".as_slice(), OsStrExt::as_bytes);
            if value.is_empty() {
                options.all();
                continue;
            }
            let result = if names {
                for name in value.split(|b| *b == b',') {
                    match name {
                        b"follow-links" => (follow, any) = (true, true),
                        b"no-follow-links" => follow = false,
                        _ => {}
                    }
                }
                options.names(value)
            } else {
                for letter in value {
                    match letter {
                        b'K' => (follow, any) = (true, true),
                        b'N' => follow = false,
                        _ => {}
                    }
                }
                options.letters(value)
            };
            if let Err(text) = result {
                warn(a.1, w, text)?;
            }
        }
        options.wide = a.has("wide");
        options.depth = a.get("dwarf-depth").map(number);
        options.start = a.get("dwarf-start").map(number);
        any |= options.any();
        Ok(Self {
            options,
            follow: follow || a.has("process-links"),
            any,
        })
    }
}

/// A number as strtoul reads it with base zero: what is not a digit ends it.
pub fn number(text: &[u8]) -> u64 {
    let (digits, base) = match text {
        [b'0', b'x' | b'X', rest @ ..] => (rest, 16),
        [b'0', rest @ ..] => (rest, 8),
        _ => (text, 10),
    };
    digits
        .iter()
        .map_while(|b| char::from(*b).to_digit(base))
        .fold(0u64, |n, d| {
            n.saturating_mul(base.into()).saturating_add(d.into())
        })
}

/// A separate file that holds debugging information.
pub struct Linked {
    pub path: PathBuf,
    pub bytes: Vec<u8>,
}

/// The file that .gnu_debuglink names, if its checksum matches, and the places tried.
pub fn debuglink(e: &Elf, path: &Path) -> (Option<Linked>, Vec<String>) {
    let mut notes = Vec::new();
    let Some((name, crc)) = e.section(b".gnu_debuglink").and_then(|s| {
        let name = string(s.data, 0).ok()?;
        let crc = s.data.get((name.len() + 1).next_multiple_of(4)..)?;
        Some((name, u32::from_le_bytes(crc.get(..4)?.try_into().ok()?)))
    }) else {
        return (None, notes);
    };
    let name = Path::new(OsStr::from_bytes(name));
    let dir = path.parent().unwrap_or(Path::new(""));
    let global = fs::canonicalize(path).unwrap_or_default();
    let global = global.parent().unwrap_or(Path::new("/"));
    let system = Path::new("/usr/lib/debug");
    let below = system.join(global.strip_prefix("/").unwrap_or(global));
    let mut tried = Vec::new();
    for dir in [dir, &dir.join(".debug"), &below, system] {
        let path = dir.join(name);
        match fs::read(&path) {
            Ok(bytes) if bu_crc::crc32(0, &bytes) == crc => {
                return (Some(Linked { path, bytes }), notes);
            }
            Ok(_) => notes.push(format!(
                "Separate debug info file {} found, but CRC does not match - ignoring",
                path.display()
            )),
            Err(_) => {}
        }
        tried.push(format!("tried: {}", path.display()));
    }
    notes.push(format!(
        "could not find separate debug file '{}'",
        name.display()
    ));
    notes.extend(tried);
    (None, notes)
}

/// Read the files that an object names, and say so as the commands do.
pub fn follow(
    request: &Request,
    e: &Elf,
    path: &[u8],
    tool: &str,
    w: &mut dyn Write,
) -> Result<Vec<Linked>> {
    let object = object(e, None)?;
    let links = request.options.links();
    if links {
        dwarf::links(&object, w)?;
    }
    let mut found = Vec::new();
    if !request.follow {
        return Ok(found);
    }
    let file = Path::new(OsStr::from_bytes(path));
    let (linked, notes) = debuglink(e, file);
    if links {
        for note in notes {
            warn(tool, w, note)?;
        }
        if let Some(linked) = &linked {
            writeln!(w)?;
            w.write_all(path)?;
            writeln!(
                w,
                ": Found separate debug info file: {}",
                linked.path.display()
            )?;
        }
    }
    found.extend(linked);
    for (name, dir) in object.split_units() {
        let target = if name.starts_with('/') || dir.is_empty() {
            name
        } else {
            format!("{dir}/{name}")
        };
        match fs::read(&target) {
            Ok(bytes) => {
                w.write_all(path)?;
                writeln!(w, ": Found separate debug object file: {target}\n")?;
                found.push(Linked {
                    path: target.into(),
                    bytes,
                });
            }
            Err(_) => warn(tool, w, format!("Unable to load dwo file: {target}"))?,
        }
    }
    Ok(found)
}

/// The debugging sections of an object, decompressed and relocated.
fn object<'a>(e: &Elf<'a>, origin: Option<&'a [u8]>) -> Result<dwarf::Object<'a>> {
    let mut sections = Vec::new();
    for (i, s) in e.sections.iter().enumerate() {
        let named = [
            &b".debug"[..],
            b".zdebug",
            b".eh_frame",
            b".gnu_debug",
            b".gdb_index",
            b".trace_",
        ];
        if s.kind == 8 || !named.iter().any(|prefix| s.name.starts_with(prefix)) {
            continue;
        }
        let relocated = e
            .sections
            .iter()
            .any(|r| matches!(r.kind, 4 | 9) && r.info as usize == i);
        sections.push(dwarf::Section {
            name: s.name,
            data: e.relocated(i, |_| 0).map_err(bad)?,
            addr: s.addr,
            relocated: relocated && e.kind == 1,
        });
    }
    Ok(dwarf::Object {
        origin,
        sections,
        machine: e.machine,
        relocatable: e.kind == 1,
    })
}

/// Write the DWARF reports of one file. `origin` is its name when other files take
/// part in the report.
pub fn report(
    request: &Request,
    e: &Elf,
    origin: Option<&[u8]>,
    tool: Tool,
    w: &mut dyn Write,
) -> Result {
    if !request.options.any() {
        return Ok(());
    }
    let mut warnings = Vec::new();
    let object = object(e, origin)?;
    dwarf::report(&object, &request.options, tool, w, &mut |text| {
        warnings.push(text.to_owned())
    })?;
    let name = if tool == Tool::Readelf {
        "readelf"
    } else {
        "objdump"
    };
    for text in warnings {
        warn(name, w, text)?;
    }
    Ok(())
}

/// Write the report of a CTF section.
pub fn ctf(
    a: &Args,
    e: &Elf,
    index: usize,
    symbols: Option<usize>,
    strings: Option<usize>,
    tool: Tool,
    w: &mut dyn Write,
) -> Result<std::result::Result<(), String>> {
    let data = |i: usize| e.contents(i).map_err(bad);
    let own = data(index)?;
    let symbols = symbols.map(data).transpose()?;
    let strings = strings.map(data).transpose()?;
    let section = bu_frames::Ctf {
        name: e.sections[index].name,
        data: &own,
        symbols: symbols.as_deref(),
        strings: strings.as_deref(),
        parent: a.get("ctf-parent"),
    };
    let tool = match tool {
        Tool::Objdump => bu_frames::Tool::Objdump,
        Tool::Readelf => bu_frames::Tool::Readelf,
    };
    bu_frames::ctf(&section, tool, w)
}

/// Write the report of an SFrame section.
pub fn sframe(
    e: &Elf,
    index: usize,
    tool: Tool,
    w: &mut dyn Write,
) -> Result<std::result::Result<(), String>> {
    let data = e.contents(index).map_err(bad)?;
    let tool = match tool {
        Tool::Objdump => bu_frames::Tool::Objdump,
        Tool::Readelf => bu_frames::Tool::Readelf,
    };
    let section = &e.sections[index];
    bu_frames::sframe(section.name, &data, section.addr, tool, w)
}

impl Linked {
    pub fn name(&self) -> &[u8] {
        self.path.as_os_str().as_bytes()
    }
}

#[test]
fn numbers_end_at_the_first_other_character() {
    let read = |text: &str| number(text.as_bytes());
    assert_eq!(
        [read("0x44"), read("12"), read("010"), read("x"), read("3k")],
        [68, 12, 8, 0, 3]
    );
}
