//! Sparse shared storage. Allocations and page zeroing run outside object/PM locks.
use crate::fs::attrs::{Kgid, Kuid};
use crate::fs::vfs::attributes::{change_metadata, timestamp_change, AttributeChange, TimesAccess};
use crate::fs::vfs::Timestamp;
use crate::irq_safe_mutex::IrqSafeMutex;
#[cfg(target_arch = "aarch64")]
use crate::memory::arch_stub::{PhysFrame, Size4KiB};
use crate::syscall::errno::{EAGAIN, EBUSY, EINTR, EINVAL, ENOMEM, ENOSPC, EPERM, ETXTBSY};
use crate::sync::{Progress, SleepGuard, SleepLock};
use crate::syscall::memory_common::{self, PAGE_SIZE};
use alloc::{boxed::Box, sync::Arc};
use core::sync::atomic::{AtomicI32, AtomicI64, AtomicU64, AtomicUsize, Ordering};
#[cfg(target_arch = "x86_64")]
use x86_64::structures::paging::{PhysFrame, Size4KiB};

/// A page frame of a shared object, as `frame_at` returns it and `release_frame` takes it
/// (for the window interface, `crate::window`).
pub(crate) type Frame = PhysFrame<Size4KiB>;

static NEXT_INO: AtomicU64 = AtomicU64::new(0x100000);

// Compressed binary radix tree: two fallible nodes per resident page at most.
// Branch bits strictly decrease, bounding find/insert/split/drop to 51 levels
// for the page indices of an i64-sized object, independent of touch order.
struct PageNode {
    index: u64,
    bit: u64,
    count: u64,
    frame: Option<PhysFrame<Size4KiB>>,
    left: Option<Box<PageNode>>,
    right: Option<Box<PageNode>>,
}
impl Drop for PageNode {
    fn drop(&mut self) {
        if let Some(frame) = self.frame {
            release_frame(frame);
        }
    }
}
fn find(root: &Option<Box<PageNode>>, index: u64) -> Option<PhysFrame<Size4KiB>> {
    let mut node = root.as_deref();
    while let Some(n) = node {
        if n.bit == 0 {
            return (n.index == index).then_some(n.frame).flatten();
        }
        node = if index & n.bit == 0 {
            n.left.as_deref()
        } else {
            n.right.as_deref()
        };
    }
    None
}
/// The lowest index from `first` on of a page that is there.
fn next(root: &Option<Box<PageNode>>, first: u64) -> Option<u64> {
    let mut node = root.as_deref()?;
    // The subtree after the last turn to the left holds the indices that follow.
    let mut after = None;
    loop {
        if node.index >= first {
            return Some(node.index);
        }
        if node.bit == 0 {
            return after;
        }
        // Lower than `first` is the subtree's lowest index, so the left half may
        // end before `first`, and the right half begins at its own lowest index.
        let right = node.right.as_deref()?;
        if right.index <= first {
            node = right;
        } else {
            after = Some(right.index);
            node = node.left.as_deref()?;
        }
    }
}
fn refresh(node: &mut PageNode) {
    node.index = node.left.as_ref().map_or(node.index, |n| n.index);
    node.count =
        node.left.as_ref().map_or(0, |n| n.count) + node.right.as_ref().map_or(0, |n| n.count);
}
fn insert(root: &mut Option<Box<PageNode>>, node: Box<PageNode>, mut branch: Box<PageNode>) {
    let Some(top) = root.as_ref() else {
        *root = Some(node);
        return;
    };
    let diff = top.index ^ node.index;
    let bit = if diff == 0 {
        0
    } else {
        1u64 << (63 - diff.leading_zeros())
    };
    // A node whose highest difference from the subtree's lowest index is at or below the
    // subtree's branch bit belongs inside it; a second branch on the same bit would hide the
    // subtree's right half from `find`.
    if top.bit >= bit {
        let top = root.as_mut().unwrap();
        if node.index & top.bit == 0 {
            insert(&mut top.left, node, branch);
        } else {
            insert(&mut top.right, node, branch);
        }
        refresh(top);
    } else {
        branch.bit = bit;
        if node.index & bit == 0 {
            branch.left = Some(node);
            branch.right = root.take();
        } else {
            branch.left = root.take();
            branch.right = Some(node);
        }
        refresh(&mut branch);
        *root = Some(branch);
    }
}
// Only one branch per level straddles first. Detached subtrees are freed
// after releasing inner, never while interrupts are masked.
fn split(
    root: Option<Box<PageNode>>,
    first: u64,
) -> (Option<Box<PageNode>>, Option<Box<PageNode>>) {
    let Some(mut node) = root else {
        return (None, None);
    };
    if node.bit == 0 {
        return if node.index < first {
            (Some(node), None)
        } else {
            (None, Some(node))
        };
    }
    let low = node.index & !(node.bit | (node.bit - 1));
    if first <= low {
        return (None, Some(node));
    }
    if first > low | node.bit | (node.bit - 1) {
        return (Some(node), None);
    }
    if first <= low | node.bit {
        let (keep, remove) = split(node.left.take(), first);
        if remove.is_some() {
            node.left = remove;
            refresh(&mut node);
            (keep, Some(node))
        } else {
            (keep, node.right.take())
        }
    } else {
        let (keep, remove) = split(node.right.take(), first);
        if keep.is_some() {
            node.right = keep;
            refresh(&mut node);
            (Some(node), remove)
        } else {
            (node.left.take(), remove)
        }
    }
}

