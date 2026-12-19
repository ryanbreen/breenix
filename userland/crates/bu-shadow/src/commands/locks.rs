//! The record lock serializes native writers. Link a private PID file
//! into the four shadow lock names, so an interrupted acquisition can
//! be undone without unlinking another writer's lock.
use super::*;
use std::os::unix::fs::{fchown, DirBuilderExt, MetadataExt, OpenOptionsExt};

const NAMES: [&str; 4] = ["passwd.lock", "shadow.lock", "group.lock", "gshadow.lock"];

const PRIVATE: &str = ".account-edit-";

fn private(etc: &Path, pid: u32) -> PathBuf {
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
        .map_err(ioerr)
}

/// Call before the first rename of a set. The copies are complete before the
/// journal names them.
pub(super) fn begin(root: &Path, writes: &[Change]) -> Result<()> {
    let (etc, pid) = (root.join("etc"), std::process::id());
    let root_owned = bu_sys::user_ids().1 == 0;
    let create = |path: PathBuf, bytes: &[u8]| {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .map_err(ioerr)?;
        if root_owned {
            // A set-user-ID command has its caller's group, and `read` would
            // refuse the copies at the undo.
            fchown(&f, Some(0), Some(0)).map_err(ioerr)?;
        }
        f.write_all(bytes)
            .and_then(|()| f.sync_all())
            .map_err(ioerr)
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
pub(super) fn commit(root: &Path, pid: u32) -> Result<()> {
    fs::remove_file(journal(root, pid)).map_err(ioerr)?;
    sync(&private(&root.join("etc"), pid))
}

/// Put back the bytes of each database that the writer replaced. The account
/// functions of libbreenix do not know the journal. If one of them, or an
/// administrator, has changed a file of the set since, the set is no longer
/// this writer's to undo, and its files stay as they are.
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
            return Ok(());
        }
        writes.push((name, mode, original, current));
    }
    ac::replace_set(root, &writes, &mut || Ok(()))
}

/// Under .pwd.lock, undo what writer `pid` left unfinished. After an error its
/// locks and its private directory stay. If one of the four locks is gone,
/// other writers may have gone on, and the copies are out of date.
fn recover(root: &Path, pid: u32) -> Result<()> {
    let etc = root.join("etc");
    let dir = private(&etc, pid);
    if fs::symlink_metadata(dir.join("pid")).is_ok_and(|m| m.nlink() == 5) {
        cleanup::scratch(root)?;
        if journal(root, pid).try_exists().map_err(ioerr)? {
            restore(root, pid)?;
            commit(root, pid)?;
        }
    }
    release(&etc, &dir)
}

fn release(etc: &Path, dir: &Path) -> Result<()> {
    let marker = dir.join("pid");
    match fs::symlink_metadata(&marker) {
        Ok(owner) => {
            for name in NAMES {
                let path = etc.join(name);
                match fs::symlink_metadata(&path) {
                    Ok(m) if (m.dev(), m.ino()) == (owner.dev(), owner.ino()) => {
                        fs::remove_file(path).map_err(ioerr)?
                    }
                    Ok(_) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(ioerr(e)),
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(ioerr(e)),
    }
    match fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        // rmdir(2) refuses a directory that another process has open, such as
        // a listing of /etc. It is empty by then, and a later writer sweeps it.
        Err(e) if e.kind() == io::ErrorKind::ResourceBusy && empty(dir) => Ok(()),
        Err(e) => Err(ioerr(e)),
    }
}

fn empty(dir: &Path) -> bool {
    fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_none())
}

/// Under .pwd.lock, remove the empty directories of writers that are gone.
fn sweep(etc: &Path) -> Result<()> {
    for entry in fs::read_dir(etc).map_err(ioerr)? {
        let name = entry.map_err(ioerr)?.file_name();
        let pid = name
            .to_str()
            .and_then(|n| n.strip_prefix(PRIVATE)?.parse::<i32>().ok());
        if pid.is_some_and(|p| p as u32 == std::process::id() || p > 0 && bu_sys::process_gone(p)) {
            // This removes an empty directory only, and may find it busy again.
            let _ = fs::remove_dir(etc.join(name));
        }
    }
    Ok(())
}

/// Under .pwd.lock, and before a read of the databases. A writer holds that
/// lock until it has released its hard links, so links that are here now are
/// abandoned. Its process ID cannot show that: a dead writer keeps it until it
/// is reaped, and another process may have it since. A foreign lock has no
/// matching private marker, and stays.
pub(crate) fn reclaim(root: &Path) -> Result<()> {
    let etc = root.join("etc");
    for name in NAMES {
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

pub(super) fn write(root: &Path, old: &Db, op: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    let etc = root.join("etc");
    let pid = std::process::id();
    let dir = private(&etc, pid);
    let operate = || {
        let _lock = ac::Lock::acquire_prefix(root)?;
        reclaim(root)?;
        sweep(&etc)?;
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .map_err(ioerr)?;
        let marker = dir.join("pid");
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&marker)
            .map_err(ioerr)?;
        writeln!(f, "{pid}").map_err(ioerr)?;
        drop(f);
        for name in NAMES {
            fs::hard_link(&marker, etc.join(name)).map_err(|e| {
                if e.kind() == io::ErrorKind::AlreadyExists {
                    "password file busy".to_owned()
                } else {
                    format!("cannot acquire {name}: {e}")
                }
            })?;
        }
        if Db::load(root)? != *old {
            return Err("account database changed".into());
        }
        let result = op(&dir);
        let released = if result.is_ok() {
            release(&etc, &dir)
        } else {
            recover(root, pid)
        };
        result.and(released)
    };
    cleanup::with_recovery(root, operate, || recover(root, pid))
}
