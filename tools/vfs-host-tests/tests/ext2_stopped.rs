//! A mount whose disk refused a block twice (`kernel/src/fs/ext2/stopped.rs`):
//! what goes without the disk, and that its end does not wait for that. The
//! table of open files, their pages, and the release of a mount are the kernel's;
//! the disk and the mount's slot are stand-ins.
use super::live_inode::{LiveInodes, MountPin};
use crate::errno::Errno;
use crate::memory::file_map::{try_bind_host, HostBinding, HostFault, RemovedFrom};
use crate::syscall_errno::{EBUSY, ENOSPC};
use crate::vfs::*;
use crate::{attrs::InodeAttrs, tmpfs::Tmpfs};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

#[derive(Debug, PartialEq)]
pub enum Finalize { Idle, More }

/// The disk of a mount, with the claim that ends with it.
pub struct Disk { held: usize, read_only: AtomicBool }
static CLAIMED: AtomicUsize = AtomicUsize::new(0);
impl Drop for Disk {
    fn drop(&mut self) { CLAIMED.fetch_sub(1, Ordering::SeqCst); }
}
impl Disk {
    pub fn held(&self) -> usize { self.held }
    pub fn set_read_only(&self, read_only: bool) { self.read_only.store(read_only, Ordering::SeqCst); }
}
pub struct Stopped(AtomicBool);
impl Stopped {
    pub fn is_set(&self) -> bool { self.0.load(Ordering::SeqCst) }
}
/// A shrink, and whether a program waits for its end.
pub struct Shrink(bool);
impl Shrink {
    pub fn has_owner(&self) -> bool { self.0 }
}

pub struct Ext2Fs {
    pub mount_id: usize,
    pub mount_pin: MountPin,
    pub live_inodes: LiveInodes,
    pub shrink_reclaims: BTreeMap<u32, Shrink>,
    pub orphan_reclaims: BTreeMap<u32, ()>,
    pub revoked: bool,
    pub stopped: Stopped,
    pub device: Arc<Disk>,
}
impl Ext2Fs {
    pub fn fail_writes(&mut self) { self.stopped.0.store(true, Ordering::SeqCst); }
}

pub struct MountSlot {
    pub id: AtomicUsize,
    pub retired: AtomicBool,
    pub stacked: AtomicBool,
    pub stopped: AtomicBool,
    pub no_stores: AtomicBool,
    fs: Mutex<Option<Ext2Fs>>,
}
static SLOT: MountSlot = MountSlot {
    id: AtomicUsize::new(usize::MAX), retired: AtomicBool::new(false), stacked: AtomicBool::new(false),
    stopped: AtomicBool::new(false), no_stores: AtomicBool::new(false), fs: Mutex::new(None),
};
pub fn slot_for(_: MountPin) -> Result<&'static MountSlot, &'static str> { Ok(&SLOT) }
pub fn fs_write_raw(slot: &'static MountSlot) -> Result<MutexGuard<'static, Option<Ext2Fs>>, &'static str> {
    Ok(slot.fs.lock().unwrap_or_else(|poisoned| poisoned.into_inner()))
}
mod reclaim {
    pub fn forget(_: &super::Disk) {}
}
mod volume {
    use super::{fs_write_raw, MountSlot};
    use std::sync::{atomic::{AtomicUsize, Ordering}, Arc};
    pub static RETIRED: AtomicUsize = AtomicUsize::new(0);
    include!(concat!(env!("OUT_DIR"), "/ext2_release.rs"));
    pub fn retire(slot: &'static MountSlot) -> bool {
        slot.retired.store(true, Ordering::Release);
        RETIRED.fetch_add(1, Ordering::AcqRel);
        release(slot)
    }
    pub fn release_retired() -> bool { release(&super::SLOT) }
}

const MOUNT: MountPin = MountPin { mount_id: 1, instance: 1 };
/// The slot is one, and the tests take turns.
static TURN: Mutex<()> = Mutex::new(());

fn mount() -> MutexGuard<'static, ()> {
    let turn = TURN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    *fs_write_raw(&SLOT).unwrap() = None;
    CLAIMED.store(1, Ordering::SeqCst);
    SLOT.id.store(MOUNT.mount_id, Ordering::SeqCst);
    SLOT.no_stores.store(false, Ordering::SeqCst);
    SLOT.retired.store(false, Ordering::SeqCst);
    *fs_write_raw(&SLOT).unwrap() = Some(Ext2Fs {
        mount_id: 1, mount_pin: MOUNT, live_inodes: LiveInodes::new(), shrink_reclaims: BTreeMap::new(),
        orphan_reclaims: BTreeMap::new(), revoked: false, stopped: Stopped(AtomicBool::new(false)),
        device: Arc::new(Disk { held: 3, read_only: AtomicBool::new(false) }),
    });
    turn
}
fn with<T>(run: impl FnOnce(&mut Ext2Fs) -> T) -> T { run(fs_write_raw(&SLOT).unwrap().as_mut().unwrap()) }
fn settle() { while with(Ext2Fs::settle_stopped) == Finalize::More {} }

