//! Shared option and byte-oriented I/O for ELF inspection commands.
use super::Elf;
pub use bu_opt::{unlisted, Arg, Spec};
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{self, Read, Write},
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::Path,
    process::ExitCode,
};
pub type Result<T = ()> = io::Result<T>;
pub fn bad(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
/// The parsed options, and the name of the command.
pub struct Args<'a>(pub bu_opt::Parsed<'a>, pub &'a str);
impl<'a> Args<'a> {
    pub fn has(&self, k: &str) -> bool {
        self.0.options.iter().any(|o| o.name == k)
    }
    pub fn get(&self, k: &str) -> Option<&'a [u8]> {
        self.0
            .options
            .iter()
            .rev()
            .find(|o| o.name == k)?
            .value
            .map(OsStrExt::as_bytes)
    }
    pub fn last<'b>(&'b self, keys: &[&str]) -> Option<&'b str> {
        self.0
            .options
            .iter()
            .rev()
            .find(|o| keys.contains(&o.name))
            .map(|o| o.name)
    }
    pub fn files(&self) -> Vec<&'a OsStr> {
        if self.0.operands.is_empty() {
            vec![OsStr::new("a.out")]
        } else {
            self.0.operands.clone()
        }
    }
}
/// Replace @FILE with the words that it holds. A name that cannot be read stays as it is.
pub fn expand(arg: Vec<u8>, depth: u8, out: &mut Vec<Vec<u8>>) -> Result<()> {
    if depth > 16 || out.len() > 65535 {
        return Err(bad("too many response arguments"));
    }
    if let Some(path) = arg.strip_prefix(b"@") {
        if let Ok(bytes) = fs::read(OsStr::from_bytes(path)) {
            let mut word = Vec::new();
            let mut quote = None;
            let mut chars = bytes.into_iter();
            while let Some(c) = chars.next() {
                match c {
                    b'\\' => word.push(chars.next().ok_or_else(|| bad("incomplete escape"))?),
                    _ if quote == Some(c) => quote = None,
                    b'\'' | b'"' if quote.is_none() => quote = Some(c),
                    _ if c.is_ascii_whitespace() && quote.is_none() => {
                        if !word.is_empty() {
                            expand(std::mem::take(&mut word), depth + 1, out)?;
                        }
                    }
                    _ => word.push(c),
                }
            }
            if quote.is_some() {
                return Err(bad("missing closing quote"));
            }
            if !word.is_empty() {
                expand(word, depth + 1, out)?;
            }
            return Ok(());
        }
    }
    out.push(arg);
    Ok(())
}

/// What went wrong with one operand, in the reference's words.
pub fn complain(tool: &str, file: &OsStr, e: &io::Error) {
    let text = e.to_string();
    if text.is_empty() {
        return;
    }
    let text = text.split(" (os error").next().unwrap_or_default();
    let (head, name, tail) = match e.kind() {
        io::ErrorKind::NotFound => ("'", file, "': No such file"),
        io::ErrorKind::IsADirectory if tool == "readelf" => {
            ("'", file, "' is not an ordinary file")
        }
        io::ErrorKind::IsADirectory => ("Warning: '", file, "' is a directory"),
        _ => ("", file, ""),
    };
    let mut line = format!(
        "{tool}: {}{head}",
        if tool == "readelf" { "Error: " } else { "" }
    )
    .into_bytes();
    line.extend(name.as_bytes());
    if tail.is_empty() {
        line.extend(b": ");
        line.extend(text.bytes());
    }
    line.extend(tail.bytes());
    line.push(b'\n');
    let _ = io::stderr().lock().write_all(&line);
}
/// Open a regular file, or say that it is a directory.
pub fn open(file: &OsStr) -> Result<fs::File> {
    let opened = fs::File::open(file)?;
    if opened.metadata()?.is_dir() {
        return Err(io::ErrorKind::IsADirectory.into());
    }
    Ok(opened)
}
pub fn run(
    name: &str,
    version: &str,
    argv: impl Iterator<Item = OsString>,
    table: &[Spec],
    help: &str,
    f: impl FnOnce(&Args, &mut dyn Write) -> Result,
) -> ExitCode {
    let mut words = Vec::new();
    for word in argv.skip(1) {
        if let Err(e) = expand(word.into_vec(), 0, &mut words) {
            eprintln!("{name}: {e}");
            return ExitCode::FAILURE;
        }
    }
    let args: Vec<_> = words.into_iter().map(OsString::from_vec).collect();
    let mut err = io::stderr().lock();
    let a = match bu_opt::getopt_native(table, &args) {
        Ok(p) => Args(p, name),
        Err(e) => {
            let _ = err.write_all(&[name.as_bytes(), b": ", e.as_bytes(), b"\n"].concat());
            return ExitCode::FAILURE;
        }
    };
    drop(err);
    let mut out = io::BufWriter::new(io::stdout().lock());
    let result = if a.has("help") {
        writeln!(out, "{help}")
    } else if a.has("version") {
        writeln!(out, "{}", bu_diag::version_line(name, version))
    } else {
        f(&a, &mut out)
    };
    match result.and_then(|_| out.flush()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            if !e.to_string().is_empty() {
                eprintln!(
                    "{name}: {}{e}",
                    if name == "readelf" { "Error: " } else { "" }
                )
            }
            ExitCode::FAILURE
        }
    }
}
pub fn each(
    a: &Args,
    w: &mut dyn Write,
    mut show: impl FnMut(&Elf, &[u8], &mut dyn Write) -> Result,
) -> Result {
    files(a, |file| {
        let mut bytes = Vec::new();
        open(file)?.read_to_end(&mut bytes)?;
        show(&Elf::parse(&bytes).map_err(bad)?, file.as_bytes(), w)
    })
}

