//! Output files. Data goes to a scratch file that takes the place of the
//! target only after the last check, so a failure leaves the target alone.
use bu_diag::FilterOutput;
use bu_sys::Entry;
use std::{
    fs::{self, File, Metadata, OpenOptions, Permissions},
    io::{self, BufWriter, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{fchown, MetadataExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicU32, Ordering},
    time::SystemTime,
};

/// Keeps apart the scratch files of members that wait for the same input.
static SCRATCH: AtomicU32 = AtomicU32::new(0);

enum Kind {
    Stdout(BufWriter<FilterOutput>),
    /// An existing device or FIFO, which takes the data directly.
    Device(File, PathBuf),
    File {
        scratch: bu_sys::ScratchFile,
        file: BufWriter<File>,
        target: PathBuf,
        root: Option<PathBuf>,
        force: bool,
    },
}

pub struct Output {
    kind: Kind,
}

/// Complete output that still has to get its name.
pub struct Finished {
    scratch: bu_sys::ScratchFile,
    id: (u64, u64),
    target: PathBuf,
    root: Option<PathBuf>,
    force: bool,
}

pub struct Destination<'a> {
    pub target: &'a Path,
    pub force: bool,
    /// Set if the part of the target below this directory comes from a
    /// compressed file.
    pub root: Option<&'a Path>,
}

/// A path as the last call names it: relative to an open directory, or whole.
struct Place<'a> {
    dir: Option<File>,
    name: &'a Path,
}

impl<'a> Place<'a> {
    /// Directories below `root` are opened one by one without following links,
    /// and stay open, so that a stored path cannot lead out of `root`.
    fn find(root: Option<&Path>, path: &'a Path, create: bool) -> io::Result<Self> {
        let Some(root) = root else {
            return Ok(Self {
                dir: None,
                name: path,
            });
        };
        let outside = || io::Error::other("path outside the directory");
        let below = path.strip_prefix(root).map_err(|_| outside())?;
        let name = Path::new(below.file_name().ok_or_else(outside)?);
        let start = if root.as_os_str().is_empty() {
            Path::new(".")
        } else {
            root
        };
        let mut dir = Entry {
            parent: None,
            name: start,
        }
        .pin_directory()?;
        for part in below.parent().into_iter().flat_map(Path::components) {
            let entry = Entry {
                parent: Some(&dir),
                name: part.as_ref(),
            };
            let next = match entry.pin_directory_nofollow() {
                Err(e) if create && e.kind() == io::ErrorKind::NotFound => {
                    entry.create_directory(0o777)?;
                    entry.pin_directory_nofollow()
                }
                other => other,
            }?;
            dir = next;
        }
        Ok(Self {
            dir: Some(dir),
            name,
        })
    }

    fn entry(&self) -> Entry<'_> {
        Entry {
            parent: self.dir.as_ref(),
            name: self.name,
        }
    }

    /// Another name in the same directory.
    fn beside<'b>(&'b self, path: &'b Path) -> Entry<'b> {
        let name = match &self.dir {
            Some(_) => path.file_name().map_or(path, Path::new),
            None => path,
        };
        Entry {
            parent: self.dir.as_ref(),
            name,
        }
    }

    fn holds(&self, scratch: &Path, id: (u64, u64)) -> io::Result<()> {
        let status = self.beside(scratch).status()?;
        if (status.st_dev, status.st_ino) == id {
            Ok(())
        } else {
            Err(io::Error::other("output changed"))
        }
    }
}

impl Destination<'_> {
    pub fn create(&self) -> io::Result<Output> {
        let Self {
            target,
            force,
            root,
        } = *self;
        let place = Place::find(root, target, true)?;
        match place.entry().status() {
            Ok(_) if !force => return Err(io::ErrorKind::AlreadyExists.into()),
            Ok(status) if status.is_dir() => return Err(io::ErrorKind::IsADirectory.into()),
            _ => {}
        }
        // Follow links here. /dev/stdout is often a link to a device or pipe.
        // A stored name does not choose a device, and replaces one.
        if let (None, Ok(meta)) = (root, fs::metadata(target)) {
            if meta.is_dir() {
                return Err(io::ErrorKind::IsADirectory.into());
            }
            if !meta.is_file() {
                let file = OpenOptions::new().write(true).open(target)?;
                return Ok(Output {
                    kind: Kind::Device(file, target.to_owned()),
                });
            }
        }
        let serial = SCRATCH.fetch_add(1, Ordering::Relaxed);
        let mut temp = target.with_file_name(format!(".lzop-{}-{serial}", std::process::id()));
        if temp == target {
            temp.set_extension("tmp");
        }
        let (scratch, file) = bu_sys::ScratchFile::create(temp)?;
        // The scratch file was made by its path, so look for it in the directory.
        let meta = file.metadata()?;
        place.holds(scratch.path(), (meta.dev(), meta.ino()))?;
        Ok(Output {
            kind: Kind::File {
                scratch,
                file: BufWriter::new(file),
                target: target.to_owned(),
                root: root.map(Path::to_owned),
                force,
            },
        })
    }
}