/// The files of another filesystem, which are mapped as ext2's are: a page has
/// its blocks before the first store, and a mount that has stopped takes none.
struct Reserving { files: Arc<Tmpfs>, full: AtomicBool, asked: AtomicUsize }
macro_rules! passed {
    ($(fn $name:ident($($arg:ident: $type:ty),*) -> $out:ty;)*) => {
        $(fn $name(&self, $($arg: $type),*) -> $out { self.files.$name($($arg),*) })*
    };
}
impl FileSystem for Reserving {
    fn has_stopped(&self) -> bool { SLOT.no_stores.load(Ordering::SeqCst) }
    fn reserves(&self) -> bool { true }
    fn reserve(&self, node: &VNode, page: u64) -> Result<(), Errno> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        if self.full.load(Ordering::SeqCst) { return Err(Errno(ENOSPC)); }
        node.map.note_reserved(page);
        Ok(())
    }
    passed! {
        fn kind() -> Result<&'static str, Errno>;
        fn root() -> Result<u64, Errno>;
        fn statfs() -> Result<StatFs, Errno>;
        fn sync() -> Result<(), Errno>;
        fn read_only() -> Result<bool, Errno>;
        fn max_file_size() -> Result<u64, Errno>;
        fn getattr(ino: u64) -> Result<NodeAttrs, Errno>;
        fn setattr(ino: u64, attrs: SetAttr) -> Result<(), Errno>;
        fn open(ino: u64) -> Result<Arc<VNode>, Errno>;
        fn lookup(dir: u64, name: &[u8]) -> Result<u64, Errno>;
        fn lookup_open(dir: &VNode, name: &[u8]) -> Result<Arc<VNode>, Errno>;
        fn touch(node: &VNode, read: bool) -> ();
        fn parent(dir: u64) -> Result<u64, Errno>;
        fn readdir(dir: u64, cookie: u64, sink: &mut dyn FnMut(DirEnt, u64) -> Result<bool, Errno>) -> Result<u64, Errno>;
        fn create(dir: u64, name: &[u8], node: NewNode<'_>) -> Result<u64, Errno>;
        fn create_open(dir: u64, name: &[u8], kind: NodeKind, check: &dyn Fn(NodeAttrs) -> Result<InodeAttrs, Errno>,
            prepare: &mut dyn FnMut(Arc<VNode>) -> Result<(), Errno>) -> Result<(), Errno>;
        fn link(ino: u64, dir: u64, name: &[u8], check: &LinkCheck<'_>) -> Result<(), Errno>;
        fn remove(dir: u64, name: &[u8], which: Remove) -> Result<(), Errno>;
        fn rename(from_dir: u64, from: &[u8], to_dir: u64, to: &[u8], mode: RenameMode, check: &RenameCheck<'_>)
            -> Result<(), Errno>;
        fn readlink(ino: u64) -> Result<Vec<u8>, Errno>;
        fn mapping_io(node: &VNode) -> Result<Box<dyn MappingIo>, Errno>;
    }
}

const PAGE: u64 = 4096;

/// A file of three pages that the mount has open, as something that is mapped.
fn file(files: &Arc<Reserving>) -> (super::live_inode::FileHandle, Arc<VNode>) {
    let new = NewNode::Regular { attrs: InodeAttrs::new(0o600, 0, 0) };
    let ino = files.files.create(files.files.root().unwrap(), b"f", new).unwrap();
    let node = files.files.open(ino).unwrap();
    let request = WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: false };
    files.files.write(&node, request, &[1; 3 * PAGE as usize]).unwrap();
    let handle = with(|fs| fs.live_inodes.pin(MOUNT, ino as u32, 3 * PAGE, 0)).unwrap();
    let mapped = VNode::shared(node.mount, node.ino, node.incarnation, node.size.clone(), Default::default(),
        files.clone(), handle.map.clone(), Arc::new(handle.clone()));
    (handle, Arc::new(mapped))
}
fn files(id: usize) -> Arc<Reserving> {
    let files = Tmpfs::new(id, mount_request::TmpfsOptions::default(), crate::statfs_support::BY_ROOT, false).unwrap();
    Arc::new(Reserving { files, full: AtomicBool::new(false), asked: AtomicUsize::new(0) })
}
fn map(node: &Arc<VNode>, writable: bool) -> Result<HostBinding, Errno> {
    try_bind_host(node.clone(), 3 * PAGE, true, writable, true)
}

/// A full disk is SIGBUS for the store that needs a block, and an error for
/// nobody else.
#[test]
fn a_store_waits_for_its_blocks_and_a_full_disk_refuses_it() {
    let _turn = mount();
    let files = files(4_714_010);
    let (_handle, node) = file(&files);
    let mapping = map(&node, true).unwrap();
    assert_eq!(mapping.load(0), Ok(1));
    assert!(!node.map.has_dirty(), "a page that was only read is written");
    assert_eq!(files.asked.load(Ordering::SeqCst), 0, "a read asks for blocks");
    mapping.store(0, 7).unwrap();
    mapping.store(1, 8).unwrap();
    assert_eq!(files.asked.load(Ordering::SeqCst), 1);
    files.full.store(true, Ordering::SeqCst);
    assert_eq!(mapping.store(PAGE, 7), Err(HostFault::Sigbus));
    mapping.store(2, 9).unwrap();
    assert_eq!((mapping.load(0), mapping.load(2), mapping.load(PAGE)), (Ok(7), Ok(9), Ok(1)));
}

/// The bytes past a file's end have no blocks, so they are asked for again when
/// it has grown over them.
#[test]
fn a_page_that_was_cut_asks_for_its_blocks_again() {
    let _turn = mount();
    let files = files(4_714_011);
    let (_handle, node) = file(&files);
    let mapping = map(&node, true).unwrap();
    mapping.store(PAGE, 7).unwrap();
    node.map.prepare_resize(3 * PAGE, PAGE + 10).unwrap();
    node.map.transition(PAGE + 10);
    assert!(!mapping.has_leaf(1), "a store goes on without a fault");
    mapping.store(PAGE + 1, 8).unwrap();
    assert_eq!(files.asked.load(Ordering::SeqCst), 2);
    assert_eq!((mapping.load(PAGE), mapping.load(PAGE + 1)), (Ok(7), Ok(8)));
}

/// So have the new blocks of the page that a growth begins in.
#[test]
fn a_page_that_grew_asks_for_its_new_blocks() {
    let _turn = mount();
    let files = files(4_714_015);
    let (_handle, node) = file(&files);
    node.map.prepare_resize(3 * PAGE, PAGE + 10).unwrap();
    node.map.transition(PAGE + 10);
    let mapping = map(&node, true).unwrap();
    mapping.store(PAGE, 7).unwrap();
    node.map.prepare_resize(PAGE + 10, 2 * PAGE).unwrap();
    node.map.transition(2 * PAGE);
    assert!(!mapping.has_leaf(1), "a store goes on without a fault");
    mapping.store(2 * PAGE - 1, 8).unwrap();
    assert_eq!(files.asked.load(Ordering::SeqCst), 2);
    assert_eq!((mapping.load(PAGE), mapping.load(2 * PAGE - 1)), (Ok(7), Ok(8)));
}

/// What the kernel stores there with a fault that may not wait is kept, and the
/// program's own store asks for the blocks all the same.
#[test]
fn a_copy_that_may_not_wait_leaves_the_page_without_stores() {
    let _turn = mount();
    let files = files(4_714_016);
    let (_handle, node) = file(&files);
    let mapping = map(&node, true).unwrap();
    assert!(mapping.store_unwaited(PAGE - 2, &[7; 2]));
    assert!(node.map.has_dirty() && !mapping.has_leaf(0));
    assert_eq!((mapping.load(PAGE - 1), mapping.load(PAGE)), (Ok(7), Ok(1)));
    assert_eq!(files.asked.load(Ordering::SeqCst), 0);
    mapping.store(0, 8).unwrap();
    assert_eq!(files.asked.load(Ordering::SeqCst), 1);
    assert!(!mapping.store_unwaited(3 * PAGE, &[7]), "past the end of the file");
    with(|fs| fs.fail_writes());
    settle();
    assert!(!mapping.store_unwaited(0, &[9]), "the disk takes no more");
}

#[test]
fn a_stopped_mount_takes_no_store_and_shows_what_was_stored() {
    let _turn = mount();
    let files = files(4_714_012);
    let (_handle, node) = file(&files);
    let mapping = map(&node, true).unwrap();
    mapping.store(0, 7).unwrap();
    with(|fs| fs.fail_writes());
    settle();
    assert!(!mapping.has_leaf(0), "a store goes on without a fault");
    assert_eq!(mapping.store(0, 8), Err(HostFault::Sigbus));
    assert_eq!((mapping.load(0), mapping.load(PAGE)), (Ok(7), Ok(1)));
    // Cut in memory, and not on the disk: what is left is still shown.
    node.map.prepare_resize(3 * PAGE, PAGE).unwrap();
    node.map.transition(PAGE);
    assert_eq!((mapping.load(0), mapping.load(PAGE)), (Ok(7), Err(HostFault::Sigbus)));
    let Err(error) = map(&node, true) else { panic!("mapped for writing") };
    assert_eq!(error, Errno(EBUSY), "the host's mmap has one error");
    assert_eq!(map(&node, false).unwrap().load(0), Ok(7));
}

/// Files and directories without a name go at once, with their pages, and each
/// of them lets go of the directory that it was in. The shrink that a program
/// waits for stays until that has its error.
#[test]
fn what_nobody_can_see_goes_without_the_disk() {
    let _turn = mount();
    let files = files(4_714_013);
    let (handle, node) = file(&files);
    let mapping = map(&node, true).unwrap();
    for page in 0..3 { mapping.store(page * PAGE, 7).unwrap(); }
    drop((mapping, node));
    // A directory in a directory, both removed while they were open.
    let table = |ino| with(|fs| fs.live_inodes.pin(MOUNT, ino, 0, 0)).unwrap();
    let (parent, child) = (table(5000), table(5001));
    let from = RemovedFrom::new(5000, parent.object.key.incarnation, b"d", Some(Arc::new(parent.clone()))).unwrap();
    child.map.set_removed(from);
    for removed in [&handle, &parent, &child] { removed.object.orphan.store(true, Ordering::SeqCst); }
    let pages = handle.map.clone();
    with(|fs| {
        fs.shrink_reclaims = [(20, Shrink(true)), (21, Shrink(false))].into();
        fs.orphan_reclaims = [(22, ())].into();
        fs.fail_writes();
    });
    settle();
    assert!(pages.has_dirty(), "an open file lost what was written to it");
    drop((handle, parent, child));
    settle();
    assert!(!pages.nonempty() && !pages.has_dirty(), "pages that nobody can see stay");
    with(|fs| {
        for ino in [5000, 5001] { assert!(fs.live_inodes.get(ino).is_none(), "{ino} stays"); }
        assert_eq!(fs.shrink_reclaims.keys().copied().collect::<Vec<_>>(), [20]);
        assert!(fs.orphan_reclaims.is_empty());
    });
    assert!(super::stopped::give_up(MOUNT, false));
    assert!(volume::retire(&SLOT), "a removed directory keeps the mount");
    assert_eq!(CLAIMED.load(Ordering::SeqCst), 0);
}

#[test]
fn a_mount_that_is_given_up_leaves_with_its_claim() {
    // Not one that is well, unless it is forced.
    for (stopped, forced, gives) in [(false, false, false), (true, false, true), (false, true, true), (true, true, true)] {
        let _turn = mount();
        let files = files(4_714_014);
        let (handle, node) = file(&files);
        let mapping = map(&node, true).unwrap();
        mapping.store(0, 7).unwrap();
        if stopped { with(|fs| fs.fail_writes()); }
        assert_eq!(super::stopped::give_up(MOUNT, forced), gives);
        if !gives { continue; }
        with(|fs| assert!(fs.stopped.is_set() && fs.device.read_only.load(Ordering::SeqCst)));
        // A lazy unmount: the mapping has the file until its program ends.
        assert!(!volume::retire(&SLOT));
        settle();
        assert_eq!((mapping.store(0, 8), mapping.load(0)), (Err(HostFault::Sigbus), Ok(7)));
        assert_eq!(CLAIMED.load(Ordering::SeqCst), 1);
        let pages = handle.map.clone();
        drop((mapping, node, handle));
        assert!(volume::release_retired(), "the last user did not end the mount");
        assert!(!pages.nonempty() && fs_write_raw(&SLOT).unwrap().is_none());
        assert_eq!(CLAIMED.load(Ordering::SeqCst), 0, "the disk cannot be mounted again");
        assert_eq!((SLOT.id.load(Ordering::SeqCst), SLOT.no_stores.load(Ordering::SeqCst)), (usize::MAX, false));
    }
}
