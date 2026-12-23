//! Split archives, APPNOTE §8. The volumes NAME.z01, NAME.z02, and so on up to
//! NAME.zip hold one run of bytes. A record names the volume that it starts in
//! and its offset there, and no header crosses from one volume to the next.
use super::*;
use std::io::SeekFrom;

/// §8.5.3: the first volume of a split archive starts with this marker.
pub(super) const MARKER: &[u8; 4] = b"PK\x07\x08";

fn volume(archive: &Path, number: usize) -> PathBuf {
    archive.with_extension(format!("z{number:02}"))
}

/// An archive read as one run of bytes, whatever the number of its volumes.
pub(super) struct Source {
    files: Vec<(u64, File)>,
    len: u64,
    at: u64,
}
impl Source {
    fn join(files: Vec<File>) -> Result<Self> {
        let mut len = 0;
        let files = files
            .into_iter()
            .map(|f| {
                let start = len;
                len += f.metadata()?.len();
                Ok((start, f))
            })
            .collect::<Result<_>>()?;
        Ok(Self { files, len, at: 0 })
    }
    pub fn new(file: File) -> Result<Self> {
        Self::join(vec![file])
    }
    /// Open an archive and any volumes in front of it. The error names the
    /// file that couldn't be opened.
    pub fn open(archive: &Path) -> std::result::Result<Self, (PathBuf, io::Error)> {
        let open = |p: PathBuf| File::open(&p).map_err(|e| (p, e));
        let mut last = open(archive.to_owned())?;
        let count = Self::volumes(&mut last).map_err(|e| (archive.to_owned(), e))?;
        let mut files = (1..=count)
            .map(|n| open(volume(archive, n)))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        files.push(last);
        Self::join(files).map_err(|e| (archive.to_owned(), e))
    }
    /// Open an archive whose end record is lost, with the volumes found in
    /// front of it. The name is that of the first one missing.
    pub fn gather(archive: &Path) -> Result<(Self, PathBuf)> {
        let mut files = Vec::new();
        loop {
            let name = volume(archive, files.len() + 1);
            match File::open(&name) {
                Ok(file) => files.push(file),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    files.push(File::open(archive)?);
                    return Ok((Self::join(files)?, name));
                }
                Err(e) => return Err(e),
            }
        }
    }
    /// The number of volumes in front of this one, from its end record.
    fn volumes(file: &mut File) -> Result<usize> {
        let len = file.seek(SeekFrom::End(0))?;
        let size = len.min(22 + u64::from(u16::MAX));
        file.seek(SeekFrom::Start(len - size))?;
        let mut tail = Vec::new();
        file.take(size).read_to_end(&mut tail)?;
        let end = tail.windows(22).rposition(|w| w.starts_with(b"PK\x05\x06"));
        // §4.4.19: 0xffff leaves the number to the ZIP64 record.
        Ok(end
            .map(|i| u16::from_le_bytes([tail[i + 4], tail[i + 5]]))
            .filter(|&n| n != u16::MAX)
            .map_or(0, usize::from))
    }
    pub fn starts(&self) -> Vec<u64> {
        self.files.iter().map(|f| f.0).collect()
    }
    pub fn len(&self) -> u64 {
        self.len
    }
    /// The size of the volumes of a split archive.
    pub fn volume_size(&self) -> Option<u64> {
        self.files.get(1).map(|f| f.0)
    }
    pub fn metadata(&self) -> Result<fs::Metadata> {
        self.files[self.files.len() - 1].1.metadata()
    }
    /// Whether a file is one of the volumes.
    pub fn holds(&self, other: &fs::Metadata) -> bool {
        self.files.iter().any(|(_, f)| {
            f.metadata()
                .is_ok_and(|m| (m.dev(), m.ino()) == (other.dev(), other.ino()))
        })
    }
    pub fn is(&self, other: &fs::Metadata) -> bool {
        self.metadata()
            .is_ok_and(|m| (m.dev(), m.ino()) == (other.dev(), other.ino()))
    }
}
impl Read for Source {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        if self.at >= self.len {
            return Ok(0);
        }
        // An empty volume starts where the next one does.
        let index = self.files.partition_point(|f| f.0 <= self.at) - 1;
        let end = self.files.get(index + 1).map_or(self.len, |f| f.0);
        let (start, file) = &mut self.files[index];
        file.seek(SeekFrom::Start(self.at - *start))?;
        let room = buf
            .len()
            .min((end - self.at).min(usize::MAX as u64) as usize);
        let n = file.read(&mut buf[..room])?;
        self.at += n as u64;
        Ok(n)
    }
}
impl Seek for Source {
    fn seek(&mut self, to: SeekFrom) -> Result<u64> {
        let to = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(n) => self.len.checked_add_signed(n),
            SeekFrom::Current(n) => self.at.checked_add_signed(n),
        };
        self.at = to.ok_or_else(|| bad("invalid seek"))?;
        Ok(self.at)
    }
}

