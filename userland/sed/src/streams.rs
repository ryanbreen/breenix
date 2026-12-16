use crate::{
    script::{Action, Program},
    Config,
};
use bu_bytes::ByteString;
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, BufRead, BufReader, Write},
    os::{
        fd::AsFd,
        unix::fs::{fchown, MetadataExt},
    },
    path::{Path, PathBuf},
};
use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

#[derive(Debug)]
pub struct FileFailure(pub Vec<u8>);
impl std::fmt::Display for FileFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("file error")
    }
}
impl std::error::Error for FileFailure {}
fn failure(action: &[u8], path: &[u8], error: io::Error) -> io::Error {
    io::Error::other(FileFailure(
        [action, path, b": ", bu_diag::file_error(&error).as_bytes()].concat(),
    ))
}

pub struct Input<'a> {
    files: std::slice::Iter<'a, ByteString>,
    current: Option<BufReader<File>>,
    source: &'a [u8],
    pub name: &'a [u8],
    pub line: usize,
    pub failed: bool,
    config: &'a Config,
}
impl<'a> Input<'a> {
    pub fn new(files: &'a [ByteString], config: &'a Config) -> Self {
        Self {
            files: files.iter(),
            current: None,
            source: b"",
            name: b"",
            line: 0,
            failed: false,
            config,
        }
    }
    fn open(&self, path: &ByteString) -> io::Result<BufReader<File>> {
        let stdin = self.config.edit.is_none() && matches!(path.as_slice(), b"-" | b"/dev/stdin");
        let file = if stdin {
            File::from(io::stdin().as_fd().try_clone_to_owned()?)
        } else {
            File::open(path)?
        };
        Ok(if self.config.unbuffered {
            BufReader::with_capacity(1, file)
        } else {
            BufReader::new(file)
        })
    }

