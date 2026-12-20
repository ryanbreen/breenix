//! Output files. Data goes to a scratch file first. `publish` moves it to the
//! target after the last check, so a failure leaves the targets alone.
use bu_diag::FilterOutput;
use bu_sys::{Entry, Status};
use std::{
    collections::HashSet,
    ffi::{OsStr, OsString},
    fs::{self, File, Metadata, Permissions},
    io::{self, BufWriter, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{fchown, MetadataExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicU32, Ordering},
    time::SystemTime,
};

/// Keeps apart the files that this process puts beside its targets.
static SERIAL: AtomicU32 = AtomicU32::new(0);

/// The most links that lead to one target.
const LINKS: usize = 40;

/// The device and inode of a file.
pub type Id = (u64, u64);

enum Kind {
    Stdout(BufWriter<FilterOutput>),
    File {
        scratch: bu_sys::ScratchFile,
        file: BufWriter<File>,
        goal: Goal,
    },
}

pub struct Output {
    kind: Kind,
}

/// What complete output becomes.
struct Goal {
    target: PathBuf,
    root: Option<PathBuf>,
    force: bool,
    /// An existing device or FIFO, which takes a copy of the data.
    device: Option<File>,
}

/// Complete output that still has to reach its target.
pub struct Finished {
    scratch: bu_sys::ScratchFile,
    id: Id,
    goal: Goal,
}

pub struct Destination<'a> {
    pub target: &'a Path,
    pub force: bool,
    /// Files that must not be replaced, also with `force`.
    pub inputs: &'a HashSet<Id>,
    /// Set if the part of the target below this directory comes from a
    /// compressed file.
    pub root: Option<&'a Path>,
}

/// Why there is no output file.
#[derive(Debug)]
pub enum Refusal {
    /// The target is this input.
    Input(Id),
    Io(io::Error),
}

impl From<io::Error> for Refusal {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// A path as the last call names it: relative to an open directory, or whole.
struct Place {
    dir: Option<File>,
    name: PathBuf,
}

/// What a name leads to.
enum Found {
    Nothing,
    Entry(Status),
    /// A link such as /dev/stdout can lead to a pipe that has no name.
    Nameless(File),
}

impl Place {
    /// Directories below `root` are opened one by one without following links,
    /// and stay open, so that a stored path cannot lead out of `root`.
    fn find(root: Option<&Path>, path: &Path, create: bool) -> io::Result<Self> {
        let Some(root) = root else {
            return Ok(Self {
                dir: None,
                name: path.to_owned(),
            });
        };
        let outside = || io::Error::other("path outside the directory");
        let below = path.strip_prefix(root).map_err(|_| outside())?;
        let name = below.file_name().ok_or_else(outside)?;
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
            name: name.into(),
        })
    }

    fn at<'a>(&'a self, name: &'a Path) -> Entry<'a> {
        Entry {
            parent: self.dir.as_ref(),
            name,
        }
    }

    fn entry(&self) -> Entry<'_> {
        self.at(&self.name)
    }

    /// Another name in the directory that holds the target.
    fn beside(&self, name: &OsStr) -> PathBuf {
        self.name.with_file_name(name)
    }

    /// Follow links at the name itself. The place then names the file that
    /// they lead to, or the one that is missing.
    fn follow(&mut self) -> io::Result<Found> {
        let mut link = None;
        for _ in 0..LINKS {
            let status = match self.entry().status() {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    let nameless = link.map(|link: PathBuf| self.at(&link).open_write());
                    return Ok(match nameless {
                        Some(Ok(file)) => Found::Nameless(file),
                        _ => Found::Nothing,
                    });
                }
                other => other?,
            };
            if !status.is_symlink() {
                return Ok(Found::Entry(status));
            }
            let target = self.entry().read_link(4096)?;
            let next = self.beside(OsStr::from_bytes(&target));
            link = Some(std::mem::replace(&mut self.name, next));
        }
        Err(io::Error::other("Too many levels of symbolic links"))
    }

    fn holds(&self, name: &Path, id: Id) -> io::Result<()> {
        let status = self.at(name).status()?;
        if (status.st_dev, status.st_ino) == id {
            Ok(())
        } else {
            Err(io::Error::other("output changed"))
        }
    }

    /// A name that is free now.
    fn spare(&self) -> io::Result<OsString> {
        loop {
            let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
            let name = OsString::from(format!(".lzop-{}-{serial}", std::process::id()));
            match self.at(&self.beside(&name)).status() {
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(name),
                Ok(_) => {}
                Err(e) => return Err(e),
            }
        }
    }
}

