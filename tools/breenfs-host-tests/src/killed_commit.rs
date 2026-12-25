//! What latched a mount read-only at the kill of a process inside fsync.
//!
//! A disk may end a request of a killed thread while the request waits for its
//! turn, unless the thread is in a kill-custody section (`block::held`). And an
//! inode the front end's overlay dropped must not stay cached with the block
//! count it had there: the file's next drain subtracts the blocks it replaces.
use super::*;
use super::fill_interface::{during_publication, YieldWait};
use crate::task::thread::{kill_ends_wait, KILLED};
use std::sync::{atomic::{AtomicBool, AtomicUsize}, Mutex as HostMutex};

const ROOT_DIR: u64 = 2;
const PAGES: usize = 4;
type Fs = BreenFs<YieldWait>;

/// A disk with a queue ahead of each write and flush: a kill ends the wait of
/// a thread that is in no section but its syscall's, as the drivers do.
struct Disk {
    bytes: HostMutex<Vec<u8>>,
    /// Requests a pending kill met, and those it ended.
    killed: AtomicUsize,
    refused: AtomicUsize,
    broken: AtomicBool,
}

impl Disk {
    fn turn(&self) -> Result<(), BlockError> {
        if self.broken.load(Ordering::Relaxed) {
            return Err(BlockError::IoError);
        }
        self.killed.fetch_add(usize::from(KILLED.get()), Ordering::Relaxed);
        if kill_ends_wait() {
            self.refused.fetch_add(1, Ordering::Relaxed);
            return Err(BlockError::KillClaimed);
        }
        Ok(())
    }
}

impl BlockDevice for Disk {
    fn block_size(&self) -> usize { BLOCK_SIZE }
    fn num_blocks(&self) -> u64 { (self.bytes.lock().unwrap().len() / BLOCK_SIZE) as u64 }
    fn read_block(&self, block: u64, bytes: &mut [u8]) -> Result<(), BlockError> {
        let at = block as usize * BLOCK_SIZE;
        bytes.copy_from_slice(&self.bytes.lock().unwrap()[at..at + bytes.len()]);
        Ok(())
    }
    fn write_block(&self, block: u64, bytes: &[u8]) -> Result<(), BlockError> {
        self.turn()?;
        let at = block as usize * BLOCK_SIZE;
        self.bytes.lock().unwrap()[at..at + bytes.len()].copy_from_slice(bytes);
        Ok(())
    }
    fn flush(&self) -> Result<(), BlockError> { self.turn() }
}

/// A journalled mount with an open file `f` of `PAGES` pages in the open
/// generation: its create and its writes are the front end's.
fn volume(id: usize) -> (Arc<Fs>, Arc<Disk>, Arc<VNode>) {
    let disk = Arc::new(Disk {
        bytes: HostMutex::new(crate::test_image::image()),
        killed: AtomicUsize::new(0),
        refused: AtomicUsize::new(0),
        broken: AtomicBool::new(false),
    });
    let chosen = super::super::recover::recover(disk.as_ref(), true).unwrap();
    super::super::journal_apply::add_region(disk.as_ref(), chosen, 2048).unwrap().unwrap();
    let fs = BreenFs::mount_writable(disk.clone(), Arc::new(BufferCache::new(YieldWait)), id, 1).unwrap();
    assert!(fs.inner.state.lock().files.front.is_some(), "a journalled writable mount has the front end");
    let mut node = None;
    fs.create_open(ROOT_DIR, b"f", NodeKind::Regular, &|_| Ok(InodeAttrs::new(0o644, 0, 0)),
        &mut |prepared| { node = Some(prepared); Ok(()) }).unwrap();
    let node = node.unwrap();
    write(&fs, &node, b'A');
    (fs, disk, node)
}

fn write(fs: &Fs, node: &VNode, byte: u8) {
    let req = WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: false };
    let bytes = [byte; PAGES * BLOCK_SIZE];
    assert_eq!(fs.write(node, req, &bytes).map(|written| written.bytes), Ok(bytes.len()));
}

fn commit(fs: &Fs) -> Result<bool, Errno> {
    let generation = fs.inner.state.lock().durable.generation + 1;
    fs.commit_generation_up_to(0, generation, true)
}

fn recovered(disk: &Disk, id: usize) -> Vec<u8> {
    let copy = Disk {
        bytes: HostMutex::new(disk.bytes.lock().unwrap().clone()),
        killed: AtomicUsize::new(0),
        refused: AtomicUsize::new(0),
        broken: AtomicBool::new(false),
    };
    let fs = BreenFs::mount_writable(Arc::new(copy), Arc::new(BufferCache::new(YieldWait)), id, 1).unwrap();
    let node = fs.open(fs.lookup(ROOT_DIR, b"f").unwrap()).unwrap();
    let mut bytes = alloc::vec![0; PAGES * BLOCK_SIZE];
    assert_eq!(fs.read(&node, 0, &mut bytes), Ok(bytes.len()));
    bytes
}