    // A caller may keep reading a redirected regular file after q or Q.
    // Synchronize the duplicated descriptor without seeking on pipes.
    pub fn finish(&mut self) -> io::Result<()> {
        use std::io::{Seek, SeekFrom};
        if self.config.edit.is_none() && matches!(self.source, b"-" | b"/dev/stdin") {
            if let Some(reader) = self.current.as_mut() {
                let unread = reader.buffer().len();
                if unread != 0 && reader.get_ref().metadata()?.is_file() {
                    reader.get_mut().seek(SeekFrom::Current(-(unread as i64)))?;
                }
            }
        }
        Ok(())
    }
    // Only '$' needs lookahead. Do not advance the visible filename or
    // line number until a record is actually consumed.
    pub fn last(&mut self) -> io::Result<bool> {
        loop {
            if let Some(input) = &mut self.current {
                if !input
                    .fill_buf()
                    .map_err(|e| failure(b"read error on ", self.source, e))?
                    .is_empty()
                {
                    return Ok(false);
                }
                self.current = None;
            }
            let Some(path) = self.files.next() else {
                return Ok(true);
            };
            match self.open(path) {
                Ok(file) => {
                    self.current = Some(file);
                    self.source = path;
                }
                Err(e) => {
                    crate::file_error(b"can't read ", path, &e)?;
                    self.failed = true;
                }
            }
        }
    }
    pub fn read(&mut self) -> io::Result<Option<Record>> {
        if self.last()? {
            return Ok(None);
        }
        let mut bytes = vec![];
        self.current
            .as_mut()
            .unwrap()
            .read_until(self.config.sep, &mut bytes)?;
        self.name = self.source;
        self.line += 1;
        let terminated = bytes.last() == Some(&self.config.sep);
        if terminated {
            bytes.pop();
        }
        let text = ByteString(bytes);
        Ok(Some(Record { text, terminated }))
    }
}
#[derive(Clone)]
pub struct Record {
    pub text: ByteString,
    pub terminated: bool,
}
impl Record {
    pub fn new(text: ByteString) -> Self {
        Self {
            text,
            terminated: true,
        }
    }
    pub fn append(&mut self, other: &Self, sep: u8) {
        self.text.push(sep);
        self.text.extend_from_slice(&other.text);
        self.terminated = other.terminated;
    }
}
pub struct Output<W> {
    pub dest: W,
    pending: bool,
    sep: u8,
    immediate: bool,
}
impl<W: Write> Output<W> {
    pub fn new(dest: W, c: &Config) -> Self {
        Self {
            dest,
            pending: false,
            sep: c.sep,
            immediate: c.unbuffered,
        }
    }
    pub fn stdout(dest: W, c: &Config) -> Self {
        let mut out = Self::new(dest, c);
        out.immediate |= bu_sys::isatty_fd(1);
        out
    }
    fn begin(&mut self) -> io::Result<()> {
        if self.pending {
            self.dest.write_all(&[self.sep])?;
            self.pending = false
        }
        Ok(())
    }
    pub fn raw(&mut self, data: &[u8]) -> io::Result<()> {
        self.begin()?;
        self.dest.write_all(data)?;
        if self.immediate {
            self.dest.flush()?
        }
        Ok(())
    }
    pub fn print(&mut self, r: &Record, first: bool) -> io::Result<()> {
        self.print_slice(&r.text, r.terminated, first)
    }
    pub fn print_slice(&mut self, text: &[u8], terminated: bool, first: bool) -> io::Result<()> {
        self.begin()?;
        let part = first
            .then(|| text.iter().position(|&b| b == self.sep))
            .flatten();
        self.dest.write_all(&text[..part.unwrap_or(text.len())])?;
        if part.is_some() || terminated {
            self.dest.write_all(&[self.sep])?
        } else {
            self.pending = true
        }
        if self.immediate {
            self.dest.flush()?
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct SideFiles {
    writers: HashMap<ByteString, Output<Box<dyn Write>>>,
    readers: HashMap<ByteString, Box<dyn BufRead>>,
}
impl SideFiles {
    pub fn prepare(program: &Program, config: &Config) -> io::Result<Self> {
        let mut side = Self::default();
        for cmd in &program.code {
            let name = match &cmd.action {
                Action::Replace(s) => s.write.as_ref(),
                Action::Text('w' | 'W', path) => Some(path),
                _ => None,
            };
            if let Some(path) = name {
                if side.writers.contains_key(path) {
                    continue;
                }
                let file: Box<dyn Write> = match path.as_slice() {
                    b"/dev/stdout" => Box::new(bu_sys::Stdout),
                    b"/dev/stderr" => Box::new(io::stderr()),
                    _ => Box::new(
                        File::create(path)
                            .map_err(|e| failure(b"couldn\x27t open file ", path, e))?,
                    ),
                };
                side.writers.insert(path.clone(), Output::new(file, config));
            }
        }
        Ok(side)
    }
    pub fn reset(&mut self) {
        self.readers.clear()
    }
    pub fn write(&mut self, name: &ByteString, r: &Record, first: bool) -> io::Result<()> {
        self.writers.get_mut(name).unwrap().print(r, first)
    }
    pub fn queue_line(&mut self, name: &ByteString, sep: u8, data: &mut Vec<u8>) -> io::Result<()> {
        if !self.readers.contains_key(name) {
            let Ok(reader) = side_input(name) else {
                return Ok(());
            };
            self.readers.insert(name.clone(), reader);
        }
        self.readers
            .get_mut(name)
            .unwrap()
            .read_until(sep, data)
            .map_err(|e| failure(b"read error on ", name, e))?;
        Ok(())
    }
}

fn side_input(name: &ByteString) -> io::Result<Box<dyn BufRead>> {
    bu_io::input(if name.as_slice() == b"/dev/stdin" {
        OsStr::new("-")
    } else {
        name.as_os_str()
    })
}

// An r command schedules a file at the current end of the text queue.
// Open it only at flush time so that Q can discard it without reading.
#[derive(Default)]
pub struct AppendQueue<'a> {
    pub text: Vec<u8>,
    pub files: Vec<(usize, &'a ByteString)>,
    pub empty: bool,
}
impl AppendQueue<'_> {
    pub fn flush(&mut self, out: &mut Output<impl Write>) -> io::Result<()> {
        let mut pos = 0;
        for (end, path) in self.files.drain(..) {
            if end > pos {
                out.raw(&self.text[pos..end])?;
            }
            pos = end;
            if let Ok(mut reader) = side_input(path) {
                out.begin()?;
                out.dest.flush()?;
                io::copy(&mut reader, &mut out.dest)
                    .map_err(|e| failure(b"read error on ", path, e))?;
            }
        }
        if self.empty || pos < self.text.len() {
            out.raw(&self.text[pos..])?;
        }
        self.text.clear();
        self.empty = false;
        Ok(())
    }
}

pub fn target(name: &ByteString, follow: bool) -> io::Result<PathBuf> {
    let mut path = PathBuf::from(name.as_os_str());
    if follow {
        let mut seen = std::collections::HashSet::new();
        while fs::symlink_metadata(&path)?.is_symlink() {
            if !seen.insert(path.clone()) {
                return Err(io::Error::other("Too many levels of symbolic links"));
            }
            let next = fs::read_link(&path)?;
            path = path.with_file_name(next);
        }
    }
    Ok(path)
}

pub fn edit(
    path: &Path,
    suffix: &[u8],
    index: usize,
    run: impl FnOnce(&mut io::BufWriter<File>) -> io::Result<()>,
) -> io::Result<()> {
    let metadata = fs::metadata(path)?;
    if !metadata.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    let (guard, file) = bu_sys::ScratchFile::create(
        path.with_file_name(format!(".sed-{}-{index}", std::process::id())),
    )?;
    bu_io::buffered(file, |out| {
        run(out)?;
        out.flush()?;
        let file = out.get_ref();
        let staged = file.metadata()?;
        if (staged.uid(), staged.gid()) != (metadata.uid(), metadata.gid()) {
            // Changing ownership can clear the set-ID bits. Restore mode last.
            fchown(file, Some(metadata.uid()), Some(metadata.gid()))?;
        }
        file.set_permissions(metadata.permissions())
    })?;
    let backup = if suffix.is_empty() || suffix == b"*" {
        None
    } else {
        let name = path.as_os_str().as_bytes();
        let bytes = if suffix.contains(&b'*') {
            suffix.split(|&b| b == b'*').collect::<Vec<_>>().join(name)
        } else {
            [name, suffix].concat()
        };
        let backup = PathBuf::from(OsStr::from_bytes(&bytes));
        fs::rename(path, &backup)
            .map_err(|e| failure(b"cannot rename ", backup.as_os_str().as_bytes(), e))?;
        Some(backup)
    };
    if let Err(e) = fs::rename(guard.path(), path) {
        if let Some(backup) = backup {
            fs::rename(backup, path)?
        }
        return Err(e);
    }
    Ok(())
}
