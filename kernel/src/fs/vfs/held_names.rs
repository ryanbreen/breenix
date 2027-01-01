//! The current name of each open regular file, for proc_pid_fd(5) and
//! proc_pid_maps(5), and for inotify(7).
//!
//! A name is that of an entry and the number of the directory which has it, and
//! takes no reference on the directory: `rename` does not replace a held directory
//! (EBUSY), and an open file must not cause that. A pathname is derived from the
//! two when one is asked for (`namei::file_path`), so a rename of a directory changes
//! nothing here, and `sys_rename` only moves the names of the files it moved.
//! The names are for display, not for lookup or permission checks.
use super::names::PATH_MAX;
use crate::fs::errno::Errno;
use crate::sync::SpinLock;
use crate::syscall::errno::ENOMEM;
use alloc::{sync::Arc, vec::Vec};
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};

const SHARDS: usize = 64;

static NAMES: [SpinLock<Vec<Entry>>; SHARDS] = [const { SpinLock::new(Vec::new()) }; SHARDS];
/// The directories that the entries of a shard are in, one bit for each (`folder_bit`), and
/// perhaps more that they were in. It spares rmdir(2) the shards without an entry of its own.
static FOLDERS: [AtomicU64; SHARDS] = [const { AtomicU64::new(0) }; SHARDS];

struct Entry {
    /// The address of the `HeldName` this name belongs to.
    owner: usize,
    device: usize,
    ino: u64,
    /// The inode of the directory that has the name, or 0 for one that is not known.
    parent: u64,
    /// The name was removed while the file was open.
    unlinked: bool,
    /// With the names of the directories removed since, which it was in.
    name: Vec<u8>,
}

/// One open's name, shared by its descriptors and mappings. Dropping the last
/// share removes it.
#[derive(Debug)]
pub struct HeldName {
    /// The mount that the file was opened through.
    pub mount: usize,
    /// The filesystem, as its files name it (`VNode::mount`).
    device: usize,
    pub ino: u64,
}

fn shard_of(device: usize, ino: u64) -> usize {
    (ino as usize ^ device) % SHARDS
}

fn folder_bit(device: usize, folder: u64) -> u64 {
    1 << ((folder ^ (folder >> 6) ^ device as u64) % 64)
}

/// Say that an entry of `shard`, which the caller has locked, is in `folder`.
fn note_folder(shard: usize, device: usize, folder: u64) {
    let bit = folder_bit(device, folder);
    if FOLDERS[shard].load(SeqCst) & bit == 0 {
        FOLDERS[shard].fetch_or(bit, SeqCst);
    }
}

impl HeldName {
    /// The file `ino` of `device`, opened through `mount` as `name` in the directory `parent`.
    pub fn new(mount: usize, device: usize, ino: u64, parent: u64, name: &[u8]) -> Result<Arc<Self>, Errno> {
        let mut text = Vec::new();
        text.try_reserve_exact(name.len()).map_err(|_| Errno(ENOMEM))?;
        text.extend_from_slice(name);
        Self::owned(mount, device, ino, parent, text)
    }

    /// `new` for a caller that has no more use for the name.
    pub fn owned(mount: usize, device: usize, ino: u64, parent: u64, name: Vec<u8>) -> Result<Arc<Self>, Errno> {
        let held = Arc::try_new(Self { mount, device, ino }).map_err(|_| Errno(ENOMEM))?;
        let shard = shard_of(device, ino);
        let mut names = NAMES[shard].lock();
        let room = names.try_reserve(1);
        if room.is_ok() {
            names.push(Entry { owner: held.owner(), device, ino, parent, unlinked: false, name });
            note_folder(shard, device, parent);
        }
        // Dropping an unlisted name takes this lock.
        drop(names);
        room.map_err(|_| Errno(ENOMEM))?;
        Ok(held)
    }

    fn owner(&self) -> usize {
        self as *const Self as usize
    }

    fn names(&self) -> &'static SpinLock<Vec<Entry>> {
        &NAMES[shard_of(self.device, self.ino)]
    }

    /// The directory of the name, the length of the name, which goes into
    /// `name`, and whether it was removed.
    pub fn entry(&self, name: &mut [u8; 255]) -> (u64, usize, bool) {
        let names = self.names().lock();
        let Some(entry) = names.iter().find(|entry| entry.owner == self.owner()) else { return (0, 0, true) };
        let (parent, last) = match entry.name.iter().rposition(|&byte| byte == b'/') {
            // The directory that had it has gone.
            Some(at) => (0, &entry.name[at + 1..]),
            None => (entry.parent, &entry.name[..]),
        };
        let last = &last[..last.len().min(name.len())];
        name[..last.len()].copy_from_slice(last);
        (parent, last.len(), entry.unlinked)
    }

    /// The directory of the name as of the last rename, or 0 for one that is not known, and the
    /// name, with those of the directories removed since that it was in.
    pub fn place(&self) -> Result<(u64, Vec<u8>), Errno> {
        let names = self.names().lock();
        let Some(entry) = names.iter().find(|entry| entry.owner == self.owner()) else { return Ok((0, Vec::new())) };
        let mut name = Vec::new();
        name.try_reserve_exact(entry.name.len()).map_err(|_| Errno(ENOMEM))?;
        name.extend_from_slice(&entry.name);
        Ok((entry.parent, name))
    }
}