impl Destination<'_> {
    pub fn create(&self) -> Result<Output, Refusal> {
        let Self {
            target,
            force,
            inputs,
            root,
        } = *self;
        let mut place = Place::find(root, target, true)?;
        // Without -f, a link is in the way whether or not it leads somewhere.
        if !force && place.entry().status().is_ok() {
            return Err(io::Error::from(io::ErrorKind::AlreadyExists).into());
        }
        let found = place.follow()?;
        let id = match &found {
            Found::Nothing => None,
            Found::Entry(status) => Some((status.st_dev, status.st_ino)),
            Found::Nameless(file) => {
                let meta = file.metadata()?;
                Some((meta.dev(), meta.ino()))
            }
        };
        if let Some(id) = id.filter(|id| inputs.contains(id)) {
            return Err(Refusal::Input(id));
        }
        let device = match found {
            Found::Nothing => None,
            Found::Entry(status) if status.is_file() => None,
            Found::Entry(status) if status.is_dir() => {
                return Err(io::Error::from(io::ErrorKind::IsADirectory).into())
            }
            Found::Entry(_) => Some(place.entry().open_write()?),
            Found::Nameless(file) => Some(file),
        };
        let (scratch, file) = if device.is_some() {
            let temp = Place {
                dir: None,
                name: std::env::temp_dir().join("lzop"),
            };
            bu_sys::ScratchFile::create(temp.beside(&temp.spare()?))?
        } else {
            let name = place.beside(&place.spare()?);
            let shown = match root {
                Some(_) => target.parent().unwrap_or(Path::new("")).join(&name),
                None => name.clone(),
            };
            bu_sys::ScratchFile::create_at(&place.at(&name), shown)?
        };
        Ok(Output {
            kind: Kind::File {
                scratch,
                file: BufWriter::new(file),
                goal: Goal {
                    target: target.to_owned(),
                    root: root.map(Path::to_owned),
                    force,
                    device,
                },
            },
        })
    }
}

/// Remove the input unless another file has taken its name. The result is
/// true if that was the last name, so that a new file can get the same inode.
pub fn remove_input(path: &Path, opened: Id) -> io::Result<bool> {
    let meta = fs::metadata(path)?;
    if (meta.dev(), meta.ino()) != opened {
        return Err(io::Error::other("file changed during conversion"));
    }
    let last = meta.nlink() == 1 && !fs::symlink_metadata(path)?.is_symlink();
    fs::remove_file(path)?;
    Ok(last)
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
            Kind::File { goal, .. } => Some(goal.target.clone()),
        }
    }

    pub fn display(&self) -> Vec<u8> {
        self.target()
            .map_or(b"<stdout>".to_vec(), |t| t.as_os_str().as_bytes().to_vec())
    }

    /// Finish the data and set the metadata of a new file. The data then waits
    /// for `publish`, without an open descriptor unless it is for a device.
    pub fn finish(
        self,
        source: Option<&Metadata>,
        mode: Option<u32>,
        time: Option<SystemTime>,
    ) -> io::Result<Option<Finished>> {
        let (scratch, file, goal) = match self.kind {
            Kind::Stdout(mut out) => return out.flush().map(|()| None),
            Kind::File {
                scratch,
                file,
                goal,
            } => (scratch, file, goal),
        };
        let file = file.into_inner().map_err(io::IntoInnerError::into_error)?;
        let meta = file.metadata()?;
        let finished = Finished {
            scratch,
            id: (meta.dev(), meta.ino()),
            goal,
        };
        if finished.goal.device.is_some() {
            return Ok(Some(finished));
        }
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
        Ok(Some(finished))
    }
}

/// A target that has its new file, and the old one under another name.
struct Change<'a> {
    file: &'a Finished,
    old: Option<OsString>,
}

impl Finished {
    pub fn target(&self) -> &Path {
        &self.goal.target
    }

    /// Leave an existing target alone, in spite of -f.
    pub fn keep_existing(&mut self) {
        self.goal.force = false;
    }

    fn place(&self) -> io::Result<Place> {
        let mut place = Place::find(self.goal.root.as_deref(), self.target(), false)?;
        if self.goal.force {
            place.follow()?;
        }
        Ok(place)
    }

