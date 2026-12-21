//! Command history: the line editor's list, and its file `~/.bsh_history`.
//!
//! The file holds one entry per line, oldest first, as raw bytes. A backslash
//! is written `\\`, a newline `\n` and a carriage return `\r`, so an entry with
//! a line break stays one line. Each entry is appended under an exclusive
//! flock(2) as it is entered, so sessions sharing the file keep each other's
//! lines. The file keeps the newest [`LIMIT`] entries: past that, a new file
//! with the newest entries is written beside it and renamed into its place.
//!
//! Only an interactive shell opens the file, and only in a home directory the
//! shell's effective user owns. A file that is missing, unreadable, not a
//! regular file, or owned by someone else gives an empty history, and bsh does
//! not write to it. A failed read or write does not stop the shell.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// The most entries kept, in the list and in the file.
pub const LIMIT: usize = 1000;

/// The file's name in the home directory.
pub const FILE_NAME: &str = ".bsh_history";

/// The session's history list, and the file it is saved in, if any.
#[derive(Debug, Default)]
pub struct History {
    entries: Vec<Vec<u8>>,
    file: Option<PathBuf>,
    /// Whether the newest entry is the line that is running now.
    running: bool,
    /// Lines in the file as of this session's last read or write, plus its appends.
    on_file: usize,
}

impl History {
    /// An empty list with no file, as a script session has.
    pub fn new() -> Self {
        Self::default()
    }

