use crate::{
    script::{Action, Program},
    Config,
};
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

pub struct Input<'a> {
    files: std::slice::Iter<'a, String>,
    current: Option<Box<dyn BufRead>>,
    source: &'a str,
    pub name: &'a str,
    pub line: usize,
    pub failed: bool,
    config: &'a Config,
}
impl<'a> Input<'a> {
    pub fn new(files: &'a [String], config: &'a Config) -> Self {
        Self {
            files: files.iter(),
            current: None,
            source: "",
            name: "",
            line: 0,
            failed: false,
            config,
        }
    }
    fn open(&self, path: &str) -> io::Result<Box<dyn BufRead>> {
        let stdin = self.config.edit.is_none() && matches!(path, "-" | "/dev/stdin");
        if self.config.unbuffered {
            let file = if stdin {
                File::from(io::stdin().as_fd().try_clone_to_owned()?)
            } else {
                File::open(path)?
            };
            return Ok(Box::new(BufReader::with_capacity(1, file)));
        }
        if self.config.edit.is_some() {
            return Ok(Box::new(BufReader::new(File::open(path)?)));
        }
        bu_io::input(if stdin { "-" } else { path }.as_ref())
    }
    // Only '$' needs lookahead. Do not advance the visible filename or
    // line number until a record is actually consumed.
    pub fn last(&mut self) -> io::Result<bool> {
        loop {
            if let Some(input) = &mut self.current {
                if !input.fill_buf()?.is_empty() {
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
                    bu_diag::Diagnostics("sed").error(
                        format_args!("can't read {path}: {}", bu_diag::file_error(&e)),
                        2,
                    );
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
        let text = String::from_utf8(bytes)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid UTF-8 input"))?;
        Ok(Some(Record { text, terminated }))
    }
}
#[derive(Clone)]
pub struct Record {
    pub text: String,
    pub terminated: bool,
}
impl Record {
    pub fn new(text: String) -> Self {
        Self {
            text,
            terminated: true,
        }
    }
    pub fn append(&mut self, other: &Self, sep: u8) {
        self.text.push(char::from(sep));
        self.text.push_str(&other.text);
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
        self.begin()?;
        let part = first
            .then(|| r.text.split_once(char::from(self.sep)))
            .flatten();
        self.dest
            .write_all(part.map_or(r.text.as_str(), |p| p.0).as_bytes())?;
        if part.is_some() || r.terminated {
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
    writers: HashMap<String, Output<Box<dyn Write>>>,
    readers: HashMap<usize, Box<dyn BufRead>>,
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
                let file: Box<dyn Write> = match path.as_str() {
                    "/dev/stdout" => Box::new(bu_sys::Stdout),
                    "/dev/stderr" => Box::new(io::stderr()),
                    _ => Box::new(File::create(path)?),
                };
                side.writers.insert(path.clone(), Output::new(file, config));
            }
        }
        Ok(side)
    }
    pub fn reset(&mut self) {
        self.readers.clear()
    }
    pub fn write(&mut self, name: &str, r: &Record, first: bool) -> io::Result<()> {
        self.writers.get_mut(name).unwrap().print(r, first)
    }
    pub fn queue(&mut self, name: &str, one: Option<usize>, sep: u8, data: &mut Vec<u8>) {
        let open = || bu_io::input(if name == "/dev/stdin" { "-" } else { name }.as_ref());
        if let Some(index) = one {
            if let std::collections::hash_map::Entry::Vacant(slot) = self.readers.entry(index) {
                let Ok(reader) = open() else { return };
                slot.insert(reader);
            }
            let _ = self.readers.get_mut(&index).unwrap().read_until(sep, data);
        } else if let Ok(mut reader) = open() {
            let _ = io::copy(&mut reader, data);
        }
    }
}

pub fn target(name: &str, follow: bool) -> io::Result<PathBuf> {
    let mut path = PathBuf::from(name);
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
    suffix: &str,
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
    let backup = if suffix.is_empty() || suffix == "*" {
        None
    } else {
        let name = path.to_string_lossy();
        let backup = if suffix.contains('*') {
            suffix.replace('*', &name)
        } else {
            format!("{name}{suffix}")
        };
        fs::rename(path, &backup)?;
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