/// The seals of a file (fcntl(2), "File Sealing"), each of which stays.
pub(crate) mod seal {
    /// No further seal.
    pub(crate) const SEAL: u32 = 0x01;
    pub(crate) const SHRINK: u32 = 0x02;
    pub(crate) const GROW: u32 = 0x04;
    pub(crate) const WRITE: u32 = 0x08;
    /// No new write, while a mapping that writes already goes on.
    pub(crate) const FUTURE_WRITE: u32 = 0x10;
    /// The execute bits stay as they are.
    pub(crate) const EXEC: u32 = 0x20;
    pub(super) const ALL: u32 = 0x3f;
}

struct ShmInner {
    size: u64,
    pages: Option<Box<PageNode>>,
    mode: u32,
    uid: Kuid,
    gid: Kgid,
    links: u32,
    /// The size that a resize in progress makes it (`Resize`).
    resizing: Option<u64>,
    generation: u64,
    seals: u32,
    /// The opens that write it (`Writer`), or as a negative number the
    /// processes that run it (`Running`): there are never both (ETXTBSY).
    users: i32,
    times: Times,
}

/// What stat(2) shows. Reads do not move the first, and neither do accesses
/// through a mapping the second.
#[derive(Clone, Copy)]
pub(crate) struct Times {
    pub(crate) accessed: Timestamp,
    pub(crate) modified: Timestamp,
    pub(crate) changed: Timestamp,
}

fn now() -> Timestamp {
    let (sec, nsec) = crate::time::get_real_time_ns();
    Timestamp { sec, nsec: nsec as u32 }
}

impl ShmInner {
    fn was_modified(&mut self) {
        self.times.modified = now();
        self.times.changed = self.times.modified;
    }
    /// The bytes from `offset` to `end` of the pages that are there become 0.
    fn zero(&self, offset: u64, end: u64) {
        let Some(frame) = find(&self.pages, offset / PAGE_SIZE) else {
            return;
        };
        // SAFETY: the frame is the object's, whose lock is held, and the range lies in its page.
        unsafe {
            core::ptr::write_bytes(
                (crate::memory::physical_memory_offset().as_u64() + frame.start_address().as_u64() + offset % PAGE_SIZE)
                    as *mut u8,
                0,
                (end - offset) as usize,
            );
        }
    }
    /// Writes through an existing mapping past EOF must not become file data.
    fn zero_tail(&self, tail: u64) {
        let offset = tail % PAGE_SIZE;
        if offset == 0 {
            return;
        }
        if let Some(frame) = find(&self.pages, tail / PAGE_SIZE) {
            unsafe {
                core::ptr::write_bytes(
                    (crate::memory::physical_memory_offset().as_u64()
                        + frame.start_address().as_u64()
                        + offset) as *mut u8,
                    0,
                    (PAGE_SIZE - offset) as usize,
                );
                #[cfg(target_arch = "aarch64")]
                core::arch::asm!("dsb ishst", options(nostack, preserves_flags));
            }
        }
    }
}