    /// The history of an interactive session for the user whose home is `home`.
    /// Loads `home/.bsh_history`, and appends each entry to it afterwards.
    pub fn open(home: &Path) -> Self {
        let mut history = Self::new();
        let euid = bu_sys::user_ids().1;
        let owned_dir = fs::metadata(home).is_ok_and(|m| m.is_dir() && m.uid() == euid);
        if !owned_dir {
            return history;
        }
        let path = home.join(FILE_NAME);
        match fs::symlink_metadata(&path) {
            Ok(meta) if !(meta.is_file() && meta.uid() == euid) => return history,
            Ok(_) => {
                if let Ok(mut file) = open_existing(&path, euid) {
                    let mut data = Vec::new();
                    if file.read_to_end(&mut data).is_ok() {
                        let lines = parse(&data);
                        history.on_file = lines.len();
                        let skip = lines.len().saturating_sub(LIMIT);
                        history.entries = lines.into_iter().skip(skip).collect();
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return history,
        }
        history.file = Some(path);
        history
    }

    /// The entries, oldest first, including a line that is running now.
    pub fn entries(&self) -> &[Vec<u8>] {
        &self.entries
    }

    /// The entries a running line sees, oldest first: the list without that line.
    pub fn earlier(&self) -> &[Vec<u8>] {
        let end = self.entries.len() - usize::from(self.running);
        &self.entries[..end]
    }

    /// Record a line about to run. Empty lines and a repeat of the newest
    /// entry are not recorded. The line stays out of [`History::earlier`]
    /// until [`History::finish`].
    pub fn add(&mut self, line: &[u8]) {
        self.running = false;
        if line.is_empty() || self.entries.last().is_some_and(|last| last == line) {
            return;
        }
        self.entries.push(line.to_vec());
        if self.entries.len() > LIMIT {
            self.entries.remove(0);
        }
        self.running = true;
        if let Some(path) = &self.file {
            // A full disk or a lost permission only stops saving.
            if let Ok(lines) = append(path, line, self.on_file + 1) {
                self.on_file = lines;
            }
        }
    }

    /// The running line has finished.
    pub fn finish(&mut self) {
        self.running = false;
    }

    /// Empty the list and the file.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.running = false;
        if let Some(path) = &self.file {
            if let Ok(file) = open_existing(path, bu_sys::user_ids().1) {
                if lock(&file).is_ok() && file.set_len(0).is_ok() {
                    self.on_file = 0;
                }
            }
        }
    }
}

/// Up and Down through the history while a line is edited.
#[derive(Debug, Default)]
pub struct Browse {
    /// The index of the entry shown; empty while the line being edited is shown.
    shown: Option<usize>,
    /// The line being edited, kept while an entry is shown.
    edited: Vec<u8>,
}

impl Browse {
    /// Up: the next older entry, if there is one.
    pub fn up(&mut self, entries: &[Vec<u8>], line: &[u8]) -> Option<Vec<u8>> {
        let older = match self.shown {
            None => entries.len().checked_sub(1)?,
            Some(shown) => shown.min(entries.len()).checked_sub(1)?,
        };
        if self.shown.is_none() {
            self.edited = line.to_vec();
        }
        self.shown = Some(older);
        Some(entries[older].clone())
    }

    /// Down: the next newer entry, then the line being edited; after that, no change.
    pub fn down(&mut self, entries: &[Vec<u8>]) -> Option<Vec<u8>> {
        let shown = self.shown?;
        if shown + 1 < entries.len() {
            self.shown = Some(shown + 1);
            Some(entries[shown + 1].clone())
        } else {
            self.shown = None;
            Some(std::mem::take(&mut self.edited))
        }
    }
}

/// Write an entry as one line of the file.
pub fn escape(entry: &[u8]) -> Vec<u8> {
    let mut line = Vec::with_capacity(entry.len() + 1);
    for &byte in entry {
        match byte {
            b'\\' => line.extend_from_slice(b"\\\\"),
            b'\n' => line.extend_from_slice(b"\\n"),
            b'\r' => line.extend_from_slice(b"\\r"),
            _ => line.push(byte),
        }
    }
    line.push(b'\n');
    line
}

/// Read the entries of a history file, oldest first. A backslash before any
/// other byte, or at the end of a line, stands for itself.
pub fn parse(data: &[u8]) -> Vec<Vec<u8>> {
    let mut entries = Vec::new();
    for line in data.split(|&b| b == b'\n').filter(|line| !line.is_empty()) {
        let mut entry = Vec::with_capacity(line.len());
        let mut bytes = line.iter().copied();
        while let Some(byte) = bytes.next() {
            if byte != b'\\' {
                entry.push(byte);
                continue;
            }
            match bytes.next() {
                Some(b'\\') => entry.push(b'\\'),
                Some(b'n') => entry.push(b'\n'),
                Some(b'r') => entry.push(b'\r'),
                Some(other) => entry.extend_from_slice(&[b'\\', other]),
                None => entry.push(b'\\'),
            }
        }
        entries.push(entry);
    }
    entries
}

/// Open an existing history file for reading and writing, refusing anything
/// but a regular file the user owns. Opening does not follow a symbolic link
/// swapped in after the caller's check, because the result is compared with
/// the path's own metadata.
fn open_existing(path: &Path, euid: u32) -> io::Result<File> {
    let before = fs::symlink_metadata(path)?;
    let file = OpenOptions::new().read(true).write(true).open(path)?;
    let meta = file.metadata()?;
    if !before.is_file() || meta.dev() != before.dev() || meta.ino() != before.ino() || meta.uid() != euid {
        return Err(io::Error::other("history file is not the user's regular file"));
    }
    Ok(file)
}

/// Append one entry, creating the file with mode 0600, and trim the file to
/// the newest [`LIMIT`] entries when `lines` (the lines it now holds, as far
/// as this session knows) exceeds that. Returns the lines it then holds.
fn append(path: &Path, entry: &[u8], lines: usize) -> io::Result<usize> {
    let mut file = open_locked(path)?;
    // One write after the lock: another session's append lands before or after it.
    file.seek(SeekFrom::End(0))?;
    file.write_all(&escape(entry))?;
    if lines <= LIMIT {
        return Ok(lines);
    }
    let mut data = Vec::new();
    file.seek(SeekFrom::Start(0))?;
    file.read_to_end(&mut data)?;
    let entries = parse(&data);
    let keep = &entries[entries.len().saturating_sub(LIMIT)..];
    let text: Vec<u8> = keep.iter().flat_map(|entry| escape(entry)).collect();
    // The lock is held until `file` closes, after the new file is in place.
    replace(path, &text)?;
    Ok(keep.len())
}

/// Open the history file for appending, creating it with mode 0600, and lock
/// it. A trim renames a new file over the path, so a file that is no longer
/// the one at the path once the lock is held is closed and the path opened again.
fn open_locked(path: &Path) -> io::Result<File> {
    let euid = bu_sys::user_ids().1;
    loop {
        // O_EXCL creates no file through a symbolic link. When another session
        // created the file first, append to that one.
        let created = OpenOptions::new().read(true).write(true).create_new(true).mode(0o600).open(path);
        let file = match created {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => open_existing(path, euid)?,
            Err(e) => return Err(e),
        };
        let meta = file.metadata()?;
        if meta.permissions().mode() & 0o077 != 0 {
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        lock(&file)?;
        match fs::symlink_metadata(path) {
            Ok(now) if now.dev() == meta.dev() && now.ino() == meta.ino() => return Ok(file),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
}

/// Put `text` in place of the file at `path` without emptying it first: write
/// a new file, mode 0600, in the same directory, and rename it over `path`.
/// A crash leaves the old file or the new one.
fn replace(path: &Path, text: &[u8]) -> io::Result<()> {
    let Some(name) = path.file_name() else {
        return Err(io::Error::other("history path has no file name"));
    };
    let mut temp_name = name.to_os_string();
    temp_name.push(format!(".{}.tmp", std::process::id()));
    let temp = path.with_file_name(temp_name);
    // Left by an earlier session with this process ID that crashed here.
    if let Err(e) = fs::remove_file(&temp) {
        if e.kind() != io::ErrorKind::NotFound {
            return Err(e);
        }
    }
    let result = write_new(&temp, text).and_then(|()| fs::rename(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// Create `path` with O_EXCL, which does not follow a symbolic link, and mode
/// 0600, write `text` to it, and flush it to the disk.
fn write_new(path: &Path, text: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
    // Exactly 0600, whatever the umask removed.
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    file.write_all(text)?;
    file.sync_all()
}

/// Hold an exclusive flock(2) on `file` until it is closed.
fn lock(file: &File) -> io::Result<()> {
    extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }
    const LOCK_EX: i32 = 2;
    // SAFETY: flock(2) takes a descriptor number and an integer. `file` owns
    // the descriptor and outlives the call. Std locks only on some targets.
    if unsafe { flock(file.as_raw_fd(), LOCK_EX) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}