impl Drop for HeldName {
    fn drop(&mut self) {
        let mut names = self.names().lock();
        let at = names.iter().position(|entry| entry.owner == self.owner());
        let entry = at.map(|at| names.swap_remove(at));
        drop(names);
        drop(entry);
    }
}

/// `name` in the directory `parent` no longer names inode `ino`. An open file keeps the name.
#[cold]
pub fn removed(device: usize, ino: u64, parent: u64, name: &[u8]) {
    for entry in NAMES[shard_of(device, ino)].lock().iter_mut() {
        entry.unlinked |= (entry.device, entry.ino, entry.parent) == (device, ino, parent) && entry.name == name;
    }
}

/// A rename moved the file `ino`, which is not a directory, from one name to another, each
/// with its directory. Another hard link of the file keeps its name. Without memory for a
/// longer one, so does this one.
pub fn renamed(device: usize, ino: u64, from: (u64, &[u8]), to: (u64, &[u8])) {
    let shard = shard_of(device, ino);
    for entry in NAMES[shard].lock().iter_mut() {
        if (entry.device, entry.ino, entry.parent, &entry.name[..]) == (device, ino, from.0, from.1) {
            let (parent, name) = to;
            if entry.name.try_reserve(name.len().saturating_sub(entry.name.len())).is_err() {
                continue;
            }
            entry.name.clear();
            entry.name.extend_from_slice(name);
            entry.parent = parent;
            note_folder(shard, device, parent);
        }
    }
}

/// The directory `folder`, which was `name` in the directory `parent`, has been removed. A
/// file that was removed from it before that, and is still open, keeps its whole pathname.
pub fn folder_removed(device: usize, folder: u64, parent: u64, name: &[u8]) {
    let bit = folder_bit(device, folder);
    for (shard, folders) in FOLDERS.iter().enumerate() {
        if folders.load(SeqCst) & bit == 0 {
            continue;
        }
        let mut names = NAMES[shard].lock();
        let mut left = 0;
        for entry in names.iter_mut() {
            if (entry.device, entry.parent) == (device, folder) {
                entry.parent = if put_before(&mut entry.name, name) { parent } else { 0 };
            }
            left |= folder_bit(entry.device, entry.parent);
        }
        folders.store(left, SeqCst);
    }
}

/// Make `rest` "`name`/`rest`", unless that is longer than a pathname can be or there is no
/// memory for it.
fn put_before(rest: &mut Vec<u8>, name: &[u8]) -> bool {
    let more = name.len() + 1;
    if rest.len() + more >= PATH_MAX || rest.try_reserve(more).is_err() {
        return false;
    }
    let old = rest.len();
    rest.resize(old + more, b'/');
    rest.copy_within(..old, more);
    rest[..name.len()].copy_from_slice(name);
    rest[name.len()] = b'/';
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    // Filesystem numbers no other test in this crate opens a file on.
    const DEVICE: usize = 0x6b62;

    fn open(ino: u64, parent: u64, name: &[u8]) -> Arc<HeldName> {
        HeldName::new(1, DEVICE, ino, parent, name).unwrap()
    }

    #[test]
    fn a_name_follows_a_rename_of_its_own_link_alone() {
        let (opened, link) = (open(7, 20, b"f"), open(7, 20, b"g"));
        renamed(DEVICE, 7, (20, b"f"), (21, b"longer"));
        renamed(DEVICE, 7 + SHARDS as u64, (20, b"g"), (21, b"x"));
        renamed(DEVICE, 7, (21, b"g"), (22, b"x"));
        assert_eq!(opened.place().unwrap(), (21, b"longer".to_vec()));
        assert_eq!(link.place().unwrap(), (20, b"g".to_vec()));
    }

    #[test]
    fn a_removed_file_keeps_the_names_of_the_directories_removed_after_it() {
        let (file, other) = (open(8, 32, b"f"), open(8 + 64, 33, b"f"));
        removed(DEVICE, 8, 32, b"f");
        folder_removed(DEVICE, 32, 31, b"lower");
        folder_removed(DEVICE, 31, 30, b"d");
        assert_eq!(file.place().unwrap(), (30, b"d/lower/f".to_vec()));
        let mut name = [0; 255];
        assert_eq!((file.entry(&mut name), &name[..1]), ((0, 1, true), &b"f"[..]));
        assert_eq!(other.place().unwrap(), (33, b"f".to_vec()));
        // One that no pathname could have is not kept.
        for folder in (1..=30).rev() {
            folder_removed(DEVICE, folder, folder - 1, &[b'n'; 255]);
        }
        let (parent, name) = file.place().unwrap();
        assert!(parent == 0 && name.len() < PATH_MAX);
    }

    #[test]
    fn the_last_share_removes_the_name() {
        let held = || NAMES[shard_of(DEVICE, 9)].lock().iter().filter(|entry| entry.device == DEVICE && entry.ino == 9).count();
        let name = open(9, 1, b"i");
        let mapping = name.clone();
        drop(name);
        assert_eq!(held(), 1);
        drop(mapping);
        assert_eq!(held(), 0);
    }
}
