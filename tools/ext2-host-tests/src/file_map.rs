//! What ext2 sees of the cache of an open file (kernel/src/memory/file_map.rs): its
//! clean pages, all mapped, the size that it knows, and the pages that nobody can
//! use until they are read again. As there, a file that grows has zeros behind its
//! old end, and only a page before the end is read again.
use super::{recorded, Ext2Fs, LiveInode};
use alloc::sync::Arc;
use std::{cell::RefCell, collections::{BTreeMap, BTreeSet}, sync::Mutex};

const PAGE: u64 = 4096;

std::thread_local! {
    /// The one file of the thread that has pages in memory.
    pub static OPEN: RefCell<Option<Arc<LiveInode>>> = const { RefCell::new(None) };
}

#[derive(Default)]
pub struct Pages {
    pub size: u64,
    pub pages: BTreeMap<u64, Vec<u8>>,
    pub poisoned: BTreeSet<u64>,
}

#[derive(Default)]
pub struct FileMap(pub Mutex<Pages>);

impl FileMap {
    pub fn restore_disk_epoch(&self, _epoch: u64) {}

    pub fn set_removed<T: 'static>(&self, from: T) { recorded::set(from) }

    pub fn keeps_above(&self, _above: &FileMap) -> bool { true }

    pub fn has_dirty(&self) -> bool { false }

    pub fn note_disk_write(&self, _epoch: u64) -> u64 { 0 }

    pub fn prepare_write(&self, _offset: u64, _len: usize) -> Result<(), &'static str> { Ok(()) }

    pub fn commit_write(&self, offset: u64, bytes: &[u8]) {
        let mut inner = self.0.lock().unwrap();
        for (at, byte) in (offset..).zip(bytes) {
            if let Some(page) = inner.pages.get_mut(&(at / PAGE)) { page[(at % PAGE) as usize] = *byte; }
        }
    }

    pub fn invalidate(&self, offset: u64, len: u64) {
        let mut inner = self.0.lock().unwrap();
        for page in offset / PAGE..(offset + len).div_ceil(PAGE) {
            inner.pages.remove(&page);
            inner.poisoned.insert(page);
        }
    }

    pub fn repair(&self, fs: &Ext2Fs, ino: u64) {
        let mut inner = self.0.lock().unwrap();
        let again: Vec<u64> = inner.poisoned.range(..inner.size.div_ceil(PAGE)).copied().collect();
        for page in again {
            let inode = fs.read_inode(ino as u32).unwrap();
            let Ok(mut bytes) = fs.read_file_range(&inode, page * PAGE, PAGE as usize) else { continue };
            bytes.resize(PAGE as usize, 0);
            inner.pages.insert(page, bytes);
            inner.poisoned.remove(&page);
        }
    }

    pub fn transition(&self, size: u64) {
        let mut inner = self.0.lock().unwrap();
        let old = core::mem::replace(&mut inner.size, size);
        let boundary = old.min(size);
        if old == size { return }
        if let Some(page) = inner.pages.get_mut(&(boundary / PAGE)) {
            page[(boundary % PAGE) as usize..].fill(0);
        }
        for page in old.div_ceil(PAGE)..size.div_ceil(PAGE) {
            if !inner.poisoned.contains(&page) { inner.pages.insert(page, vec![0; PAGE as usize]); }
        }
        inner.pages.retain(|page, _| *page < size.div_ceil(PAGE));
    }
}
