//! GNU ar(1) command mode for the PATH command and the toolchain's bar.
//! The native spelling of a name stays in bytes, including in diagnostics.
#![forbid(unsafe_code)]
mod archive;
pub use archive::{Archive, Header, Input};
mod edit;
mod elf;
mod format;
mod options;
mod show;

pub(crate) use format::Member;
use format::Source;
use options::Options;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, IsTerminal, Seek, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::process::{self, ExitCode};
use std::sync::atomic::{AtomicUsize, Ordering};

pub(crate) struct Error(pub(crate) Vec<u8>);
type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub(crate) fn at(name: &[u8], message: &str) -> Self {
        Self([name, b": ", message.as_bytes()].concat())
    }
    fn file(path: &Path, e: io::Error) -> Self {
        let msg = e.to_string();
        Self::at(
            path.as_os_str().as_bytes(),
            msg.split(" (os error ").next().unwrap_or(&msg),
        )
    }
    fn context(self, path: &Path) -> Self {
        Self([path.as_os_str().as_bytes(), b": ", &self.0].concat())
    }
}
impl From<&str> for Error {
    fn from(s: &str) -> Self {
        Self(s.as_bytes().to_vec())
    }
}
impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self(e.to_string().into_bytes())
    }
}
impl From<std::collections::TryReserveError> for Error {
    fn from(_: std::collections::TryReserveError) -> Self {
        "not enough memory for archive tables".into()
    }
}
fn line(s: &[u8]) -> io::Result<()> {
    let mut out = io::stdout().lock();
    out.write_all(s)?;
    out.write_all(b"\n")
}
fn shown(name: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    bu_quote::shown(name, io::stdout().is_terminal())
}
fn warning(s: &[u8]) -> io::Result<()> {
    io::stderr()
        .lock()
        .write_all(&[&b"ar: "[..], s, b"\n"].concat())
}

// Stage the edit before changing its destination. Extraction passes
// no archive metadata and replaces the leaf by rename.
fn publish(
    path: &Path,
    mode: Option<u32>,
    archive: Option<&fs::Metadata>,
    write: impl FnOnce(&mut File) -> Result<()>,
) -> Result<()> {
    static NEXT_TEMP: AtomicUsize = AtomicUsize::new(0);
    let linked = archive.filter(|m| m.nlink() > 1);
    let parent = path.parent().unwrap_or(Path::new(""));
    let sequence = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    let temp = parent.join(format!(".bar-{}-{sequence}", process::id()));
    let mut file = OpenOptions::new()
        .read(linked.is_some())
        .write(true)
        .create_new(true)
        .mode(if mode.is_some() { 0o600 } else { 0o666 })
        .open(&temp)?;
    let result = (|| {
        write(&mut file)?;
        if let Some(original) = linked {
            // Rename would detach this name from the other hard links.
            let mut target = OpenOptions::new().write(true).open(path)?;
            let current = target.metadata()?;
            if (current.dev(), current.ino()) != (original.dev(), original.ino()) {
                return Err("archive changed during update".into());
            }
            file.rewind()?;
            let len = io::copy(&mut file, &mut target)?;
            target.set_len(len)?;
            fs::remove_file(&temp)?;
            return Ok(());
        }
        if let Some(mode) = mode {
            file.set_permissions(Permissions::from_mode(mode & 0o777))?;
        }
        drop(file);
        fs::rename(&temp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

// Only the toolchain knows the E25 output layout. Keep its encoder as
// a callback so both front ends share parsing, selection, and publication.
type Encoder = fn(&Path, &mut Option<File>, &[Member]) -> Result<Vec<u8>>;

impl Options {
    fn key<'a>(&self, name: &'a [u8]) -> &'a [u8] {
        let name = if self.paths {
            name
        } else {
            name.rsplit(|&c| c == b'/').next().unwrap_or(name)
        };
        if self.truncate {
            &name[..name.len().min(format::SHORT)]
        } else {
            name
        }
    }

    fn find(&self, members: &[Member], query: &[u8]) -> Option<usize> {
        members
            .iter()
            .enumerate()
            .filter(|(_, m)| self.key(&m.name) == self.key(query))
            .nth(self.instance.unwrap_or(1) - 1)
            .map(|(i, _)| i)
    }

    fn action(&self, tag: u8, name: &[u8]) -> Result<()> {
        if self.verbose {
            line(&[&[tag][..], b" - ", &shown(name)].concat())?;
        }
        Ok(())
    }

    fn execute(mut self) -> Result<()> {
        let path = &self.archive;
        let mut file = match File::open(path) {
            Ok(file) => Some(file),
            Err(e) if e.kind() == io::ErrorKind::NotFound && matches!(self.op, b'r' | b'q') => {
                if !self.create && self.encoder.is_none() {
                    warning(&[&b"creating "[..], path.as_os_str().as_bytes()].concat())?;
                }
                None
            }
            Err(e) => return Err(Error::file(path, e)),
        };
        let (thin, mut members) = match &mut file {
            Some(f) => format::read(f, path).map_err(|e| e.context(path))?,
            None => (self.thin, Vec::new()),
        };
        if self.thin && !thin {
            return Err("cannot convert a regular archive to a thin one".into());
        }
        self.thin = thin;
        if thin {
            self.encoder = None;
        }
        if self.op == b'x' && thin {
            return Err("`x' cannot be used on thin archives.".into());
        }
        let reading = matches!(self.op, b't' | b'p' | b'x');
        if reading {
            self.show(&mut file, &members)?;
        }
        if reading && self.index != Some(true) || self.op == b'd' && self.inputs.is_empty() {
            return Ok(());
        }
        if !reading {
            self.edit(&mut members)?;
        }
        let original = file.as_ref().map(File::metadata).transpose()?;
        let mode = original.as_ref().map(|m| m.mode());
        let resolved;
        let destination = if path.is_symlink() {
            resolved = path.canonicalize().map_err(|e| Error::file(path, e))?;
            &resolved
        } else {
            path
        };
        publish(destination, mode, original.as_ref(), |out| {
            if let Some(encode) = self.encoder {
                out.write_all(&encode(path, &mut file, &members)?)?;
                return Ok(());
            }
            format::write(
                out,
                &mut file,
                &members,
                thin,
                self.index != Some(false),
                self.actual,
            )
        })
        .map_err(|e| e.context(path))
    }
}

pub fn run(version: &str, args: impl IntoIterator<Item = OsString>) -> ExitCode {
    run_with(version, args, None)
}

pub(crate) fn run_with(
    version: &str,
    args: impl IntoIterator<Item = OsString>,
    encoder: Option<Encoder>,
) -> ExitCode {
    match Options::parse(version, args.into_iter())
        .and_then(|opt| opt.map_or(Ok(()), |o| Options { encoder, ..o }.execute()))
    {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let _ = warning(&e.0);
            ExitCode::FAILURE
        }
    }
}