/// Remove the input unless another file has taken its name.
pub fn remove_input(path: &Path, opened: (u64, u64)) -> io::Result<()> {
    let meta = fs::metadata(path)?;
    if (meta.dev(), meta.ino()) != opened {
        return Err(io::Error::other("file changed during conversion"));
    }
    fs::remove_file(path)
}

impl Output {
    pub fn stdout() -> Self {
        Self {
            kind: Kind::Stdout(BufWriter::new(FilterOutput)),
        }
    }

    pub fn is_stdout(&self) -> bool {
        matches!(self.kind, Kind::Stdout(_))
    }

    pub fn target(&self) -> Option<PathBuf> {
        match &self.kind {
            Kind::Stdout(_) => None,
            Kind::Device(_, target) | Kind::File { target, .. } => Some(target.clone()),
        }
    }

    pub fn display(&self) -> Vec<u8> {
        self.target()
            .map_or(b"<stdout>".to_vec(), |t| t.as_os_str().as_bytes().to_vec())
    }

    /// Finish the data and set the metadata. A file then waits for its name,
    /// without an open descriptor.
    pub fn finish(
        self,
        source: Option<&Metadata>,
        mode: Option<u32>,
        time: Option<SystemTime>,
    ) -> io::Result<Option<Finished>> {
        let (scratch, file, target, root, force) = match self.kind {
            Kind::Stdout(mut out) => return out.flush().map(|()| None),
            Kind::Device(..) => return Ok(None),
            Kind::File {
                scratch,
                file,
                target,
                root,
                force,
            } => (scratch, file, target, root, force),
        };
        let file = file.into_inner().map_err(io::IntoInnerError::into_error)?;
        if let Some(source) = source {
            // Another user's input may be readable, but its owner not ours to set.
            let _ = fchown(&file, Some(source.uid()), Some(source.gid()));
        }
        // After fchown, which can clear bits. A header is untrusted input, so
        // set-ID bits are dropped.
        let mode = match mode {
            Some(mode) => mode & 0o777,
            None => {
                let mask = bu_sys::replace_umask(0);
                bu_sys::replace_umask(mask);
                0o666 & !mask
            }
        };
        file.set_permissions(Permissions::from_mode(mode))?;
        if let Some(time) = time {
            // A stored time can be more than the file system holds. Keep the data.
            let _ = file.set_modified(time);
        }
        file.sync_all()?;
        let meta = file.metadata()?;
        Ok(Some(Finished {
            scratch,
            id: (meta.dev(), meta.ino()),
            target,
            root,
            force,
        }))
    }
}

impl Finished {
    pub fn target(&self) -> &Path {
        &self.target
    }

    /// Give the file its name.
    pub fn publish(&self) -> io::Result<()> {
        let place = Place::find(self.root.as_deref(), &self.target, false)?;
        place.holds(self.scratch.path(), self.id)?;
        let from = place.beside(self.scratch.path());
        if self.force {
            from.rename(&place.entry())
        } else {
            // Unlike rename, this fails if the target has appeared meanwhile.
            from.link_to(&place.entry())
        }
    }
}

impl Write for Output {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match &mut self.kind {
            Kind::Stdout(out) => out.write(bytes),
            Kind::Device(file, _) => file.write(bytes),
            Kind::File { file, .. } => file.write(bytes),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match &mut self.kind {
            Kind::Stdout(out) => out.flush(),
            Kind::Device(file, _) => file.flush(),
            Kind::File { file, .. } => file.flush(),
        }
    }
}

/// Keeps a write error apart from the read errors of the same conversion.
pub struct Tracked<'a, W> {
    pub inner: &'a mut W,
    pub failed: &'a mut Option<io::Error>,
}

impl<W: Write> Write for Tracked<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.inner.write(bytes).map_err(|e| {
            let copy = io::Error::from(e.kind());
            *self.failed = Some(e);
            copy
        })
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}
