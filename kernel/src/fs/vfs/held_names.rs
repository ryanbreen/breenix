//! The current pathname of each open regular file, for proc_pid_fd(5) and
//! proc_pid_maps(5).
//!
//! A name is text in this table and takes no reference on the file's
//! directory: `rename` does not replace a held directory (EBUSY), and an open
//! file must not cause that. `sys_rename` rewrites the names its edit moved.
//! The names are for display, not for lookup or permission checks.
use crate::fs::errno::Errno;
use crate::sync::SpinLock;
use crate::syscall::errno::ENOMEM;
use alloc::{sync::Arc, vec::Vec};

const SHARDS: usize = 64;

static NAMES: [SpinLock<Vec<Entry>>; SHARDS] = [const { SpinLock::new(Vec::new()) }; SHARDS];

struct Entry {
    /// The address of the `HeldName` this text belongs to.
    owner: usize,
    mount: usize,
    ino: u64,
    path: Vec<u8>,
}

/// One open's name, shared by its descriptors and mappings. Dropping the last
/// share removes the text.
#[derive(Debug)]
pub struct HeldName {
    pub mount: usize,
    pub ino: u64,
}

fn shard(mount: usize, ino: u64) -> &'static SpinLock<Vec<Entry>> {
    &NAMES[(ino as usize ^ mount) % SHARDS]
}

impl HeldName {
    /// `path` is the physical absolute pathname the open resolved.
    pub fn new(mount: usize, ino: u64, path: &[u8]) -> Result<Arc<Self>, Errno> {
        let mut text = Vec::new();
        text.try_reserve_exact(path.len()).map_err(|_| Errno(ENOMEM))?;
        text.extend_from_slice(path);
        Self::owned(mount, ino, text)
    }

    /// `new` for a caller that has no more use for the pathname.
    pub fn owned(mount: usize, ino: u64, text: Vec<u8>) -> Result<Arc<Self>, Errno> {
        let name = Arc::try_new(Self { mount, ino }).map_err(|_| Errno(ENOMEM))?;
        let mut names = shard(mount, ino).lock();
        let room = names.try_reserve(1);
        if room.is_ok() {
            names.push(Entry { owner: name.owner(), mount, ino, path: text });
        }
        // Dropping an unlisted name takes this lock.
        drop(names);
        room.map_err(|_| Errno(ENOMEM))?;
        Ok(name)
    }

    fn owner(&self) -> usize {
        self as *const Self as usize
    }

    /// The name's physical absolute pathname as of the last rename.
    pub fn text(&self) -> Result<Vec<u8>, Errno> {
        let names = shard(self.mount, self.ino).lock();
        let mut text = Vec::new();
        if let Some(entry) = names.iter().find(|entry| entry.owner == self.owner()) {
            text.try_reserve_exact(entry.path.len()).map_err(|_| Errno(ENOMEM))?;
            text.extend_from_slice(&entry.path);
        }
        Ok(text)
    }
}

impl Drop for HeldName {
    fn drop(&mut self) {
        let mut names = shard(self.mount, self.ino).lock();
        let at = names.iter().position(|entry| entry.owner == self.owner());
        let entry = at.map(|at| names.swap_remove(at));
        drop(names);
        drop(entry);
    }
}

/// A rename moved inode `ino` from `from` to `to`, physical pathnames both.
/// Another hard link of the file keeps its name; a directory takes the names
/// of the files below it along.
pub fn renamed(mount: usize, ino: u64, directory: bool, from: &[u8], to: &[u8]) {
    if directory {
        for shard in &NAMES {
            for entry in shard.lock().iter_mut() {
                if entry.path.strip_prefix(from).is_some_and(|rest| rest.starts_with(b"/")) {
                    replace_prefix(&mut entry.path, from.len(), to);
                }
            }
        }
        return;
    }
    for entry in shard(mount, ino).lock().iter_mut() {
        if entry.mount == mount && entry.ino == ino && entry.path == from {
            replace_prefix(&mut entry.path, from.len(), to);
        }
    }
}

