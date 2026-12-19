//! The record lock serializes native writers. Link a private PID file
//! into the four shadow lock names, so an interrupted acquisition can
//! be undone without unlinking another writer's lock.
use super::*;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};

const NAMES: [&str; 4] = ["passwd.lock", "shadow.lock", "group.lock", "gshadow.lock"];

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
        Err(e) => Err(ioerr(e)),
    }
}

// Under .pwd.lock, reclaim only our own abandoned hard links. A foreign
// lock (even one containing a dead PID) has no matching private marker.
fn reclaim(etc: &Path) -> Result<()> {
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
            .and_then(|s| s.strip_suffix('\n')?.parse::<i32>().ok())
            .filter(|&pid| pid > 0)
        else {
            continue;
        };
        if pid as u32 != std::process::id() && !bu_sys::process_gone(pid) {
            continue;
        }
        let dir = etc.join(format!(".account-edit-{pid}"));
        if fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir())
            && fs::symlink_metadata(dir.join("pid"))
                .is_ok_and(|m| (m.dev(), m.ino()) == (lock.dev(), lock.ino()))
        {
            release(etc, &dir)?;
        }
    }
    Ok(())
}

pub(super) fn write(root: &Path, old: &Db, op: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    let etc = root.join("etc");
    let pid = std::process::id();
    let dir = etc.join(format!(".account-edit-{pid}"));
    let operate = || {
        let _lock = ac::Lock::acquire_prefix(root)?;
        reclaim(&etc)?;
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
        release(&etc, &dir)?;
        result
    };
    let recover = || {
        // A death between the gshadow and group renames can leave two
        // individually complete files that disagree. Restore the old
        // protected table if the public file is still the old one.
        let repair = || {
            if fs::symlink_metadata(dir.join("pid")).is_ok_and(|m| m.nlink() == 5) {
                cleanup::scratch(root)?;
                let current = Db::load(root)?;
                if current.groups == old.groups && current.validate_edit().is_err() {
                    let mut original = old.clone();
                    let bytes = encode(groups::protected(&mut original), "gshadow")?;
                    ac::replace(root, "gshadow", &bytes, 0o600, &mut || Ok(()))?;
                }
            }
            Ok(())
        };
        let result = repair();
        release(&etc, &dir)?;
        result
    };
    cleanup::with_recovery(root, operate, recover)
}
