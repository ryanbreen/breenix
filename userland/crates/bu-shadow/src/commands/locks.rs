//! The record lock serializes native writers. The journal links a private PID
//! file into the four shadow lock names, so an interrupted acquisition can
//! be undone without unlinking another writer's lock.
use super::*;
use ac::journal::{no_hook, open, reclaim};

pub(super) fn write(root: &Path, old: &Db, op: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    let operate = || {
        let _lock = ac::Lock::acquire_prefix(root)?;
        let result = open(root, &mut no_hook).and_then(|dir| {
            if Db::load(root)? != *old {
                return Err("account database changed".into());
            }
            op(&dir)
        });
        // This keeps a committed set, and puts back the files of any other.
        match (result, reclaim(root, &mut no_hook)) {
            (Err(why), Err(kept)) => Err(format!("{why}; {kept}")),
            (result, ended) => result.and(ended),
        }
    };
    cleanup::journaled(root, operate)
}