/// The volumes of a new archive. They keep temporary names until `keep`.
pub(super) struct Volumes {
    size: u64,
    temp: PathBuf,
    guards: Vec<bu_sys::ScratchFile>,
    out: File,
    used: u64,
    /// The volumes filled since the last call to `closed`.
    pub filled: Vec<usize>,
}
impl Volumes {
    pub fn create(temp: &Path, size: u64) -> Result<Self> {
        let (guard, mut out) = bu_sys::ScratchFile::create_with_mode(volume(temp, 1), 0o666)?;
        out.write_all(MARKER)?;
        Ok(Self {
            size,
            temp: temp.to_owned(),
            guards: vec![guard],
            out,
            used: MARKER.len() as u64,
            filled: Vec::new(),
        })
    }
    /// The current volume, counted from 0, and the offset in it.
    pub fn place(&self) -> (u16, u64) {
        ((self.guards.len() - 1) as u16, self.used)
    }
    fn next(&mut self) -> Result<()> {
        let count = self.guards.len();
        if count >= usize::from(u16::MAX) - 1 {
            return Err(bad("too many volumes; choose a larger size"));
        }
        let name = volume(&self.temp, count + 1);
        let (guard, out) = bu_sys::ScratchFile::create_with_mode(name, 0o666)?;
        self.guards.push(guard);
        self.out = out;
        self.used = 0;
        self.filled.push(count);
        Ok(())
    }
    /// Start a new volume unless `len` more bytes fit in this one.
    pub fn reserve(&mut self, len: u64) -> Result<()> {
        if len > self.size {
            return Err(bad("volume size too small"));
        }
        if len > self.size - self.used {
            self.next()?;
        }
        Ok(())
    }
    pub fn source(&self) -> Result<Source> {
        Source::join(
            self.guards
                .iter()
                .map(|g| File::open(g.path()))
                .collect::<Result<_>>()?,
        )
    }
    /// The final names, with the one that ends the archive last.
    pub fn names(&self, archive: &Path) -> Vec<PathBuf> {
        let mut names: Vec<_> = (1..self.guards.len()).map(|n| volume(archive, n)).collect();
        names.push(archive.to_owned());
        names
    }
    /// Name the last volume so that a command given its path finds the others
    /// beside it, as it will find those of the archive.
    pub fn stage(&mut self, archive: &Path) -> Result<PathBuf> {
        let name = self
            .temp
            .with_extension(archive.extension().unwrap_or_default());
        let (guard, _) = bu_sys::ScratchFile::create(name.clone())?;
        let last = self.guards.len() - 1;
        fs::rename(self.guards[last].path(), &name)?;
        self.guards[last] = guard;
        Ok(name)
    }
    /// Give every volume its final name.
    pub fn keep(self, archive: &Path, mtime: Option<std::time::SystemTime>) -> Result<()> {
        if let Some(t) = mtime {
            self.out.set_modified(t)?;
        }
        for guard in &self.guards {
            File::open(guard.path())?.sync_all()?;
        }
        let names = self.names(archive);
        place(self.guards.into_iter().zip(names).collect())
    }
}

/// Put a set of files in place, or leave everything as it was. Files that had
/// the names wait under others until the whole set is there. Two names can lead
/// to one file, as .Z01 and .z01 do on some file systems, and then it stops.
pub(super) fn place(files: Vec<(bu_sys::ScratchFile, PathBuf)>) -> Result<()> {
    let id = |m: &fs::Metadata| (m.dev(), m.ino());
    let (mut saved, mut placed) = (Vec::new(), Vec::new());
    let mut result = Ok(());
    for (i, (guard, name)) in files.into_iter().enumerate() {
        let old = name.with_file_name(format!(".zip-{}-old{i}", std::process::id()));
        let moved = match (fs::symlink_metadata(&name), fs::symlink_metadata(&old)) {
            (Err(e), _) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            (Err(e), _) => Err(e),
            (Ok(m), _) if placed.contains(&id(&m)) => Err(bad("two volumes have this name")),
            (Ok(_), Ok(_)) => Err(bad("reserved temporary path")),
            (Ok(_), Err(_)) => fs::rename(&name, &old).map(|()| Some(old)),
        };
        result = moved.and_then(|old| {
            let made = super::update::install(guard, &name)
                .and_then(|()| Ok(placed.push(id(&fs::symlink_metadata(&name)?))));
            if made.is_ok() || old.is_some() {
                saved.push((name, old));
            }
            made
        });
        if result.is_err() {
            break;
        }
    }
    let good = result.is_ok();
    for (name, old) in saved.into_iter().rev() {
        let settled = match old {
            Some(old) if good => fs::remove_file(old),
            Some(old) => fs::rename(old, name),
            None if good => Ok(()),
            None => fs::remove_file(name),
        };
        result = result.and(settled);
    }
    result
}
impl Write for Volumes {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        if self.used == self.size {
            self.next()?;
        }
        let room = (self.size - self.used).min(buf.len() as u64) as usize;
        let n = self.out.write(&buf[..room])?;
        self.used += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> Result<()> {
        self.out.flush()
    }
}

/// The name of a closed volume, for -sv.
pub(super) fn name(archive: &Path, number: usize) -> Vec<u8> {
    volume(archive, number).into_os_string().into_vec()
}