/// The names of the ELF formats that the reference reads. Any of them finds the
/// file's own format, so only an unknown name matters.
pub const TARGETS: [&[u8]; 9] = [
    b"elf64-littleaarch64",
    b"elf64-bigaarch64",
    b"elf32-littleaarch64",
    b"elf32-bigaarch64",
    b"elf64-little",
    b"elf64-big",
    b"elf32-little",
    b"elf32-big",
    b"elf64-x86-64",
];
/// Check the value of --target.
pub fn target(a: &Args) -> Result {
    match a.get("target") {
        Some(name) if !TARGETS.contains(&name) => Err(bad("invalid bfd target")),
        _ => Ok(()),
    }
}

pub enum ArchiveReport {
    None,
    Members,
    Map,
    Index,
}

pub fn objects(
    a: &Args,
    w: &mut dyn Write,
    report: ArchiveReport,
    mut show: impl FnMut(&Elf, &[u8], Option<(&[u8], bu_ar::Header)>, &mut dyn Write) -> Result,
) -> Result {
    files(a, |file| {
        match bu_ar::Archive::detect(open(file)?, Path::new(file))? {
            bu_ar::Input::Object(mut f) => {
                let mut bytes = Vec::new();
                f.read_to_end(&mut bytes)?;
                match Elf::parse(&bytes) {
                    Ok(elf) => show(&elf, file.as_bytes(), None, w),
                    Err(msg) => {
                        w.flush()?;
                        Err(unreadable(a, Some(bytes.len()), msg))
                    }
                }
            }
            bu_ar::Input::Archive(mut archive) => {
                let path = file.as_bytes();
                match report {
                    ArchiveReport::None => (),
                    ArchiveReport::Members => {
                        write!(w, "In archive ")?;
                        w.write_all(path)?;
                        writeln!(w, ":")?;
                    }
                    ArchiveReport::Map => archive.print_map(None, w)?,
                    ArchiveReport::Index => {
                        archive.print_map(Some(path), w)?;
                        if a.0
                            .options
                            .iter()
                            .all(|o| matches!(o.name, "archive-index" | "wide"))
                        {
                            return Ok(());
                        }
                    }
                }
                let mut failed = false;
                archive.visit(|name, bytes, header| match Elf::parse(bytes) {
                    Ok(elf) => show(&elf, name, Some((file.as_bytes(), header)), w),
                    Err(msg) => {
                        failed |= a.1 != "nm";
                        if a.1 == "readelf" {
                            w.write_all(b"\nFile: ")?;
                            w.write_all(&[file.as_bytes(), b"(", name, b")\n"].concat())?;
                        }
                        w.flush()?;
                        let e = unreadable(a, None, msg);
                        complain(a.1, OsStr::from_bytes(name), &e);
                        Ok(())
                    }
                })?;
                if failed {
                    Err(bad(""))
                } else {
                    Ok(())
                }
            }
        }
    })
}
/// Why a file is not an object, in the reference's words. An error without a text has
/// been reported. Only a file of its own has a size here.
fn unreadable(a: &Args, size: Option<usize>, msg: &'static str) -> io::Error {
    if a.1 != "readelf" || msg != crate::FORMAT {
        return bad(msg);
    }
    match size {
        Some(..8) => bad("Failed to read file's magic number"),
        Some(..64) => bad("Failed to read file header"),
        _ => {
            eprintln!(
                "readelf: Error: Not an ELF file - it has the wrong magic bytes at the start"
            );
            bad("")
        }
    }
}
fn files(a: &Args, mut visit: impl FnMut(&OsStr) -> Result) -> Result {
    let mut failed = false;
    for file in a.files() {
        let result = visit(file);
        if let Err(e) = result {
            failed = true;
            complain(a.1, file, &e);
        }
    }
    if failed {
        Err(bad(""))
    } else {
        Ok(())
    }
}
pub fn field(w: &mut dyn Write, s: &[u8], width: usize) -> Result {
    w.write_all(s)?;
    for _ in s.len()..width {
        w.write_all(b" ")?
    }
    Ok(())
}
pub fn dump(w: &mut dyn Write, data: &[u8], base: u64, readelf: bool) -> Result {
    for (i, row) in data.chunks(16).enumerate() {
        let addr = base.wrapping_add(i as u64 * 16);
        if readelf {
            write!(w, "  0x{addr:08x} ")?
        } else {
            write!(w, " {addr:04x} ")?
        }
        for n in 0..16 {
            if let Some(b) = row.get(n) {
                write!(w, "{b:02x}")?
            } else {
                write!(w, "  ")?
            }
            if n % 4 == 3 {
                write!(w, " ")?
            }
        }
        if !readelf {
            write!(w, " ")?
        }
        for &b in row {
            w.write_all(&[if (32..127).contains(&b) { b } else { b'.' }])?
        }
        if !readelf {
            field(w, b"", 16 - row.len())?
        }
        writeln!(w)?;
    }
    Ok(())
}