    /// Give the file its name. `undo` sets an existing file aside.
    fn install(&self, undo: bool) -> io::Result<Change<'_>> {
        let place = self.place()?;
        let name = place.beside(self.scratch.path().file_name().unwrap_or_default());
        place.holds(&name, self.id)?;
        let from = place.at(&name);
        let mut change = Change {
            file: self,
            old: None,
        };
        if !self.goal.force {
            // Unlike rename, this fails if the target exists.
            from.link_to(&place.entry())?;
            return Ok(change);
        }
        let exists = match place.entry().status() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Ok(status) if status.is_file() => true,
            Ok(status) if status.is_dir() => return Err(io::ErrorKind::IsADirectory.into()),
            Ok(_) => return Err(io::Error::other("output changed")),
            Err(e) => return Err(e),
        };
        if undo && exists {
            let old = place.spare()?;
            let path = place.beside(&old);
            // A second name keeps the target in place. Some file systems have
            // no second names, so the target moves away for a moment there.
            if place.entry().link_to(&place.at(&path)).is_err() {
                place.entry().rename(&place.at(&path))?;
            }
            change.old = Some(old);
        }
        if let Err(e) = from.rename(&place.entry()) {
            return Err(change.undo().err().unwrap_or(e));
        }
        Ok(change)
    }

    fn copy(&self, device: &File) -> io::Result<()> {
        if !self.goal.force {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        let mut data = File::open(self.scratch.path())?;
        let meta = data.metadata()?;
        if (meta.dev(), meta.ino()) != self.id {
            return Err(io::Error::other("output changed"));
        }
        // A pipe without a reader has to be an error here, so that files with
        // new names can be restored. Standard output is not in use here.
        bu_sys::ignore_sigpipe()?;
        if device.metadata()?.is_file() {
            device.set_len(0)?;
        }
        io::copy(&mut data, &mut &*device).map(|_| ())
    }
}

impl Change<'_> {
    /// Put the old file back, or remove a file that is new.
    fn undo(&self) -> io::Result<()> {
        let place = self.file.place()?;
        let Some(old) = &self.old else {
            return match place.holds(&place.name, self.file.id) {
                Ok(()) => place.entry().remove(false),
                Err(_) => Ok(()),
            };
        };
        let path = place.beside(old);
        place.at(&path).rename(&place.entry()).map_err(|e| {
            let old = old.display();
            io::Error::other(format!("cannot put the old file {old} back: {e}"))
        })?;
        // Rename keeps both names if they still lead to the same file.
        let _ = place.at(&path).remove(false);
        Ok(())
    }

    fn keep(&self) -> io::Result<()> {
        match &self.old {
            Some(old) => {
                let place = self.file.place()?;
                place.at(&place.beside(old)).remove(false)
            }
            None => Ok(()),
        }
    }
}

/// Move the data to its targets, or restore them after a failure. Data
/// cannot be taken back from a device, so devices come last.
pub fn publish(files: &[Finished]) -> Result<(), Vec<(&Path, io::Error)>> {
    let mut changes = Vec::new();
    let mut errors = Vec::new();
    for file in files.iter().filter(|f| f.goal.device.is_none()) {
        match file.install(files.len() > 1) {
            Ok(change) => changes.push(change),
            Err(e) => {
                errors.push((file.target(), e));
                break;
            }
        }
    }
    for file in files {
        if let (true, Some(device)) = (errors.is_empty(), &file.goal.device) {
            errors.extend(file.copy(device).err().map(|e| (file.target(), e)));
        }
    }
    let failed = !errors.is_empty();
    for change in changes.iter().rev() {
        let result = if failed { change.undo() } else { change.keep() };
        errors.extend(result.err().map(|e| (change.file.target(), e)));
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

impl Write for Output {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match &mut self.kind {
            Kind::Stdout(out) => out.write(bytes),
            Kind::File { file, .. } => file.write(bytes),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match &mut self.kind {
            Kind::Stdout(out) => out.flush(),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_input_is_gone_with_its_last_name() {
        let dir = std::env::temp_dir().join(format!("lzop-remove-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let [file, hard, link] = ["file", "hard", "link"].map(|name| dir.join(name));
        fs::write(&file, b"data").unwrap();
        fs::hard_link(&file, &hard).unwrap();
        std::os::unix::fs::symlink(&file, &link).unwrap();
        let meta = fs::metadata(&file).unwrap();
        let id = (meta.dev(), meta.ino());
        assert!(!remove_input(&hard, id).unwrap());
        assert!(!remove_input(&link, id).unwrap());
        assert!(remove_input(&file, id).unwrap());
        fs::remove_dir(dir).unwrap();
    }

    /// A target can change between the last check and its new name.
    #[test]
    fn a_name_that_fails_restores_the_earlier_ones() {
        let dir = std::env::temp_dir().join(format!("lzop-publish-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("old"), b"original").unwrap();
        let finished = ["old", "new", "blocked"].map(|name| {
            let target = dir.join(name);
            let destination = Destination {
                target: &target,
                force: true,
                inputs: &HashSet::new(),
                root: None,
            };
            let mut output = destination.create().unwrap();
            output.write_all(b"restored").unwrap();
            output.finish(None, None, None).unwrap().unwrap()
        });
        fs::create_dir(dir.join("blocked")).unwrap();
        let errors = publish(&finished).unwrap_err();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].0, dir.join("blocked"));
        drop(finished);
        assert_eq!(fs::read(dir.join("old")).unwrap(), b"original");
        // No new file and no scratch file stays.
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        fs::remove_dir_all(dir).unwrap();
    }
}