/// Anonymous backing also used by System V segments.
pub struct ShmObject {
    ino: u64,
    inner: IrqSafeMutex<ShmInner>,
    /// Held for one read of the bytes, and for the whole of a call that writes
    /// them, cuts the file, punches a hole in it, gives it its pages, or seals
    /// it. It sleeps: a large write copies from the caller's memory meanwhile.
    io: SleepLock<()>,
    /// Moves when a resize ends, on every way out of it. A fault and a
    /// population sleep here while the size changes.
    resized: Progress,
    maps: AtomicUsize,
    /// The shared mappings that may write, or may be made to (mprotect(2)).
    /// It grows from 0 under `inner` only, where no seal forbids it.
    writing_maps: AtomicUsize,
    /// The shmat calls that have found the segment and not yet returned.
    attaching: AtomicUsize,
    atime: AtomicI64,
    dtime: AtomicI64,
    lpid: AtomicI32,
}
/// A resize in progress. No page of the object is given out from its start to
/// its end, and its end, on success or not, wakes whoever waits for that.
struct Resize<'a>(&'a ShmObject);
impl<'a> Resize<'a> {
    /// Begin one to `len`, with the I/O guard held, which leaves no room for a
    /// second. The size until now is returned too.
    fn begin(object: &'a ShmObject, len: u64) -> (Self, u64) {
        let mut inner = object.inner.lock();
        debug_assert!(inner.resizing.is_none(), "a resize without the I/O guard");
        inner.resizing = Some(len);
        inner.generation = inner.generation.wrapping_add(1);
        (Self(object), inner.size)
    }
}
impl Drop for Resize<'_> {
    fn drop(&mut self) {
        self.0.inner.lock().resizing = None;
        self.0.resized.advance();
    }
}
/// A shmat in progress on an object, which holds it.
pub(crate) struct Attaching(Arc<ShmObject>);
impl core::ops::Deref for Attaching {
    type Target = Arc<ShmObject>;
    fn deref(&self) -> &Arc<ShmObject> {
        &self.0
    }
}
impl Drop for Attaching {
    fn drop(&mut self) {
        self.0.attaching.fetch_sub(1, Ordering::Release);
    }
}
/// An open of a file that may write it. A program is not run meanwhile, as one
/// that runs is not opened to write (ETXTBSY: open(2), execve(2)).
pub(crate) struct Writer(Arc<ShmObject>);
impl Writer {
    pub(crate) fn new(object: &Arc<ShmObject>) -> Result<Self, u64> {
        let mut inner = object.inner.lock();
        if inner.users < 0 {
            return Err(ETXTBSY as u64);
        }
        inner.users += 1;
        Ok(Self(object.clone()))
    }
}
impl Drop for Writer {
    fn drop(&mut self) {
        self.0.inner.lock().users -= 1;
    }
}
/// A file that a process runs.
#[derive(Debug)]
pub(crate) struct Running(Arc<ShmObject>);
impl Running {
    pub(crate) fn new(object: &Arc<ShmObject>) -> Result<Self, u64> {
        let mut inner = object.inner.lock();
        if inner.users > 0 {
            return Err(ETXTBSY as u64);
        }
        inner.users -= 1;
        Ok(Self(object.clone()))
    }
    pub(crate) fn object(&self) -> &Arc<ShmObject> {
        &self.0
    }
}
impl Drop for Running {
    fn drop(&mut self) {
        self.0.inner.lock().users += 1;
    }
}
/// Counted as a shared mapping that writes while one is being made.
pub(crate) struct WritingMap<'a>(&'a ShmObject);
impl Drop for WritingMap<'_> {
    fn drop(&mut self) {
        self.0.writing_maps.fetch_sub(1, Ordering::AcqRel);
    }
}
impl Drop for ShmObject {
    fn drop(&mut self) {
        use crate::fs::notify;
        if notify::wanted(notify::ANY) {
            notify::shared_ended(self);
        }
    }
}
impl core::fmt::Debug for ShmObject {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ShmObject").field("ino", &self.ino).finish()
    }
}

