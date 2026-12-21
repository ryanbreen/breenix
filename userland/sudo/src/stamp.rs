//! Remembered authentications, one small file for each caller and session.
//!
//! A record is for one terminal session, or for one parent process when there
//! is no terminal. Session and process numbers are used again, so a record
//! also has the start time of the session's leader or of the parent. Its age
//! is counted on the monotonic clock, which setting the date does not move.
use bu_proc::Proc;
use std::{
    fs::{self, DirBuilder, File},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

/// `/run` starts empty at each boot, so no record is older than the clock.
const DIR: &str = "run/sudo/ts";

pub struct Stamp {
    dir: PathBuf,
    name: String,
    /// Whose session this is, as the record must have it.
    owner: String,
}

fn now() -> io::Result<u64> {
    // CLOCK_MONOTONIC: the time since boot, which no caller can set.
    let [[seconds, nanoseconds], _] = bu_sys::util::clock(1)?;
    Ok(seconds as u64 * 1_000_000_000 + nanoseconds as u64)
}

fn all(uid: u32) -> PathBuf {
    Path::new("/").join(DIR).join(uid.to_string())
}

/// Whether root alone can have made this.
fn own(meta: &fs::Metadata) -> bool {
    meta.uid() == 0 && meta.mode() & 0o077 == 0
}

impl Stamp {
    /// The record for this process. Without the process's own numbers it does
    /// not exist, and the caller types the password each time.
    pub fn new(uid: u32) -> Option<Self> {
        let proc = Proc::new("/");
        let me = proc.stat(std::process::id()).ok()?;
        let start = |pid: u32| proc.stat(pid).ok()?.field(22);
        let (name, owner) = if me.tty == 0 {
            (format!("parent-{}", me.ppid), start(me.ppid)?)
        } else {
            let session = u32::try_from(me.field(6)?).ok()?;
            (format!("tty-{:x}-{session}", me.tty), start(session)?)
        };
        Some(Self {
            dir: all(uid),
            owner: format!("{uid} {name} {owner}"),
            name,
        })
    }

    /// Whether an authentication at most `minutes` old is on record.
    pub fn valid(&self, minutes: f64) -> bool {
        let read = || -> io::Result<Option<u64>> {
            if !own(&fs::symlink_metadata(&self.dir)?) {
                return Ok(None);
            }
            let path = self.dir.join(&self.name);
            if !fs::symlink_metadata(&path)?.is_file() {
                return Ok(None);
            }
            let file = File::open(path)?;
            if !own(&file.metadata()?) {
                return Ok(None);
            }
            let mut text = String::new();
            file.take(256).read_to_string(&mut text)?;
            let time = text.trim_end().strip_prefix(&self.owner);
            Ok(time.and_then(|time| time.strip_prefix(' ')?.parse().ok()))
        };
        let (Ok(Some(then)), Ok(now)) = (read(), now()) else {
            return false;
        };
        fresh(then, now, minutes)
    }

    pub fn update(&self) -> io::Result<()> {
        let mut dir = PathBuf::from("/run");
        for part in [
            Path::new("sudo"),
            Path::new("ts"),
            Path::new(self.dir.file_name().unwrap_or_default()),
        ] {
            dir.push(part);
            match DirBuilder::new().mode(0o700).create(&dir) {
                Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
                _ => {}
            }
            let meta = fs::symlink_metadata(&dir)?;
            if !meta.is_dir() || !own(&meta) {
                return Err(io::Error::other(
                    "unsafe owner or mode of the record directory",
                ));
            }
        }
        let path = self.dir.join(&self.name);
        let temp = self.dir.join(format!(".{}", std::process::id()));
        let _ = fs::remove_file(&temp);
        let mut file = File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        file.write_all(format!("{} {}\n", self.owner, now()?).as_bytes())?;
        fs::rename(&temp, &path)
    }

    /// -k
    pub fn forget(&self) -> io::Result<()> {
        gone(fs::remove_file(self.dir.join(&self.name)))
    }
}

/// -K
pub fn forget_all(uid: u32) -> io::Result<()> {
    gone(fs::remove_dir_all(all(uid)))
}

fn gone(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// timestamp_timeout: 0 forgets at once, and a negative number has no end.
fn fresh(then: u64, now: u64, minutes: f64) -> bool {
    let age = now.checked_sub(then);
    age.is_some_and(|age| minutes < 0.0 || (age as f64) < minutes * 60e9)
}

#[test]
fn records_age_by_the_timeout() {
    const MINUTE: u64 = 60_000_000_000;
    assert!(fresh(5, 5 + MINUTE, 1.5) && !fresh(5, 5 + 2 * MINUTE, 1.5));
    assert!(!fresh(5, 5, 0.0) && fresh(5, u64::MAX, -1.0));
    // A time still to come is from another boot.
    assert!(!fresh(6, 5, 5.0) && !fresh(6, 5, -1.0));
}
