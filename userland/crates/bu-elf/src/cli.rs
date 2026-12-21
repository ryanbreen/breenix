//! Shared option and byte-oriented I/O for ELF inspection commands.
use super::Elf;
pub use bu_opt::{Arg, Spec};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Read, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};
pub type Result<T = ()> = io::Result<T>;
pub fn bad(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
pub struct Args<'a>(pub bu_opt::Parsed<'a>);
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
pub fn run(
    name: &str,
    version: &str,
    argv: impl Iterator<Item = OsString>,
    table: &[Spec],
    help: &str,
    f: impl FnOnce(&Args, &mut dyn Write) -> Result,
) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    let mut err = io::stderr().lock();
    let a = match bu_opt::getopt_native(table, &args) {
        Ok(p) => Args(p),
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
                eprintln!("{name}: {e}")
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
        let bytes = std::fs::read(file)?;
        show(&Elf::parse(&bytes).map_err(bad)?, file.as_bytes(), w)
    })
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
        let path = std::path::Path::new(file);
        match bu_ar::Archive::detect(std::fs::File::open(path)?, path)? {
            bu_ar::Input::Object(mut f) => {
                let mut bytes = Vec::new();
                f.read_to_end(&mut bytes)?;
                show(&Elf::parse(&bytes).map_err(bad)?, file.as_bytes(), None, w)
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
                        failed = true;
                        let mut err = io::stderr().lock();
                        err.write_all(name)?;
                        writeln!(err, ": {msg}")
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
fn files(a: &Args, mut visit: impl FnMut(&OsStr) -> Result) -> Result {
    let mut failed = false;
    for file in a.files() {
        let result = visit(file);
        if let Err(e) = result {
            failed = true;
            if !e.to_string().is_empty() {
                let mut err = io::stderr().lock();
                err.write_all(file.as_bytes())?;
                writeln!(err, ": {e}")?;
            }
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