pub fn page_count(size: u64) -> Result<usize, u64> {
    if size > i64::MAX as u64 {
        return Err(EINVAL as u64);
    }
    usize::try_from(size.div_ceil(PAGE_SIZE)).map_err(|_| ENOMEM as u64)
}
pub(crate) fn release_frame(frame: PhysFrame<Size4KiB>) {
    if crate::memory::frame_metadata::frame_decref(frame) {
        crate::memory::frame_allocator::deallocate_frame(frame);
    }
}
impl ShmObject {
    pub fn new(size: u64, mode: u32, uid: Kuid, gid: Kgid) -> Result<Arc<ShmObject>, u64> {
        page_count(size)?;
        let now = now();
        Arc::try_new(Self {
            ino: NEXT_INO.fetch_add(1, Ordering::Relaxed),
            inner: IrqSafeMutex::new(ShmInner {
                size,
                pages: None,
                mode: mode & 0o7777,
                uid,
                gid,
                links: 1,
                resizing: None,
                generation: 0,
                seals: seal::SEAL,
                users: 0,
                times: Times { accessed: now, modified: now, changed: now },
            }),
            io: SleepLock::new(()),
            resized: Progress::new(),
            maps: AtomicUsize::new(0),
            writing_maps: AtomicUsize::new(0),
            attaching: AtomicUsize::new(0),
            atime: AtomicI64::new(0),
            dtime: AtomicI64::new(0),
            lpid: AtomicI32::new(0),
        })
        .map_err(|_| ENOMEM as u64)
    }
    pub fn size(&self) -> u64 {
        self.inner.lock().size
    }
    pub(crate) fn seals(&self) -> u32 {
        self.inner.lock().seals
    }
    /// The seals of a new object, which nobody else has yet.
    pub(crate) fn start_seals(&self, seals: u32) {
        self.inner.lock().seals = seals;
    }
    /// fcntl(2), F_ADD_SEALS: EPERM once F_SEAL_SEAL is there, and EBUSY for
    /// F_SEAL_WRITE while a shared mapping may write. Sealing the execute bits
    /// of a program seals its bytes too. A write that has begun ends first.
    pub(crate) fn add_seals(&self, seals: u32) -> Result<(), u64> {
        if seals & !seal::ALL != 0 {
            return Err(EINVAL as u64);
        }
        let _io = self.io_guard();
        let mut inner = self.inner.lock();
        if inner.seals & seal::SEAL != 0 {
            return Err(EPERM as u64);
        }
        let seals = if seals & seal::EXEC != 0 && inner.mode & 0o111 != 0 {
            seals | seal::SHRINK | seal::GROW | seal::WRITE | seal::FUTURE_WRITE
        } else {
            seals
        };
        if seals & !inner.seals & seal::WRITE != 0 && self.writing_maps.load(Ordering::Acquire) != 0 {
            return Err(EBUSY as u64);
        }
        inner.seals |= seals;
        Ok(())
    }
    /// Leave to make a shared mapping that may write; None under a seal
    /// against writes. Until it is dropped no such seal is added.
    pub(crate) fn writing_map(&self) -> Option<WritingMap<'_>> {
        let inner = self.inner.lock();
        if inner.seals & (seal::WRITE | seal::FUTURE_WRITE) != 0 {
            return None;
        }
        self.writing_maps.fetch_add(1, Ordering::AcqRel);
        Some(WritingMap(self))
    }
    /// Read from `at` up to the file's end, with the I/O guard held.
    pub(crate) fn read_locked(&self, at: u64, bytes: &mut [u8]) -> usize {
        let len = (bytes.len() as u64).min(self.size().saturating_sub(at)) as usize;
        bytes[..len].fill(0);
        let mut done = 0;
        while done < len {
            let offset = at + done as u64;
            let part = (len - done).min((PAGE_SIZE - offset % PAGE_SIZE) as usize);
            if let Some(frame) = self.frame_at(offset) {
                // SAFETY: frame_at holds the frame until release_frame, and the part lies in its page.
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        (crate::memory::physical_memory_offset().as_u64()
                            + frame.start_address().as_u64()
                            + offset % PAGE_SIZE) as *const u8,
                        bytes.as_mut_ptr().add(done),
                        part,
                    );
                }
                release_frame(frame);
            }
            done += part;
        }
        len
    }
    /// fallocate(2): give the range its pages, and unless `keep` make the file
    /// reach its end. ENOSPC when memory has no room for them.
    pub(crate) fn allocate(&self, offset: u64, end: u64, keep: bool) -> Result<(), u64> {
        let _io = self.io_guard();
        if end > self.size() && self.seals() & seal::GROW != 0 {
            return Err(EPERM as u64);
        }
        let pages = offset / PAGE_SIZE..end.div_ceil(PAGE_SIZE);
        if pages.end - pages.start > crate::memory::frame_allocator::memory_stats().free_frames as u64 {
            return Err(ENOSPC as u64);
        }
        for index in pages {
            if crate::syscall::fatal_signal_pending() {
                return Err(EINTR as u64);
            }
            if find(&self.inner.lock().pages, index).is_some() {
                continue;
            }
            let (node, branch) = prepare_page(index).map_err(|_| ENOSPC as u64)?;
            let mut inner = self.inner.lock();
            // A fault on a mapping can have brought the page.
            let spare = if find(&inner.pages, index).is_some() {
                Some((node, branch))
            } else {
                insert(&mut inner.pages, node, branch);
                None
            };
            drop(inner);
            drop(spare);
        }
        if !keep && end > self.size() {
            self.resize_locked(end)?;
        }
        Ok(())
    }
    /// fallocate(2), FALLOC_FL_PUNCH_HOLE: the range reads as zeros. Its pages
    /// stay with the object, for a mapping may have them. The work is by the
    /// pages that are there, not by the length of the range.
    pub(crate) fn punch(&self, offset: u64, end: u64) -> Result<(), u64> {
        let _io = self.io_guard();
        if self.seals() & (seal::WRITE | seal::FUTURE_WRITE) != 0 {
            return Err(EPERM as u64);
        }
        let end = end.min(self.size());
        let mut at = offset;
        while at < end {
            if crate::syscall::fatal_signal_pending() {
                return Err(EINTR as u64);
            }
            let inner = self.inner.lock();
            let Some(index) = next(&inner.pages, at / PAGE_SIZE) else { break };
            at = at.max(index * PAGE_SIZE);
            let stop = end.min((index + 1) * PAGE_SIZE);
            if at < stop {
                inner.zero(at, stop);
            }
            at = stop;
        }
        self.was_modified();
        Ok(())
    }
    pub fn ino(&self) -> u64 {
        self.ino
    }
    pub fn attachments(&self) -> usize {
        self.maps.load(Ordering::Acquire)
    }
    /// Announce a shmat of `object`, until the result is dropped.
    pub(crate) fn attaching(object: Arc<Self>) -> Attaching {
        object.attaching.fetch_add(1, Ordering::Relaxed);
        Attaching(object)
    }
    /// Whether the segment is attached, or a shmat of it is in progress. A
    /// shmat counts its mapping before it ends, so with the calls read first
    /// one that ends between the two reads is still seen. The caller holds
    /// the segment table's lock, which no shmat can begin without.
    pub(crate) fn is_attached(&self) -> bool {
        self.attaching.load(Ordering::Acquire) != 0 || self.attachments() != 0
    }
    /// System V attachment activity, including implicit detach at exec/exit.
    pub fn activity(&self) -> (i64, i64, i32) {
        (
            self.atime.load(Ordering::Acquire),
            self.dtime.load(Ordering::Acquire),
            self.lpid.load(Ordering::Acquire),
        )
    }
    /// The calling process ended an attachment with shmdt. In an address space
    /// that processes share it can have been another's.
    pub(crate) fn detached_by_caller(&self) {
        self.lpid.store(current_pid(), Ordering::Release);
    }
    fn record_activity(&self, attach: bool, pid: i32) {
        let now = crate::time::current_unix_time_coarse();
        if attach {
            self.atime.store(now, Ordering::Release);
        } else {
            self.dtime.store(now, Ordering::Release);
        }
        self.lpid.store(pid, Ordering::Release);
    }
    pub fn allocated_pages(&self) -> u64 {
        self.inner.lock().pages.as_ref().map_or(0, |n| n.count)
    }
    pub fn metadata(&self) -> (u32, Kuid, Kgid, bool) {
        let i = self.inner.lock();
        (i.mode, i.uid, i.gid, i.links != 0)
    }
    pub fn unlink(&self) {
        let mut inner = self.inner.lock();
        inner.links = inner.links.saturating_sub(1);
        inner.times.changed = now();
    }
    pub fn links(&self) -> u32 {
        self.inner.lock().links
    }
    pub fn link(&self) -> Result<(), u64> {
        let mut inner = self.inner.lock();
        inner.links = inner
            .links
            .checked_add(1)
            .ok_or(crate::syscall::errno::EMLINK as u64)?;
        inner.times.changed = now();
        Ok(())
    }
    pub fn attrs(&self) -> crate::fs::attrs::InodeAttrs {
        let (mode, uid, gid, _) = self.metadata();
        crate::fs::attrs::InodeAttrs::of(0o100000 | mode, uid, gid)
    }
    /// fchmod(2) or fchown(2).
    pub fn change(&self, change: AttributeChange, cred: &crate::fs::permissions::Credentials) -> Result<(), u64> {
        let mut i = self.inner.lock();
        let mut metadata = (i.uid, i.gid, i.mode);
        change_metadata(&mut metadata, 0o100000, change, cred)?;
        if matches!(change, AttributeChange::Mode(mode) if i.seals & seal::EXEC != 0 && (i.mode ^ mode) & 0o111 != 0) {
            return Err(EPERM as u64);
        }
        (i.uid, i.gid, i.mode) = metadata;
        i.times.changed = now();
        Ok(())
    }
    pub(crate) fn times(&self) -> Times {
        self.inner.lock().times
    }
    /// utimensat(2). None leaves a time as it is.
    pub(crate) fn set_times(
        &self, atime: Option<Timestamp>, mtime: Option<Timestamp>, cred: &crate::fs::permissions::Credentials,
        access: TimesAccess,
    ) -> Result<(), u64> {
        let mut i = self.inner.lock();
        let attrs = crate::fs::attrs::InodeAttrs::of(0o100000 | i.mode, i.uid, i.gid);
        timestamp_change(attrs, atime, mtime, cred, access)?;
        i.times.accessed = atime.unwrap_or(i.times.accessed);
        i.times.modified = mtime.unwrap_or(i.times.modified);
        i.times.changed = now();
        Ok(())
    }
    /// The bytes of the file have changed.
    pub(crate) fn was_modified(&self) {
        self.inner.lock().was_modified();
    }
    pub(crate) fn io_guard(&self) -> SleepGuard<'_, ()> {
        self.io.lock()
    }
    pub fn resize(&self, len: u64) -> Result<(), u64> {
        let _io = self.io_guard();
        self.resize_locked(len)
    }
    pub(crate) fn resize_locked(&self, len: u64) -> Result<(), u64> {
        page_count(len)?;
        let (resize, old) = Resize::begin(self, len);
        // No object lock held while taking PM; faults sleep meanwhile.
        if len < old {
            super::invalidate_object(self, len)?;
        }
        let removed = {
            let mut inner = self.inner.lock();
            inner.zero_tail(len.min(old));
            let (keep, remove) = split(inner.pages.take(), len.div_ceil(PAGE_SIZE));
            inner.pages = keep;
            inner.size = len;
            inner.was_modified();
            remove
        };
        drop(resize);
        drop(removed);
        Ok(())
    }
    /// Called outside PM. A concurrent shrink prevents stale publication;
    /// EAGAIN requests a retry after the resize transition completes.
    pub(crate) fn ensure_page(&self, offset: u64) -> Result<(), u64> {
        let index = offset / PAGE_SIZE;
        let generation = {
            let inner = self.inner.lock();
            if inner.resizing.is_some() {
                return Err(EAGAIN as u64);
            }
            if index >= inner.size.div_ceil(PAGE_SIZE) {
                return Ok(());
            }
            if find(&inner.pages, index).is_some() {
                return Ok(());
            }
            inner.generation
        };
        let (node, branch) = prepare_page(index)?;
        let mut inner = self.inner.lock();
        if inner.resizing.is_some() || inner.generation != generation {
            drop(inner);
            drop(node);
            return Err(EAGAIN as u64);
        }
        if find(&inner.pages, index).is_some() {
            drop(inner);
            drop(node);
            return Ok(());
        }
        insert(&mut inner.pages, node, branch);
        Ok(())
    }

    /// Write one page-bounded chunk with the descriptor's I/O guard held.
    /// A missing page and its radix nodes are prepared before EOF can move.
    pub(crate) fn write_page_locked(&self, offset: u64, bytes: &[u8]) -> Result<(), u64> {
        let index = offset / PAGE_SIZE;
        let in_page = offset % PAGE_SIZE;
        let end = offset + bytes.len() as u64;
        let mut inner = self.inner.lock();
        let mut spare = None;
        let frame = if let Some(frame) = find(&inner.pages, index) {
            frame
        } else {
            drop(inner);
            let (node, branch) = prepare_page(index)?;
            inner = self.inner.lock();
            if let Some(frame) = find(&inner.pages, index) {
                // A mapped writer or reader fault could have populated it.
                spare = Some((node, branch));
                frame
            } else {
                let frame = node.frame.expect("prepared shared-memory leaf");
                insert(&mut inner.pages, node, branch);
                frame
            }
        };
        if end > inner.size {
            inner.zero_tail(inner.size);
        }
        // The I/O guard excludes resize, and the object lock keeps a newly
        // backed page and its extended EOF behind the same publication point.
        unsafe {
            core::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                (crate::memory::physical_memory_offset().as_u64()
                    + frame.start_address().as_u64()
                    + in_page) as *mut u8,
                bytes.len(),
            );
        }
        inner.size = inner.size.max(end);
        drop(inner);
        drop(spare);
        Ok(())
    }
    pub(crate) fn resizing(&self) -> bool {
        self.inner.lock().resizing.is_some()
    }
    /// While a resize goes on, what to give `resized().wait_past` to sleep until
    /// it ends. It is read before the look, so an end after that is not missed.
    pub(crate) fn resize_to_wait_for(&self) -> Option<u64> {
        let seen = self.resized.seq();
        self.resizing().then_some(seen)
    }
    pub(crate) fn resized(&self) -> &Progress {
        &self.resized
    }
    /// The byte from which on a shrink in progress takes the object's pages: the
    /// new size, in whole pages.
    pub(crate) fn cut(&self) -> Option<u64> {
        let inner = self.inner.lock();
        inner.resizing.filter(|&len| len < inner.size).map(|len| len.div_ceil(PAGE_SIZE) * PAGE_SIZE)
    }
    pub(crate) fn frame_at(&self, offset: u64) -> Option<PhysFrame<Size4KiB>> {
        let inner = self.inner.lock();
        if inner.resizing.is_some() || offset / PAGE_SIZE >= inner.size.div_ceil(PAGE_SIZE) {
            return None;
        }
        let frame = find(&inner.pages, offset / PAGE_SIZE)?;
        crate::memory::frame_metadata::frame_incref(frame);
        Some(frame)
    }
}

