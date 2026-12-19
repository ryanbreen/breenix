//! The undo of an account edit whose writer died while it published. The writer
//! keeps its PID file, copies of the databases, and the journal in a private
//! directory under etc. `Lock` finishes the undo before its holder reads a file.
use super::store::MAX_DATABASE;
use super::{replace_set, Result};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::{fchown, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

extern "C" {
    fn geteuid() -> u32;
}

fn failure(e: io::Error) -> String {
    e.to_string()
}

/// Each is a link to the PID file of the writer that holds it.
pub const LOCKS: [&str; 4] = ["passwd.lock", "shadow.lock", "group.lock", "gshadow.lock"];

pub const PRIVATE: &str = ".account-edit-";

/// The private directory of writer `pid`.
pub fn private(etc: &Path, pid: u32) -> PathBuf {
    etc.join(format!("{PRIVATE}{pid}"))
}

const TABLES: [(&str, u32); 4] = [
    ("shadow", 0o600),
    ("gshadow", 0o600),
    ("group", 0o644),
    ("passwd", 0o644),
];

/// Present in the writer's private directory while its set is incomplete.
fn journal(root: &Path, pid: u32) -> PathBuf {
    private(&root.join("etc"), pid).join("publishing")
}

/// The copy of a database from before the set, as a name under etc.
fn saved(pid: u32, name: &str) -> String {
    format!("{PRIVATE}{pid}/original-{name}")
}

/// The new contents of a database that the set replaces, also under etc.
fn replacement(pid: u32, name: &str) -> String {
    format!("{PRIVATE}{pid}/replacement-{name}")
}

fn sync(dir: &Path) -> Result<()> {
    fs::File::open(dir)
        .and_then(|f| f.sync_all())
        .map_err(failure)
}

/// Call before the first rename of a set. The copies are complete before the
/// journal names them.
pub fn begin(root: &Path, writes: &[(&str, u32, Vec<u8>, Vec<u8>)]) -> Result<()> {
    let (etc, pid) = (root.join("etc"), std::process::id());
    let root_owned = unsafe { geteuid() } == 0;
    let create = |path: PathBuf, bytes: &[u8]| {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .map_err(failure)?;
        if root_owned {
            // A set-user-ID command has its caller's group, and `read` would
            // refuse the copies at the undo.
            fchown(&f, Some(0), Some(0)).map_err(failure)?;
        }
        f.write_all(bytes)
            .and_then(|()| f.sync_all())
            .map_err(failure)
    };
    for (name, mode) in TABLES {
        if let Some(bytes) = read(root, name, mode)? {
            create(etc.join(saved(pid, name)), &bytes)?
        }
    }
    for (name, _, bytes, _) in writes {
        create(etc.join(replacement(pid, name)), bytes)?
    }
    sync(&private(&etc, pid))?;
    create(journal(root, pid), b"")
}

/// The set is complete, or undone.
pub fn commit(root: &Path, pid: u32) -> Result<()> {
    fs::remove_file(journal(root, pid)).map_err(failure)?;
    sync(&private(&root.join("etc"), pid))
}

/// Put back the bytes of each database that the writer replaced. An editor that
/// ignores the record lock may have changed one of them since. Then this does not
/// write, and the journal and the copies stay for the administrator.
fn restore(root: &Path, pid: u32) -> Result<()> {
    let mut writes = Vec::new();
    for (name, mode) in TABLES {
        let Some(replacement) = read(root, &replacement(pid, name), 0o600)? else {
            continue;
        };
        let original = read(root, &saved(pid, name), 0o600)?;
        let current = read(root, name, mode)?;
        let (Some(original), Some(current)) = (original, current) else {
            return Err(format!("cannot restore {name}"));
        };
        if current == original {
            continue;
        }
        if current != replacement {
            let dir = private(&root.join("etc"), pid);
            return Err(format!(
                "{name} changed after a lost edit; the files from before it are in {}",
                dir.display()
            ));
        }
        writes.push((name, mode, original, current));
    }
    replace_set(root, &writes, &mut || Ok(()))
}

/// Under .pwd.lock, undo what writer `pid` left unfinished. After an error its
/// locks and its private directory stay. If one of the four locks is gone,
/// other writers may have gone on, and the copies are out of date.
pub fn recover(root: &Path, pid: u32) -> Result<()> {
    let etc = root.join("etc");
    let dir = private(&etc, pid);
    if fs::symlink_metadata(dir.join("pid")).is_ok_and(|m| m.nlink() == 5) {
        scratch(root)?;
        if journal(root, pid).try_exists().map_err(failure)? {
            restore(root, pid)?;
            commit(root, pid)?;
        }
    }
    release(&etc, &dir)
}

/// Remove the writer's links, and then its private directory.
pub fn release(etc: &Path, dir: &Path) -> Result<()> {
    let marker = dir.join("pid");
    match fs::symlink_metadata(&marker) {
        Ok(owner) => {
            for name in LOCKS {
                let path = etc.join(name);
                match fs::symlink_metadata(&path) {
                    Ok(m) if (m.dev(), m.ino()) == (owner.dev(), owner.ino()) => {
                        fs::remove_file(path).map_err(failure)?
                    }
                    Ok(_) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(failure(e)),
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(failure(e)),
    }
    match fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        // rmdir(2) refuses a directory that another process has open, such as
        // a listing of /etc. It is empty by then, and a later writer sweeps it.
        Err(e) if e.kind() == io::ErrorKind::ResourceBusy && empty(dir) => Ok(()),
        Err(e) => Err(failure(e)),
    }
}

fn empty(dir: &Path) -> bool {
    fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_none())
}

/// Under .pwd.lock, and before a read of the databases. A writer holds that
/// lock until it has released its hard links, so links that are here now are
/// abandoned. Its process ID cannot show that: a dead writer keeps it until it
/// is reaped, and another process may have it since. A foreign lock has no
/// matching private marker, and stays.
pub(super) fn reclaim(root: &Path) -> Result<()> {
    let etc = root.join("etc");
    for name in LOCKS {
        let path = etc.join(name);
        let Ok(lock) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !lock.is_file() || lock.len() > 11 || lock.nlink() < 2 {
            continue;
        }
        let Some(pid) = fs::read_to_string(&path)
            .ok()
            .and_then(|s| s.strip_suffix('\n')?.parse::<u32>().ok())
        else {
            continue;
        };
        let dir = private(&etc, pid);
        if fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir())
            && fs::symlink_metadata(dir.join("pid"))
                .is_ok_and(|m| (m.dev(), m.ino()) == (lock.dev(), lock.ino()))
        {
            recover(root, pid)?;
        }
    }
    Ok(())
}

/// Under .pwd.lock, remove the staged files of a lost writer.
pub fn scratch(root: &Path) -> Result<()> {
    for name in ["shadow+", "gshadow+", "group+", "passwd+"] {
        match fs::remove_file(root.join("etc").join(name)) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(failure(e)),
        }
    }
    Ok(())
}

/// The bytes of a file under etc, if it exists with this mode and a safe owner.
pub fn read(root: &Path, name: &str, mode: u32) -> Result<Option<Vec<u8>>> {
    let path = root.join("etc").join(name);
    let m = match fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(failure(e)),
    };
    let uid = unsafe { geteuid() };
    if !m.is_file()
        || m.uid() != uid
        || (uid == 0 && m.gid() != 0)
        || m.nlink() != 1
        || m.mode() & 0o7777 != mode
    {
        return Err(format!(
            "unsafe {name} ownership, type, link count, or mode"
        ));
    }
    let file = File::open(path).map_err(failure)?;
    let opened = file.metadata().map_err(failure)?;
    if (m.dev(), m.ino()) != (opened.dev(), opened.ino()) {
        return Err("account database changed".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_DATABASE + 1)
        .read_to_end(&mut bytes)
        .map_err(failure)?;
    if bytes.len() as u64 > MAX_DATABASE {
        return Err(format!("{name} exceeds 1 MiB"));
    }
    Ok(Some(bytes))
}