/// The kill is pending from before the call's first request, the worst place.
fn killed<T>(during: impl FnOnce() -> T) -> T {
    KILLED.set(true);
    let result = during();
    KILLED.set(false);
    result
}

#[test]
fn a_killed_fsync_writes_its_journal_entry_and_leaves_the_mount_writable() {
    let (fs, disk, node) = volume(20_261_225_01);
    let entries = |fs: &Fs| fs.inner.state.lock().journal.as_ref().map(|journal| journal.entries);
    let before = entries(&fs);
    assert_eq!(killed(|| fs.fsync(&node, false)), Ok(()));
    assert_eq!(fs.failure(), None);
    assert_ne!(entries(&fs), before, "the fsync did not take the journal");
    assert!(disk.killed.load(Ordering::Relaxed) >= 2, "an entry is a write and a flush");
    assert_eq!(disk.refused.load(Ordering::Relaxed), 0);
    assert!(recovered(&disk, 20_261_225_02).iter().all(|&byte| byte == b'A'));
}

#[test]
fn a_killed_commit_writes_its_generation_and_leaves_the_mount_writable() {
    let (fs, disk, node) = volume(20_261_225_03);
    assert_eq!(killed(|| commit(&fs)), Ok(true));
    assert_eq!(fs.failure(), None);
    assert!(disk.killed.load(Ordering::Relaxed) >= 3, "data, nodes, and a superblock");
    assert_eq!(disk.refused.load(Ordering::Relaxed), 0);
    write(&fs, &node, b'B');
    assert_eq!(fs.sync(), Ok(()));
    assert!(recovered(&disk, 20_261_225_04).iter().all(|&byte| byte == b'B'));
}

#[test]
fn a_disk_error_under_a_killed_fsync_still_latches() {
    let (fs, disk, node) = volume(20_261_225_05);
    disk.broken.store(true, Ordering::Relaxed);
    assert_eq!(killed(|| fs.fsync(&node, false)), Err(Errno(EIO)));
    assert!(fs.failure().is_some());
    assert_eq!(fs.read_only(), Ok(true));
}

/// The stored block count of `f`, which the front end leaves to the drain.
fn stored_blocks(fs: &Fs, node: &VNode) -> u64 {
    fs.inner.state.lock().files.files.inode(node.ino).unwrap().nblocks
}

fn rewrite_drains(fs: &Fs, node: &VNode) {
    write(fs, node, b'D');
    assert_eq!(commit(fs), Ok(true), "the drain replaces the file's blocks");
    assert_eq!(fs.failure(), None);
    assert_eq!(stored_blocks(fs, node), PAGES as u64);
}

/// The overlay keeps the inode that N+1 wrote while N's drain, on its own
/// copy, gave the file its blocks. A settle then empties the overlay.
#[test]
fn a_settled_front_end_leaves_no_inode_from_before_the_drain() {
    let (fs, _, node) = volume(20_261_225_06);
    let (live, file) = (fs.clone(), node.clone());
    during_publication(&fs, move || write(&live, &file, b'B'));
    write(&fs, &node, b'C');
    assert!(fs.inner.state.lock().files.front_inode(node.ino).is_some(), "the overlay holds N+1's inode");
    fs.create(ROOT_DIR, b"d", NewNode::Directory { attrs: InodeAttrs::new(0o755, 0, 0) }).unwrap();
    assert!(fs.inner.state.lock().files.front_inode(node.ino).is_none(), "a directory's create settles the front end");
    rewrite_drains(&fs, &node);
}

/// The same, with the overlay emptied by the install of N+1, which has no page
/// of the file to drain: only its mode changed while N was frozen.
#[test]
fn an_installed_generation_leaves_no_inode_from_before_the_drain() {
    let (fs, _, node) = volume(20_261_225_07);
    let (live, ino) = (fs.clone(), node.ino);
    during_publication(&fs, move || live.setattr(ino, SetAttr { mode: Some(0o600), ..SetAttr::default() }).unwrap());
    assert!(fs.inner.state.lock().files.front_inode(ino).is_some(), "the overlay holds N+1's inode");
    fs.getattr(ino).unwrap();
    assert_eq!(commit(&fs), Ok(true));
    assert!(fs.inner.state.lock().files.front_inode(ino).is_none(), "N+1's install empties the overlay");
    rewrite_drains(&fs, &node);
}