fn prepare_page(index: u64) -> Result<(Box<PageNode>, Box<PageNode>), u64> {
    let mut frames = memory_common::allocate_zeroed_frames(1).ok_or(ENOMEM as u64)?;
    let frame = frames.pop().ok_or(ENOMEM as u64)?;
    crate::memory::frame_metadata::frame_register(frame);
    // The node owns the registered frame, including allocation failure.
    let node = Box::try_new(PageNode {
        index,
        bit: 0,
        count: 1,
        frame: Some(frame),
        left: None,
        right: None,
    })
    .map_err(|_| ENOMEM as u64)?;
    let branch = Box::try_new(PageNode {
        index,
        bit: 0,
        count: 0,
        frame: None,
        left: None,
        right: None,
    })
    .map_err(|_| ENOMEM as u64)?;
    Ok((node, branch))
}

fn current_pid() -> i32 {
    let pid = crate::arch_without_interrupts(|| {
        #[cfg(target_arch = "x86_64")]
        let ptr = {
            use crate::arch_impl::PerCpuOps;
            crate::arch_impl::x86_64::percpu::X86PerCpu::current_thread_ptr()
        };
        #[cfg(target_arch = "aarch64")]
        let ptr = crate::per_cpu_aarch64::current_thread_ptr();
        let ptr = ptr as *const crate::task::thread::Thread;
        if ptr.is_null() {
            return 0;
        }
        // IRQ masking stabilizes the current thread; its group identity is
        // immutable. Do not call getpid's PM-taking fallback from drop.
        unsafe {
            (*ptr)
                .cpu_account
                .as_ref()
                .map_or(0, |a| a.process_id as i32)
        }
    });
    pid
}