/// renameat2(2) RENAME_EXCHANGE: `from` now names `b` and `to` names `a`,
/// each an (inode, is a directory) pair. Each held name under one moves under
/// the other in the same pass, so neither move is undone by the other.
pub fn exchanged(mount: usize, a: (u64, bool), b: (u64, bool), from: &[u8], to: &[u8]) {
    let under = |entry: &Entry, name: &[u8], (ino, directory): (u64, bool)| {
        if directory {
            entry.path.strip_prefix(name).is_some_and(|rest| rest.starts_with(b"/"))
        } else {
            entry.mount == mount && entry.ino == ino && entry.path == name
        }
    };
    for shard in &NAMES {
        for entry in shard.lock().iter_mut() {
            if under(entry, from, a) {
                replace_prefix(&mut entry.path, from.len(), to);
            } else if under(entry, to, b) {
                replace_prefix(&mut entry.path, to.len(), from);
            }
        }
    }
}

/// Without memory for a longer name, the old text stays.
fn replace_prefix(path: &mut Vec<u8>, prefix: usize, to: &[u8]) {
    let old = path.len();
    let new = old - prefix + to.len();
    if path.try_reserve(new.saturating_sub(old)).is_err() {
        return;
    }
    path.resize(old.max(new), 0);
    path.copy_within(prefix..old, to.len());
    path.truncate(new);
    path[..to.len()].copy_from_slice(to);
}

#[cfg(test)]
mod tests {
    use super::*;

    // Mount numbers no other test in this crate opens a file on.
    const MOUNT: usize = 0x6b62;

    #[test]
    fn a_name_follows_renames_of_the_file_and_of_its_directories() {
        let name = HeldName::new(MOUNT, 7, b"/tmp/a/f").unwrap();
        renamed(MOUNT, 7, false, b"/tmp/a/f", b"/tmp/other/longer");
        assert_eq!(name.text().unwrap(), b"/tmp/other/longer");
        renamed(MOUNT, 90, true, b"/tmp/other", b"/v");
        assert_eq!(name.text().unwrap(), b"/v/longer");
        // A sibling whose name only starts alike is not below the directory.
        renamed(MOUNT, 91, true, b"/v/long", b"/w");
        assert_eq!(name.text().unwrap(), b"/v/longer");
    }

    #[test]
    fn a_rename_of_another_link_or_inode_leaves_the_name() {
        let opened = HeldName::new(MOUNT, 8, b"/t/g").unwrap();
        let link = HeldName::new(MOUNT, 8, b"/t/h").unwrap();
        renamed(MOUNT, 8, false, b"/t/h", b"/u/h");
        renamed(MOUNT, 8 + SHARDS as u64, false, b"/t/g", b"/u/g");
        assert_eq!(opened.text().unwrap(), b"/t/g");
        assert_eq!(link.text().unwrap(), b"/u/h");
    }

    #[test]
    fn an_exchange_swaps_the_names_under_both_operands() {
        let file = HeldName::new(MOUNT, 10, b"/x/a").unwrap();
        let other = HeldName::new(MOUNT, 11, b"/y/b").unwrap();
        exchanged(MOUNT, (10, false), (11, false), b"/x/a", b"/y/b");
        assert_eq!((file.text().unwrap(), other.text().unwrap()), (b"/y/b".to_vec(), b"/x/a".to_vec()));
        // Two directories: each one's contents follow it, neither twice.
        let left = HeldName::new(MOUNT, 12, b"/p/d1/f").unwrap();
        let right = HeldName::new(MOUNT, 13, b"/p/d2/g").unwrap();
        exchanged(MOUNT, (92, true), (93, true), b"/p/d1", b"/p/d2");
        assert_eq!((left.text().unwrap(), right.text().unwrap()), (b"/p/d2/f".to_vec(), b"/p/d1/g".to_vec()));
    }

    #[test]
    fn the_last_share_removes_the_text() {
        let held = || {
            let names = shard(MOUNT, 9).lock();
            names.iter().filter(|entry| entry.mount == MOUNT && entry.ino == 9).count()
        };
        let name = HeldName::new(MOUNT, 9, b"/t/i").unwrap();
        let mapping = name.clone();
        drop(name);
        assert_eq!(held(), 1);
        drop(mapping);
        assert_eq!(held(), 0);
    }
}
