//! POSIX.1-2024 ex, Initialization in ex and vi, Preserve, Recover and -r.
use super::{command_line, Editor, Result, MODIFIED, WRITE};
use std::{
    env,
    ffi::OsStr,
    fs::{self, File, Metadata, OpenOptions},
    io::{self, BufRead, BufReader, IsTerminal, Read, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const STARTUP: &str = "Cannot read unsafe or inaccessible .exrc";
const SAVE: &str = "Cannot preserve edit buffer";
const READ: &str = "Cannot read recovery data";
// Private format v1: signature, Unix nanoseconds (u128 LE), buffer length
// (u64 LE), absolute pathname terminated by NUL, then exact buffer bytes.
const MAGIC: &[u8] = b"Breenix ex recovery 1\n";
const PREFIX: &str = ".bu-ex-";

fn same(a: &Metadata, b: &Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}

fn checked_file(path: &Path, before: &Metadata, private: bool) -> io::Result<File> {
    // POSIX file mode bits: startup files forbid group/other writes,
    // private recovery records also forbid other access and hard links.
    let allowed = |m: &Metadata| {
        m.is_file()
            && m.uid() == bu_sys::user_ids().0
            && (!private || m.nlink() == 1)
            && m.mode() & (if private { 0o077 } else { 0o022 }) == 0
    };
    if !allowed(before) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    // Darwin fcntl.h O_NOFOLLOW | O_NONBLOCK on the host. On target use
    // the userland ABI. A FIFO substituted during open must not block.
    #[cfg(target_vendor = "apple")]
    let flags = 0x100 | 0x4;
    #[cfg(not(target_vendor = "apple"))]
    let flags = (bu_sys::OpenFlags::NOFOLLOW | bu_sys::OpenFlags::NONBLOCK) as i32;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(path)?;
    let after = file.metadata()?;
    if !same(before, &after) || !allowed(&after) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(file)
}

#[derive(Default)]
pub(crate) struct Recovery {
    automatic: Option<Snapshot>,
}

// Keep the inode open until cleanup, so a replacement cannot reuse its ID.
struct Snapshot {
    file: File,
    path: PathBuf,
    name: Vec<u8>,
    created: Instant,
    retain: bool,
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        if !self.retain {
            if let (Ok(opened), Ok(current)) =
                (self.file.metadata(), fs::symlink_metadata(&self.path))
            {
                if same(&opened, &current) {
                    let _ = fs::remove_file(&self.path);
                }
            }
        }
    }
}

struct Record {
    reader: BufReader<File>,
    time: u128,
    name: Vec<u8>,
    size: u64,
}

fn read_record(path: &Path) -> io::Result<Record> {
    let meta = fs::symlink_metadata(path)?;
    let mut reader = BufReader::new(checked_file(path, &meta, true)?);
    let mut signature = [0; MAGIC.len()];
    reader.read_exact(&mut signature)?;
    if signature != MAGIC {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut time = [0; size_of::<u128>()];
    let mut size = [0; size_of::<u64>()];
    reader.read_exact(&mut time)?;
    reader.read_exact(&mut size)?;
    let header = (signature.len() + time.len() + size.len()) as u64;
    let size = u64::from_le_bytes(size);
    let mut name = Vec::new();
    reader.read_until(0, &mut name)?;
    // A crash while writing leaves a short record. Prefer
    // the previous completed checkpoint.
    if meta.len().checked_sub(header + name.len() as u64) != Some(size) || name.pop() != Some(0) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(Record {
        reader,
        time: u128::from_le_bytes(time),
        name,
        size,
    })
}

fn key(name: &[u8]) -> Result<Vec<u8>> {
    let path = std::path::absolute(OsStr::from_bytes(name)).map_err(|_| "Invalid filename")?;
    // Resolve the directory, keeping the final component even for a new
    // or deleted document. A symlink operand remains the user's pathname.
    let path = match (path.parent(), path.file_name()) {
        (Some(dir), Some(base)) => dir.canonicalize().map(|p| p.join(base)).unwrap_or(path),
        _ => path,
    };
    Ok(path.as_os_str().as_bytes().to_vec())
}

impl Editor {
    fn startup_commands(&mut self, mut input: impl BufRead, out: &mut dyn Write) -> Result<()> {
        while !self.done() {
            let Some(line) = command_line(&mut input)? else {
                break;
            };
            if !line.trim_ascii().is_empty() {
                self.command(&line, &mut input, out)?;
            }
        }
        Ok(())
    }

    fn exrc(&mut self, dir: &Path, out: &mut dyn Write) -> Result<()> {
        let path = dir.join(".exrc");
        let opened = match fs::symlink_metadata(&path) {
            Ok(m) => checked_file(&path, &m, false),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => Err(e),
        };
        // POSIX ex Consequences of Errors. Skip the rejected source and
        // continue interactive startup without executing any of its text.
        let file = match opened {
            Ok(file) => file,
            Err(_) if io::stdin().is_terminal() => return self.diagnose(STARTUP, out),
            Err(_) => return Err(STARTUP),
        };
        self.startup_commands(BufReader::new(file), out)
    }

    pub fn initialize(&mut self, out: &mut dyn Write) -> Result<()> {
        if !self.options.ex || self.options.script {
            return Ok(());
        }
        let home = env::var_os("HOME")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        if let Some(commands) = env::var_os("EXINIT") {
            self.startup_commands(commands.as_bytes(), out)?;
        } else if let Some(dir) = &home {
            self.exrc(dir, out)?;
        }
        if !self.done() && self.flag("exrc") {
            let here = fs::metadata(".").map_err(|_| STARTUP)?;
            if !home
                .and_then(|dir| fs::metadata(dir).ok())
                .is_some_and(|m| same(&here, &m))
            {
                self.exrc(Path::new("."), out)?;
            }
        }
        Ok(())
    }

    fn recovery_dir(&self) -> Result<PathBuf> {
        let configured = self.value("directory");
        let dir = if configured.is_empty() {
            if Path::new("/var/tmp").is_dir() {
                Path::new("/var/tmp")
            } else {
                Path::new("/tmp")
            }
        } else {
            Path::new(OsStr::from_bytes(configured))
        };
        // Resolve system aliases (including Darwin's /tmp) once, so :cd
        // cannot redirect cleanup. Do not accept a symlink as a custom dir.
        if !configured.is_empty() && !fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()) {
            return Err("Invalid recovery directory");
        }
        let dir = dir
            .canonicalize()
            .map_err(|_| "Invalid recovery directory")?;
        let m = dir.metadata().map_err(|_| "Invalid recovery directory")?;
        // POSIX S_ISVTX protects entries against other writers in shared tmp.
        if !m.is_dir()
            || (m.uid() != 0 && m.uid() != bu_sys::user_ids().0)
            || (m.mode() & 0o022 != 0 && m.mode() & 0o1000 == 0)
        {
            return Err("Unsafe recovery directory");
        }
        Ok(dir)
    }

    fn snapshot(&self) -> Result<Snapshot> {
        let dir = self.recovery_dir()?;
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| SAVE)?
            .as_nanos();
        let id = std::process::id();
        let path = dir.join(format!("{PREFIX}{id}-{time}"));
        let name = if self.name.is_empty() {
            key(format!("unnamed-{id}").as_bytes())?
        } else {
            key(&self.name)?
        };
        // O_EXCL with owner read/write permissions protects a pre-existing
        // file, including a dangling link or the document itself.
        if path.as_os_str().as_bytes() == name {
            return Err(SAVE);
        }
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(|_| SAVE)?;
        let mut snap = Snapshot {
            file,
            path,
            name,
            created: Instant::now(),
            retain: false,
        };
        let data = self.buffer.bytes();
        let f = &mut snap.file;
        for part in [
            MAGIC,
            &time.to_le_bytes(),
            &(data.len() as u64).to_le_bytes(),
            &snap.name,
            &[0],
            &data,
        ] {
            f.write_all(part).map_err(|_| SAVE)?;
        }
        f.sync_all().map_err(|_| SAVE)?;
        Ok(snap)
    }

    pub fn preserve(&mut self) -> Result<()> {
        // Even if the final write fails on hangup, retain the last good copy.
        let mut snap = self.snapshot().inspect_err(|_| {
            if let Some(old) = &mut self.recovery.automatic {
                old.retain = true;
            }
        })?;
        snap.retain = true;
        self.recovery.automatic = None;
        // POSIX ex Asynchronous Events defines preserve as a complete write.
        self.buffer.saved();
        Ok(())
    }

    pub fn checkpoint_recovery(&mut self) -> Result<()> {
        if !self.options.ex || !self.buffer.modified() {
            self.recovery.automatic = None;
            return Ok(());
        }
        // POSIX -r leaves the interval unspecified. Save the first change,
        // then coalesce edits for one second to limit sync traffic.
        if let Some(old) = &self.recovery.automatic {
            if old.created.elapsed() < Duration::from_secs(1)
                && (self.name.is_empty() || old.name == key(&self.name)?)
            {
                return Ok(());
            }
        }
        self.recovery.automatic = Some(self.snapshot()?);
        Ok(())
    }

    fn records(&self) -> Result<impl Iterator<Item = Record>> {
        let entries = fs::read_dir(self.recovery_dir()?).map_err(|_| READ)?;
        Ok(entries.flatten().filter_map(|entry| {
            if entry.file_name().as_bytes().starts_with(PREFIX.as_bytes()) {
                read_record(&entry.path()).ok()
            } else {
                None
            }
        }))
    }

    pub fn list_recovery(&self, out: &mut dyn Write) -> Result<()> {
        for record in self.records()? {
            out.write_all(&record.name)
                .and_then(|()| out.write_all(b"\n"))
                .map_err(|_| WRITE)?;
        }
        Ok(())
    }

    pub fn recover(&mut self, name: &[u8], force: bool) -> Result<()> {
        if !force && self.buffer.modified() {
            return Err(MODIFIED);
        }
        let name = if name.is_empty() {
            self.name.clone()
        } else {
            name.to_vec()
        };
        if name.is_empty() {
            return Err("No current filename");
        }
        let target = key(&name)?;
        let mut matches = self.records()?.filter(|r| r.name == target);
        let Some(first) = matches.next() else {
            if !self.options.script {
                eprintln!("No recovery information, editing file");
            }
            return self.open(&name, &mut io::sink());
        };
        let mut latest = first;
        let mut previous = false;
        for other in matches {
            previous = true;
            if other.time > latest.time {
                latest = other;
            }
        }
        if previous && !self.options.script {
            eprintln!("Previous versions are available for recovery");
        }
        let mut data = Vec::new();
        latest.reader.read_to_end(&mut data).map_err(|_| READ)?;
        if data.len() as u64 != latest.size {
            return Err(READ);
        }
        self.load(&name, &data);
        self.buffer.mark_recovered();
        Ok(())
    }
}