/// Origin and the original maximum permission survive VMA splits and fork.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MappingOrigin {
    Mmap,
    SysV(Attachment),
    /// A window interface buffer or tree page (`crate::window`): never copied by fork,
    /// its protection changed only by the window interface.
    Window,
}
/// What one shmat made. Each VMA of it holds this, through splits and, as a
/// child inherits the attached segments (shmop(2)), in a fork's copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Attachment {
    /// The address that shmat returned, by which shmdt names it.
    pub address: u64,
    /// Greater than any earlier attachment's. SHM_REMAP can put a second one
    /// at an address where part of the first is still mapped.
    pub number: u64,
}
static NEXT_ATTACHMENT: AtomicU64 = AtomicU64::new(0);
impl MappingOrigin {
    /// A new attachment, at `address`.
    pub fn attached(address: u64) -> Self {
        Self::SysV(Attachment { address, number: NEXT_ATTACHMENT.fetch_add(1, Ordering::Relaxed) })
    }
}
/// A VMA's hold on a shared object. The object counts its holds: making one
/// is an attach, and dropping one a detach (shmop(2)'s shm_nattch, times, and
/// last process).
#[derive(Debug)]
pub struct ShmMapping {
    object: Arc<ShmObject>,
    origin: MappingOrigin,
    /// Whether the mapping may be made writable.
    may_write: bool,
    /// Whether what it writes is the object's own bytes: it is shared, and may write.
    writes_object: bool,
    /// Whether the object counts this hold; `replacement` moves the count.
    counted: bool,
    /// The process whose attachment this is. Its last detach can be the work of
    /// another one, which killed it and takes its mappings down.
    pid: i32,
    pub(crate) tree_reader: Option<Arc<crate::window::readers::Reader>>,
}
impl ShmMapping {
    /// An mmap of `object` that may be made writable.
    pub fn new(object: &Arc<ShmObject>) -> Self {
        Self::with_origin(object, MappingOrigin::Mmap, true, true)
    }
    pub fn with_origin(object: &Arc<ShmObject>, origin: MappingOrigin, may_write: bool, shared: bool) -> Self {
        Self::attach(object, origin, may_write, shared && may_write, None, current_pid())
    }
    /// The one place an attach is counted, as made by `pid`.
    fn attach(
        object: &Arc<ShmObject>,
        origin: MappingOrigin,
        may_write: bool,
        writes_object: bool,
        tree_reader: Option<Arc<crate::window::readers::Reader>>,
        pid: i32,
    ) -> Self {
        object.maps.fetch_add(1, Ordering::AcqRel);
        if writes_object {
            object.writing_maps.fetch_add(1, Ordering::AcqRel);
        }
        object.record_activity(true, pid);
        Self { object: object.clone(), origin, may_write, writes_object, counted: true, pid, tree_reader }
    }
    /// The hold of the same mapping in a new child, `pid`.
    pub fn fork(&self, pid: i32) -> Self {
        Self::attach(&self.object, self.origin, self.may_write, self.writes_object, self.tree_reader.clone(), pid)
    }
    /// Move this hold to the VMA that takes this one's place: neither an attach
    /// nor a detach.
    pub fn replacement(&mut self) -> Self {
        Self {
            object: self.object.clone(),
            origin: self.origin,
            may_write: self.may_write,
            writes_object: self.writes_object,
            counted: core::mem::replace(&mut self.counted, false),
            pid: self.pid,
            tree_reader: self.tree_reader.take(),
        }
    }
    pub fn object(&self) -> &Arc<ShmObject> {
        &self.object
    }
    pub fn may_write(&self) -> bool {
        self.may_write
    }
    pub fn origin(&self) -> MappingOrigin {
        self.origin
    }
    /// The mapping has moved, and the first byte of the object is, or would
    /// be, at `address`: an attachment is found there from now on.
    pub fn attach_at(&mut self, address: u64) {
        if self.attachment().is_some() {
            self.origin = MappingOrigin::attached(address);
        }
    }
    /// The attachment this VMA is part of, if shmat made it.
    pub fn attachment(&self) -> Option<Attachment> {
        match self.origin {
            MappingOrigin::SysV(attachment) => Some(attachment),
            MappingOrigin::Mmap | MappingOrigin::Window => None,
        }
    }
}
impl Clone for ShmMapping {
    /// The hold of another piece of a split mapping.
    fn clone(&self) -> Self {
        self.fork(self.pid)
    }
}
impl Drop for ShmMapping {
    fn drop(&mut self) {
        if self.counted {
            self.object.record_activity(false, self.pid);
            if self.writes_object {
                self.object.writing_maps.fetch_sub(1, Ordering::AcqRel);
            }
            self.object.maps.fetch_sub(1, Ordering::AcqRel);
        }
    }
}
