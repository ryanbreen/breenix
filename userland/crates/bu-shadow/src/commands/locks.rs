//! The record lock serializes native writers. Link a private PID file
//! into the four shadow lock names, so an interrupted acquisition can
//! be undone without unlinking another writer's lock.
use super::*;
use ac::journal::{private, recover, release, LOCKS, PRIVATE};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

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

pub(super) fn write(root: &Path, old: &Db, op: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    let etc = root.join("etc");
    let pid = std::process::id();
    let dir = private(&etc, pid);
    let operate = || {
        let _lock = ac::Lock::acquire_prefix(root)?;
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
        for name in LOCKS {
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
