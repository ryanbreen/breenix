//! File operations over the private transaction tree (design 2.3 and 2.5).
//! Callers serialize operations and discard the transaction after a storage error.
//! Credentials and pathname traversal belong to VFS; reservation policy is separate.
use super::preempt::preemption_point;
use super::{
    btree::{self, NodeStore},
    commit::{self, Committer},
    crc32c,
    format::{
        self, BlockPtr, DirRecord, Extent, Inode, Key, Root, Superblock, Time, Xattr, BLOCK_SIZE,
    },
    ordered::{NoMemory, OrderedMap, OrderedSet},
    recover, siphash, space,
    txn::{self, Transaction},
};
use crate::block::BlockDevice;
use core::cell::{Cell, RefCell};
use alloc::{
    collections::BTreeSet,
    sync::Arc,
    vec::Vec,
};

const MAX_FILE_SIZE: u64 = (1u64 << 63) - 4096;

// BreenFS format::Xattr limits each record to 4096 value bytes. Keep
// the first record under its ordinary name. For additional records use
// a private namespace outside xattr(7), replacing the namespace prefix
// so even a 255-byte name fits. The suffix stays byte-for-byte intact.
pub(super) const XATTR_PART: usize = 4096;
const PART_PREFIX: &[u8] = b"\xffBX";
const XATTR_MAX: usize = 64 * 1024; // xattr(7)

fn part_name(name: &[u8], index: usize) -> Result<Vec<u8>, format::Error> {
    let mut part = format::copied(name)?;
    let Some(dot) = name.iter().position(|&b| b == b'.') else { return Err(format::Error::Invalid); };
    if !matches!(&name[..dot], b"user" | b"trusted" | b"security") { return Err(format::Error::Invalid); }
    part[..3].copy_from_slice(PART_PREFIX);
    part[3] = name[0];
    part[4] = index as u8;
    part.copy_within(dot + 1.., 5);
    part.truncate(name.len() - (dot + 1) + 5);
    Ok(part)
}

pub fn xattr_edits_for(old: usize, new: usize) -> u64 {
    // The inode and each replaced, new, or removed record.
    1 + old.max(new).div_ceil(XATTR_PART).max(1) as u64
}
/// The EXTENT items one trim batch changes (DEV-97(3)). A batch is its own
/// unit: a shrink's first, a publication's, or one a growing edit runs. A
/// write's unit plans up to 256 EXTENT inserts for one run (vfs.rs
/// `reserve_data`), so a batch's plan fits the room one unit reserves.
pub(super) const TRIM_BATCH: usize = 16;
/// The batches the worker's service step tries, largest first: a file of very
/// many extents goes in large ones while the space lasts, and near the floor
/// a batch is what a shrink's first one is.
#[cfg(any(test, target_os = "none", target_os = "breenix"))]
pub(super) const SERVICE_BATCHES: [usize; 4] = [1000, 250, 60, TRIM_BATCH];
/// The most items a file may hold for one commit to delete it whole. A larger
/// one goes in service steps, on any volume, so a commit holds no list that
/// grows with a file.
const LARGE_ORPHAN: usize = 8192;
/// What a commit needs to set ro_compat TRIM (review C2) and the incompat
/// bits stored inodes need (INODE_FLAGS, POSIX_ACL): whether a trim is
/// pending in the trees this view indexes, and whether one was pending at
/// some point of the generation.
#[derive(Clone, Copy, Default)]
pub(crate) struct TrimMark {
    pub pending: bool,
    pub seen: bool,
    /// The incompat bits the inodes stored in this generation need
    /// (`format::Inode::incompat`).
    pub incompat: u64,
}
/// The open-inode set, shared copy-on-write with forks and copies; a
/// change copies it fallibly first (review C6).
pub(super) type Inodes = Arc<OrderedSet<u64>>;
/// An unlinked inode awaiting reclaim. `work`: preparation reclaims it (it is
/// closed, or its ORPHAN item is not yet validated). `unvalidated`: found at
/// mount and not yet checked. `service`: on a volume holding one ROOT the
/// bounded service reclaims it, because it was found at mount or its
/// deletion did not fit above R (#3571 review). `deferred`: its file was open
/// when its last link went, so no release priced its deletion; on a volume
/// holding one ROOT the first publication after its close prices it
/// (DEV-261(3)). On a volume holding more than one ROOT neither kind is
/// reclaimed until a publication prices its whole deletion and that fits
/// (DEV-266(2)). One map holds the three former sets, so opening or closing
/// an orphan flips a flag without allocating (DEV-88(1)). `large`: found to
/// hold more than LARGE_ORPHAN items, so service steps delete it on any
/// volume and no commit takes it whole.
#[derive(Clone, Copy, Debug, Default)]
struct Orphan {
    work: bool,
    unvalidated: bool,
    service: bool,
    deferred: bool,
    large: bool,
}
/// The most items one `reclaim_run` batch deletes, which bounds the run's
/// key and extent lists.
const ORPHAN_BATCH: usize = 1024;
/// The most items (its INODE, INLINE and XATTR items) an unlinked closed
/// file may hold for its unlink to delete them itself (`delete_closed_file`).
const DIRECT_DELETE: usize = 4;
/// Checked orphans of one tree whose deletions wait for one batch.
#[derive(Default)]
struct OrphanRun {
    /// The tree's tag (`Files::tag`).
    tag: u64,
    /// Each orphan, and whether it has a TRIM item.
    inos: Vec<(u64, bool)>,
    /// Their items, ORPHAN records and TRIM items.
    keys: Vec<Key>,
    /// The data references of their EXTENT items.
    extents: Vec<(u64, u64)>,
    /// The items and references of the orphan under examination.
    next_keys: Vec<Key>,
    next_extents: Vec<(u64, u64)>,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    EIO,
    Metadata(btree::ReadFailure),
    DataRead(crate::block::BlockError),
    EROFS,
    EBUSY,
    EPERM,
    ENOTEMPTY,
    ENOENT,
    ENODATA,
    EEXIST,
    ENOTDIR,
    EISDIR,
    EINVAL,
    EFBIG,
    EMLINK,
    ENAMETOOLONG,
    ENOSPC,
    /// The heap refused memory the change needs, before the change was made.
    ENOMEM,
}
impl From<format::Error> for Error {
    fn from(error: format::Error) -> Self {
        match error {
            format::Error::NoMemory => Self::ENOMEM,
            _ => Self::EIO,
        }
    }
}
impl From<btree::Error> for Error {
    fn from(error: btree::Error) -> Self {
        match error { btree::Error::Read(failure) => Self::Metadata(failure), _ => Self::EIO }
    }
}
impl From<commit::Error> for Error {
    fn from(error: commit::Error) -> Self {
        match error {
            commit::Error::NodeRead(failure) => Self::Metadata(failure),
            commit::Error::BlockRead(crate::block::BlockError::OutOfMemory) => Self::ENOMEM,
            _ => Self::EIO,
        }
    }
}
impl From<txn::Error> for Error {
    fn from(e: txn::Error) -> Self {
        match e {
            txn::Error::Space(super::space::Error::ENOSPC) => Self::ENOSPC,
            txn::Error::Space(super::space::Error::EMLINK) => Self::EMLINK,
            txn::Error::Tree(error) | txn::Error::Space(super::space::Error::Tree(error)) => error.into(),
            _ => Self::EIO,
        }
    }
}
// Data corruption fails the read without poisoning unrelated files. Metadata
// failures also close writable admission at the adapter (design 2.7).
pub(super) enum ReadError {
    Metadata(Error),
    Device(crate::block::BlockError),
    Data,
}
impl From<Error> for ReadError {
    fn from(error: Error) -> Self { Self::Metadata(error) }
}
impl ReadError {
    pub(super) fn error(self) -> Error {
        match self {
            Self::Metadata(error) => error,
            Self::Device(error) => Error::DataRead(error),
            Self::Data => Error::EIO,
        }
    }
}
impl From<btree::Error> for ReadError {
    fn from(error: btree::Error) -> Self { Self::Metadata(error.into()) }
}

// Clean file reads (Phase 1.1, audit R7). A read seeks to the first EXTENT
// item that intersects it and issues one device request per run of blocks
// that are adjacent both in the file and on the device, up to the block
// cache's per-request limit, straight into the caller's buffer. The format
// keeps one CRC per 4 KiB block in the extent's REF, so each block is still
// checked on its own; what is shared per extent is the REF lookup.
const RUN_BLOCKS: usize = crate::block::cache::RUN_BYTES / BLOCK_SIZE;

/// One EXTENT item: file bytes `[offset, end)` map `extent`.
#[derive(Clone, Copy)]
struct Mapped {
    offset: u64,
    end: u64,
    extent: Extent,
}
impl Mapped {
    /// The one place that decodes an EXTENT item. It refuses, with EIO, one
    /// that cannot be in a file (design 2.4), so a sum of its offsets, its
    /// lengths, and its blocks' device bytes cannot overflow after it.
    fn decode(key: Key, bytes: &[u8]) -> Result<Self, Error> {
        let extent = Extent::decode(bytes)?;
        let block = BLOCK_SIZE as u64;
        let (first, blocks, run) = (u64::from(extent.extent_offset), u64::from(extent.num_blocks), u64::from(extent.phys_len));
        let in_run = blocks != 0 && first + blocks <= run && run <= EXTENT_BLOCKS;
        let on_device = extent.phys_start <= u64::MAX / block - EXTENT_BLOCKS;
        let in_file = key.offset % block == 0 && key.offset <= MAX_FILE_SIZE && blocks * block <= MAX_FILE_SIZE - key.offset;
        if !(in_run && on_device && in_file) {
            return Err(Error::EIO);
        }
        Ok(Self { offset: key.offset, end: key.offset + blocks * block, extent })
    }
}
/// `Inode::decode`, and EIO for a size or a block count that no file can have.
pub(super) fn decode_inode(bytes: &[u8]) -> Result<Inode, Error> {
    let inode = Inode::decode(bytes)?;
    if inode.size > MAX_FILE_SIZE || inode.nblocks > MAX_FILE_SIZE / BLOCK_SIZE as u64 {
        return Err(Error::EIO);
    }
    Ok(inode)
}

// In-core extent maps (audit R7). A Files view keeps the decoded EXTENT
// items of recently read inodes, sorted by file offset, and the REF
// checksums of the extents they name. EXTENT inserts and deletes for an
// inode go through Files::insert and Files::delete, which drop that inode's
// map, so a map does not outlive the items it decodes. The table of maps, the
// maps and their checksum lists share one byte budget, a sixty-fourth of the
// smallest kernel heap, and the budget counts a map before it is allocated:
// a miss counts the inode's items, evicts least recently used maps until a
// map of that size fits, then allocates it once at that size. A file whose
// items alone exceed the budget is read through a B-tree seek on each call
// instead. Every cache allocation is fallible; a refused one reads the file
// without the cache, as the kernel heap's failure path panics.
// claim-lint:ok: in ops.rs the only FS-tree edits are Files::insert, Files::delete and create_empty_root's INODE insert; the cache's allocations are the three try_reserve_exact calls below, checked by extent_runs.rs a_cold_read_survives_each_refused_cache_allocation.
const EXTENT_MAP_BYTES: usize = 1 << 20;
const EXTENT_MAPS: usize = 64;
const TABLE_BYTES: usize = EXTENT_MAPS * core::mem::size_of::<ExtentMap>();
const _: () = assert!(TABLE_BYTES < EXTENT_MAP_BYTES);
const CRC_ENTRY: usize = core::mem::size_of::<(u64, Vec<u32>)>();
/// The EXTENT changes after which an oversized file's extents are counted
/// again, a count of some 26,000 items.
const RECOUNT_CHANGES: usize = 4096;

// Host tests refuse the extent-map cache's own allocations one at a time
// (tools/breenfs-host-tests/src/extent_runs.rs); a scope marks them.
#[cfg(test)]
pub mod cache_allocations {
    extern crate std;
    std::thread_local! {
        static DEPTH: core::cell::Cell<u32> = const { core::cell::Cell::new(0) };
    }
    pub struct Scope;
    impl Drop for Scope {
        fn drop(&mut self) {
            let _ = DEPTH.try_with(|depth| depth.set(depth.get() - 1));
        }
    }
    pub fn scope() -> Scope {
        let _ = DEPTH.try_with(|depth| depth.set(depth.get() + 1));
        Scope
    }
    /// Whether this thread is inside a cache allocation.
    pub fn active() -> bool {
        DEPTH.try_with(|depth| depth.get() > 0).unwrap_or(false)
    }
}
#[derive(Default)]
struct ExtentMaps {
    // Projected roots (with_read_root) are not cached.
    disabled: bool,
    // At most EXTENT_MAPS, reserved once; the budget counts the whole table.
    maps: Vec<ExtentMap>,
    // Bytes held by the maps, apart from the table.
    bytes: usize,
    clock: u64,
}
struct ExtentMap {
    ino: u64,
    // Sorted by offset and non-overlapping; empty when `oversized`.
    extents: Vec<Mapped>,
    // The file holds more extents than the budget. Its reads look each part
    // up in the tree (`read_seek`).
    oversized: bool,
    // The EXTENT changes since `oversized` was found.
    changes: usize,
    // REF checksums by extent start, sorted by start.
    crcs: Vec<(u64, Vec<u32>)>,
    bytes: usize,
    used: u64,
}
impl ExtentMaps {
    fn disabled() -> Self {
        Self { disabled: true, ..Self::default() }
    }
    fn invalidate(&mut self, ino: u64) {
        if let Some(at) = self.maps.iter().position(|map| map.ino == ino) {
            self.bytes -= self.maps.swap_remove(at).bytes;
        }
    }
    /// An EXTENT item of `ino` changed. A map is out of date with it. The
    /// record that a file is oversized stays for a while, so that reads
    /// between the writes of such a file do not count its extents each time.
    fn changed(&mut self, ino: u64) {
        if let Some(map) = self.maps.iter_mut().find(|map| map.ino == ino && map.oversized) {
            map.changes += 1;
            if map.changes < RECOUNT_CHANGES { return; }
        }
        self.invalidate(ino);
    }
    /// Evict least recently used maps until a new map holding `bytes` fits,
    /// both in the budget and in the table, and reserve the table.
    fn make_room(&mut self, bytes: usize) -> bool {
        if TABLE_BYTES + bytes > EXTENT_MAP_BYTES {
            return false;
        }
        while TABLE_BYTES + self.bytes + bytes > EXTENT_MAP_BYTES || self.maps.len() >= EXTENT_MAPS {
            let Some(victim) = self.maps.iter().min_by_key(|map| map.used).map(|map| map.ino) else {
                return false;
            };
            self.invalidate(victim);
        }
        #[cfg(test)]
        let cache = cache_allocations::scope();
        let reserved = self.maps.capacity() != 0 || self.maps.try_reserve_exact(EXTENT_MAPS).is_ok();
        #[cfg(test)]
        drop(cache);
        reserved
    }
}
impl ExtentMap {
    /// Keep the REF checksums of the extent at `phys`, which belong at `at`
    /// in the sorted list, when they and any growth of the list fit the
    /// budget with `used` bytes held; otherwise hand them back.
    fn keep_crcs(&mut self, used: &mut usize, at: usize, phys: u64, crcs: Vec<u32>) -> Result<(), Vec<u32>> {
        let held = crcs.capacity() * core::mem::size_of::<u32>();
        let capacity = self.crcs.capacity();
        let grow = if self.crcs.len() < capacity { 0 } else { capacity.max(4) };
        // Growing the list copies it: the old and the new list are both held
        // until the copy ends.
        let peak = held + if grow == 0 { 0 } else { (capacity + grow) * CRC_ENTRY };
        if TABLE_BYTES + *used + peak > EXTENT_MAP_BYTES {
            return Err(crcs);
        }
        #[cfg(test)]
        let cache = cache_allocations::scope();
        let refused = grow != 0 && self.crcs.try_reserve_exact(grow).is_err();
        #[cfg(test)]
        drop(cache);
        if refused {
            return Err(crcs);
        }
        let kept = held + (self.crcs.capacity() - capacity) * CRC_ENTRY;
        self.crcs.insert(at, (phys, crcs));
        *used += kept;
        self.bytes += kept;
        Ok(())
    }
}

/// Where a clean read puts a file's bytes: one buffer (`read_verified`), or
/// the frames of a fill batch (E3-4, docs/plans/e3-page-cache.md 6.2). The
/// positions are byte offsets from the read's start. A read tells the
/// target each byte once, in increasing order.
pub(super) trait ReadTarget {
    /// The bytes the read covers, to EOF at most.
    fn len(&self) -> usize;
    /// `[at, at + len)` as one slice, when the target holds it contiguously,
    /// for a run read in place. The read reports it with `wrote` or `failed`.
    fn contiguous(&mut self, at: usize, len: usize) -> Option<&mut [u8]>;
    /// `[at, at + len)` was read in place and checked.
    fn wrote(&mut self, at: usize, len: usize);
    /// `bytes` are the checked file bytes at `at`.
    fn copy_in(&mut self, at: usize, bytes: &[u8]);
    /// No extent covers `[at, at + len)`: those bytes read as 00.
    fn hole(&mut self, at: usize, len: usize);
    /// The device read or the CRC check of the run covering `[at, at + len)`
    /// failed. `Ok` goes on with the next run; an error ends the read.
    fn failed(&mut self, at: usize, len: usize, error: ReadError) -> Result<(), ReadError>;
}

/// A clean read into `buf`, which tells `holes` each range of file offsets
/// it fills with 00 bytes; a failed run fails the read.
struct Bytes<'a> {
    buf: &'a mut [u8],
    base: u64,
    holes: &'a mut dyn FnMut(u64, u64),
}
impl ReadTarget for Bytes<'_> {
    fn len(&self) -> usize {
        self.buf.len()
    }
    fn contiguous(&mut self, at: usize, len: usize) -> Option<&mut [u8]> {
        Some(&mut self.buf[at..at + len])
    }
    fn wrote(&mut self, _: usize, _: usize) {}
    fn copy_in(&mut self, at: usize, bytes: &[u8]) {
        self.buf[at..at + bytes.len()].copy_from_slice(bytes);
    }
    fn hole(&mut self, at: usize, len: usize) {
        self.buf[at..at + len].fill(0);
        (self.holes)(self.base + at as u64, self.base + (at + len) as u64);
    }
    fn failed(&mut self, _: usize, _: usize, error: ReadError) -> Result<(), ReadError> {
        Err(error)
    }
}

/// Identity of one clean run across read passes (E2 design 7.2). The
/// requested file range is [lo, hi), inside blocks starting at file offset
/// first and device block phys. The REF checksums validate those blocks.
#[derive(Debug)]
pub(super) struct DeferredRun {
    pub lo: u64,
    pub hi: u64,
    pub first: u64,
    pub phys: u64,
    blocks: usize,
    crcs: [u32; RUN_BLOCKS],
}
impl DeferredRun {
    pub fn crcs(&self) -> &[u32] {
        &self.crcs[..self.blocks]
    }
}
impl PartialEq for DeferredRun {
    fn eq(&self, other: &Self) -> bool {
        self.lo == other.lo
            && self.hi == other.hi
            && self.first == other.first
            && self.phys == other.phys
            && self.crcs() == other.crcs()
    }
}

/// How a no-wait pass reads clean runs: from an earlier read made with the
/// mount lock released, recording the rest for such a read.
pub(super) trait Deferral {
    /// Put the run's wanted bytes in `out` (already there, or copied from a
    /// staged read) if an earlier read with the lock released supplied them.
    /// `out` is the target's run when it holds the run contiguously, else
    /// empty: a deferral that copies into `out` is used only with a
    /// contiguous target (`read_runs`), and a fill's (E3-4) placed the
    /// bytes in its frames when it read them.
    fn filled(&mut self, run: &DeferredRun, out: &mut [u8]) -> bool;
    /// Record a run to read with the lock released. An error is the run's
    /// failure, which the read's target takes as a failed run.
    fn want(&mut self, run: DeferredRun) -> Result<(), ReadError>;
}

/// One clean read: `target` takes file bytes from `base`, `len` of them.
/// Bytes before `done` are final; a pending run of `blocks` device blocks
/// from `phys` covers file bytes `[lo, hi)` of blocks starting at `first`.
struct Runs<'r> {
    device: &'r dyn BlockDevice,
    base: u64,
    target: &'r mut dyn ReadTarget,
    len: usize,
    done: usize,
    first: u64,
    lo: u64,
    hi: u64,
    phys: u64,
    blocks: usize,
    crcs: [u32; RUN_BLOCKS],
    // Whole blocks for a run the target cannot take in place.
    staging: &'r mut Vec<u8>,
    // A no-wait pass's deferral; without one, runs read through `device`.
    deferral: Option<&'r mut dyn Deferral>,
}
/// Read `bytes.len()` bytes of whole blocks from block `phys` in one device
/// request, and check each block against its REF checksum in `crcs`.
fn read_checked(device: &dyn BlockDevice, phys: u64, bytes: &mut [u8], crcs: &[u32]) -> Result<(), ReadError> {
    commit::read_into(device, phys, bytes).map_err(|error| match error {
        commit::Error::BlockRead(error) => ReadError::Device(error),
        _ => ReadError::Data,
    })?;
    let corrupt = bytes
        .chunks_exact(BLOCK_SIZE)
        .zip(crcs)
        .position(|(block, expected)| crc32c::checksum(block) != *expected);
    #[cfg(feature = "breenfs_corrupt_inject")]
    if let Some(n) = corrupt {
        crate::serial_println!(
            "\n[breenfs] corrupt-read block={} result=ReadError::Data", phys + n as u64);
    }
    match corrupt {
        Some(_) => Err(ReadError::Data),
        None => Ok(()),
    }
}
impl<'r> Runs<'r> {
    fn new(
        device: &'r dyn BlockDevice,
        base: u64,
        target: &'r mut dyn ReadTarget,
        len: usize,
        staging: &'r mut Vec<u8>,
    ) -> Self {
        Self {
            device, base, target, len, done: 0, first: 0, lo: 0, hi: 0, phys: 0, blocks: 0,
            crcs: [0; RUN_BLOCKS], staging, deferral: None,
        }
    }
    /// Tell the target that `[done, at)` is a hole.
    fn zero_hole(&mut self, at: usize) {
        if at > self.done {
            self.target.hole(self.done, at - self.done);
        }
    }
    fn end(&self) -> u64 {
        self.base + self.len as u64
    }
    /// The part of `m` this read wants, as file offsets.
    fn wanted(&self, m: &Mapped) -> Option<(u64, u64)> {
        let (lo, hi) = (self.base.max(m.offset), self.end().min(m.end));
        (lo < hi).then_some((lo, hi))
    }
    /// The hole up to file offset `to`, which must not precede `done`.
    fn zero_to(&mut self, to: u64) -> Result<usize, ReadError> {
        let at = (to - self.base) as usize;
        if at < self.done {
            return Err(ReadError::Metadata(Error::EIO));
        }
        self.zero_hole(at);
        Ok(at)
    }
    /// Add the wanted blocks of a device extent, checked against `crcs`
    /// (the REF's per-block checksums), to the pending run or new ones.
    fn push(&mut self, m: Mapped, crcs: &[u32]) -> Result<(), ReadError> {
        let Some((lo, hi)) = self.wanted(&m) else { return Ok(()) };
        let size = BLOCK_SIZE as u64;
        let mut index = (lo - m.offset) / size;
        let last = (hi - m.offset).div_ceil(size);
        while index < last {
            preemption_point();
            let logical = m.offset + index * size;
            let within = u64::from(m.extent.extent_offset) + index;
            let phys = m.extent.phys_start.checked_add(within).ok_or(ReadError::Metadata(Error::EIO))?;
            let crc = *usize::try_from(within).ok().and_then(|i| crcs.get(i))
                .ok_or(ReadError::Metadata(Error::EIO))?;
            let joins = self.blocks != 0
                && self.blocks < RUN_BLOCKS
                && self.phys.checked_add(self.blocks as u64) == Some(phys)
                && self.first + self.blocks as u64 * size == logical
                && self.hi == logical;
            if !joins {
                self.flush()?;
                self.first = logical;
                self.phys = phys;
                self.lo = logical.max(lo);
            }
            self.crcs[self.blocks] = crc;
            self.blocks += 1;
            self.hi = (logical + size).min(hi);
            index += 1;
        }
        Ok(())
    }
    /// Copy the wanted part of an extent whose data has not reached the device.
    fn private(&mut self, m: Mapped, bytes: &[u8]) -> Result<(), ReadError> {
        let Some((lo, hi)) = self.wanted(&m) else { return Ok(()) };
        self.flush()?;
        let at = self.zero_to(lo)?;
        let from = u64::from(m.extent.extent_offset) * BLOCK_SIZE as u64 + (lo - m.offset);
        let length = (hi - lo) as usize;
        let source = usize::try_from(from).ok()
            .and_then(|from| bytes.get(from..from.checked_add(length)?))
            .ok_or(ReadError::Data)?;
        self.target.copy_in(at, source);
        self.done = at + length;
        Ok(())
    }
    /// Issue the pending run as one device request and check its blocks: in
    /// place when the target holds the run contiguously, else through
    /// `staging`. A failed run goes to the target, which may go on. With a
    /// deferral (a no-wait pass), a run comes from an earlier read made with
    /// the lock released, or is recorded for such a read; the device is not
    /// read, and no block cache holds file data to serve it from
    /// (docs/plans/e3-page-cache.md 14).
    fn flush(&mut self) -> Result<(), ReadError> {
        if self.blocks == 0 {
            return Ok(());
        }
        let blocks = core::mem::take(&mut self.blocks);
        let length = blocks * BLOCK_SIZE;
        let at = self.zero_to(self.lo)?;
        let skip = (self.lo - self.first) as usize;
        let take = (self.hi - self.lo) as usize;
        let run = DeferredRun {
            lo: self.lo, hi: self.hi, first: self.first, phys: self.phys, blocks, crcs: self.crcs,
        };
        let crcs = run.crcs();
        if let Some(deferral) = self.deferral.as_deref_mut() {
            let out = self.target.contiguous(at, take).unwrap_or(&mut []);
            let filled = deferral.filled(&run, out);
            if filled {
                self.target.wrote(at, take);
                self.done = at + take;
                return Ok(());
            }
            // The pass ends in NeedsIo; these bytes come from the read made
            // with the lock released. A run the deferral refuses (its read
            // failed) goes to the target as a failed run.
            if let Err(error) = deferral.want(run) {
                self.target.failed(at, take, error)?;
            }
            self.done = at + take;
            return Ok(());
        }
        let (result, staged) = {
            let direct = if skip == 0 && take == length { self.target.contiguous(at, length) } else { None };
            let staged = direct.is_none();
            let bytes = match direct {
                Some(bytes) => bytes,
                None => {
                    if self.staging.len() < length {
                        self.staging
                            .try_reserve_exact(length - self.staging.len())
                            .map_err(|_| ReadError::Device(crate::block::BlockError::OutOfMemory))?;
                        self.staging.resize(length, 0);
                    }
                    &mut self.staging[..length]
                }
            };
            (read_checked(self.device, self.phys, bytes, crcs), staged)
        };
        match result {
            Ok(()) => {
                if staged {
                    self.target.copy_in(at, &self.staging[skip..skip + take]);
                } else {
                    self.target.wrote(at, take);
                }
            }
            Err(error) => self.target.failed(at, take, error)?,
        }
        self.done = at + take;
        Ok(())
    }
    /// Issue the last run, and tell the target the hole after it.
    fn finish(mut self) -> Result<(), ReadError> {
        self.flush()?;
        self.zero_hole(self.len);
        Ok(())
    }
}
#[derive(Clone, Default)]
pub struct SetAttr {
    pub mode: Option<u32>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    pub atime: Option<Time>,
    pub mtime: Option<Time>,
}

// DIR_ENTRY is ordered by name hash, DIR_INDEX by cookie. Keep the cookies
// of the most recently searched directory per Files view, by name hash, so a
// directory is emptied without a walk of DIR_INDEX for each name (#3078). A
// larger directory than this, whose cookies would take some megabytes, or an
// allocation failure uses a streaming lookup.
const COOKIE_CACHE_ENTRIES: usize = 128 * 1024;
/// The first lookup in a directory with more entries than this streams, since
/// it can be the only one. The next one reads all the cookies.
const COOKIE_CACHE_AT_ONCE: u64 = 512;
struct DirectoryCookies {
    dir: u64,
    /// (name hash, cookie) of each entry, or None before the second lookup.
    cookies: Option<OrderedSet<(u64, u64)>>,
}

impl DirectoryCookies {
    /// The cookies of the names that hash to `hash`.
    fn of(cookies: &OrderedSet<(u64, u64)>, hash: u64) -> impl Iterator<Item = u64> + '_ {
        cookies.range((hash, 0)..=(hash, u64::MAX)).map(|&(_, cookie)| cookie)
    }

    fn insert(cookies: &mut OrderedSet<(u64, u64)>, hash: u64, cookie: u64) -> bool {
        cookies.len() < COOKIE_CACHE_ENTRIES && cookies.try_insert((hash, cookie)).is_ok()
    }
}

// In a persistent mount, default-root inodes are tagged only in memory.
// Both trees retain their on-disk inode numbers and share one SPACE transaction.
pub(super) const DEFAULT_TREE: u64 = 1 << 63;
// A writable clone attached to the live writer for a paired deploy
// (docs/metal/paired-generations.md 3.1). The tag is the two-bit field
// `ino & TREE_TAGS`, with three valid values: 0, DEFAULT_TREE and STAGING_TREE.
pub const STAGING_TREE: u64 = 1 << 62;
pub(super) const TREE_TAGS: u64 = DEFAULT_TREE | STAGING_TREE;

/// The most blocks a data REF covers (design 2.4), and so an EXTENT item.
const EXTENT_BLOCKS: u64 = 256;
const EXTENT_RUN_BYTES: usize = EXTENT_BLOCKS as usize * BLOCK_SIZE;

pub(crate) enum StagedRun {
    Heap(Vec<u8>),
    #[cfg(any(target_os = "none", target_os = "breenix"))]
    Direct(crate::block::cache::frames::Block),
}

impl StagedRun {
    fn copy(bytes: &[u8], checkpoint: bool) -> Result<Self, Error> {
        if checkpoint && bytes.len() == EXTENT_RUN_BYTES {
            #[cfg(any(target_os = "none", target_os = "breenix"))]
            if let Some(block) = crate::block::cache::frames::Block::try_copy_no_reclaim(bytes) {
                return Ok(Self::Direct(block));
            }
        }
        Ok(Self::Heap(format::copied(bytes)?))
    }
    /// A staged run of `len` bytes that `fill` writes in place, chosen as
    /// `copy` chooses: a checkpoint's whole run goes to a direct-map block
    /// when one is free without reclaim. A byte `fill` does not reach reads
    /// as 0 (`format::RunFill::finish`).
    fn filled(len: usize, checkpoint: bool, fill: &dyn Fn(&mut format::RunFill<'_>)) -> Result<Self, Error> {
        if checkpoint && len == EXTENT_RUN_BYTES {
            #[cfg(any(target_os = "none", target_os = "breenix"))]
            if let Some(block) = crate::block::cache::frames::Block::try_fill_no_reclaim(len, |out| {
                let mut run = format::RunFill::new(out);
                fill(&mut run);
                run.finish()
            }) {
                return Ok(Self::Direct(block));
            }
        }
        let mut bytes = Vec::new();
        format::filled_into(&mut bytes, len, fill)?;
        Ok(Self::Heap(bytes))
    }
}

/// An extent's data for `Files::place_extent`: bytes it copies into staged
/// runs, or a run a checkpoint's drain already staged.
enum Placed<'b> {
    Copy(&'b [u8]),
    Staged(StagedRun),
}

impl Placed<'_> {
    fn bytes(&self) -> &[u8] {
        match self {
            Self::Copy(bytes) => bytes,
            Self::Staged(run) => run,
        }
    }
}

impl core::ops::Deref for StagedRun {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match self {
            Self::Heap(bytes) => bytes,
            #[cfg(any(target_os = "none", target_os = "breenix"))]
            Self::Direct(block) => block.as_slice(),
        }
    }
}

#[cfg(test)]
impl core::ops::DerefMut for StagedRun {
    fn deref_mut(&mut self) -> &mut [u8] {
        match self {
            Self::Heap(bytes) => bytes,
            #[cfg(any(target_os = "none", target_os = "breenix"))]
            Self::Direct(block) => block.as_mut_slice(),
        }
    }
}

pub struct Files<'a, S: NodeStore + 'a> {
    txn: Transaction<'a, S>,
    root: Root,
    root_id: u64,
    default: Option<Root>,
    // The attached staging tree's root id and ROOT item (3.1). It has no
    // on-disk record of its attachment.
    staging: Option<(u64, Root)>,
    // Shared copy-on-write with a scratch fork, so freeze copies no set.
    roots: Arc<OrderedMap<u64, Root>>,
    next_root_id: u64,
    changed_roots: OrderedSet<u64>,
    writable: bool,
    hash_key: [u8; 16],
    cookies: Option<DirectoryCookies>,
    // Non-private extents retain their generation's immutable REF tree. New
    // extents are served from data until the next Files view is opened.
    space_root: BlockPtr,
    data: OrderedMap<u64, StagedRun>,
    // The runs that a checkpoint's drain wrote already, by their length in
    // bytes. Only the device has their bytes: nothing reads a drained run in
    // the view that drained it.
    written: OrderedMap<u64, usize>,
    // While a checkpoint's drain records them (DEV-312(3)): the addresses
    // of the data runs placed since its last `take_placed`.
    placed: Option<Vec<u64>>,
    open_inodes: Inodes,
    // A journal replay's view (`journal_apply::replay_view`): the journal
    // records no opens, so `open_inodes` does not say which files were open.
    journal_replay: bool,
    orphans: OrderedMap<u64, Orphan>,
    // Cleanup newly deferred by this transaction, funded by its namespace grants.
    orphan_count: u64,
    // The topology bound on that cleanup's FS nodes (DEV-286(c)).
    orphan_reach: Cell<Option<OrphanReach>>,
    // Pending trims (DEV-97(3)): each file's TRIM item, by inode, with the
    // size its trim batches cut its extents back to.
    trims: OrderedMap<u64, u64>,
    // A trim was pending at some point of this generation, so a snapshot may
    // have copied its TRIM item to a root this view does not index (review C2).
    trim_seen: bool,
    // The incompat bits the inodes stored this generation need (Inode::incompat).
    incompat_seen: u64,
    // Changes give back the blocks they replace one by one (`carve_run`).
    thrift: bool,
    // Decoded EXTENT items of recently read inodes; see ExtentMaps.
    extent_maps: RefCell<ExtentMaps>,
    // A namespace operation's edits while it computes them (DEV-79(3b)).
    staged: Option<Staged>,
}
/// The topology bound on one generation's queued orphan cleanup
/// (Files::orphan_fs_nodes, DEV-286(c)).
#[derive(Clone, Copy)]
struct OrphanReach {
    generation: u64,
    /// The mounted root's id, the staging tree's id (0 without one), and
    /// whether the default tree is included: the trees the count covers.
    trees: (u64, u64, bool),
    /// 2 × earlier nodes + height once found, at least `priced`.
    bound: Option<u64>,
    /// The budget of the last walk that passed it.
    walked: u64,
    /// The most FS nodes an estimate of this generation has priced.
    priced: u64,
}
/// The Files fields a fork or a restartable copy carries over (DEV-88(3)).
struct CopiedState {
    root: Root,
    root_id: u64,
    default: Option<Root>,
    staging: Option<(u64, Root)>,
    roots: Arc<OrderedMap<u64, Root>>,
    next_root_id: u64,
    changed_roots: OrderedSet<u64>,
    writable: bool,
    hash_key: [u8; 16],
    space_root: BlockPtr,
    open_inodes: Inodes,
    journal_replay: bool,
    orphans: OrderedMap<u64, Orphan>,
    orphan_count: u64,
    orphan_reach: Option<OrphanReach>,
    trims: OrderedMap<u64, u64>,
    trim_seen: bool,
    // The incompat bits the inodes stored this generation need (Inode::incompat).
    incompat_seen: u64,
}
/// One tree change a namespace operation stages before the transaction
/// changes: the tree (an inode's tag), the inode that selects it, the key and
/// the new value, or no value to delete.
struct StagedEdit {
    tag: u64,
    ino: u64,
    key: Key,
    value: Option<Vec<u8>>,
}
/// A staged change of the reference count of the data run at `start`: one
/// reference more, or one fewer.
struct StagedCount {
    /// How many edits were staged before it. It is applied after them and
    /// before the next.
    at: usize,
    start: u64,
    length: u64,
    increment: bool,
}
/// Files state a staged operation changes after its edits apply.
enum Follow {
    NextInode { dir: u64, next: u64 },
    Orphan { ino: u64 },
    /// The file's TRIM item now holds `end`, or the item is removed.
    Trim { ino: u64, end: Option<u64> },
}
/// A namespace operation's computed changes (DEV-79(3b)). The operation
/// runs its reads, copies and encodings against this list, which its reads
/// see over the tree; the transaction stays unchanged until the list is
/// complete and applied.
#[derive(Default)]
struct Staged {
    edits: Vec<StagedEdit>,
    counts: Vec<StagedCount>,
    follow: Vec<Follow>,
    /// What the staged inodes add to `Files::incompat_seen`. The superblock
    /// keeps such a bit for good, so an operation that is refused adds none.
    incompat: u64,
}
/// Edits `Files::prepare` planned and reserved, for `apply_prepared`.
pub(super) struct Prepared(Staged);
/// How one `Files::batch` ended.
enum Batched {
    /// Its edits were made.
    Made,
    /// Its plan found a full leaf group; the transaction is as it was.
    Full,
    /// Its first pass or plan refused; the transaction is as it was.
    Refused,
}
/// One tree's run of a sorted staged list, as a B-tree batch.
struct SortedRun<'a>(&'a [StagedEdit]);
impl btree::Batch for SortedRun<'_> {
    fn len(&self) -> usize { self.0.len() }
    fn key(&self, i: usize) -> Key { self.0[i].key }
    fn value(&self, i: usize) -> Option<&[u8]> { self.0[i].value.as_deref() }
}
/// One name `Files::remove_batch` removes: a file's (`unlink`) or an empty
/// directory's (`rmdir`).
pub struct Removal<'a> {
    pub dir: u64,
    pub name: &'a [u8],
    pub directory: bool,
    pub at: Time,
}
/// One file `Files::create_batch` creates: `create_born`'s arguments, or
/// with `plain`, a regular file's `create_node_prepared` arguments with no
/// symlink target, `after` being the inode given to the create.
pub struct Birth<'a> {
    pub dir: u64,
    pub name: &'a [u8],
    pub ino: u64,
    pub at: Time,
    pub after: Inode,
    pub plain: bool,
}
impl Staged {
    fn latest(&self, tag: u64, key: Key) -> Option<Option<&[u8]>> {
        self.edits.iter().rev().find(|edit| edit.tag == tag && edit.key == key)
            .map(|edit| edit.value.as_deref())
    }
    fn touches(&self, tag: u64, lower: Key, upper: Key) -> bool {
        self.edits.iter().any(|edit| edit.tag == tag && (lower..=upper).contains(&edit.key))
    }
}
/// The format-v1 namespace of an installed single-root checkpoint. A caller
/// supplies the node store and retains the generation pin while walking it.
#[derive(Clone, Copy)]
pub struct NamespaceRoot {
    root: BlockPtr,
    hash_key: [u8; 16],
    pub next_inode: u64,
}

impl NamespaceRoot {
    pub fn inode(self, store: &impl NodeStore, ino: u64) -> Result<Inode, Error> {
        let bytes = btree::search(store, self.root, key(ino, format::INODE, 0))?
            .ok_or(Error::ENOENT)?;
        decode_inode(&bytes)
    }

    pub fn bucket(self, store: &impl NodeStore, dir: u64, name: &[u8]) -> Result<Vec<DirRecord>, Error> {
        let offset = siphash::hash(&self.hash_key, name);
        let bytes = btree::search(store, self.root, key(dir, format::DIR_ENTRY, offset))?
            .unwrap_or_default();
        dir_records(&bytes)
    }

    pub fn hash(self, name: &[u8]) -> u64 {
        siphash::hash(&self.hash_key, name)
    }

    pub fn visit_cookies(
        self,
        store: &impl NodeStore,
        dir: u64,
        next_index: u64,
        cookie: u64,
        emit: &mut dyn FnMut(u64, DirRecord) -> bool,
    ) -> Result<(), Error> {
        btree::visit_range(
            store,
            self.root,
            key(dir, format::DIR_INDEX, cookie.max(2)),
            key(dir, format::DIR_INDEX, u64::MAX),
            &mut |k, bytes| {
                if k.offset >= next_index {
                    return Err(Error::EIO);
                }
                Ok(emit(k.offset + 1, dir_index_record(bytes)?))
            },
        )
    }
}

impl<'a, S: NodeStore + 'a> Files<'a, S> {
    /// Create root 1 in the formatter's sole, unpublished generation.
    pub fn format(store: S, sb: &Superblock) -> Result<Self, Error> {
        valid_time(sb.mkfs_time)?;
        let mut txn = Transaction::format(store, sb.fs_uuid, sb.total_blocks)?;
        let root = txn.create_tree(sb.fs_uuid)?;
        let mut files = Self {
            txn,
            root: Root {
                root,
                next_inode: 16,
                source_root: 0,
                created_generation: 1,
                ctime: sb.mkfs_time,
                flags: 0,
                name: format::copied(b"default")?,
            },
            root_id: 1,
            default: None,
            staging: None,
            roots: Arc::default(),
            next_root_id: sb.next_root_id,
            changed_roots: OrderedSet::new(),
            writable: true,
            hash_key: sb.dirhash_key,
            cookies: None,
            space_root: sb.space_root,
            data: OrderedMap::new(),
            written: OrderedMap::new(),
            placed: None,
            thrift: false,
            open_inodes: Inodes::default(),
            journal_replay: false,
            orphans: OrderedMap::new(),
            orphan_count: 0,
            orphan_reach: Cell::new(None),
            trims: OrderedMap::new(),
            trim_seen: false,
            incompat_seen: 0,
            extent_maps: RefCell::default(),
            staged: None,
        };
        files.put_inode(
            2,
            root_inode(1, sb.mkfs_time),
        )?;
        Ok(files)
    }

    /// Reserve the journal and put its coordinates in the first publication.
    /// The formatter supplies a zeroed region.
    pub fn allocate_initial_journal(&mut self) -> Result<format::JournalFields, Error> {
        self.require_writable()?;
        let blocks = super::journal::DEFAULT_REGION_BLOCKS;
        let start = self.txn.allocate_journal(blocks)?;
        Ok(format::JournalFields { start, blocks, seq: 1, head: 0, record: 0 })
    }

    /// Import source timestamps after data and children, before mkfs publication.
    /// Later transactions must use setattr's normal ctime/btime semantics.
    pub fn set_initial_times(&mut self, ino: u64, times: [Time; 4]) -> Result<(), Error> {
        self.require_writable()?;
        if self.txn.generation() != 1 {
            return Err(Error::EINVAL);
        }
        for t in times {
            valid_time(t)?;
        }
        let mut inode = self.inode(ino)?;
        [inode.atime, inode.mtime, inode.ctime, inode.btime] = times;
        self.put_inode(ino, inode)
    }
    pub fn new(store: S, sb: &Superblock, root_id: u64, writable: bool) -> Result<Self, Error> {
        let entries = recover::space_items(&store, sb)?;
        #[cfg(test)]
        super::commit::publication_measurement::files_view(entries.len());
        let mut roots = OrderedMap::new();
        for (k, bytes) in entries {
            preemption_point();
            if k.item_type == format::ROOT {
                roots.put(k.offset, Root::decode(&bytes)?).map_err(|_| Error::ENOMEM)?;
            }
        }
        let root = roots.get(&root_id).ok_or(Error::ENOENT)?.clone();
        if writable && root.flags & 1 != 0 {
            return Err(Error::EROFS);
        }
        // Initial recovery reads the ORPHAN range once. Continuations retain
        // this index; later publications visit only newly eligible work.
        let mut orphans = OrderedMap::new();
        for (key, _) in btree::range(&store, root.root,
            key(ORPHAN_OBJECT, format::ORPHAN, 0),
            key(ORPHAN_OBJECT, format::ORPHAN, u64::MAX))?
        {
            orphans.put(key.offset, Orphan { work: true, unvalidated: true, service: true, ..Orphan::default() })
                .map_err(|_| Error::ENOMEM)?;
        }
        let mut trims = OrderedMap::new();
        read_trims(&store, &root, 0, &mut trims)?;
        let trim_seen = !trims.is_empty();
        let roots = Arc::try_new(roots).map_err(|_| Error::ENOMEM)?;
        Ok(Self {
            txn: Transaction::new_owned(
                store,
                sb.space_root,
                sb.generation.checked_add(1).ok_or(Error::EIO)?,
            )?,
            root,
            root_id,
            default: None,
            staging: None,
            roots,
            next_root_id: sb.next_root_id,
            changed_roots: OrderedSet::new(),
            writable,
            hash_key: sb.dirhash_key,
            cookies: None,
            space_root: sb.space_root,
            data: OrderedMap::new(),
            written: OrderedMap::new(),
            placed: None,
            thrift: false,
            open_inodes: Inodes::default(),
            journal_replay: false,
            orphans,
            orphan_count: 0,
            orphan_reach: Cell::new(None),
            trims,
            trim_seen,
            incompat_seen: 0,
            extent_maps: RefCell::default(),
            staged: None,
        })
    }
    /// Attach the default tree for persistent-root binds, including read-only recovery.
    pub fn include_default_tree(&mut self) -> Result<(), Error> {
        if self.root_id == 1 {
            return Err(Error::EINVAL);
        }
        let default = self.roots.get(&1).ok_or(Error::ENOENT)?.clone();
        if default.flags & 1 != 0 || default.next_inode >= STAGING_TREE
            || self.root.next_inode >= STAGING_TREE
        {
            return Err(Error::EIO);
        }
        self.include_orphans(&default, DEFAULT_TREE)?;
        self.default = Some(default);
        Ok(())
    }

    /// Index a tree's ORPHAN and TRIM items under its namespace tag. A refusal
    /// part way removes the entries it added, so no item of a tree that is
    /// not included stays indexed (review C3).
    fn include_orphans(&mut self, root: &Root, tag: u64) -> Result<(), Error> {
        let result = (|| {
            let orphans = btree::range(&self.txn.view(), root.root,
                key(ORPHAN_OBJECT, format::ORPHAN, 0),
                key(ORPHAN_OBJECT, format::ORPHAN, u64::MAX))?;
            for (record, _) in orphans {
                if record.offset >= STAGING_TREE { return Err(Error::EIO); }
                let ino = record.offset | tag;
                self.orphans.put(ino, Orphan { work: true, unvalidated: true, service: true, ..Orphan::default() })
                    .map_err(|_| Error::ENOMEM)?;
            }
            read_trims(&self.txn.view(), root, tag, &mut self.trims)
        })();
        if result.is_err() {
            self.forget_tagged_work(tag);
        }
        result?;
        self.trim_seen |= !self.trims.is_empty();
        Ok(())
    }
    /// Remove the ORPHAN and TRIM index entries of namespace tag `tag`. It
    /// only removes, so it makes no heap request.
    fn forget_tagged_work(&mut self, tag: u64) {
        self.orphans.retain(|&ino, _| ino & TREE_TAGS != tag);
        self.trims.retain(|&ino, _| ino & TREE_TAGS != tag);
    }

    pub fn includes_default_tree(&self) -> bool { self.default.is_some() }

    /// Serve writable root `id` as the staging tree, tagged STAGING_TREE
    /// (docs/metal/paired-generations.md 3.1). The root must be committed:
    /// a clone made in this transaction would share nodes the booted tree
    /// already holds privately.
    pub fn include_staging_tree(&mut self, id: u64) -> Result<(), Error> {
        self.require_writable()?;
        if id == 1 || id == self.root_id || self.staging.is_some() || self.changed_roots.contains(&id) {
            return Err(Error::EBUSY);
        }
        let root = self.roots.get(&id).ok_or(Error::ENOENT)?.clone();
        if root.flags & 1 != 0 {
            return Err(Error::EROFS);
        }
        if root.next_inode >= STAGING_TREE || self.root.next_inode >= STAGING_TREE {
            return Err(Error::EIO);
        }
        self.forget_staged()?;
        self.include_orphans(&root, STAGING_TREE)?;
        self.staging = Some((id, root));
        Ok(())
    }

    /// Stop serving the staging tree; returns its root id. Refused while a
    /// staged orphan or trim awaits its work or the tree has changes not yet committed.
    pub fn exclude_staging_tree(&mut self) -> Result<u64, Error> {
        let (id, root) = self.staging.as_ref().ok_or(Error::EINVAL)?;
        if self.orphans.range(STAGING_TREE..DEFAULT_TREE).next().is_some()
            || self.trims.range(STAGING_TREE..DEFAULT_TREE).next().is_some()
            || self.roots.get(id) != Some(root)
        {
            return Err(Error::EBUSY);
        }
        let id = *id;
        self.forget_staged()?;
        self.staging = None;
        Ok(id)
    }

    /// Stop serving a staging tree whose attach failed before its first change
    /// (review C3): its ORPHAN and TRIM entries are only the index the attach
    /// built, and the items stay in the draft for its next attach.
    pub fn abandon_staging_tree(&mut self) -> Result<(), Error> {
        self.staging.as_ref().ok_or(Error::EINVAL)?;
        self.forget_staged()?;
        self.forget_tagged_work(STAGING_TREE);
        self.staging = None;
        Ok(())
    }

    /// Drop per-inode state of the staging tag. The next attach reuses the
    /// tag for a root whose local inode numbers name other files.
    /// The open set's copy is its only refusable step, and it comes first.
    fn forget_staged(&mut self) -> Result<(), Error> {
        let staged = |ino: u64| ino & TREE_TAGS == STAGING_TREE;
        if self.open_inodes.iter().any(|&ino| staged(ino)) {
            self.open_set_mut()?.retain(|&ino| !staged(ino));
        }
        let maps = self.extent_maps.get_mut();
        while let Some(at) = maps.maps.iter().position(|map| staged(map.ino)) {
            maps.bytes -= maps.maps.swap_remove(at).bytes;
        }
        if self.cookies.as_ref().is_some_and(|cache| staged(cache.dir)) {
            self.cookies = None;
        }
        Ok(())
    }

    pub fn includes_staging_tree(&self) -> bool { self.staging.is_some() }

    pub fn namespace_root(&self) -> NamespaceRoot {
        NamespaceRoot { root: self.root.root, hash_key: self.hash_key, next_inode: self.root.next_inode }
    }

    /// The namespace tag of `ino`: 0 (the booted tree), DEFAULT_TREE or
    /// STAGING_TREE. A tag whose tree is not included selects the booted tree,
    /// whose stored inode numbers stay below STAGING_TREE (namespace_ino), so
    /// its lookups return ENOENT.
    pub(super) fn tag(&self, ino: u64) -> u64 {
        match ino & TREE_TAGS {
            DEFAULT_TREE if self.default.is_some() => DEFAULT_TREE,
            STAGING_TREE if self.staging.is_some() => STAGING_TREE,
            _ => 0,
        }
    }

    fn tagged(&self) -> bool {
        self.default.is_some() || self.staging.is_some()
    }

    fn tree(&self, ino: u64) -> &Root {
        match self.tag(ino) {
            0 => &self.root,
            DEFAULT_TREE => self.default.as_ref().unwrap(),
            _ => &self.staging.as_ref().unwrap().1,
        }
    }

    fn tree_mut(&mut self, ino: u64) -> (&mut Transaction<'a, S>, &mut Root) {
        match self.tag(ino) {
            0 => (&mut self.txn, &mut self.root),
            DEFAULT_TREE => (&mut self.txn, self.default.as_mut().unwrap()),
            _ => (&mut self.txn, &mut self.staging.as_mut().unwrap().1),
        }
    }

    fn inode_key(&self, ino: u64, kind: u8, offset: u64) -> Key {
        key(ino ^ self.tag(ino), kind, offset)
    }

    // An EXTENT change is the inode's write generation for its extent map.
    fn insert(&mut self, ino: u64, key: Key, bytes: &[u8]) -> Result<(), Error> {
        if self.staged.is_some() {
            let value = format::copied(bytes)?;
            return self.stage(ino, key, Some(value));
        }
        self.apply(ino, key, Some(bytes))
    }

    fn delete(&mut self, ino: u64, key: Key) -> Result<(), Error> {
        if self.staged.is_some() {
            return self.stage(ino, key, None);
        }
        self.apply(ino, key, None)
    }

    fn apply(&mut self, ino: u64, key: Key, value: Option<&[u8]>) -> Result<(), Error> {
        if key.item_type == format::EXTENT {
            self.extent_maps.get_mut().changed(ino);
        }
        let (txn, root) = self.tree_mut(ino);
        match value {
            Some(bytes) => { txn.insert(&mut root.root, key, bytes)?; }
            None => { txn.delete(&mut root.root, key)?; }
        }
        Ok(())
    }

    fn stage(&mut self, ino: u64, key: Key, value: Option<Vec<u8>>) -> Result<(), Error> {
        let tag = self.tag(ino);
        let staged = self.staged.as_mut().ok_or(Error::EIO)?;
        staged.edits.try_reserve(1).map_err(|_| Error::ENOMEM)?;
        staged.edits.push(StagedEdit { tag, ino, key, value });
        Ok(())
    }

    /// Change the reference count of the allocation at `start`, or stage
    /// the change after the edits staged so far.
    fn change_count(&mut self, start: u64, length: u64, increment: bool) -> Result<(), Error> {
        if let Some(staged) = self.staged.as_mut() {
            staged.counts.try_reserve(1).map_err(|_| Error::ENOMEM)?;
            staged.counts.push(StagedCount { at: staged.edits.len(), start, length, increment });
            return Ok(());
        }
        self.apply_count(start, length, increment)
    }

    fn apply_count(&mut self, start: u64, length: u64, increment: bool) -> Result<(), Error> {
        if increment {
            Ok(self.txn.increment(start, length)?)
        } else {
            Ok(self.txn.release(start, length, false)?)
        }
    }

    /// Record a Files change that follows the staged edits, or make it now.
    fn follow(&mut self, follow: Follow) -> Result<(), Error> {
        match self.staged.as_mut() {
            Some(staged) => {
                staged.follow.try_reserve(1).map_err(|_| Error::ENOMEM)?;
                staged.follow.push(follow);
                Ok(())
            }
            None => self.apply_follow(follow),
        }
    }

    fn apply_follow(&mut self, follow: Follow) -> Result<(), Error> {
        match follow {
            Follow::NextInode { dir, next } => self.tree_mut(dir).1.next_inode = next,
            Follow::Orphan { ino } => {
                self.orphan_count = self.orphan_count.checked_add(1).ok_or(Error::EIO)?;
                // planning reserved this entry (staged_whole).
                // An open file's release prices only its unlink: its
                // deletion after the last close is priced then (DEV-261(3)).
                let open = self.open_inodes.contains(&ino);
                match self.orphans.get_mut(&ino) {
                    Some(orphan) => {
                        orphan.work |= !open;
                        orphan.deferred |= open;
                    }
                    None => {
                        self.orphans.put(ino, Orphan { work: !open, deferred: open, ..Orphan::default() })
                            .map_err(|_| Error::ENOMEM)?;
                    }
                }
            }
            // trim_batch reserved a new entry's room before its first change.
            Follow::Trim { ino, end: Some(end) } => {
                self.trims.insert_reserved(ino, end);
                self.trim_seen = true;
            }
            Follow::Trim { ino, end: None } => { self.trims.remove(&ino); }
        }
        Ok(())
    }

    /// One item of `ino`'s tree, as the staged edits leave it.
    fn search(&self, ino: u64, key: Key) -> Result<Option<Vec<u8>>, Error> {
        if let Some(value) = self.staged.as_ref().and_then(|staged| staged.latest(self.tag(ino), key)) {
            return value.map(format::copied).transpose().map_err(Error::from);
        }
        Ok(btree::search(&self.txn.view(), self.tree(ino).root, key)?)
    }

    /// Visit `ino`'s items in [lower, upper] as the staged edits leave them.
    fn visit(
        &self,
        ino: u64,
        lower: Key,
        upper: Key,
        visit: &mut dyn FnMut(Key, &[u8]) -> Result<bool, Error>,
    ) -> Result<(), Error> {
        let tag = self.tag(ino);
        let Some(staged) = self.staged.as_ref().filter(|staged| staged.touches(tag, lower, upper)) else {
            return btree::visit_range(&self.txn.view(), self.tree(ino).root, lower, upper, visit);
        };
        // Merge each staged key's last edit into the stored range as it
        // streams, so a visitor that stops early (a cookie lookup in a
        // directory over the cookie cache) reads no further and copies no
        // stored item (#3653 review).
        let in_range = |edit: &&StagedEdit| edit.tag == tag && (lower..=upper).contains(&edit.key);
        let mut edits: Vec<(Key, usize, Option<&[u8]>)> = Vec::new();
        edits.try_reserve_exact(staged.edits.iter().filter(in_range).count()).map_err(|_| Error::ENOMEM)?;
        edits.extend(staged.edits.iter().enumerate().filter(|(_, edit)| in_range(edit))
            .map(|(at, edit)| (edit.key, at, edit.value.as_deref())));
        edits.sort_unstable_by_key(|&(key, at, _)| (key, core::cmp::Reverse(at)));
        edits.dedup_by_key(|&mut (key, _, _)| key);
        let mut next = 0;
        let mut open = true;
        btree::visit_range(&self.txn.view(), self.tree(ino).root, lower, upper, &mut |key, bytes| {
            while let Some(&(staged_key, _, value)) = edits.get(next).filter(|edit| edit.0 < key) {
                next += 1;
                if let Some(value) = value {
                    if !visit(staged_key, value)? { open = false; return Ok(false); }
                }
            }
            let value = match edits.get(next) {
                Some(&(staged_key, _, value)) if staged_key == key => { next += 1; value }
                _ => Some(bytes),
            };
            match value {
                Some(value) if !visit(key, value)? => { open = false; Ok(false) }
                _ => Ok::<_, Error>(true),
            }
        })?;
        for &(key, _, value) in edits[next..].iter().filter(|_| open) {
            if let Some(value) = value {
                if !visit(key, value)? { break; }
            }
        }
        Ok(())
    }

    /// Run a namespace operation in two passes (DEV-79(3b)). The first runs
    /// it against a staged edit list: its reads, copies and encodings, with the
    /// transaction unchanged, so a refusal there is ENOMEM with the
    /// transaction as it was. The second applies the list as one unit (`whole`).
    /// Inside another operation's first pass, `op`'s edits join that
    /// operation's list, and are planned and applied with it.
    pub(super) fn staged_whole<T>(&mut self, op: impl FnOnce(&mut Self) -> Result<T, Error>) -> Result<T, Error> {
        if self.staged.is_some() {
            return op(self);
        }
        let (value, prepared) = self.prepare(op)?;
        self.apply_prepared(prepared)?;
        Ok(value)
    }
    /// `staged_whole`'s first pass, for a caller with its own change between
    /// the passes (review C2: a page edit). Run `op` against a staged edit
    /// list, plan each edit against the trees as they stand and reserve what
    /// the plans ask of the transaction. A refusal leaves it unchanged. The
    /// plan stays in the transaction's pool for `apply_prepared`; the next
    /// `prepare` drops a plan left unapplied.
    pub(super) fn prepare<T>(&mut self, op: impl FnOnce(&mut Self) -> Result<T, Error>) -> Result<(T, Prepared), Error> {
        self.prepare_with(op, None)
    }
    /// Remove each name in turn, as one operation whose edits are planned
    /// and made as B-tree batches: the staged list keeps each key's last
    /// edit, in key order, and each leaf takes its group of them in one walk
    /// (DEV-316(3)). The tree ends as the removals one at a time leave it.
    /// Returns how many of the leading removals it made, each batch with the
    /// transaction unchanged when its first pass or plan refuses (a failed
    /// removal, a refused allocation, or a count or EXTENT edit a batch does
    /// not take); the caller then removes the next one on its own, which
    /// meets the same refusal at the same removal. A batch whose plan finds
    /// a full leaf group is made as two halves (`batches`).
    pub fn remove_batch(&mut self, removals: &[Removal<'_>]) -> Result<usize, Error> {
        self.batches(removals.len(), |files, range| {
            for removal in &removals[range] {
                preemption_point();
                if removal.directory {
                    files.rmdir_edits(removal.dir, removal.name, removal.at)?;
                } else {
                    files.unlink_edits(removal.dir, removal.name, removal.at)?;
                }
            }
            Ok(())
        })
    }
    /// Create each file in turn, as `create_born` (or for a plain birth,
    /// `create_node_prepared`) does, as one batch (`remove_batch`;
    /// DEV-318(2)). Each create's first pass reads the inode number the
    /// creates before it staged (`next_inode`), so the batch assigns the
    /// numbers one at a time would; a number other than the birth's refuses
    /// the batch, as the one-at-a-time replay refuses it. Returns how many of
    /// the leading creates it made, as `remove_batch` does.
    pub fn create_batch(&mut self, births: &[Birth<'_>]) -> Result<usize, Error> {
        self.batches(births.len(), |files, range| {
            for birth in &births[range] {
                preemption_point();
                if birth.plain {
                    files.plain_edits(birth.dir, birth.name, birth.ino, birth.at, birth.after)?;
                } else {
                    files.born_edits(birth.dir, birth.name, birth.ino, birth.at, birth.after)?;
                }
            }
            Ok(())
        })
    }
    /// Make `op` over `0..len` as batches (`batch`), and return how many
    /// leading entries were made. A batch whose plan has a full leaf group
    /// is retried as its first half, and the rest follow in batches of that
    /// size (#3660 review: one plan cannot size a leaf an earlier group of
    /// the same batch split). Another refusal ends it.
    fn batches(&mut self, len: usize, op: impl Fn(&mut Self, core::ops::Range<usize>) -> Result<(), Error>)
        -> Result<usize, Error>
    {
        let (mut done, mut size) = (0, len);
        while done < len {
            let range = done..len.min(done + size);
            let count = range.len();
            // An apply error returns without `done`: the transaction is
            // poisoned then (`Transaction::result`), so the parts already
            // made are not published and need no replay record (#3661
            // review Nit 1).
            match self.batch(|files| op(files, range))? {
                Batched::Made => done += count,
                Batched::Full if count > 1 => {
                    #[cfg(test)]
                    btree::measurement::halving();
                    size = count.div_ceil(2);
                }
                Batched::Full | Batched::Refused => break,
            }
        }
        Ok(done)
    }
    /// `op`'s edits, staged, sorted, planned and made as B-tree batches.
    fn batch(&mut self, op: impl FnOnce(&mut Self) -> Result<(), Error>) -> Result<Batched, Error> {
        let mut full = false;
        let prepared = self.prepare_with(op, Some(&mut full));
        let Ok(((), Prepared(staged))) = prepared else {
            return Ok(if full { Batched::Full } else { Batched::Refused });
        };
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        let mut lap = crate::profile::ReplayLap::start();
        let applied = self.whole(|files| {
            let mut start = 0;
            while start < staged.edits.len() {
                let tag = staged.edits[start].tag;
                let end = start + staged.edits[start..].iter().take_while(|edit| edit.tag == tag).count();
                let (txn, root) = files.tree_mut(staged.edits[start].ino);
                txn.change_batch(&mut root.root, &SortedRun(&staged.edits[start..end]))?;
                start = end;
            }
            for follow in staged.follow {
                files.apply_follow(follow)?;
            }
            files.incompat_seen |= staged.incompat;
            Ok(())
        });
        self.txn.end_planned();
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        lap.lap(crate::profile::DR_APPLY);
        applied.map(|()| Batched::Made)
    }
    /// The staged list in (tree, key) order with each key's last edit only,
    /// for `remove_batch`'s plan. Refused when the operation staged a count
    /// change or an EXTENT edit, which a batch does not take.
    fn sort_staged(edits: Vec<StagedEdit>) -> Result<Vec<StagedEdit>, Error> {
        if edits.iter().any(|edit| edit.key.item_type == format::EXTENT) {
            return Err(Error::EIO);
        }
        let mut order: Vec<(u64, Key, usize)> = Vec::new();
        order.try_reserve_exact(edits.len()).map_err(|_| Error::ENOMEM)?;
        order.extend(edits.iter().enumerate().map(|(i, edit)| (edit.tag, edit.key, i)));
        order.sort_unstable();
        let mut sorted = Vec::new();
        sorted.try_reserve_exact(edits.len()).map_err(|_| Error::ENOMEM)?;
        let mut slots: Vec<Option<StagedEdit>> = Vec::new();
        slots.try_reserve_exact(edits.len()).map_err(|_| Error::ENOMEM)?;
        slots.extend(edits.into_iter().map(Some));
        for (n, &(tag, key, i)) in order.iter().enumerate() {
            // The last staged edit of a key is the one the tree keeps.
            if order.get(n + 1).is_some_and(|&(next_tag, next_key, _)| next_tag == tag && next_key == key) {
                continue;
            }
            sorted.push(slots[i].take().ok_or(Error::EIO)?);
        }
        Ok(sorted)
    }
    /// `prepare`, or with `full` given, its batch form (`batch`): the edits
    /// planned as B-tree batches, and `full` set when a plan refuses because
    /// a leaf group is full.
    fn prepare_with<T>(&mut self, op: impl FnOnce(&mut Self) -> Result<T, Error>, mut full: Option<&mut bool>)
        -> Result<(T, Prepared), Error>
    {
        let batch = full.is_some();
        if self.staged.is_some() {
            return Err(Error::EIO);
        }
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        let mut lap = crate::profile::ReplayLap::start();
        self.txn.end_planned();
        self.staged = Some(Staged::default());
        let before = self.txn.changes();
        let result = op(self);
        let mut staged = self.staged.take().unwrap_or_default();
        debug_assert_eq!(self.txn.changes(), before, "a staged pass changed the transaction");
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        {
            lap.lap(crate::profile::DR_OP);
            lap.add(crate::profile::DR_EDITS, staged.edits.len() as u64);
        }
        let planned = result.and_then(|value| {
            if batch {
                if !staged.counts.is_empty() {
                    return Err(Error::EIO);
                }
                staged.edits = Self::sort_staged(core::mem::take(&mut staged.edits))?;
                let mut start = 0;
                while start < staged.edits.len() {
                    let tag = staged.edits[start].tag;
                    let end = start + staged.edits[start..].iter().take_while(|edit| edit.tag == tag).count();
                    let root = self.tree(staged.edits[start].ino).root;
                    if !self.txn.plan_batch(root, &SortedRun(&staged.edits[start..end]))? {
                        if let Some(full) = full.as_deref_mut() {
                            *full = true;
                        }
                        return Err(Error::ENOMEM);
                    }
                    start = end;
                }
            }
            for edit in staged.edits.iter().filter(|_| !batch) {
                preemption_point();
                let root = self.tree(edit.ino).root;
                self.txn.plan_change(root, edit.key, edit.value.as_deref())?;
            }
            for count in &staged.counts {
                self.txn.plan_count_change(count.start, count.length)?;
            }
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            lap.lap(crate::profile::DR_PLAN);
            self.txn.reserve_planned()?;
            let orphans = staged.follow.iter().filter(|follow| matches!(follow, Follow::Orphan { .. })).count();
            self.orphans.reserve_inserts(orphans).map_err(|_| Error::ENOMEM)?;
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            lap.lap(crate::profile::DR_RESERVE);
            Ok(value)
        });
        match planned {
            Ok(value) => Ok((value, Prepared(staged))),
            Err(error) => {
                self.txn.end_planned();
                // The cookie cache may name an edit that was not applied.
                self.cookies = None;
                Err(error)
            }
        }
    }
    /// Apply what `prepare` planned and reserved, as one unit.
    pub(super) fn apply_prepared(&mut self, Prepared(staged): Prepared) -> Result<(), Error> {
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        let mut lap = crate::profile::ReplayLap::start();
        let applied = self.apply_staged(staged);
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        lap.lap(crate::profile::DR_APPLY);
        applied
    }
    fn apply_staged(&mut self, staged: Staged) -> Result<(), Error> {
        let applied = self.whole(|files| {
            // Each count change runs where the operation made it, between
            // its edits, so an EXTENT edit sees the counts it saw.
            let mut counts = staged.counts.iter().peekable();
            for (i, edit) in staged.edits.iter().enumerate() {
                preemption_point();
                while let Some(count) = counts.next_if(|count| count.at == i) {
                    files.apply_count(count.start, count.length, count.increment)?;
                }
                files.apply(edit.ino, edit.key, edit.value.as_deref())?;
            }
            for count in counts {
                files.apply_count(count.start, count.length, count.increment)?;
            }
            for follow in staged.follow {
                files.apply_follow(follow)?;
            }
            files.incompat_seen |= staged.incompat;
            Ok(())
        });
        self.txn.end_planned();
        applied
    }

    fn namespace_ino(&self, context: u64, local: u64) -> Result<u64, Error> {
        if self.tagged() && local >= STAGING_TREE {
            return Err(Error::EIO);
        }
        Ok(local | self.tag(context))
    }

    fn decode_inode(&self, ino: u64, value: &[u8]) -> Result<Inode, Error> {
        let mut inode = decode_inode(value)?;
        if inode.parent != 0 {
            inode.parent = self.namespace_ino(ino, inode.parent)?;
        }
        Ok(inode)
    }

    /// Freeze generation N (E24 coordinator 597/601(1)) and return N+1's
    /// scratch Files view over frozen N and `store`, the published N-1 store.
    /// Constant work: the transaction's private maps move into one shared
    /// immutable layer, the open and ROOT indexes are shared copy-on-write,
    /// and the fork's orphan sets start empty. This view keeps preparing N; the fork only describes N+1
    /// for foreground callers until N+1's changes are replayed onto N's
    /// published view. Its data map starts empty: N's private data is written
    /// only by preparation.
    pub fn fork(&mut self, store: S) -> Result<Self, Error> {
        let state = self.copy_state(false)?;
        let txn = self.txn.fork(store)?;
        Ok(Self::from_state(state, txn))
    }
    /// Freeze as `fork` does, and also return N's preparation view
    /// (DEV-88(3)). This view stays N's immutable seed. The preparation's
    /// copy is allocated before the freeze moves any map, so a
    /// refusal leaves N open and unchanged.
    pub fn fork_restartable(&mut self, scratch: S, preparation: S) -> Result<(Self, Self), Error> {
        let copy = self.copy_state(true)?;
        let fork = self.copy_state(false)?;
        let (scratch, txn) = self.txn.fork_restartable(scratch, preparation)?;
        Ok((Self::from_state(fork, scratch), Self::from_state(copy, txn)))
    }
    /// A fresh preparation (or replay) of this seed, whose transaction's
    /// private maps are empty or frozen (DEV-88(3)).
    pub fn restart_copy(&self, store: S) -> Result<Self, Error> {
        let state = self.copy_state(true)?;
        let txn = self.txn.restart_copy(store)?;
        Ok(Self::from_state(state, txn))
    }
    #[inline(never)]
    #[cfg(any(test, target_os = "none", target_os = "breenix"))]
    pub(super) fn admission_copy(&self, store: S) -> Result<Self, Error> {
        let state = self.copy_state(true)?;
        let txn = self.txn.admission_copy(store)?;
        Ok(Self::from_state(state, txn))
    }
    /// `admission_copy` of a preparation that has drained its dirty data:
    /// the copy keeps the transaction's allocations but not the drained
    /// blocks' bytes, which only reads and serialization use. For a trial
    /// that prices a publication and is then dropped (DEV-261(3)).
    #[cfg(any(test, target_os = "none", target_os = "breenix"))]
    pub(super) fn pricing_copy(&self, store: S) -> Result<Self, Error> {
        let state = self.copy_state_without_data(true)?;
        let txn = self.txn.admission_copy(store)?;
        Ok(Self::from_state(state, txn))
    }

    #[cfg(any(test, target_os = "none", target_os = "breenix"))]
    pub(super) fn admission_allocated(&self) -> u64 {
        self.txn.admission_allocated()
    }

    pub fn restart_journaled(&mut self, store: S) -> Result<Self, Error> {
        let state = space::index_memory(|| self.copy_state(true))?;
        let txn = self.txn.journaled_restart(store)?;
        Ok(Self::from_state(state, txn))
    }

    pub fn restore_journal(&mut self, attempt: &mut Self) -> Result<(), Error> {
        Ok(self.txn.restore_journal(&mut attempt.txn)?)
    }

    pub fn finish_journal(&mut self) {
        self.txn.finish_journal();
    }

    /// The Files state a view over a transaction copy starts from, copied
    /// fallibly. A scratch fork (`whole` false) starts with empty orphan sets
    /// and changed roots: the orphan sets decide which orphans preparation
    /// reclaims, and N+1's unlinks, opens and closes reach them in N's view by
    /// replay. A restartable copy takes them whole; its seed has no staged
    /// operation and no private data.
    fn copy_state(&self, whole: bool) -> Result<CopiedState, Error> {
        if whole && !(self.data.is_empty() && self.written.is_empty()) {
            return Err(Error::EIO);
        }
        self.copy_state_without_data(whole)
    }
    /// `copy_state`, leaving private data buffers out of the copy.
    fn copy_state_without_data(&self, whole: bool) -> Result<CopiedState, Error> {
        if whole && self.staged.is_some() {
            return Err(Error::EIO);
        }
        let staging = match &self.staging {
            Some((id, root)) => Some((*id, root.try_clone()?)),
            None => None,
        };
        let (changed_roots, orphans, orphan_count, orphan_reach) = if whole {
            (self.changed_roots.try_clone().map_err(|_| Error::ENOMEM)?,
                self.orphans.try_clone().map_err(|_| Error::ENOMEM)?, self.orphan_count, self.orphan_reach.get())
        } else {
            (OrderedSet::new(), OrderedMap::new(), 0, None)
        };
        Ok(CopiedState {
            root: self.root.try_clone()?,
            root_id: self.root_id,
            default: self.default.as_ref().map(Root::try_clone).transpose()?,
            staging,
            roots: self.roots.clone(),
            next_root_id: self.next_root_id,
            changed_roots,
            writable: self.writable,
            hash_key: self.hash_key,
            space_root: self.space_root,
            open_inodes: self.open_inodes.clone(),
            journal_replay: self.journal_replay,
            orphans,
            orphan_count,
            orphan_reach,
            trims: self.trims.try_clone().map_err(|_| Error::ENOMEM)?,
            trim_seen: self.trim_seen,
            incompat_seen: self.incompat_seen,
        })
    }
    fn from_state(state: CopiedState, txn: Transaction<'a, S>) -> Self {
        Self {
            txn,
            root: state.root,
            root_id: state.root_id,
            default: state.default,
            staging: state.staging,
            roots: state.roots,
            next_root_id: state.next_root_id,
            changed_roots: state.changed_roots,
            writable: state.writable,
            hash_key: state.hash_key,
            // Resolve cookies against the new tree when it first needs them.
            // The publisher keeps its own cache through continuation.
            cookies: None,
            space_root: state.space_root,
            // N's private data is written only by preparation.
            data: OrderedMap::new(),
            written: OrderedMap::new(),
            placed: None,
            thrift: false,
            open_inodes: state.open_inodes,
            journal_replay: state.journal_replay,
            orphans: state.orphans,
            orphan_count: state.orphan_count,
            orphan_reach: Cell::new(state.orphan_reach),
            trims: state.trims,
            trim_seen: state.trim_seen,
            incompat_seen: state.incompat_seen,
            // Built on first read, as cookies are.
            extent_maps: RefCell::default(),
            staged: None,
        }
    }
    /// The stored INODE item, whether or not the inode is still linked.
    pub fn stored_inode(&self, ino: u64) -> Result<Inode, Error> {
        let value = self.search(ino, self.inode_key(ino, format::INODE, 0))?.ok_or(Error::ENOENT)?;
        self.decode_inode(ino, &value)
    }
    /// Continue from this generation's COW state. The immutable node store
    /// supplies filled pointers; ROOT and DEAD indexes retain their custody.
    /// No mount/recovery scan belongs on this publication path.
    pub fn next_generation(&mut self, store: S, sb: &Superblock) -> Result<(), Error> {
        let generation = sb.generation.checked_add(1).ok_or(Error::EIO)?;
        #[cfg(test)]
        super::commit::publication_measurement::files_view(self.changed_roots.len());
        // The index is made unshared once, then filled in place.
        space::index_memory(|| self.roots_mut().map(|_| ()))?;
        for &id in &self.changed_roots {
            preemption_point();
            let root = persisted_root(&store, sb, id)?;
            space::index_memory(|| {
                if id == self.root_id { self.root = root.try_clone()?; }
                if id == 1 && self.default.is_some() { self.default = Some(root.try_clone()?); }
                if let Some((_, current)) = self.staging.as_mut().filter(|(staged, _)| *staged == id) {
                    *current = root.try_clone()?;
                }
                let root = if space::index_credit_in_use() { root.try_clone()? } else { root };
                Arc::get_mut(&mut self.roots).ok_or(Error::EIO)?.put(id, root)
                    .map_err(|_| Error::ENOMEM)?;
                Ok::<_, Error>(())
            })?;
        }
        self.txn = self.txn.continue_with(store, sb.space_root, generation)?;
        self.space_root = sb.space_root;
        self.next_root_id = sb.next_root_id;
        self.changed_roots.clear();
        self.orphan_count = 0;
        self.orphan_reach.set(None);
        self.trim_seen = !self.trims.is_empty();
        Ok(())
    }
    /// Optional caches built during private preparation may point into the
    /// protected workspace. The installed view starts with cold caches.
    pub fn discard_preparation_caches(&mut self) {
        self.changed_roots = OrderedSet::new();
        self.extent_maps = RefCell::default();
        self.cookies = None;
    }

    fn require_writable(&self) -> Result<(), Error> {
        if self.writable { Ok(()) } else { Err(Error::EROFS) }
    }
    /// Run one operation's edits as a unit (E1-15 review C1). An error after
    /// the transaction changed leaves part of the operation in it, so `whole`
    /// poisons the transaction and commit refuses it. An error before the
    /// first change, such as a refused copy, leaves it healthy.
    fn whole<T>(&mut self, op: impl FnOnce(&mut Self) -> Result<T, Error>) -> Result<T, Error> {
        let before = self.txn.changes();
        let result = op(self);
        if result.is_err() && self.txn.changes() != before {
            self.txn.poison();
        }
        result
    }
    /// The ROOT index, made unshared first: a scratch fork shares it.
    fn roots_mut(&mut self) -> Result<&mut OrderedMap<u64, Root>, Error> {
        if Arc::get_mut(&mut self.roots).is_none() {
            let copy = self.roots.try_clone_with(|root| root.try_clone().map_err(|_| NoMemory))
                .map_err(|_| Error::ENOMEM)?;
            self.roots = Arc::try_new(copy).map_err(|_| Error::ENOMEM)?;
        }
        Arc::get_mut(&mut self.roots).ok_or(Error::EIO)
    }
    /// Room to record one ROOT in the index and the changed set, taken
    /// before the operation's first change (DEV-79(3b)).
    fn reserve_root_records(&mut self) -> Result<(), Error> {
        self.roots_mut()?.reserve_inserts(1).map_err(|_| Error::ENOMEM)?;
        self.changed_roots.reserve_inserts(1).map_err(|_| Error::ENOMEM)
    }
    /// Record a ROOT into the room `reserve_root_records` took.
    fn record_root(&mut self, id: u64, root: Root) -> Result<(), Error> {
        self.roots_mut()?.put(id, root).map_err(|_| Error::ENOMEM)?;
        self.changed_roots.try_insert(id).map_err(|_| Error::ENOMEM)?;
        Ok(())
    }
    /// Whether an error has poisoned this view's transaction.
    pub fn poisoned(&self) -> bool {
        self.txn.poisoned()
    }
    /// Leave the transaction as an edit that failed after its first change does.
    #[cfg(test)]
    pub fn end_midway(&mut self) { self.txn.poison(); }
    /// Map `extent` at `offset` of `ino` as damage would, with no reference
    /// counted and nothing checked.
    #[cfg(test)]
    pub fn put_extent(&mut self, ino: u64, offset: u64, extent: Extent) {
        let key = self.inode_key(ino, format::EXTENT, offset);
        self.extent_maps.get_mut().changed(ino);
        let (txn, root) = self.tree_mut(ino);
        txn.put_unchecked(&mut root.root, key, &extent.encode());
    }
    /// The caller closes dirty-page admission before taking this tree view.
    /// Share only the root; descendants acquire extra references on later COW.
    pub fn snapshot(&mut self, name: &[u8], read_only: bool) -> Result<u64, Error> {
        self.whole(|files| files.snapshot_edits(name, read_only))
    }
    fn snapshot_edits(&mut self, name: &[u8], read_only: bool) -> Result<u64, Error> {
        self.require_writable()?;
        valid_root_name(name)?;
        if self.root.name == name || self.roots.values().any(|root| root.name == name) {
            return Err(Error::EEXIST);
        }
        let id = self.next_root_id;
        if id <= 1 || self.roots.contains_key(&id) {
            return Err(Error::EIO);
        }
        let next = id.checked_add(1).ok_or(Error::ENOSPC)?;
        let root = Root {
            source_root: self.root_id,
            created_generation: self.txn.generation(),
            flags: u32::from(read_only),
            name: format::copied(name)?,
            ..self.root.try_clone()?
        };
        // The record, its copy for the ROOT index, its encoding and its
        // queue slot come before the reference it records (DEV-79(3b)).
        let indexed = root.try_clone()?;
        self.txn.check_root(&root)?;
        self.txn.reserve_root_change()?;
        self.reserve_root_records()?;
        self.txn.reserve_root_reference()?;
        self.txn.read_count(root.root.addr, 4)?;
        self.txn.increment(root.root.addr, 4)?;
        self.txn.update_checked_root(id, root)?;
        self.record_root(id, indexed)?;
        self.next_root_id = next;
        Ok(id)
    }
    /// Allocate an independent filesystem tree for a staged installation.
    pub fn create_empty_root(&mut self, name: &[u8], at: Time) -> Result<u64, Error> {
        self.whole(|files| files.create_empty_root_edits(name, at))
    }
    fn create_empty_root_edits(&mut self, name: &[u8], at: Time) -> Result<u64, Error> {
        self.require_writable()?;
        valid_root_name(name)?;
        valid_time(at)?;
        if self.root.name == name || self.roots.values().any(|root| root.name == name) {
            return Err(Error::EEXIST);
        }
        let id = self.next_root_id;
        if id <= 1 || self.roots.contains_key(&id) {
            return Err(Error::EIO);
        }
        let next = id.checked_add(1).ok_or(Error::ENOSPC)?;
        let generation = self.txn.generation();
        let uuid = self.txn.view().read_node(self.root.root)?.header.fs_uuid;
        // The names, the ROOT record's encoding and queue slot, and the new
        // tree's first item come before the tree is allocated (DEV-79(3b)).
        let record = |root, name| Root {
            root, next_inode: 16, source_root: 0, created_generation: generation,
            ctime: at, flags: 0, name,
        };
        let indexed_name = format::copied(name)?;
        let name = format::copied(name)?;
        let provisional = record(BlockPtr::default(), name);
        self.txn.check_root(&provisional)?;
        self.txn.reserve_root_change()?;
        self.reserve_root_records()?;
        let root = self.txn.create_tree_with(uuid, key(2, format::INODE, 0), &root_inode(generation, at).encode())?;
        self.txn.update_checked_root(id, record(root, provisional.name))?;
        self.record_root(id, record(root, indexed_name))?;
        self.next_root_id = next;
        Ok(id)
    }
    /// Publish a staged tree by changing its ROOT name in one transaction.
    pub fn rename_root(&mut self, from: &[u8], to: &[u8]) -> Result<(), Error> {
        self.require_writable()?;
        valid_root_name(from)?;
        valid_root_name(to)?;
        let (&id, root) = self.roots.iter().find(|(_, root)| root.name == from)
            .ok_or(Error::ENOENT)?;
        if id == 1 || id == self.root_id || self.staging.as_ref().is_some_and(|(staged, _)| *staged == id) {
            return Err(Error::EBUSY);
        }
        if self.roots.values().any(|root| root.name == to) {
            return Err(Error::EEXIST);
        }
        let root = Root { name: format::copied(to)?, ..root.try_clone()? };
        let indexed = root.try_clone()?;
        self.reserve_root_records()?;
        self.txn.update_root(id, root)?;
        self.record_root(id, indexed)?;
        Ok(())
    }
    /// Remove the incoming ROOT reference; a zero-count node keeps its children
    /// under DEAD ownership until a later reaper step (design 2.6).
    pub fn delete_root(&mut self, name: &[u8]) -> Result<(), Error> {
        self.whole(|files| files.delete_root_edits(name))
    }
    fn delete_root_edits(&mut self, name: &[u8]) -> Result<(), Error> {
        self.require_writable()?;
        valid_root_name(name)?;
        if self.root.name == name {
            return Err(Error::EBUSY);
        }
        let (&id, root) = self.roots.iter().find(|(_, root)| root.name == name)
            .ok_or(Error::ENOENT)?;
        if id == 1 || self.staging.as_ref().is_some_and(|(staged, _)| *staged == id) {
            return Err(Error::EBUSY);
        }
        // The ROOT removal's queue slot, and an unshared ROOT index to remove
        // it from, come before the reference drop, so a refusal leaves the
        // ROOT and its reference as they were (review C2, DEV-79(3b)).
        let addr = root.root.addr;
        self.txn.reserve_root_change()?;
        self.roots_mut()?;
        self.txn.reserve_root_release()?;
        // The tree's count is read and cached here, as snapshot create does,
        // so the release below makes no read or count-map insert (review C4).
        self.txn.read_count(addr, 4)?;
        self.txn.release(addr, 4, true)?;
        self.txn.delete_root(id)?;
        self.roots_mut()?.remove(&id);
        self.changed_roots.remove(&id);
        Ok(())
    }
    /// The mount snapshots live VNodes under its mutex; drops perform no I/O.
    pub fn retain_open_inodes(&mut self, inodes: BTreeSet<u64>) -> Result<(), Error> {
        let mut set = OrderedSet::new();
        set.reserve_inserts(inodes.len()).map_err(|_| Error::ENOMEM)?;
        for ino in inodes { set.insert_reserved(ino); }
        self.retain_open_set(Arc::try_new(set).map_err(|_| Error::ENOMEM)?)
    }
    /// `retain_open_inodes` with a shared snapshot, which a replayed record
    /// keeps for a restart (DEV-88(3)).
    pub fn retain_open_set(&mut self, inodes: Inodes) -> Result<(), Error> {
        let previous = core::mem::replace(&mut self.open_inodes, inodes);
        // The inodes in exactly one of the two sets: their orphans' work flags.
        let mut old = previous.iter().peekable();
        let mut new = self.open_inodes.iter().peekable();
        loop {
            let ino = match (old.peek(), new.peek()) {
                (None, None) => break,
                (Some(&&a), Some(&&b)) if a == b => { old.next(); new.next(); continue; }
                (Some(&&a), Some(&&b)) if a < b => { old.next(); a }
                (Some(_), Some(&&b)) => { new.next(); b }
                (Some(&&a), None) => { old.next(); a }
                (None, Some(&&b)) => { new.next(); b }
            };
            let open = self.open_inodes.contains(&ino);
            if let Some(orphan) = self.orphans.get_mut(&ino) {
                orphan.work = !(open && !orphan.unvalidated);
            }
        }
        Ok(())
    }
    /// The open-inode set, made unshared first: forks and restartable copies
    /// share it (review C6). A refused copy leaves the set as it was.
    fn open_set_mut(&mut self) -> Result<&mut OrderedSet<u64>, Error> {
        if Arc::get_mut(&mut self.open_inodes).is_none() {
            let copy = self.open_inodes.try_clone().map_err(|_| Error::ENOMEM)?;
            self.open_inodes = Arc::try_new(copy).map_err(|_| Error::ENOMEM)?;
        }
        Arc::get_mut(&mut self.open_inodes).ok_or(Error::EIO)
    }
    /// Give back the transaction's idle edit pool (`Transaction::release_idle_pool`)
    /// and the directory cookies.
    pub fn release_idle_pool(&mut self) {
        self.cookies = None;
        self.txn.release_idle_pool();
    }
    /// The shells and spares the transaction's edit pool keeps.
    #[cfg(test)]
    pub fn pool_kept(&self) -> usize {
        self.txn.pool_kept()
    }
    /// Room to mark one more inode open, with the set unshared, so a
    /// `set_inode_open(_, true)` after an operation's change makes no heap
    /// request (create_open, review M2).
    pub fn reserve_open(&mut self) -> Result<(), Error> {
        self.open_set_mut()?.reserve_inserts(1).map_err(|_| Error::ENOMEM)
    }
    /// Whether the open-inode set holds `ino`.
    pub fn inode_open(&self, ino: u64) -> bool {
        self.open_inodes.contains(&ino)
    }
    /// Update one VNode lifetime without rebuilding the open-inode snapshot.
    /// A refusal is ENOMEM with the set unchanged.
    pub fn set_inode_open(&mut self, ino: u64, open: bool) -> Result<(), Error> {
        if self.open_inodes.contains(&ino) != open {
            let set = self.open_set_mut()?;
            if open {
                set.reserve_inserts(1).map_err(|_| Error::ENOMEM)?;
                set.insert_reserved(ino);
            } else {
                set.remove(&ino);
            }
        }
        if let Some(orphan) = self.orphans.get_mut(&ino) {
            orphan.work = !(open && !orphan.unvalidated);
        }
        Ok(())
    }
    pub fn items(&self) -> Result<Vec<(Key, Vec<u8>)>, Error> {
        items(&self.txn.view(), self.root.root)
    }
    /// Describe COW paths without changing the private transaction.
    pub fn reservation_paths(&self, ino: u64) -> Result<txn::ReservationPaths, Error> {
        self.reservation_paths_with(ino, None)
    }
    /// `reservation_paths` with a count of the uncopied FS nodes that the
    /// caller has already.
    pub(super) fn reservation_paths_with(&self, ino: u64, uncopied: Option<u64>) -> Result<txn::ReservationPaths, Error> {
        let mut paths = self.txn.reservation_paths(self.tree(ino).root, ino ^ self.tag(ino), uncopied)?;
        // FS nodes gain a second reference only from a DEAD parent or from
        // `snapshot`, which shares its source's root node.
        paths.shared |= self.may_share_nodes(self.tree_id(ino));
        Ok(paths)
    }
    /// The key ranges that a batch of at most `items` changes reaches in
    /// `ino`: its INODE item, and its EXTENT items from the one that covers
    /// `start` to one past the batch. An `orphan`'s batch may also take the
    /// items after its last extent, so its range goes on through them. With
    /// them, how many of `items` there are.
    fn batch_ranges(&self, ino: u64, start: u64, items: usize, orphan: bool)
        -> Result<([(Key, Key); 2], usize), Error> {
        let block = BLOCK_SIZE as u64;
        let inode = self.inode_key(ino, format::INODE, 0);
        let lower = self.inode_key(ino, format::EXTENT, start.saturating_sub(255 * block));
        let mut upper = self.inode_key(ino, if orphan { u8::MAX } else { format::EXTENT }, u64::MAX);
        let mut found = 0;
        self.visit(ino, lower, upper, &mut |k, bytes| {
            preemption_point();
            if k.item_type == format::EXTENT
                && Mapped::decode(k, bytes)?.end <= start
            {
                return Ok(true);
            }
            found += 1;
            if found <= items + 1 { return Ok(true); }
            upper = k;
            Ok(false)
        })?;
        Ok(([(inode, inode), (lower, upper)], found.min(items)))
    }
    /// Read the nodes that `batch_paths` counts for a trim from `start`,
    /// leaves and their neighbors included.
    pub fn read_batch(&self, ino: u64, start: u64) -> Result<(), Error> {
        for (lower, upper) in self.batch_ranges(ino, start, TRIM_BATCH, false)?.0 {
            btree::read_range_nodes(&self.txn.view(), self.tree(ino).root, lower, upper)?;
        }
        Ok(())
    }
    /// The COW paths of one batch of at most `items` changes to `ino`'s
    /// EXTENT items from `start` on, its INODE item included, and how many
    /// changes there are to make. What the rest of the file holds does not
    /// count.
    pub(super) fn batch_paths(&self, ino: u64, start: u64, items: usize, orphan: bool)
        -> Result<(txn::ReservationPaths, usize), Error> {
        let mut nodes = 0;
        let (ranges, found) = self.batch_ranges(ino, start, items, orphan)?;
        for (lower, upper) in ranges {
            btree::range_nodes(&self.txn.view(), self.tree(ino).root, lower, upper, self.txn.generation(),
                &mut |_| { nodes += 1; true })?;
        }
        Ok((self.reservation_paths_with(ino, Some(nodes))?, found))
    }
    /// `batch_paths` with the paths of the ORPHAN and TRIM items.
    pub(super) fn trim_paths(&self, ino: u64, start: u64, items: usize, orphan: bool)
        -> Result<(txn::ReservationPaths, usize), Error> {
        let (mut paths, found) = self.batch_paths(ino, start, items, orphan)?;
        paths.uncopied_fs_nodes = paths.uncopied_fs_nodes.checked_add(
            self.txn.reservation_paths(self.tree(ino).root, ORPHAN_OBJECT, None)?.uncopied_fs_nodes,
        ).ok_or(Error::ENOSPC)?;
        Ok((paths, found))
    }
    fn tree_id(&self, ino: u64) -> u64 {
        match self.tag(ino) {
            0 => self.root_id,
            DEFAULT_TREE => 1,
            _ => self.staging.as_ref().unwrap().0,
        }
    }
    /// Whether another ROOT may hold nodes of tree `id`. Only `snapshot`
    /// shares FS nodes, and it records its source in `source_root`: a tree
    /// with no source that no other ROOT names as one is independent. A ROOT
    /// naming a deleted source may descend from any tree through it.
    fn may_share_nodes(&self, id: u64) -> bool {
        self.roots.get(&id).is_none_or(|root| root.source_root != 0)
            || self.roots.iter().any(|(&other, root)| other != id && root.source_root != 0
                && (root.source_root == id || !self.roots.contains_key(&root.source_root)))
    }
    pub fn root_pointer(&self) -> BlockPtr { self.root.root }
    /// The front end's name check for a create (BreenFS v2 design 7): the
    /// tree's side of `vacant`, from one read of the name's bucket. The
    /// caller asked the overlay first and checks the parent's kind and
    /// counters on the overlay's copy of it.
    /// `removed`: the front end holds an unlink of this name not yet applied,
    /// so the tree's entry is one the apply removes first; the bucket's room
    /// is still counted with it.
    pub fn front_vacant(&self, dir: u64, name: &[u8], removed: bool) -> Result<(), Error> {
        valid_name(name)?;
        let (_, bucket) = self.bucket(dir, name)?;
        if !removed && bucket.iter().any(|r| r.name == name) {
            return Err(Error::EEXIST);
        }
        if bucket.iter().map(|r| 10 + r.name.len()).sum::<usize>() + 10 + name.len() > 6144 {
            return Err(Error::ENOSPC);
        }
        Ok(())
    }
    /// The front end's room check for a rename (DEV-306): `rename`'s check of
    /// the destination name's bucket, from one read of it. Like
    /// `front_vacant`, it counts the bucket's names as the tree holds them.
    pub fn front_rename_room(&self, (from_dir, from): (u64, &[u8]), (to_dir, to): (u64, &[u8])) -> Result<(), Error> {
        valid_name(to)?;
        let (_, bucket) = self.bucket(to_dir, to)?;
        let retained: usize = bucket.iter()
            .filter(|r| r.name != to && !(from_dir == to_dir && r.name == from))
            .map(|r| 10 + r.name.len())
            .sum();
        if retained + 10 + to.len() > 6144 {
            return Err(Error::ENOSPC);
        }
        Ok(())
    }
    /// The front end's view of a create (BreenFS v2 design 7): the checks
    /// `create_node_prepared` makes before its first edit that
    /// `front_vacant` does not, and the new inode's number and contents,
    /// without an edit. Only the booted tree, so numbers are untagged.
    pub fn front_birth(&self, dir: u64, inode: Inode, at: Time, local: u64) -> Result<(u64, Inode), Error> {
        self.require_writable()?;
        if self.tagged() || self.tag(dir) != 0 {
            return Err(Error::EINVAL);
        }
        valid_time(at)?;
        let kind = inode_kind(inode.mode)?;
        if kind == 2 || kind == 7 {
            return Err(Error::EINVAL);
        }
        local.checked_add(1).filter(|_| local >= 16 && local < STAGING_TREE).ok_or(Error::EMLINK)?;
        Ok((local, created_inode(inode, kind, dir, None, at, self.txn.generation())))
    }
    /// A front-end create its unlink cancelled in the same open generation
    /// (BreenFS v2 design 7.2), applied in the create's place: the tree's
    /// inode number and the directory's next index advance and its times
    /// move as the create's did, with no inode, entry or size change, so
    /// the creates after it take the numbers and indices the overlay gave.
    pub fn front_vanished(&mut self, dir: u64, ino: u64, at: Time) -> Result<(), Error> {
        self.require_writable()?;
        if self.tagged() || self.tag(dir) != 0 || self.tree(dir).next_inode != ino {
            return Err(Error::EIO);
        }
        valid_time(at)?;
        let mut parent = self.directory(dir)?;
        parent.next_index = parent.next_index.checked_add(1).ok_or(Error::EMLINK)?;
        parent.mtime = at;
        parent.ctime = at;
        self.staged_whole(|files| {
            files.put_inode(dir, parent)?;
            files.follow(Follow::NextInode { dir, next: ino + 1 })
        })
    }
    /// The booted tree's next inode number.
    pub fn next_local_inode(&self) -> u64 { self.root.next_inode }
    /// The live SPACE root's level and node count.
    pub fn space_geometry(&self) -> (u64, u64) { self.txn.space_geometry() }
    /// Whether this view is N+1's scratch fork over frozen N (`fork`).
    #[cfg(any(test, target_os = "none", target_os = "breenix"))]
    pub(super) fn is_scratch(&self) -> bool { self.txn.is_scratch() }
    /// Mark this view as a journal replay's (`journal_replay`).
    pub(super) fn set_journal_replay(&mut self) { self.journal_replay = true; }
    /// The booted tree's nodes from earlier generations whose key ranges can
    /// hold the items of an object in `objects` (first and last), by address
    /// (`btree::object_nodes`): what a checkpoint's apply of the front end's
    /// keys of those objects can copy. `ORPHAN_OBJECT` names the orphan
    /// items. `each` returns false when it is out of memory, and the walk
    /// stops with ENOMEM.
    pub fn front_object_nodes(&self, objects: (u64, u64), each: &mut dyn FnMut(u64) -> bool) -> Result<(), Error> {
        match btree::object_nodes(&self.txn.view(), self.root.root, objects, self.txn.generation(), each)? {
            true => Ok(()),
            false => Err(Error::ENOMEM),
        }
    }
    /// Whether the view includes a default or staging tree.
    pub fn includes_tagged_tree(&self) -> bool { self.tagged() }
    /// The view's read-only store.
    pub fn store(&self) -> &S { self.txn.base() }
    pub fn store_mut(&mut self) -> &mut S { self.txn.base_mut() }
    /// See `Transaction::set_reuse_bound` (E2 design 7.1).
    pub fn set_reuse_bound(&mut self, bound: Arc<core::sync::atomic::AtomicU64>) {
        self.txn.set_reuse_bound(bound);
    }
    /// See `Transaction::place_nodes_together` (DEV-264(3), DEV-271).
    pub fn place_nodes_together(&mut self) {
        self.txn.place_nodes_together();
    }
    /// Project a pinned root through the same transaction's read paths. Open
    /// orphans in the writer's inode number space do not belong to this root.
    pub fn with_read_root<T>(
        &mut self,
        id: u64,
        closed: &Inodes,
        read: impl FnOnce(&Self) -> T,
    ) -> Result<T, Error> {
        let root = self.roots.get(&id).ok_or(Error::ENOENT)?.root;
        let original = core::mem::replace(&mut self.root.root, root);
        let opened = core::mem::replace(&mut self.open_inodes, closed.clone());
        // The writer's maps describe its own root, not the projected one.
        let maps = core::mem::replace(self.extent_maps.get_mut(), ExtentMaps::disabled());
        let value = read(self);
        *self.extent_maps.get_mut() = maps;
        self.open_inodes = opened;
        self.root.root = original;
        Ok(value)
    }
    #[cfg(test)]
    pub fn staging_pointer_for_test(&self) -> Option<BlockPtr> {
        self.staging.as_ref().map(|(_, root)| root.root)
    }
    #[cfg(test)]
    pub fn read_node_for_test(&self, ptr: BlockPtr) -> Result<Arc<btree::Node>, btree::Error> {
        self.txn.view().read_node(ptr)
    }
    pub fn root_growth(&self, root: BlockPtr) -> Result<btree::RootGrowth, Error> {
        Ok(btree::RootGrowth::read(&self.txn.view(), root)?)
    }
    pub fn has_orphans(&self) -> bool { !self.orphans.is_empty() }
    /// The orphans this view holds: unlinked inodes whose ORPHAN and INODE
    /// items stay in the FS tree until a checkpoint reclaims them.
    pub fn orphans_held(&self) -> usize { self.orphans.len() }
    /// Namespace edits can reach parents, victims, the next inode and ORPHAN.
    /// Count their COW paths before publishing any item changes. Shared ancestors
    /// may be counted more than once, making this an upper bound.
    pub fn metadata_reservation_paths(
        &self,
        objects: &[u64],
        new_inode: bool,
        orphans: bool,
    ) -> Result<txn::ReservationPaths, Error> {
        // A few objects: a sorted, deduplicated vector in reserved room.
        let mut unique = Vec::new();
        unique.try_reserve_exact(objects.len() + 1).map_err(|_| Error::ENOMEM)?;
        unique.extend_from_slice(objects);
        unique.sort_unstable();
        unique.dedup();
        let mut objects = unique;
        let dir = objects.first().copied().or((new_inode || orphans).then_some(2))
            .ok_or(Error::EINVAL)?;
        let tag = self.tag(dir);
        if objects.iter().any(|ino| self.tag(*ino) != tag) {
            return Err(Error::EINVAL);
        }
        if new_inode {
            objects.push(self.tree(dir).next_inode | tag);
            objects.sort_unstable();
            objects.dedup();
        }
        let mut paths = self.reservation_paths(dir)?;
        paths.uncopied_fs_nodes = 0;
        for object in objects {
            paths.uncopied_fs_nodes = paths.uncopied_fs_nodes.checked_add(
                self.reservation_paths(object)?.uncopied_fs_nodes,
            ).ok_or(Error::ENOSPC)?;
        }
        if orphans {
            paths.uncopied_fs_nodes = paths.uncopied_fs_nodes.checked_add(
                self.txn.reservation_paths(self.tree(dir).root, ORPHAN_OBJECT, None)?.uncopied_fs_nodes,
            ).ok_or(Error::ENOSPC)?;
        }
        Ok(paths)
    }
    /// Newly deferred orphan cleanup belongs to this transaction's grants;
    /// existing ORPHAN items are already part of the durable filesystem.
    pub fn metadata_debt(&self) -> Result<u64, Error> {
        Ok(self.metadata_estimate()?.blocks().map_err(txn::Error::from)?)
    }
    /// `metadata_debt` once an edit has happened: it reads no node, so it
    /// fails only where main's arithmetic did (#3586 review). It uses the
    /// cleanup bound the admission's estimate found, or else prices the
    /// cleanup per orphan.
    pub fn settled_metadata_debt(&self) -> Result<u64, Error> {
        Ok(self.estimate(false)?.blocks().map_err(txn::Error::from)?)
    }
    pub(super) fn metadata_estimate(&self) -> Result<super::reserve::Estimate, Error> {
        self.estimate(true)
    }
    /// `metadata_estimate` once an edit has happened (`settled_metadata_debt`).
    #[cfg(any(test, target_os = "none", target_os = "breenix"))]
    pub(super) fn settled_metadata_estimate(&self) -> Result<super::reserve::Estimate, Error> {
        self.estimate(false)
    }
    /// `metadata_estimate`; `walk` false counts no tree (`orphan_fs_nodes`).
    fn estimate(&self, walk: bool) -> Result<super::reserve::Estimate, Error> {
        // The deepest of the included trees, and each extra tree's ROOT update.
        let extra = [self.default.as_ref(), self.staging.as_ref().map(|(_, root)| root)];
        let root = self.deepest_root();
        let fs = self.orphan_fs_nodes(root.root.level, walk)?;
        let mut estimate = self.txn.metadata_estimate(root.root, self.orphan_count, fs)?;
        for _ in extra.iter().flatten() {
            estimate.space_changes = estimate.space_changes.checked_add(3).ok_or(Error::ENOSPC)?;
        }
        Ok(estimate)
    }
    fn deepest_root(&self) -> &Root {
        let extra = [self.default.as_ref(), self.staging.as_ref().map(|(_, root)| root)];
        extra.into_iter().flatten()
            .fold(&self.root, |deepest, root| if root.root.level > deepest.root.level { root } else { deepest })
    }
    /// The FS nodes the queued orphans' cleanup can copy, with the deepest
    /// included root at `level` (DEV-286(c)): the per-orphan estimate,
    /// twelve per orphan per level, capped by the trees' topology.
    ///
    /// The cleanup only deletes items, so it copies each node of an earlier
    /// generation at most once and allocates no other FS node; those nodes
    /// only leave the trees as the generation goes on. Their count when the
    /// bound is first found, as 2 × nodes + height (design 2.8's SPACE
    /// bound), stays a bound for the rest of the generation and is kept;
    /// the transaction's own copies and splits do not raise it, so no edit
    /// adds to it. The walk counts only up to where the bound would be below
    /// the per-orphan estimate, reading about one internal node per 441
    /// nodes counted, and walks again only once that estimate has doubled.
    /// A bound found later is at least what an earlier estimate priced, so
    /// the debt stays at or above grants already settled against it.
    ///
    /// Only an admission walks (`walk`): settlement after an edit takes the
    /// bound already found, or the per-orphan estimate, so a read refused
    /// there cannot fail an edit that has happened (#3586 review).
    ///
    /// A scratch fork takes the per-orphan estimate, as main does: its trees
    /// are frozen N's, but the cleanup runs on N's installed trees once the
    /// unlinks replay there, and N's preparation can add nodes to those trees
    /// first, such as the EXTENT leaves its drain inserts (#3586 review).
    fn orphan_fs_nodes(&self, level: u8, walk: bool) -> Result<u64, Error> {
        let levels = self.orphan_count.checked_mul(3 * 4 * (u64::from(level) + 2)).ok_or(Error::ENOSPC)?;
        if self.orphan_count == 0 || self.txn.is_scratch() {
            return Ok(levels);
        }
        let generation = self.txn.generation();
        let trees = (self.root_id, self.staging.as_ref().map_or(0, |(id, _)| *id), self.default.is_some());
        let cached = self.orphan_reach.get().filter(|reach| reach.generation == generation);
        let mut reach = cached.filter(|reach| reach.trees == trees).unwrap_or(OrphanReach {
            generation,
            trees,
            bound: None,
            walked: 0,
            priced: cached.map_or(0, |reach| reach.priced),
        });
        let budget = levels.saturating_sub(u64::from(level)) / 2;
        if walk && reach.bound.is_none() && budget > 0 && budget >= reach.walked.saturating_mul(2) {
            reach.walked = budget;
            if let Some(nodes) = self.earlier_tree_nodes(budget)? {
                let bound = nodes.saturating_mul(2).saturating_add(u64::from(level));
                reach.bound = Some(bound.max(reach.priced));
            }
        }
        let fs = reach.bound.map_or(levels, |bound| levels.min(bound));
        reach.priced = reach.priced.max(fs);
        self.orphan_reach.set(Some(reach));
        Ok(fs)
    }
    /// Nodes of an earlier generation in the trees that can hold orphans, or
    /// an empty result past `budget`.
    fn earlier_tree_nodes(&self, mut budget: u64) -> Result<Option<u64>, Error> {
        let view = self.txn.view();
        let generation = self.txn.generation();
        let trees = [Some(&self.root), self.default.as_ref(), self.staging.as_ref().map(|(_, root)| root)];
        let mut nodes = 0u64;
        for root in trees.into_iter().flatten() {
            let Some(count) = btree::earlier_nodes(&view, root.root, generation, budget)? else {
                return Ok(None);
            };
            nodes += count;
            budget -= count;
        }
        Ok(Some(nodes))
    }
    /// Quarantine of the prepared generation, before opening its successor.
    pub fn pending_summary(&self) -> space::PendingSummary {
        self.txn.pending_summary()
    }
    /// What a growing edit that can add a level to `dir`'s root adds to the
    /// queued orphans' cleanup estimate: (FS nodes, nodes whose SPACE changes
    /// it prices). The per-orphan estimate adds twelve of each per orphan;
    /// a topology bound already found caps the FS nodes (DEV-286(c)).
    pub fn orphan_growth_paths(&self, dir: u64, growing_items: usize) -> Result<(u64, u64), Error> {
        if self.orphan_count == 0 || !btree::may_grow_root(&self.txn.view(), self.tree(dir).root, growing_items)? {
            return Ok((0, 0));
        }
        let per_level = self.orphan_count.checked_mul(3 * 4).ok_or(Error::ENOSPC)?;
        let level = self.deepest_root().root.level;
        let before = self.orphan_fs_nodes(level, true)?;
        let fs = match self.orphan_reach.get().and_then(|reach| reach.bound) {
            Some(bound) => per_level.saturating_mul(u64::from(level) + 3).min(bound).saturating_sub(before),
            None => per_level,
        };
        Ok((fs, per_level))
    }
    pub fn inode(&self, ino: u64) -> Result<Inode, Error> {
        let inode = self.stored_inode(ino)?;
        if inode.nlink == 0 && !self.open_inodes.contains(&ino) {
            return Err(Error::ENOENT);
        }
        Ok(inode)
    }
    pub(super) fn put_inode(&mut self, ino: u64, mut inode: Inode) -> Result<(), Error> {
        #[cfg(test)]
        btree::measurement::mutation(4, 1);
        self.require_writable()?;
        inode.parent ^= self.tag(inode.parent);
        self.insert(ino, self.inode_key(ino, format::INODE, 0), &inode.encode())?;
        let incompat = self.staged.as_mut().map_or(&mut self.incompat_seen, |staged| &mut staged.incompat);
        *incompat |= inode.incompat();
        Ok(())
    }
    fn regular(&self, ino: u64) -> Result<Inode, Error> {
        let inode = self.inode(ino)?;
        match inode.mode & 0o170000 {
            0o100000 => Ok(inode),
            0o040000 => Err(Error::EISDIR),
            _ => Err(Error::EINVAL),
        }
    }
    fn directory(&self, ino: u64) -> Result<Inode, Error> {
        let inode = self.inode(ino)?;
        if inode.mode & 0o170000 != 0o040000 {
            return Err(Error::ENOTDIR);
        }
        Ok(inode)
    }
    fn bucket(&self, dir: u64, name: &[u8]) -> Result<(Key, Vec<DirRecord>), Error> {
        let k = self.inode_key(dir, format::DIR_ENTRY, siphash::hash(&self.hash_key, name));
        let bytes = self.search(dir, k)?.unwrap_or_default();
        Ok((k, dir_records(&bytes)?))
    }
    pub fn lookup(&self, dir: u64, name: &[u8]) -> Result<u64, Error> {
        valid_name(name)?;
        self.directory(dir)?;
        self.lookup_entry(dir, name)
    }
    /// `lookup` for a caller that checked `dir` is a directory.
    pub fn lookup_entry(&self, dir: u64, name: &[u8]) -> Result<u64, Error> {
        valid_name(name)?;
        self.bucket(dir, name)?
            .1
            .into_iter()
            .find(|r| r.name == name)
            .ok_or(Error::ENOENT)
            .and_then(|record| self.namespace_ino(dir, record.ino))
    }
    /// DIR_INDEX order is the persistent directory-cookie order. A read-only
    /// caller can bound each batch without materializing the whole directory.
    pub fn directory_entries(
        &self,
        dir: u64,
        cookie: u64,
        limit: usize,
    ) -> Result<Vec<(u64, DirRecord)>, Error> {
        let mut out = Vec::new();
        if limit != 0 {
            // A batch of at most `limit`: its room is taken before the walk.
            out.try_reserve_exact(limit.min(1024)).map_err(|_| Error::ENOMEM)?;
            let mut refused = false;
            self.visit_directory_entries(dir, cookie, &mut |next, entry| {
                if out.len() == out.capacity() && out.try_reserve(1).is_err() {
                    refused = true;
                    return false;
                }
                out.push((next, entry));
                out.len() < limit
            })?;
            if refused {
                return Err(Error::ENOMEM);
            }
        } else {
            self.directory(dir)?;
        }
        Ok(out)
    }
    /// Stream DIR_INDEX records without restarting at internal batch boundaries.
    /// The caller keeps the tree stable for the duration of the sink call.
    pub fn visit_directory_entries(
        &self,
        dir: u64,
        cookie: u64,
        emit: &mut dyn FnMut(u64, DirRecord) -> bool,
    ) -> Result<(), Error> {
        let mut copied = Ok(());
        self.visit_directory_names(dir, cookie, &mut |next, ino, kind, name| {
            match format::copied(name) {
                Ok(name) => emit(next, DirRecord { ino, kind, name }),
                Err(error) => { copied = Err(error); false }
            }
        })?;
        copied.map_err(Error::from)
    }
    /// `visit_directory_entries` with each record's inode number, kind byte
    /// and name, the name lent from the tree node for the call.
    pub fn visit_directory_names(
        &self,
        dir: u64,
        cookie: u64,
        emit: &mut dyn FnMut(u64, u64, u8, &[u8]) -> bool,
    ) -> Result<(), Error> {
        let inode = self.directory(dir)?;
        // The call that finds the end of a listing starts where no entry is.
        if cookie >= inode.next_index {
            return Ok(());
        }
        btree::visit_range(
            &self.txn.view(),
            self.tree(dir).root,
            self.inode_key(dir, format::DIR_INDEX, cookie.max(2)),
            self.inode_key(dir, format::DIR_INDEX, u64::MAX),
            &mut |k, bytes| {
                if k.offset >= inode.next_index {
                    return Err(Error::EIO);
                }
                let (ino, kind, name) = dir_index_name(bytes)?;
                let ino = self.namespace_ino(dir, ino).map_err(|_| btree::Error::InvalidNode)?;
                Ok(emit(k.offset + 1, ino, kind, name))
            },
        )
    }
    // Check the next directory cookie and collision payload before edits.
    fn vacant(&self, dir: u64, name: &[u8], kind: u8) -> Result<(), Error> {
        valid_name(name)?;
        let parent = self.directory(dir)?;
        let (_, bucket) = self.bucket(dir, name)?;
        if bucket.iter().any(|r| r.name == name) {
            return Err(Error::EEXIST);
        }
        if bucket.iter().map(|r| 10 + r.name.len()).sum::<usize>() + 10 + name.len() > 6144 {
            return Err(Error::ENOSPC);
        }
        parent.next_index.checked_add(1).ok_or(Error::EMLINK)?;
        parent.size.checked_add(1).ok_or(Error::EIO)?;
        if kind == 2 {
            parent.nlink.checked_add(1).ok_or(Error::EMLINK)?;
        }
        Ok(())
    }
    /// The staged checkpoint covers one root without orphan or trim service.
    pub fn supports_funded_checkpoint(&self) -> bool {
        self.roots.len() == 1 && self.default.is_none() && self.staging.is_none()
            && !self.has_orphans() && !self.has_trims()
    }

    pub fn namespace_bound(&self) -> Result<(Option<super::deferred::SpaceBound>, bool), Error> {
        if self.roots.len() != 1 || self.default.is_some() || self.staging.is_some() || self.has_trims() {
            return Ok((None, false));
        }
        Ok(self.txn.certify_single_leaf_namespace(self.root.root)?)
    }

    pub fn free_capacity(&self) -> (u64, u64) {
        self.txn.free_capacity()
    }
    /// `free_capacity` where this view holds a FREE index; a scratch fork
    /// holds no index and returns no stock.
    pub fn live_free(&self) -> Option<(u64, u64)> {
        self.txn.live_free()
    }

    /// D10-1R recovery floor at the live FS and SPACE geometry (DEV-240(2)).
    pub fn single_root_floor(&self) -> Result<super::reserve::Stock, super::space::Error> {
        let (space_height, _) = self.txn.space_geometry();
        super::reserve::single_root_floor(u64::from(self.root.root.level), space_height)
    }

    /// D10-1R service floor R0 at the live FS and SPACE geometry (DEV-257(1)).
    pub fn single_root_service_floor(&self) -> Result<super::reserve::Stock, super::space::Error> {
        let (space_height, _) = self.txn.space_geometry();
        super::reserve::single_root_service_floor(u64::from(self.root.root.level), space_height)
    }

    fn add_entry(
        &mut self,
        dir: u64,
        name: &[u8],
        ino: u64,
        kind: u8,
        at: Time,
    ) -> Result<(), Error> {
        self.vacant(dir, name, kind)?;
        let mut parent = self.directory(dir)?;
        let (k, records) = self.bucket(dir, name)?;
        let added = DirRecord {
            ino: ino ^ self.tag(ino),
            kind,
            name: format::copied(name)?,
        };
        let bytes = dir_bytes(&records, Some(&added))?;
        let record = added.encode()?;
        self.insert(dir, k, &bytes)?;
        self.insert(dir, self.inode_key(dir, format::DIR_INDEX, parent.next_index), &record)?;
        let cookie = parent.next_index;
        parent.next_index += 1;
        parent.size += 1;
        if kind == 2 {
            parent.nlink += 1;
        }
        parent.mtime = at;
        parent.ctime = at;
        self.put_inode(dir, parent)?;
        if let Some(cookies) = self.cookies.as_mut().filter(|cache| cache.dir == dir)
            .and_then(|cache| cache.cookies.as_mut())
        {
            if !DirectoryCookies::insert(cookies, k.offset, cookie) {
                self.cookies = None;
            }
        }
        Ok(())
    }

    /// The cookie of `name`, whose hash is `hash`, in a directory that has it.
    fn directory_cookie(&mut self, dir: u64, parent: &Inode, name: &[u8], hash: u64) -> Result<u64, Error> {
        let known = self.cookies.as_ref().filter(|cache| cache.dir == dir);
        if let Some(cookies) = known.and_then(|cache| cache.cookies.as_ref()) {
            // The caller compares the record of the cookie with the entry, so
            // only names with the same hash are read here.
            let mut same = DirectoryCookies::of(cookies, hash);
            let first = same.next().ok_or(Error::EIO)?;
            let Some(second) = same.next() else { return Ok(first) };
            let mut found = None;
            for cookie in [first, second].into_iter().chain(same) {
                let record = self.search(dir, self.inode_key(dir, format::DIR_INDEX, cookie))?.ok_or(Error::EIO)?;
                if DirRecord::decode_name(&record)? == name && found.replace(cookie).is_some() {
                    return Err(Error::EIO);
                }
            }
            return found.ok_or(Error::EIO);
        }
        let reads_all = parent.size <= COOKIE_CACHE_AT_ONCE
            || (known.is_some() && parent.size <= COOKIE_CACHE_ENTRIES as u64);
        let mut cache = reads_all.then(OrderedSet::new);
        self.cookies = None;
        let mut cookie = None;
        #[cfg(test)]
        super::preempt::context::observe(super::preempt::context::Event::ReadDirectoryCookie);
        self.visit(
            dir,
            self.inode_key(dir, format::DIR_INDEX, 0),
            self.inode_key(dir, format::DIR_INDEX, u64::MAX),
            &mut |key, bytes| {
                let entry = DirRecord::decode_name(bytes)?;
                if bytes.len() != 10 + entry.len() || !(2..parent.next_index).contains(&key.offset) {
                    return Err(Error::EIO);
                }
                if entry == name && cookie.replace(key.offset).is_some() {
                    return Err(Error::EIO);
                }
                if let Some(building) = &mut cache {
                    if !DirectoryCookies::insert(building, siphash::hash(&self.hash_key, entry), key.offset) {
                        cache = None;
                    }
                }
                Ok(cache.is_some() || cookie.is_none())
            },
        )?;
        self.cookies = Some(DirectoryCookies { dir, cookies: cache });
        cookie.ok_or(Error::EIO)
    }

    fn remove_entry(&mut self, dir: u64, name: &[u8], at: Time) -> Result<DirRecord, Error> {
        let parent = self.directory(dir)?;
        let (k, records) = self.bucket(dir, name)?;
        self.remove_found(dir, parent, name, (k, records), at)
    }
    /// `remove_entry` with the directory's inode and the name's bucket
    /// already read, as `unlink_edits`'s lookup read them.
    fn remove_found(
        &mut self,
        dir: u64,
        mut parent: Inode,
        name: &[u8],
        (k, mut records): (Key, Vec<DirRecord>),
        at: Time,
    ) -> Result<DirRecord, Error> {
        let pos = records
            .iter()
            .position(|r| r.name == name)
            .ok_or(Error::ENOENT)?;
        let record = records.remove(pos);
        let hash = k.offset;
        let cookie = self.directory_cookie(dir, &parent, name, hash)?;
        let index = self.inode_key(dir, format::DIR_INDEX, cookie);
        let indexed = self.search(dir, index)?.ok_or(Error::EIO)?;
        if indexed != record.encode()? { return Err(Error::EIO); }
        if records.is_empty() {
            self.delete(dir, k)?;
        } else {
            let bytes = dir_bytes(&records, None)?;
            self.insert(dir, k, &bytes)?;
        }
        self.delete(dir, index)?;
        parent.size = parent.size.checked_sub(1).ok_or(Error::EIO)?;
        if record.kind == 2 {
            parent.nlink = parent.nlink.checked_sub(1).ok_or(Error::EIO)?;
        }
        parent.mtime = at;
        parent.ctime = at;
        self.put_inode(dir, parent)?;
        if let Some(cookies) = self.cookies.as_mut().and_then(|cache| cache.cookies.as_mut()) {
            cookies.remove(&(hash, cookie));
        }
        Ok(record)
    }
    fn new_inode(
        &mut self,
        dir: u64,
        name: &[u8],
        mode: u32,
        target: Option<&[u8]>,
        at: Time,
    ) -> Result<u64, Error> {
        self.create_node_prepared(
            dir,
            name,
            Inode {
                mode,
                ..Inode::default()
            },
            target,
            at,
            |_, _| Ok(()),
        )
    }
    /// Prepare an open before publishing its name. Policy and preparation errors
    /// leave the transaction tree unchanged.
    pub fn create_node_prepared(
        &mut self,
        dir: u64,
        name: &[u8],
        inode: Inode,
        target: Option<&[u8]>,
        at: Time,
        prepare: impl FnOnce(u64, Inode) -> Result<(), Error>,
    ) -> Result<u64, Error> {
        self.staged_whole(|files| files.create_node_prepared_edits(dir, name, inode, target, at, |ino, inode| {
            prepare(ino, inode)?;
            Ok(inode)
        }))
    }

    pub fn apply_birth(
        &mut self, dir: u64, name: &[u8], ino: u64, birth: Inode, mut after: Inode,
    ) -> Result<(), Error> {
        // The dirty-page drain establishes the physical block count.
        after.nblocks = 0;
        self.staged_whole(|files| files.create_node_prepared_edits(
            dir, name, birth, None, birth.ctime,
            |assigned, created| {
                if assigned != ino || created != birth {
                    return Err(Error::EIO);
                }
                Ok(after)
            },
        )).map(|_| ())
    }
    /// A front-end create with its inode edits folded in (BreenFS v2 design
    /// 7.3): the regular file's create at `at`, storing `after`, the inode
    /// its edits left, with the created inode's generation and block count.
    /// The create and then each edit, applied in turn, store the same inode:
    /// each edit sets the fields it changed from the inode before it, which
    /// starts as the created inode.
    pub fn create_born(&mut self, dir: u64, name: &[u8], ino: u64, at: Time, after: Inode) -> Result<(), Error> {
        self.staged_whole(|files| files.born_edits(dir, name, ino, at, after))
    }
    /// A regular file's create with no target, as `create_node_prepared`
    /// makes it from `inode`, under the inode number `ino`.
    fn plain_edits(&mut self, dir: u64, name: &[u8], ino: u64, at: Time, inode: Inode) -> Result<(), Error> {
        if inode.mode & 0o170000 != 0o100000 {
            return Err(Error::EINVAL);
        }
        self.create_node_prepared_edits(dir, name, inode, None, at, |assigned, created| {
            if assigned != ino {
                return Err(Error::EIO);
            }
            Ok(created)
        }).map(|_| ())
    }
    fn born_edits(&mut self, dir: u64, name: &[u8], ino: u64, at: Time, after: Inode) -> Result<(), Error> {
        let template = Inode { mode: after.mode, uid: after.uid, gid: after.gid, ..Inode::default() };
        self.create_node_prepared_edits(dir, name, template, None, at, |assigned, created| {
            if assigned != ino {
                return Err(Error::EIO);
            }
            Ok(Inode { nblocks: created.nblocks, created_generation: created.created_generation, ..after })
        }).map(|_| ())
    }
    /// `dir`'s tree's next inode number as a first pass sees it: the last
    /// one the pass staged for that tree, or the tree's own.
    fn next_inode(&self, dir: u64) -> u64 {
        let tag = self.tag(dir);
        self.staged.as_ref()
            .and_then(|staged| staged.follow.iter().rev().find_map(|follow| match *follow {
                Follow::NextInode { dir: staged_dir, next } if self.tag(staged_dir) == tag => Some(next),
                _ => None,
            }))
            .unwrap_or(self.tree(dir).next_inode)
    }
    fn create_node_prepared_edits(
        &mut self,
        dir: u64,
        name: &[u8],
        mut inode: Inode,
        target: Option<&[u8]>,
        at: Time,
        prepare: impl FnOnce(u64, Inode) -> Result<Inode, Error>,
    ) -> Result<u64, Error> {
        self.require_writable()?;
        valid_time(at)?;
        let kind = inode_kind(inode.mode)?;
        match (kind, target) {
            (7, Some(t)) if !t.is_empty() && !t.contains(&0) => {
                if t.len() > 4095 {
                    return Err(Error::ENAMETOOLONG);
                }
            }
            (7, _) | (_, Some(_)) => return Err(Error::EINVAL),
            _ => (),
        }
        self.vacant(dir, name, kind)?;
        let local = self.next_inode(dir);
        let ino = local | self.tag(dir);
        let next = local
            .checked_add(1)
            .filter(|&next| local >= 16 && (!self.tagged() || next < STAGING_TREE))
            .ok_or(Error::EMLINK)?;
        inode = created_inode(inode, kind, dir, target, at, self.txn.generation());
        let inode = prepare(ino, inode)?;
        self.put_inode(ino, inode)?;
        if let Some(target) = target {
            self.insert(ino, self.inode_key(ino, format::INLINE, 0), target)?;
        }
        self.add_entry(dir, name, ino, kind, at)?;
        self.follow(Follow::NextInode { dir, next })?;
        Ok(ino)
    }
    pub fn create(&mut self, dir: u64, name: &[u8], mode: u32, at: Time) -> Result<u64, Error> {
        self.new_inode(dir, name, 0o100000 | (mode & 0o7777), None, at)
    }
    pub fn mkdir(&mut self, dir: u64, name: &[u8], mode: u32, at: Time) -> Result<u64, Error> {
        self.new_inode(dir, name, 0o040000 | (mode & 0o7777), None, at)
    }
    pub fn symlink(
        &mut self,
        dir: u64,
        name: &[u8],
        target: &[u8],
        at: Time,
    ) -> Result<u64, Error> {
        if target.is_empty() || target.contains(&0) {
            return Err(Error::EINVAL);
        }
        if target.len() > 4095 {
            return Err(Error::ENAMETOOLONG);
        }
        self.new_inode(dir, name, 0o120777, Some(target), at)
    }
    pub fn readlink(&self, ino: u64) -> Result<Vec<u8>, Error> {
        let inode = self.inode(ino)?;
        if inode.mode & 0o170000 != 0o120000 {
            return Err(Error::EINVAL);
        }
        let target = btree::search(
            &self.txn.view(),
            self.tree(ino).root,
            self.inode_key(ino, format::INLINE, 0),
        )?
        .ok_or(Error::EIO)?;
        if target.len() as u64 != inode.size {
            return Err(Error::EIO);
        }
        Ok(target)
    }
    pub fn link(&mut self, ino: u64, dir: u64, name: &[u8], at: Time) -> Result<(), Error> {
        self.staged_whole(|files| files.link_edits(ino, dir, name, at))
    }
    fn link_edits(&mut self, ino: u64, dir: u64, name: &[u8], at: Time) -> Result<(), Error> {
        self.require_writable()?;
        if self.tag(ino) != self.tag(dir) { return Err(Error::EINVAL); }
        let mut inode = self.inode(ino)?;
        // A pathname lookup that raced the last unlink cannot resurrect it.
        if inode.nlink == 0 {
            return Err(Error::ENOENT);
        }
        let kind = inode_kind(inode.mode)?;
        if kind == 2 {
            return Err(Error::EPERM);
        }
        valid_time(at)?;
        self.vacant(dir, name, kind)?;
        inode.nlink = inode.nlink.checked_add(1).ok_or(Error::EMLINK)?;
        self.add_entry(dir, name, ino, kind, at)?;
        inode.ctime = at;
        self.put_inode(ino, inode)
    }
    fn delete_inode(&mut self, ino: u64) -> Result<(), Error> {
        for (k, _) in self.range(ino, self.inode_key(ino, 0, 0), self.inode_key(ino, u8::MAX, u64::MAX))? {
            preemption_point();
            self.delete(ino, k)?;
        }
        Ok(())
    }
    fn drop_link(&mut self, ino: u64, at: Time) -> Result<(), Error> {
        let inode = self.inode(ino)?;
        self.drop_inode_link(ino, inode, at)
    }
    /// `drop_link` with `ino`'s inode already read.
    fn drop_inode_link(&mut self, ino: u64, mut inode: Inode, at: Time) -> Result<(), Error> {
        if inode_kind(inode.mode)? == 2 {
            return self.delete_inode(ino);
        }
        inode.nlink = inode.nlink.checked_sub(1).ok_or(Error::EIO)?;
        inode.ctime = at;
        if inode.nlink == 0 && self.delete_closed_file(ino)? {
            return Ok(());
        }
        if inode.nlink == 0 {
            self.insert(ino, key(ORPHAN_OBJECT, format::ORPHAN, ino ^ self.tag(ino)), &[])?;
            self.orphan_count.checked_add(1).ok_or(Error::EIO)?;
            self.follow(Follow::Orphan { ino })?;
        }
        self.put_inode(ino, inode)
    }
    /// Delete the items of a file whose last link goes in the unlink's own
    /// edits, rather than queue an orphan for the checkpoint (DEV-329(2)),
    /// when the file is closed, has no pending trim and holds no EXTENT item:
    /// its deletion frees no data and is at most DIRECT_DELETE items next to
    /// its inode, as rmdir's `delete_inode` deletes a directory's. Returns
    /// false, before any edit, for a file that keeps the ORPHAN path: an open
    /// file's deletion waits for its last close (DEV-261(3)), and data
    /// extents are freed by the checkpoint's reclaim. A scratch fork keeps it
    /// too: its unlinks replay on N's installed trees, where N's drain can
    /// have given the file EXTENT items, so it prices the orphan (#3586
    /// review). A journal replay keeps it as well: its open set is empty, so
    /// a later record can still name a file that was open at the unlink
    /// (#3678 review); the checkpoint after recovery reclaims the orphan.
    fn delete_closed_file(&mut self, ino: u64) -> Result<bool, Error> {
        if self.txn.is_scratch() || self.journal_replay || self.open_inodes.contains(&ino)
            || self.trims.contains_key(&ino)
        {
            return Ok(false);
        }
        let mut items = [None; DIRECT_DELETE];
        let mut held = 0;
        let mut direct = true;
        self.visit(ino, self.inode_key(ino, 0, 0), self.inode_key(ino, u8::MAX, u64::MAX), &mut |k, _| {
            if k.item_type == format::EXTENT || held == DIRECT_DELETE {
                direct = false;
                return Ok(false);
            }
            items[held] = Some(k);
            held += 1;
            Ok(true)
        })?;
        if !direct {
            return Ok(false);
        }
        for k in items.into_iter().flatten() {
            self.delete(ino, k)?;
        }
        Ok(true)
    }
    pub fn unlink(&mut self, dir: u64, name: &[u8], at: Time) -> Result<(), Error> {
        self.staged_whole(|files| files.unlink_edits(dir, name, at))
    }
    /// An unlink's edits. It reads the directory's inode, the name's bucket
    /// and the victim's inode once each, as `lookup`, `remove_entry` and
    /// `drop_link` would read them in turn: removing the entry changes only
    /// the directory's inode and the bucket, and the victim is not a
    /// directory, so the victim's inode is the one `drop_link` would read.
    fn unlink_edits(&mut self, dir: u64, name: &[u8], at: Time) -> Result<(), Error> {
        self.require_writable()?;
        valid_name(name)?;
        let parent = self.directory(dir)?;
        let bucket = self.bucket(dir, name)?;
        let local = bucket.1.iter().find(|r| r.name == name).ok_or(Error::ENOENT)?.ino;
        let ino = self.namespace_ino(dir, local)?;
        let inode = self.inode(ino)?;
        if inode_kind(inode.mode)? == 2 {
            return Err(Error::EISDIR);
        }
        valid_time(at)?;
        self.remove_found(dir, parent, name, bucket, at)?;
        self.drop_inode_link(ino, inode, at)
    }
    pub fn rmdir(&mut self, dir: u64, name: &[u8], at: Time) -> Result<(), Error> {
        self.staged_whole(|files| files.rmdir_edits(dir, name, at))
    }
    fn rmdir_edits(&mut self, dir: u64, name: &[u8], at: Time) -> Result<(), Error> {
        self.require_writable()?;
        let ino = self.lookup(dir, name)?;
        if self.directory(ino)?.size != 0 {
            return Err(Error::ENOTEMPTY);
        }
        valid_time(at)?;
        self.remove_entry(dir, name, at)?;
        self.delete_inode(ino)
    }
    pub fn rename(
        &mut self,
        from_dir: u64,
        from: &[u8],
        to_dir: u64,
        to: &[u8],
        at: Time,
    ) -> Result<(), Error> {
        self.staged_whole(|files| files.rename_edits(from_dir, from, to_dir, to, at))
    }
    /// renameat2(2) RENAME_EXCHANGE: `from` and `to` name each other's inode,
    /// as one unit. EINVAL when a directory would move beneath itself.
    pub fn exchange(
        &mut self,
        from_dir: u64,
        from: &[u8],
        to_dir: u64,
        to: &[u8],
        at: Time,
    ) -> Result<(), Error> {
        self.staged_whole(|files| files.exchange_edits(from_dir, from, to_dir, to, at))
    }
    fn exchange_edits(
        &mut self,
        from_dir: u64,
        from: &[u8],
        to_dir: u64,
        to: &[u8],
        at: Time,
    ) -> Result<(), Error> {
        self.require_writable()?;
        if self.tag(from_dir) != self.tag(to_dir) { return Err(Error::EINVAL); }
        let a = self.lookup(from_dir, from)?;
        let b = self.lookup(to_dir, to)?;
        if a == b {
            return Ok(());
        }
        let (kind_a, kind_b) = (inode_kind(self.inode(a)?.mode)?, inode_kind(self.inode(b)?.mode)?);
        if kind_a == 2 {
            self.not_beneath(a, to_dir)?;
        }
        if kind_b == 2 {
            self.not_beneath(b, from_dir)?;
        }
        valid_time(at)?;
        self.remove_entry(from_dir, from, at)?;
        self.remove_entry(to_dir, to, at)?;
        self.add_entry(from_dir, from, b, kind_b, at)?;
        self.add_entry(to_dir, to, a, kind_a, at)?;
        for (ino, kind, dir) in [(a, kind_a, to_dir), (b, kind_b, from_dir)] {
            let mut inode = self.inode(ino)?;
            if kind == 2 {
                inode.parent = dir;
            }
            inode.ctime = at;
            self.put_inode(ino, inode)?;
        }
        Ok(())
    }
    /// EINVAL when `dir` is directory `ino` or lies beneath it. A parent
    /// chain that loops is EIO; the walk finds the loop without allocating by
    /// comparing each step with a checkpoint moved at doubling distances.
    fn not_beneath(&self, ino: u64, dir: u64) -> Result<(), Error> {
        let (mut ancestor, mut checkpoint, mut steps, mut span) = (dir, dir, 0u64, 1u64);
        loop {
            if ancestor == ino {
                return Err(Error::EINVAL);
            }
            if ancestor == (2 | self.tag(dir)) {
                return Ok(());
            }
            ancestor = self.directory(ancestor)?.parent;
            if ancestor == checkpoint {
                return Err(Error::EIO);
            }
            steps += 1;
            if steps == span {
                (checkpoint, steps, span) = (ancestor, 0, span.saturating_mul(2));
            }
        }
    }
    fn rename_edits(
        &mut self,
        from_dir: u64,
        from: &[u8],
        to_dir: u64,
        to: &[u8],
        at: Time,
    ) -> Result<(), Error> {
        self.require_writable()?;
        if self.tag(from_dir) != self.tag(to_dir) { return Err(Error::EINVAL); }
        let ino = self.lookup(from_dir, from)?;
        valid_name(to)?;
        let dest_parent = self.directory(to_dir)?;
        let mut inode = self.inode(ino)?;
        let kind = inode_kind(inode.mode)?;
        let (_, bucket) = self.bucket(to_dir, to)?;
        let dest = bucket.iter().find(|r| r.name == to)
            .map(|r| self.namespace_ino(to_dir, r.ino)).transpose()?;
        // In the directory that it is in already, it does not come to be beneath itself.
        if kind == 2 && from_dir != to_dir {
            self.not_beneath(ino, to_dir)?;
        }
        if dest == Some(ino) {
            return Ok(());
        }
        if let Some(replaced) = dest {
            let other = self.inode(replaced)?;
            match (kind == 2, inode_kind(other.mode)? == 2) {
                (true, false) => return Err(Error::ENOTDIR),
                (false, true) => return Err(Error::EISDIR),
                (true, true) if other.size != 0 => return Err(Error::ENOTEMPTY),
                _ => (),
            }
        }
        valid_time(at)?;
        dest_parent.next_index.checked_add(1).ok_or(Error::EMLINK)?;
        if kind == 2 && from_dir != to_dir && dest.is_none() && dest_parent.nlink == u32::MAX {
            return Err(Error::EMLINK);
        }
        let retained: usize = bucket
            .iter()
            .filter(|r| r.name != to && !(from_dir == to_dir && r.name == from))
            .map(|r| 10 + r.name.len())
            .sum();
        if retained + 10 + to.len() > 6144 {
            return Err(Error::ENOSPC);
        }
        self.remove_entry(from_dir, from, at)?;
        if let Some(replaced) = dest {
            self.remove_entry(to_dir, to, at)?;
            self.drop_link(replaced, at)?;
        }
        self.add_entry(to_dir, to, ino, kind, at)?;
        if kind == 2 {
            inode.parent = to_dir;
        }
        inode.ctime = at;
        self.put_inode(ino, inode)
    }
    fn reclaim_orphans(&mut self) -> Result<(), Error> {
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        let _stage = crate::profile::Step::tagged(crate::profile::TAG_ORPHANS, crate::profile::CK_ORPHANS);
        // Walk the orphans by cursor: a copy of them would be one allocation
        // proportional to the unlinked inodes, at commit. Each entry, with or
        // without work, is one item between points.
        // The deletions go as runs of one tree's orphans, each one batch of
        // at most ORPHAN_BATCH items (`reclaim_run`), so a sync's deletes
        // walk each leaf once rather than once per item (DEV-319(3)).
        let mut run = OrphanRun::default();
        let mut cursor = 0;
        while let Some((&ino, &Orphan { work, service, deferred, large, .. })) = self.orphans.range(cursor..).next() {
            cursor = ino.checked_add(1).ok_or(Error::EIO)?;
            preemption_point();
            if !work { continue; }
            // A one-ROOT mount leaves the orphans the bounded service owns to
            // it, one step per publication (DEV-251(1), #3571 review), and an
            // orphan unlinked while open until its deletion is priced
            // (DEV-261(3)). Any other mount has no bounded service: it takes
            // either kind only once this publication has priced its whole
            // deletion and that fit, so cleanup cannot fail the commit
            // (DEV-266(2)).
            if service || deferred || large { continue; }
            #[cfg(test)] btree::measurement::orphan_visit();
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            let check = crate::profile::Step::enter(crate::profile::CK_OR_CHECK);
            let k = key(ORPHAN_OBJECT, format::ORPHAN, ino ^ self.tag(ino));
            let value = btree::search(&self.txn.view(), self.tree(ino).root, k)?.ok_or(Error::EIO)?;
            if !value.is_empty() { return Err(Error::EIO); }
            let inode = self.stored_inode(ino).map_err(|error| {
                if error == Error::ENOENT { Error::EIO } else { error }
            })?;
            if inode.nlink != 0 || inode_kind(inode.mode)? == 2 {
                return Err(Error::EIO);
            }
            if self.open_inodes.contains(&ino) {
                if let Some(orphan) = self.orphans.get_mut(&ino) {
                    *orphan = Orphan { deferred: true, ..Orphan::default() };
                }
                continue;
            }
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            drop(check);
            let whole = {
                #[cfg(all(target_arch = "aarch64", feature = "profile"))]
                let _step = crate::profile::Step::enter(crate::profile::CK_OR_ITEMS);
                self.orphan_items(ino, &mut run.next_keys, &mut run.next_extents)?
            };
            if !whole {
                // Too many for one commit: the service's steps delete it.
                if let Some(orphan) = self.orphans.get_mut(&ino) { orphan.large = true; }
                continue;
            }
            // The inode's items, as delete_inode deletes them, its ORPHAN
            // record and a trim still pending on the file, as set_trim
            // deletes it.
            let trim = self.trims.contains_key(&ino);
            let tag = self.tag(ino);
            let more = run.next_keys.len() + 1 + usize::from(trim);
            if !run.inos.is_empty() && (run.tag != tag || run.keys.len() + more > ORPHAN_BATCH) {
                self.reclaim_run(&mut run)?;
            }
            run.tag = tag;
            run.keys.try_reserve(more).map_err(|_| Error::ENOMEM)?;
            run.inos.try_reserve(1).map_err(|_| Error::ENOMEM)?;
            run.extents.try_reserve(run.next_extents.len()).map_err(|_| Error::ENOMEM)?;
            run.keys.append(&mut run.next_keys);
            run.extents.append(&mut run.next_extents);
            run.keys.push(k);
            if trim {
                run.keys.push(key(ORPHAN_OBJECT, format::TRIM, ino ^ tag));
            }
            run.inos.push((ino, trim));
        }
        if !run.inos.is_empty() {
            self.reclaim_run(&mut run)?;
        }
        Ok(())
    }
    /// List an orphan's items and the data references of its EXTENT items.
    /// Returns false, with part of them listed, once there are more than
    /// LARGE_ORPHAN.
    fn orphan_items(&self, ino: u64, keys: &mut Vec<Key>, extents: &mut Vec<(u64, u64)>) -> Result<bool, Error> {
        keys.clear();
        extents.clear();
        self.visit(ino, self.inode_key(ino, 0, 0), self.inode_key(ino, u8::MAX, u64::MAX), &mut |item, value| {
            preemption_point();
            if item.item_type == format::EXTENT {
                let e = Mapped::decode(item, value)?.extent;
                extents.try_reserve(1).map_err(|_| Error::ENOMEM)?;
                extents.push((e.phys_start, u64::from(e.phys_len)));
            }
            keys.try_reserve(1).map_err(|_| Error::ENOMEM)?;
            keys.push(item);
            Ok(keys.len() <= LARGE_ORPHAN)
        })?;
        Ok(keys.len() <= LARGE_ORPHAN)
    }
    /// Delete a run of one tree's checked orphans (`reclaim_orphans`): their
    /// items in key order as one batch, then their Files records. The run is
    /// left empty, its buffers kept.
    fn reclaim_run(&mut self, run: &mut OrphanRun) -> Result<(), Error> {
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        let _edit = crate::profile::Step::enter(crate::profile::CK_OR_EDIT);
        if self.staged.is_some() {
            return Err(Error::EIO);
        }
        let &(first, _) = run.inos.first().ok_or(Error::EIO)?;
        run.keys.sort_unstable();
        for &(ino, _) in &run.inos {
            self.extent_maps.get_mut().invalidate(ino);
        }
        let (txn, root) = self.tree_mut(first);
        txn.delete_batch(&mut root.root, &run.keys, &run.extents)?;
        for &(ino, trim) in &run.inos {
            if trim {
                self.follow(Follow::Trim { ino, end: None })?;
            }
            self.orphans.remove(&ino);
        }
        run.inos.clear();
        run.keys.clear();
        run.extents.clear();
        Ok(())
    }
    fn range(&self, ino: u64, lower: Key, upper: Key) -> Result<Vec<(Key, Vec<u8>)>, Error> {
        if self.staged.as_ref().is_none_or(|staged| !staged.touches(self.tag(ino), lower, upper)) {
            return Ok(btree::range(&self.txn.view(), self.tree(ino).root, lower, upper)?);
        }
        let mut items = Vec::new();
        self.visit(ino, lower, upper, &mut |key, value| {
            items.try_reserve(1).map_err(|_| Error::ENOMEM)?;
            items.push((key, format::copied(value)?));
            Ok(true)
        })?;
        Ok(items)
    }
    /// lseek(2). Merge allocated ranges with the visible dirty pages in
    /// logical order. Adjacent allocations describe one data region even
    /// when their physical blocks and generations differ.
    pub fn seek_region<E: From<Error>>(
        &self, ino: u64, size: u64, start: u64, data: bool, pages: impl Iterator<Item = u64>,
    ) -> Result<Option<u64>, E> {
        if start >= size { return Ok(None); }
        let block = BLOCK_SIZE as u64;
        let mut dirty = pages.map(|index| index * block).skip_while(|&off| off + block <= start).peekable();
        let mut cursor = start;
        let mut answer = None;
        let mut advance = |from: u64, to: u64| {
            if answer.is_some() || cursor >= size { return false; }
            if to <= cursor { return true; }
            if data {
                answer = Some(cursor.max(from));
            } else if from > cursor {
                answer = Some(cursor);
            } else {
                cursor = to.min(size);
                return cursor < size;
            }
            false
        };
        // As in extents_within, a REF spans at most 256 blocks (design 2.4).
        let lower = (start / block).saturating_sub(255) * block;
        self.visit(ino, self.inode_key(ino, format::EXTENT, lower),
            self.inode_key(ino, format::EXTENT, size - 1), &mut |key, bytes| {
                preemption_point();
                while let Some(off) = dirty.next_if(|&off| off < key.offset) {
                    if !advance(off, off + block) { return Ok(false); }
                }
                let m = Mapped::decode(key, bytes)?;
                Ok(advance(m.offset, m.end))
            })?;
        for off in dirty.take_while(|&off| off < size) {
            if !advance(off, off + block) { break; }
        }
        Ok(answer.or_else(|| (!data).then_some(cursor)))
    }
    /// FS_IOC_FIEMAP (ioctl_fiemap(2)): the runs mapping a byte of
    /// `[start, size)`, in file order, at most `limit` of them. Each EXTENT
    /// item is one run of (file offset, device byte, length); dirty pages
    /// of `pages` side by side that no item maps are one run with no device
    /// byte yet. `run` makes the caller's record of each.
    pub fn mapping<E: From<Error>, R>(
        &self, ino: u64, size: u64, start: u64, pages: impl Iterator<Item = u64>, limit: usize,
        run: fn(u64, Option<u64>, u64) -> R,
    ) -> Result<Vec<R>, E> {
        let block = BLOCK_SIZE as u64;
        // The next dirty pages side by side before `end`: their place and length.
        fn stretch(dirty: &mut core::iter::Peekable<impl Iterator<Item = u64>>, end: u64) -> Option<(u64, u64)> {
            let off = dirty.next_if(|&off| off < end)?;
            let mut length = BLOCK_SIZE as u64;
            while dirty.next_if(|&next| next < end && next == off + length).is_some() {
                length += BLOCK_SIZE as u64;
            }
            Some((off, length))
        }
        let mut runs = Vec::new();
        if start >= size || limit == 0 {
            return Ok(runs);
        }
        let mut dirty = pages.map(|index| index * block).skip_while(|&off| off + block <= start).peekable();
        let push = |runs: &mut Vec<R>, (offset, physical, length)| -> Result<bool, Error> {
            runs.try_reserve(1).map_err(|_| Error::ENOMEM)?;
            runs.push(run(offset, physical, length));
            Ok(runs.len() < limit)
        };
        // As in extents_within, a REF spans at most 256 blocks (design 2.4).
        let lower = (start / block).saturating_sub(255) * block;
        let mut more = true;
        self.visit(ino, self.inode_key(ino, format::EXTENT, lower),
            self.inode_key(ino, format::EXTENT, size - 1), &mut |key, bytes| {
                preemption_point();
                let m = Mapped::decode(key, bytes)?;
                if m.end <= start {
                    return Ok(true);
                }
                while let Some((off, length)) = stretch(&mut dirty, m.offset) {
                    if !push(&mut runs, (off, None, length))? {
                        more = false;
                        return Ok(false);
                    }
                }
                while dirty.next_if(|&off| off < m.end).is_some() {}
                let physical = (m.extent.phys_start + u64::from(m.extent.extent_offset)) * block;
                more = push(&mut runs, (m.offset, Some(physical), m.end - m.offset))?;
                Ok(more)
            })?;
        if more {
            while let Some((off, length)) = stretch(&mut dirty, size) {
                if !push(&mut runs, (off, None, length))? {
                    break;
                }
            }
        }
        Ok(runs)
    }

    pub(super) fn extents(&self, ino: u64) -> Result<Vec<(Key, Extent)>, Error> {
        let items = self.range(
            ino,
            self.inode_key(ino, format::EXTENT, 0),
            self.inode_key(ino, format::EXTENT, u64::MAX),
        )?;
        let mut extents = Vec::new();
        extents.try_reserve_exact(items.len()).map_err(|_| Error::ENOMEM)?;
        for (k, v) in items {
            preemption_point();
            extents.push((k, Mapped::decode(k, &v)?.extent));
        }
        Ok(extents)
    }
    /// How many of `pages`, page numbers in increasing order, no EXTENT item
    /// maps. It holds no list of the file's extents, and looks the next page
    /// up again where a long stretch of extents lies before it.
    #[cfg(any(test, target_os = "none", target_os = "breenix"))]
    pub(super) fn unmapped(&self, ino: u64, pages: impl Iterator<Item = u64>) -> Result<u64, Error> {
        const STRETCH: u64 = 512;
        let block = BLOCK_SIZE as u64;
        let mut pages = pages.peekable();
        let mut unmapped = 0;
        while let Some(&first) = pages.peek() {
            let mut ended = true;
            self.visit(ino, self.inode_key(ino, format::EXTENT, first.saturating_sub(255) * block),
                self.inode_key(ino, format::EXTENT, u64::MAX), &mut |k, bytes| {
                    preemption_point();
                    let m = Mapped::decode(k, bytes)?;
                    let (start, end) = (m.offset / block, m.end / block);
                    while let Some(page) = pages.next_if(|&page| page < end) {
                        unmapped += u64::from(page < start);
                    }
                    ended = pages.peek().is_some_and(|&page| page <= end + STRETCH);
                    Ok(ended)
                })?;
            if ended {
                // No extent is left: nothing maps the other pages.
                return Ok(unmapped + pages.count() as u64);
            }
        }
        Ok(unmapped)
    }
    /// The EXTENT items that map a block of `[start, end)`, in file order,
    /// without visiting the file's other items (review M4). A data REF covers
    /// at most 256 blocks (design 2.4), so an item that reaches `start`
    /// begins less than 256 blocks before it.
    fn extents_within(&self, ino: u64, start: u64, end: u64) -> Result<Vec<(Key, Extent)>, Error> {
        let block = BLOCK_SIZE as u64;
        let mut extents = Vec::new();
        if start >= end {
            return Ok(extents);
        }
        let lower = start.saturating_sub(255 * block);
        self.visit(ino, self.inode_key(ino, format::EXTENT, lower),
            self.inode_key(ino, format::EXTENT, end - 1), &mut |k, bytes| {
                preemption_point();
                let m = Mapped::decode(k, bytes)?;
                if m.end > start {
                    extents.try_reserve(1).map_err(|_| Error::ENOMEM)?;
                    extents.push((k, m.extent));
                }
                Ok(true)
            })?;
        Ok(extents)
    }
    /// Whether each block of `[start, end)` is `held` by its index or lies in
    /// a data run that this file alone holds.
    pub(super) fn owns_blocks(&self, ino: u64, start: u64, end: u64, held: impl Fn(u64) -> bool) -> Result<bool, Error> {
        let block = BLOCK_SIZE as u64;
        let mut at = start;
        for (k, e) in self.extents_within(ino, start, end)? {
            preemption_point();
            while at < k.offset && held(at / block) { at += block; }
            if at < k.offset || self.own_items(ino, k, e)?.is_none() { return Ok(false); }
            at = at.max(k.offset + u64::from(e.num_blocks) * block);
        }
        while at < end && held(at / block) { at += block; }
        Ok(at >= end)
    }
    /// Whether an EXTENT item maps the block at `offset` (review M4).
    pub(super) fn backs(&self, ino: u64, offset: u64) -> Result<bool, Error> {
        let block = BLOCK_SIZE as u64;
        let mut backed = false;
        self.visit(ino, self.inode_key(ino, format::EXTENT, offset.saturating_sub(255 * block)),
            self.inode_key(ino, format::EXTENT, offset), &mut |k, bytes| {
                preemption_point();
                backed |= Mapped::decode(k, bytes)?.end > offset;
                Ok(!backed)
            })?;
        Ok(backed)
    }
    /// The REF checksums of a data extent on the device.
    fn data_crcs(&self, e: Extent) -> Result<Vec<u32>, ReadError> {
        let r = space::reference(
            &self.txn.view(), self.space_root, e.phys_start, u64::from(e.phys_len),
        ).map_err(|error| Error::from(txn::Error::from(error)))?
            .ok_or(ReadError::Metadata(Error::EIO))?;
        if r.kind != space::Kind::Data as u8 {
            return Err(ReadError::Metadata(Error::EIO));
        }
        Ok(r.crcs)
    }
    /// The number of the inode's EXTENT items, counting at most to `stop`.
    fn count_extents(&self, ino: u64, stop: usize) -> Result<usize, ReadError> {
        let mut count = 0;
        btree::visit_range(
            &self.txn.view(), self.tree(ino).root,
            self.inode_key(ino, format::EXTENT, 0),
            self.inode_key(ino, format::EXTENT, u64::MAX),
            &mut |_, _| {
                preemption_point();
                count += 1;
                Ok::<_, ReadError>(count < stop)
            },
        )?;
        Ok(count)
    }
    /// Decode the inode's EXTENT items in file order into `extents`, whose
    /// spare capacity was reserved for exactly that many.
    fn decode_extents(&self, ino: u64, extents: &mut Vec<Mapped>) -> Result<(), ReadError> {
        let mut last = 0;
        btree::visit_range(
            &self.txn.view(), self.tree(ino).root,
            self.inode_key(ino, format::EXTENT, 0),
            self.inode_key(ino, format::EXTENT, u64::MAX),
            &mut |key, bytes| {
                preemption_point();
                let m = Mapped::decode(key, bytes)?;
                if m.offset < last || extents.len() == extents.capacity() {
                    return Err(ReadError::Metadata(Error::EIO));
                }
                last = m.end;
                extents.push(m);
                Ok(true)
            },
        )
    }
    /// Whether `maps` holds a usable map for `ino`, building it on a miss.
    fn load_extent_map(&self, maps: &mut ExtentMaps, ino: u64) -> Result<bool, ReadError> {
        if maps.disabled {
            return Ok(false);
        }
        maps.clock += 1;
        if let Some(map) = maps.maps.iter_mut().find(|map| map.ino == ino) {
            map.used = maps.clock;
            return Ok(!map.oversized);
        }
        // Count first, so the map is allocated once, at its size, after
        // eviction has made room for it.
        let item = core::mem::size_of::<Mapped>();
        let limit = (EXTENT_MAP_BYTES - TABLE_BYTES) / item;
        let count = self.count_extents(ino, limit + 1)?;
        let oversized = count > limit;
        let wanted = if oversized { 0 } else { count };
        if !maps.make_room(wanted * item) {
            return Ok(false);
        }
        let mut extents = Vec::new();
        #[cfg(test)]
        let cache = cache_allocations::scope();
        let refused = extents.try_reserve_exact(wanted).is_err();
        #[cfg(test)]
        drop(cache);
        if refused {
            return Ok(false);
        }
        if !oversized {
            self.decode_extents(ino, &mut extents)?;
            if extents.len() != wanted {
                return Err(ReadError::Metadata(Error::EIO));
            }
        }
        let bytes = extents.capacity() * item;
        // make_room reserved the table and left a free slot: no allocation.
        maps.maps.push(ExtentMap {
            ino, extents, oversized, changes: 0, crcs: Vec::new(), bytes, used: maps.clock,
        });
        maps.bytes += bytes;
        Ok(!oversized)
    }
    /// Read through the inode's map: a binary search finds the first
    /// intersecting item, and REF checksums are kept while the budget allows.
    fn read_mapped(&self, maps: &mut ExtentMaps, ino: u64, runs: &mut Runs<'_>) -> Result<(), ReadError> {
        let ExtentMaps { maps: table, bytes: used, .. } = maps;
        let Some(map) = table.iter_mut().find(|map| map.ino == ino) else { return Ok(()) };
        let end = runs.end();
        let mut i = map.extents.partition_point(|m| m.end <= runs.base);
        while let Some(&m) = map.extents.get(i) {
            if m.offset >= end {
                break;
            }
            preemption_point();
            let phys = m.extent.phys_start;
            if let Some(bytes) = self.data.get(&phys) {
                runs.private(m, bytes)?;
            } else {
                match map.crcs.binary_search_by_key(&phys, |(start, _)| *start) {
                    Ok(at) => runs.push(m, &map.crcs[at].1)?,
                    Err(at) => match map.keep_crcs(used, at, phys, self.data_crcs(m.extent)?) {
                        Ok(()) => runs.push(m, &map.crcs[at].1)?,
                        Err(crcs) => runs.push(m, &crcs)?,
                    },
                }
            }
            i += 1;
        }
        Ok(())
    }
    /// Read without a map: visit the items from the first that can reach the
    /// read's start, as in `extents_within`, up to its end. So each item that
    /// overlaps what is read is seen, and two that overlap are EIO, as
    /// `decode_extents` has it for a whole map.
    fn read_seek(&self, ino: u64, runs: &mut Runs<'_>) -> Result<(), ReadError> {
        let view = self.txn.view();
        let root = self.tree(ino).root;
        let block = BLOCK_SIZE as u64;
        let start = self.inode_key(ino, format::EXTENT, (runs.base / block).saturating_sub(EXTENT_BLOCKS - 1) * block);
        let upper = self.inode_key(ino, format::EXTENT, runs.end() - 1);
        let mut last = 0;
        // Neighboring extents are often pieces of one data run.
        let mut checksums: Option<(u64, Vec<u32>)> = None;
        btree::visit_range(&view, root, start, upper, &mut |key, bytes| {
            preemption_point();
            let m = Mapped::decode(key, bytes)?;
            if m.offset < last {
                return Err(ReadError::Metadata(Error::EIO));
            }
            last = m.end;
            if let Some(bytes) = self.data.get(&m.extent.phys_start) {
                runs.private(m, bytes)?;
            } else if runs.wanted(&m).is_some() {
                let run = m.extent.phys_start;
                let crcs = match checksums.take() {
                    Some((start, crcs)) if start == run => crcs,
                    _ => self.data_crcs(m.extent)?,
                };
                runs.push(m, &crcs)?;
                checksums = Some((run, crcs));
            }
            Ok(true)
        })
    }
    pub fn read(
        &self,
        device: &dyn BlockDevice,
        ino: u64,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, Error> {
        self.read_verified(device, ino, offset, buf).map_err(ReadError::error)
    }
    /// Read file bytes at `offset`, at most to EOF. Holes read as 00 bytes.
    pub(super) fn read_verified(
        &self,
        device: &dyn BlockDevice,
        ino: u64,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, ReadError> {
        self.read_verified_holes(device, ino, offset, buf, &mut |_, _| {})
    }
    /// `read_verified`, also reporting each range of file offsets `[lo, hi)`
    /// it fills with 00 bytes because no extent covers it, in increasing
    /// order. Those are the read's holes below EOF; the other bytes came
    /// from extents (E3-2, for E3-4's `fill` to return them as `Hole`).
    pub(super) fn read_verified_holes(
        &self,
        device: &dyn BlockDevice,
        ino: u64,
        offset: u64,
        buf: &mut [u8],
        holes: &mut dyn FnMut(u64, u64),
    ) -> Result<usize, ReadError> {
        self.read_runs(device, ino, offset, buf, holes, None)
    }
    /// `read_verified_holes`, and for a no-wait pass (E2 design 7.2) with a
    /// `deferral`: clean runs come from memory or the deferral, and the rest
    /// are recorded with it. The caller's pass ends in NeedsIo when any run
    /// was recorded.
    pub(super) fn read_runs(
        &self,
        device: &dyn BlockDevice,
        ino: u64,
        offset: u64,
        buf: &mut [u8],
        holes: &mut dyn FnMut(u64, u64),
        deferral: Option<&mut dyn Deferral>,
    ) -> Result<usize, ReadError> {
        let mut staging = Vec::new();
        self.read_target(device, ino, offset, &mut Bytes { buf, base: offset, holes }, &mut staging, deferral)
    }
    /// Read file bytes at `offset` into `target`, at most to EOF, returning
    /// how many: one device request per run of blocks adjacent in the file
    /// and on the device, read in place when `target` holds the run
    /// contiguously and otherwise into `staging`, each block checked against
    /// its REF CRC. Holes and failed runs go to `target` (E3-4's fill). With
    /// a `deferral` (a no-wait pass, E2 design 7.2), clean runs come from
    /// memory or the deferral, and the rest are recorded with it.
    pub(super) fn read_target(
        &self,
        device: &dyn BlockDevice,
        ino: u64,
        offset: u64,
        target: &mut dyn ReadTarget,
        staging: &mut Vec<u8>,
        deferral: Option<&mut dyn Deferral>,
    ) -> Result<usize, ReadError> {
        let inode = self.regular(ino)?;
        let n = inode.size.saturating_sub(offset).min(target.len() as u64) as usize;
        let mut runs = Runs::new(device, offset, target, n, staging);
        if let Some(deferral) = deferral {
            runs.deferral = Some(deferral);
        }
        if n != 0 {
            // A read holds its view's maps for its duration; a nested borrow
            // would read through the seek instead.
            let mapped = match self.extent_maps.try_borrow_mut() {
                Ok(mut maps) => {
                    let usable = self.load_extent_map(&mut maps, ino)?;
                    if usable {
                        self.read_mapped(&mut maps, ino, &mut runs)?;
                    }
                    usable
                }
                Err(_) => false,
            };
            if !mapped {
                self.read_seek(ino, &mut runs)?;
            }
        }
        runs.finish()?;
        Ok(n)
    }
    /// The allocation goal for file data at `off`: the physical block the
    /// nearest preceding EXTENT would map `off` to, so a file grows in place
    /// and a sparse file keeps its spacing; without a preceding extent there is no goal.
    fn data_goal(&self, ino: u64, off: u64) -> Result<Option<u64>, Error> {
        let Some(before) = off.checked_sub(1) else {
            return Ok(None);
        };
        let mut goal = None;
        btree::visit_range_reverse(&self.txn.view(), self.tree(ino).root,
            self.inode_key(ino, format::EXTENT, 0), self.inode_key(ino, format::EXTENT, before),
            &mut |key, bytes| {
                let e = Mapped::decode(key, bytes)?.extent;
                let blocks = (off - key.offset) / BLOCK_SIZE as u64;
                goal = e.phys_start.checked_add(u64::from(e.extent_offset))
                    .and_then(|block| block.checked_add(blocks));
                Ok::<_, Error>(false)
            })?;
        Ok(goal)
    }
    // Logical runs are bounded to 1 MiB (design 1.2); fragmented FREE space
    // can require several physical extents for one such run.
    fn replace_extent(&mut self, ino: u64, off: u64, bytes: &[u8], checkpoint: bool) -> Result<(), Error> {
        self.place_extent(ino, off, Placed::Copy(bytes), checkpoint)
    }
    /// `replace_extent` from bytes to copy, or from a run already staged:
    /// the staged run becomes the extent's data when one allocation takes
    /// it whole, and fragmented FREE space copies its pieces.
    fn place_extent(&mut self, ino: u64, off: u64, mut source: Placed<'_>, checkpoint: bool) -> Result<(), Error> {
        let mut crcs = Vec::new();
        {
            let bytes = source.bytes();
            crcs.try_reserve_exact(bytes.len() / BLOCK_SIZE).map_err(|_| Error::ENOMEM)?;
            crc32c::for_each_block(bytes.as_chunks::<BLOCK_SIZE>().0, |crc| {
                crcs.push(crc);
                Ok::<_, Error>(())
            })?;
        }
        let mut done = 0;
        let mut goal = self.data_goal(ino, off)?;
        while done < crcs.len() {
            preemption_point();
            let (addr, blocks) = if self.thrift { self.txn.allocate_data_fitting(&crcs[done..])? } else {
                self.txn.allocate_data_run(&crcs[done..], goal)?
            };
            goal = addr.checked_add(blocks);
            let next = done + blocks as usize;
            // Publication's data copy: a refusal drops the preparation's
            // copy of frozen N, which restarts from its seed (DEV-88(3)).
            let staged = match source {
                Placed::Staged(_) if done == 0 && next == crcs.len() => {
                    match core::mem::replace(&mut source, Placed::Copy(&[])) {
                        Placed::Staged(run) => run,
                        Placed::Copy(_) => return Err(Error::EIO),
                    }
                }
                _ => StagedRun::copy(&source.bytes()[done * BLOCK_SIZE..next * BLOCK_SIZE], checkpoint)?,
            };
            self.data.put(addr, staged).map_err(|_| Error::ENOMEM)?;
            if let Some(placed) = self.placed.as_mut() {
                placed.try_reserve(1).map_err(|_| Error::ENOMEM)?;
                placed.push(addr);
            }
            #[cfg(test)]
            super::preempt::context::observe(super::preempt::context::Event::CheckpointDataCopy((next - done) * BLOCK_SIZE));
            self.insert(
                ino,
                self.inode_key(ino, format::EXTENT, off + (done * BLOCK_SIZE) as u64),
                &Extent {
                    phys_start: addr,
                    phys_len: blocks as u32,
                    extent_offset: 0,
                    num_blocks: blocks as u32,
                    flags: 0,
                }
                .encode(),
            )?;
            done = next;
        }
        Ok(())
    }
    /// Unmap the blocks of `ino` that begin in `[start, end)`, and return how
    /// many there were. An extent that also has blocks before `start` or from
    /// `end` on is replaced by an item for each piece kept. Each piece is a
    /// reference to the whole data run, whose blocks are freed when no item
    /// refers to the run any more.
    pub(super) fn remove_range(&mut self, ino: u64, start: u64, end: u64) -> Result<u64, Error> {
        if start >= end {
            return Ok(0);
        }
        let size = BLOCK_SIZE as u64;
        let mut removed = 0;
        let extents = self.extents_within(ino, start, end)?;
        for &(k, e) in &extents {
            preemption_point();
            let blocks = u64::from(e.num_blocks);
            // Blocks [0, head) start before `start`; blocks [tail, blocks)
            // start at or after `end`.
            let head = start.saturating_sub(k.offset).div_ceil(size).min(blocks);
            let tail = end.saturating_sub(k.offset).div_ceil(size).min(blocks);
            removed += tail.saturating_sub(head);
            for (first, last) in [(0, head), (tail, blocks)] {
                if first >= last {
                    continue;
                }
                self.change_count(e.phys_start, u64::from(e.phys_len), true)?;
                let kept = Extent {
                    extent_offset: e.extent_offset + first as u32,
                    num_blocks: (last - first) as u32,
                    ..e
                };
                // The head replaces the old key (same REF); the old incoming
                // reference is explicitly released below.
                self.insert(
                    ino,
                    self.inode_key(ino, format::EXTENT, k.offset + first * size),
                    &kept.encode(),
                )?;
            }
            if k.offset < start {
                // Same-key replacement retained its old reference in txn::insert.
                self.change_count(e.phys_start, u64::from(e.phys_len), false)?;
            } else {
                self.delete(ino, k)?;
            }
        }
        if self.thrift {
            let mut last = None;
            for (k, e) in extents {
                let run = (e.phys_start, u64::from(e.phys_len));
                if last.replace(run) != Some(run) { self.carve_run(ino, k, e)?; }
            }
        }
        Ok(removed)
    }
    /// The items that name the data run `e` names under `k`, each `(offset,
    /// blocks)` in the run, if they are all in this file and nothing else
    /// holds the run, as a snapshot does. A run lies in its file as it was
    /// written, so its items begin within its own length.
    fn own_items(&self, ino: u64, k: Key, e: Extent) -> Result<Option<Vec<(u64, u64)>>, Error> {
        let block = BLOCK_SIZE as u64;
        let length = u64::from(e.phys_len);
        let Some(base) = k.offset.checked_sub(u64::from(e.extent_offset) * block) else { return Ok(None) };
        let references = self.txn.references(e.phys_start, length)? as usize;
        let mut items: Vec<(u64, u64)> = Vec::new();
        items.try_reserve_exact(references.min(length as usize)).map_err(|_| Error::ENOMEM)?;
        let mut in_place = true;
        self.visit(ino, self.inode_key(ino, format::EXTENT, base),
            self.inode_key(ino, format::EXTENT, base + (length - 1) * block), &mut |k, bytes| {
                let item = Mapped::decode(k, bytes)?.extent;
                if (item.phys_start, item.phys_len) == (e.phys_start, e.phys_len) {
                    in_place &= items.len() < items.capacity() && item.flags == 0
                        && k.offset == base + u64::from(item.extent_offset) * block;
                    if in_place { items.push((u64::from(item.extent_offset), u64::from(item.num_blocks))); }
                }
                Ok(in_place)
            })?;
        if !in_place || items.len() != references { return Ok(None); }
        let tree = self.tree_id(ino);
        if self.may_share_nodes(tree) {
            // Trees share the leaves written up to the newest snapshot. What
            // such a leaf names has one reference, whoever holds the leaf.
            let newest = self.roots.values().filter(|root| root.source_root != 0)
                .map(|root| root.created_generation).max().unwrap_or(u64::MAX);
            for &(offset, _) in &items {
                preemption_point();
                let key = self.inode_key(ino, format::EXTENT, base + offset * block);
                if btree::leaf_generation(&self.txn.view(), self.tree(ino).root, key)? <= newest { return Ok(None); }
            }
        }
        Ok(Some(items))
    }
    /// Free the blocks of a data run that no item maps any more, though other
    /// blocks of it stay mapped: each item that names the run `e` named under
    /// `k` gets a run of its own. A run that something else holds too stays
    /// as it is.
    fn carve_run(&mut self, ino: u64, k: Key, e: Extent) -> Result<(), Error> {
        let block = BLOCK_SIZE as u64;
        let length = u64::from(e.phys_len);
        let base = k.offset.saturating_sub(u64::from(e.extent_offset) * block);
        let Some(kept) = self.own_items(ino, k, e)? else { return Ok(()) };
        let mapped: u64 = kept.iter().map(|&(_, blocks)| blocks).sum();
        if kept.is_empty() || mapped == length { return Ok(()); }
        self.txn.carve(e.phys_start, length, &kept)?;
        for (offset, blocks) in kept {
            preemption_point();
            let piece = Extent { phys_start: e.phys_start + offset, phys_len: blocks as u32,
                extent_offset: 0, num_blocks: blocks as u32, flags: 0 };
            self.insert(ino, self.inode_key(ino, format::EXTENT, base + offset * block), &piece.encode())?;
        }
        Ok(())
    }
    pub fn write(
        &mut self,
        device: &dyn BlockDevice,
        ino: u64,
        offset: u64,
        bytes: &[u8],
        at: Time,
    ) -> Result<usize, Error> {
        self.whole(|files| files.write_edits(device, ino, offset, Placed::Copy(bytes), Some(at), false))
    }

    /// The frozen drain owns its private copies until publish or retry.
    /// Funded attempts keep their original allocation routing.
    pub fn write_checkpoint(
        &mut self,
        device: &dyn BlockDevice,
        ino: u64,
        offset: u64,
        bytes: &[u8],
        at: Time,
        funded: bool,
    ) -> Result<usize, Error> {
        self.whole(|files| files.write_edits(device, ino, offset, Placed::Copy(bytes), Some(at), !funded))
    }
    /// `write_checkpoint` for a drained run of `length` bytes at `offset`
    /// that `fill` writes: a run of whole blocks is staged once, in place,
    /// and its checksums and device writes come from that copy; another run
    /// is filled into a buffer and written as `write_checkpoint` writes it.
    /// A byte `fill` does not reach is written as 0 (`format::RunFill`).
    pub fn write_checkpoint_filled(
        &mut self,
        device: &dyn BlockDevice,
        ino: u64,
        offset: u64,
        length: usize,
        fill: &dyn Fn(&mut format::RunFill<'_>),
        at: Time,
        funded: bool,
    ) -> Result<usize, Error> {
        let block = BLOCK_SIZE as u64;
        if offset % block != 0 || length % BLOCK_SIZE != 0 || length > EXTENT_RUN_BYTES {
            let mut bytes = Vec::new();
            format::filled_into(&mut bytes, length, fill)?;
            return self.write_checkpoint(device, ino, offset, &bytes, at, funded);
        }
        let run = StagedRun::filled(length, !funded, fill)?;
        self.whole(|files| files.write_edits(device, ino, offset, Placed::Staged(run), Some(at), !funded))
    }
    /// A frozen generation's drain of one dirty run of `ino`: `length` bytes
    /// at `offset` that `fill` writes, cut at EOF (`DirtyPages::stage_runs_shared`).
    /// Only the inode's nblocks changes; its size and stamps stay as stored.
    /// The run starts at a block boundary and spans at most 256 blocks, as
    /// each run `stage_runs_shared` hands out does (EIO otherwise). It is
    /// staged as whole blocks, the bytes past `length` in its last block
    /// written as 0, so the drain neither reads the block it replaces nor
    /// copies the run a second time, and makes one inode edit (DEV-318(2)).
    pub fn drain_filled(
        &mut self,
        device: &dyn BlockDevice,
        ino: u64,
        offset: u64,
        length: usize,
        fill: &dyn Fn(&mut format::RunFill<'_>),
        funded: bool,
    ) -> Result<(), Error> {
        let padded = length.div_ceil(BLOCK_SIZE) * BLOCK_SIZE;
        if offset % BLOCK_SIZE as u64 != 0 || length == 0 || padded > EXTENT_RUN_BYTES {
            return Err(Error::EIO);
        }
        let run = StagedRun::filled(padded, !funded, &|out| { out.put_fill(length, fill); })?;
        self.whole(|files| files.write_edits(device, ino, offset, Placed::Staged(run), None, !funded)).map(drop)
    }
    /// Record the data runs placed from now on (`take_placed`), or stop
    /// recording (DEV-312(3)): a checkpoint's drain writes them.
    pub fn record_placed(&mut self, on: bool) {
        self.placed = on.then(Vec::new);
    }
    /// Drain a generation of a volume with no room for new data: each run it
    /// replaces a part of gives the replaced blocks back (`carve_run`), and
    /// each new run takes the smallest free range that holds it.
    pub fn set_thrift(&mut self, on: bool) { self.thrift = on; }
    /// A data run placed and not taken yet, by its address.
    pub(super) fn take_placed(&mut self) -> Option<u64> {
        self.placed.as_mut()?.pop()
    }
    /// The staged bytes of the data run at `addr`.
    pub(super) fn staged_run(&self, addr: u64) -> Option<&[u8]> {
        self.data.get(&addr).map(|run| &**run)
    }
    /// Room for `release_run` of `runs` more, before their writes.
    pub(super) fn reserve_written(&mut self, runs: usize) -> Result<(), Error> {
        self.written.reserve_inserts(runs).map_err(|_| Error::ENOMEM)
    }
    /// The device has the bytes of the run at `addr`: free their copy.
    pub(super) fn release_run(&mut self, addr: u64) {
        if let Some(run) = self.data.remove(&addr) {
            self.written.insert_reserved(addr, run.len());
        }
    }
    fn write_edits(
        &mut self,
        device: &dyn BlockDevice,
        ino: u64,
        offset: u64,
        source: Placed<'_>,
        // The write's time, or None for a drain, which leaves the size and
        // stamps as stored (`drain_filled`).
        at: Option<Time>,
        checkpoint: bool,
    ) -> Result<usize, Error> {
        self.require_writable()?;
        let mut inode = self.regular(ino)?;
        if let Some(at) = at {
            valid_time(at)?;
        }
        let length = source.bytes().len();
        if length == 0 {
            return Ok(0);
        }
        let end = offset
            .checked_add(length as u64)
            .filter(|n| *n <= MAX_FILE_SIZE)
            .ok_or(Error::EFBIG)?;
        let start = offset / BLOCK_SIZE as u64 * BLOCK_SIZE as u64;
        let rounded = end.div_ceil(BLOCK_SIZE as u64) * BLOCK_SIZE as u64;
        // Blocks past a pending trim's recorded size still map the extents
        // the trim removes. The VFS finishes the trim before a change reaches
        // them (DEV-97(3)); a write there would map those bytes back.
        if self.pending_trim(ino).is_some_and(|recorded| rounded > recorded.div_ceil(BLOCK_SIZE as u64) * BLOCK_SIZE as u64) {
            return Err(Error::EIO);
        }
        let removed = match source {
            // A drained run of whole blocks, staged by `write_checkpoint_filled`.
            Placed::Staged(run) => {
                if offset != start || end != rounded || length > EXTENT_RUN_BYTES {
                    return Err(Error::EIO);
                }
                let removed = self.remove_range(ino, start, rounded)?;
                self.place_extent(ino, start, Placed::Staged(run), checkpoint)?;
                removed
            }
            Placed::Copy(bytes) => {
                let mut scratch;
                let blocks = if offset == start && end == rounded {
                    bytes
                } else {
                    scratch = format::zeroed((rounded - start) as usize)?;
                    // Preserve the bytes outside an unaligned overwrite. Replaced
                    // blocks can be corrupt, so only the edge blocks are read.
                    if offset != start {
                        self.read(device, ino, start, &mut scratch[..BLOCK_SIZE])?;
                    }
                    let tail = scratch.len() - BLOCK_SIZE;
                    if end != rounded && (tail != 0 || offset == start) {
                        self.read(device, ino, start + tail as u64, &mut scratch[tail..])?;
                    }
                    let lo = (offset - start) as usize;
                    scratch[lo..lo + bytes.len()].copy_from_slice(bytes);
                    &scratch
                };
                let removed = self.remove_range(ino, start, rounded)?;
                for (n, run) in blocks.chunks(EXTENT_RUN_BYTES).enumerate() {
                    preemption_point();
                    self.replace_extent(ino, start + (n * EXTENT_RUN_BYTES) as u64, run, checkpoint)?;
                }
                removed
            }
        };
        if let Some(at) = at {
            inode.size = inode.size.max(end);
            inode.mtime = at;
            inode.ctime = at;
        }
        // nblocks is the extents' sum (F7): the write unmapped `removed` of
        // them and maps the blocks of [start, rounded), so the file's other
        // extents need not be read (review M4).
        inode.nblocks = inode.nblocks.checked_sub(removed)
            .and_then(|kept| kept.checked_add((rounded - start) / BLOCK_SIZE as u64))
            .ok_or(Error::EIO)?;
        self.put_inode(ino, inode)?;
        Ok(length)
    }
    /// Drop mappings beyond a VNode's new EOF without allocating data, in
    /// bounded batches (DEV-97(3)). The adapter retains and zeroes a partial
    /// mapped tail in its dirty map. This call runs the first batch; when
    /// extents remain past it, the file's TRIM item records `size` and later
    /// batches (`trim_step`) finish the trim. Returns the file's nblocks after
    /// this batch.
    pub fn trim(&mut self, ino: u64, size: u64) -> Result<u64, Error> {
        self.staged_whole(|files| {
            files.require_writable()?;
            files.trim_batch(ino, size, TRIM_BATCH).map(|(nblocks, _)| nblocks)
        })
    }
    /// Plan the first trim and any mapped tail COW without reading file
    /// data. The tail frame is filled and zeroed by the real cache edit;
    /// its checksum value does not change the layout of the REF record.
    #[cfg(any(test, target_os = "none", target_os = "breenix"))]
    pub(super) fn preview_shrink(&mut self, ino: u64, mut inode: Inode, mapped_tail: bool)
        -> Result<(), Error> {
        inode.nblocks = self.trim(ino, inode.size)?;
        self.put_inode(ino, inode)?;
        if mapped_tail {
            let block = BLOCK_SIZE as u64;
            let offset = inode.size / block * block;
            let removed = self.remove_range(ino, offset, offset + block)?;
            self.replace_extent(ino, offset, &format::zeroed(BLOCK_SIZE)?, false)?;
            inode.nblocks = inode.nblocks.checked_sub(removed)
                .and_then(|left| left.checked_add(1)).ok_or(Error::EIO)?;
            self.put_inode(ino, inode)?;
        }
        Ok(())
    }

    /// The next batch of `ino`'s pending trim, with the inode's nblocks
    /// (DEV-97(3)). Returns whether the trim is still pending after it.
    pub fn trim_step(&mut self, ino: u64) -> Result<bool, Error> {
        self.staged_whole(|files| files.trim_edits(ino, TRIM_BATCH))
    }
    fn trim_edits(&mut self, ino: u64, items: usize) -> Result<bool, Error> {
        self.require_writable()?;
        let Some(&end) = self.trims.get(&ino) else { return Ok(false) };
        let mut inode = self.stored_inode(ino)?;
        let (nblocks, more) = self.trim_batch(ino, end, items)?;
        inode.nblocks = nblocks;
        self.put_inode(ino, inode)?;
        Ok(more)
    }
    /// Whether a file's trim is pending (DEV-97(3)).
    pub fn has_trims(&self) -> bool { !self.trims.is_empty() }
    /// This generation's trims, for ro_compat TRIM (review C2).
    pub(crate) fn trim_mark(&self) -> TrimMark {
        TrimMark { pending: self.has_trims(), seen: self.trim_seen, incompat: self.incompat_seen }
    }
    /// The size `ino`'s pending trim cuts its extents back to.
    pub fn pending_trim(&self, ino: u64) -> Option<u64> { self.trims.get(&ino).copied() }
    /// The file the next publication's trim batch belongs to.
    pub fn next_trim(&self) -> Option<u64> { self.trims.first_key_value().map(|(&ino, _)| ino) }
    /// A writable view of a volume holding one ROOT reclaims through the
    /// bounded service the orphans it found at mount (DEV-251(1)) and those
    /// unlinked while open whose deletion did not fit above R (#3571 review,
    /// DEV-261(3)).
    fn bounded_recovery(&self) -> bool { self.writable && self.roots.len() == 1 }
    /// The closed orphans a volume holding one ROOT still owes outside
    /// main's reclaim, in inode order: those the bounded service owns and
    /// those unlinked while open whose deletion is not priced yet. A second
    /// ROOT waits for the ones owed when it was requested (#3572 review,
    /// DEV-265(2b)): it would keep the closed files, and a volume holding
    /// two ROOTs reclaims one only when its whole deletion fits
    /// (DEV-266(2)). The list comes from the in-core flags alone and reads
    /// no item.
    pub fn owed_orphans(&self) -> Result<Vec<u64>, Error> {
        let mut owed = Vec::new();
        if !self.bounded_recovery() { return Ok(owed); }
        for (&ino, orphan) in self.orphans.iter() {
            preemption_point();
            if !(orphan.work && (orphan.service || orphan.deferred || orphan.large)) { continue; }
            owed.try_reserve(1).map_err(|_| Error::ENOMEM)?;
            owed.push(ino);
        }
        Ok(owed)
    }
    /// The releases that free nothing in the commit that records them: DEAD
    /// nodes, and the orphans that are open or wait for a price.
    pub fn waiting_releases(&self) -> u64 {
        let orphans = self.orphans.values().filter(|orphan| {
            preemption_point();
            !orphan.work || orphan.deferred
        });
        self.txn.dead_count() + orphans.count() as u64
    }
    /// Leave the closed orphans that this generation would delete whole to
    /// the bounded service of a volume holding one ROOT. Returns whether
    /// there was one.
    pub fn serve_closed_orphans(&mut self) -> bool {
        let mut any = false;
        if self.bounded_recovery() {
            for orphan in self.orphans.values_mut() {
                preemption_point();
                if orphan.work && !orphan.service && !orphan.deferred {
                    orphan.service = true;
                    any = true;
                }
            }
        }
        any
    }
    /// Whether `ino` is still one of `owed_orphans`: one map lookup.
    pub fn owes_orphan(&self, ino: u64) -> bool {
        self.bounded_recovery()
            && self.orphans.get(&ino)
                .is_some_and(|orphan| orphan.work && (orphan.service || orphan.deferred || orphan.large))
    }
    /// The EXTENT and XATTR items `ino` holds: what its deletion removes, as
    /// the service's batches count them. The count ends one past
    /// LARGE_ORPHAN.
    fn deletion_items(&self, ino: u64) -> Result<u64, Error> {
        let mut items = 0u64;
        for kind in [format::EXTENT, format::XATTR] {
            self.visit(ino, self.inode_key(ino, kind, 0), self.inode_key(ino, kind, u64::MAX), &mut |_, _| {
                preemption_point();
                items += 1;
                Ok(items <= LARGE_ORPHAN as u64)
            })?;
        }
        Ok(items)
    }
    /// Whether a closed orphan waits for a publication to price its whole
    /// deletion: on a volume holding one ROOT, one unlinked while open
    /// (DEV-261(3)); on a volume holding more ROOTs, also one the bounded
    /// service would own on one ROOT, since that service runs only there
    /// (DEV-266(2)).
    fn awaits_pricing(&self, orphan: &Orphan) -> bool {
        orphan.work && !orphan.large && (orphan.deferred || (orphan.service && !self.bounded_recovery()))
    }
    /// Whether a writable view holds a closed orphan that waits to be priced.
    pub fn prices_deferred_orphans(&self) -> bool {
        self.writable && self.orphans.iter().any(|(_, orphan)| self.awaits_pricing(orphan))
    }
    /// The closed orphans whose deletion waits to be priced, as (EXTENT and
    /// XATTR items the inode holds, inode), fewest first: the order in which
    /// pricing takes them into one commit. The items are what the deletion
    /// removes, as the service's batches count them; data blocks leave XATTR
    /// items out (#3572 review). One of more than LARGE_ORPHAN items is not
    /// among them: it goes to the service's steps.
    pub fn deferred_orphans_by_items(&mut self) -> Result<Vec<(u64, u64)>, Error> {
        let mut order = Vec::new();
        let mut cursor = 0;
        while let Some((&ino, &orphan)) = self.orphans.range(cursor..).next() {
            cursor = ino.checked_add(1).ok_or(Error::EIO)?;
            preemption_point();
            if !self.awaits_pricing(&orphan) { continue; }
            let items = self.deletion_items(ino)?;
            if items > LARGE_ORPHAN as u64 {
                if let Some(orphan) = self.orphans.get_mut(&ino) { orphan.large = true; }
                continue;
            }
            order.try_reserve(1).map_err(|_| Error::ENOMEM)?;
            order.push((items, ino));
        }
        order.sort_unstable();
        Ok(order)
    }
    /// Price the deletions of the closed orphans that wait for it: this
    /// publication's `reclaim_orphans` deletes those in `one_commit` (from
    /// `deferred_orphans_by_items`), as it deletes a closed file's orphan.
    /// On a volume holding one ROOT the bounded service owns the rest
    /// (DEV-261(3), #3572 review); on any other the rest stay recorded and
    /// owed, and a later publication prices them again (DEV-266(2)). It
    /// flips flags in place and makes no heap request.
    pub fn price_deferred_orphans(&mut self, one_commit: &[(u64, u64)]) {
        if self.bounded_recovery() {
            for orphan in self.orphans.values_mut() {
                if orphan.work && orphan.deferred {
                    orphan.deferred = false;
                    orphan.service = true;
                }
            }
        }
        for &(_, ino) in one_commit {
            if let Some(orphan) = self.orphans.get_mut(&ino) {
                orphan.service = false;
                orphan.deferred = false;
            }
        }
    }
    /// The first closed orphan the bounded service still owes. On a volume
    /// holding more than one ROOT it owes only those too large for one commit.
    pub fn next_recovered_orphan(&self) -> Option<u64> {
        if !self.writable { return None; }
        let bounded = self.bounded_recovery();
        self.orphans.iter().find(|(_, orphan)| orphan.work && (orphan.large || (bounded && orphan.service)))
            .map(|(&ino, _)| ino)
    }
    /// The file of the next publication's service step: a pending trim
    /// first, then an orphan the service owns.
    pub fn next_service(&self) -> Option<u64> { self.next_trim().or_else(|| self.next_recovered_orphan()) }
    /// Whether the cleanup service owes a step.
    pub fn has_service_work(&self) -> bool { self.next_service().is_some() }
    /// Whether `reclaim_orphans` has an orphan to reclaim at this
    /// publication: one with work whose deletion a release or this
    /// publication's pricing has covered.
    pub fn reclaims_orphans(&self) -> bool {
        self.orphans.iter().any(|(_, orphan)| orphan.work && !(orphan.service || orphan.deferred || orphan.large))
    }
    /// The COW paths of the next publication's service step, a batch of
    /// `items`: the items it reaches in its file, and the file's TRIM item
    /// under the orphan object; and how many of `items` there are.
    pub(super) fn next_trim_paths(&self, items: usize) -> Result<Option<(txn::ReservationPaths, usize)>, Error> {
        self.next_service().map(|ino| {
            let trim = self.pending_trim(ino);
            self.trim_paths(ino, trim.unwrap_or(0), items, trim.is_none())
        }).transpose()
    }
    /// One bounded step of an orphan the service owns (DEV-251(1)): the
    /// orphan is checked as `reclaim_orphans` checks it, then loses at most
    /// `limit` extent items or, once those are gone, `limit` xattr
    /// buckets (DEV-226). A step that finds at most `limit` extent and
    /// xattr items left removes the inode with them and the ORPHAN record,
    /// as main's reclaim does: with TRIM_BATCH items, those, INLINE, TRIM,
    /// INODE, and ORPHAN are the 20 paths R prices for one step. A larger
    /// batch runs only where the ledger grants it. A step records no TRIM item,
    /// so its cut keeps F7 (#3542 review; checked by recovery_space.rs
    /// `bounded_orphan_service_cuts_check_and_bound_xattr_removal`, and the
    /// one-step reclaim of a small orphan by ops.rs
    /// `namespace_replacement_and_orphan_recovery`).
    fn recovered_orphan_step(&mut self, ino: u64, limit: usize) -> Result<(), Error> {
        self.whole(|files| {
            files.require_writable()?;
            let k = key(ORPHAN_OBJECT, format::ORPHAN, ino ^ files.tag(ino));
            let value = btree::search(&files.txn.view(), files.tree(ino).root, k)?.ok_or(Error::EIO)?;
            if !value.is_empty() { return Err(Error::EIO); }
            let mut inode = files.stored_inode(ino).map_err(|error| {
                if error == Error::ENOENT { Error::EIO } else { error }
            })?;
            if inode.nlink != 0 || inode_kind(inode.mode)? == 2 {
                return Err(Error::EIO);
            }
            if !files.fits_one_batch(ino, limit)? {
                let (nblocks, _, removed) = files.extent_batch(ino, 0, limit)?;
                if removed != 0 {
                    inode.nblocks = nblocks;
                    return files.put_inode(ino, inode);
                }
                files.xattr_batch(ino, limit)?;
                return Ok(());
            }
            files.set_trim(ino, None)?;
            files.delete_inode(ino)?;
            files.delete(ino, k)?;
            files.orphans.remove(&ino);
            Ok(())
        })
    }
    /// Whether `ino` has at most `limit` EXTENT and XATTR items together.
    fn fits_one_batch(&self, ino: u64, limit: usize) -> Result<bool, Error> {
        let mut count = 0;
        for kind in [format::EXTENT, format::XATTR] {
            self.visit(ino, self.inode_key(ino, kind, 0), self.inode_key(ino, kind, u64::MAX), &mut |_, _| {
                preemption_point();
                count += 1;
                Ok(count <= limit)
            })?;
            if count > limit { return Ok(false); }
        }
        Ok(true)
    }
    /// Remove at most `limit` of `ino`'s XATTR buckets, in key order.
    /// Returns how many went.
    fn xattr_batch(&mut self, ino: u64, limit: usize) -> Result<usize, Error> {
        let mut batch = Vec::new();
        batch.try_reserve_exact(limit).map_err(|_| Error::ENOMEM)?;
        self.visit(ino, self.inode_key(ino, format::XATTR, 0),
            self.inode_key(ino, format::XATTR, u64::MAX), &mut |k, _| {
                preemption_point();
                batch.push(k);
                Ok(batch.len() < limit)
            })?;
        for &k in &batch {
            preemption_point();
            self.delete(ino, k)?;
        }
        Ok(batch.len())
    }
    /// One trim batch: `extent_batch` at `size`. The TRIM item then records
    /// `size` if extents remain past the batch, and goes once a batch
    /// reaches the last one. Returns the nblocks after the batch and whether
    /// extents remain.
    fn trim_batch(&mut self, ino: u64, size: u64, limit: usize) -> Result<(u64, bool), Error> {
        // Room for the index entry the TRIM item may add, before any change.
        if !self.trims.contains_key(&ino) {
            self.trims.reserve_inserts(1).map_err(|_| Error::ENOMEM)?;
        }
        let (nblocks, more, _) = self.extent_batch(ino, size, limit)?;
        self.set_trim(ino, more.then_some(size))?;
        Ok((nblocks, more))
    }
    /// At most `limit` of `ino`'s EXTENT items at or past `size` rounded
    /// up to a block change, in key order. The item that crosses that offset
    /// keeps its head, under its key and reference; the others go. Returns
    /// the nblocks after the batch, whether extents remain past it, and how
    /// many items it changed.
    fn extent_batch(&mut self, ino: u64, size: u64, limit: usize) -> Result<(u64, bool, usize), Error> {
        let block = BLOCK_SIZE as u64;
        let start = size.div_ceil(block) * block;
        // A data REF covers at most 256 blocks (design 2.4), so an item that
        // crosses `start` begins less than 256 blocks before it.
        let lower = start.saturating_sub(255 * block);
        let mut batch = Vec::new();
        batch.try_reserve_exact(limit + 1).map_err(|_| Error::ENOMEM)?;
        self.visit(ino, self.inode_key(ino, format::EXTENT, lower),
            self.inode_key(ino, format::EXTENT, u64::MAX), &mut |k, bytes| {
                preemption_point();
                let m = Mapped::decode(k, bytes)?;
                if m.end > start {
                    batch.push((k, m.extent));
                }
                Ok(batch.len() <= limit)
            })?;
        let more = batch.len() > limit;
        batch.truncate(limit);
        let changed = batch.len();
        let mut nblocks = self.stored_inode(ino)?.nblocks;
        for (k, e) in batch {
            preemption_point();
            let kept = if k.offset < start {
                // The item crosses `start`: a shorter one takes its place under
                // the same key. The new item's reference is taken before the
                // old one's is dropped, so the run is not freed in between.
                let kept = (start - k.offset) / block;
                self.change_count(e.phys_start, u64::from(e.phys_len), true)?;
                self.insert(ino, k, &Extent { num_blocks: kept as u32, ..e }.encode())?;
                self.change_count(e.phys_start, u64::from(e.phys_len), false)?;
                kept
            } else {
                self.delete(ino, k)?;
                0
            };
            nblocks = nblocks.checked_sub(u64::from(e.num_blocks) - kept).ok_or(Error::EIO)?;
        }
        Ok((nblocks, more, changed))
    }
    /// Record `end` in `ino`'s TRIM item; without an `end`, remove the item.
    fn set_trim(&mut self, ino: u64, end: Option<u64>) -> Result<(), Error> {
        let k = key(ORPHAN_OBJECT, format::TRIM, ino ^ self.tag(ino));
        match end {
            Some(end) if self.trims.get(&ino) == Some(&end) => return Ok(()),
            Some(end) => self.insert(ino, k, &end.to_le_bytes())?,
            None if self.trims.contains_key(&ino) => self.delete(ino, k)?,
            None => return Ok(()),
        }
        self.follow(Follow::Trim { ino, end })
    }
    pub fn truncate(
        &mut self,
        device: &dyn BlockDevice,
        ino: u64,
        size: u64,
        at: Time,
    ) -> Result<(), Error> {
        self.whole(|files| files.truncate_edits(device, ino, size, at))
    }
    fn truncate_edits(
        &mut self,
        device: &dyn BlockDevice,
        ino: u64,
        size: u64,
        at: Time,
    ) -> Result<(), Error> {
        self.require_writable()?;
        let mut inode = self.regular(ino)?;
        valid_time(at)?;
        if size > MAX_FILE_SIZE {
            return Err(Error::EFBIG);
        }
        // This whole-file call finishes a pending trim in one unit; the VFS
        // runs a trim in batches (DEV-97(3)).
        if let Some(recorded) = self.pending_trim(ino) {
            self.remove_range(ino, recorded.div_ceil(BLOCK_SIZE as u64) * BLOCK_SIZE as u64, u64::MAX)?;
            self.set_trim(ino, None)?;
        }
        if size < inode.size {
            let floor = size / BLOCK_SIZE as u64 * BLOCK_SIZE as u64;
            let tail = if size % BLOCK_SIZE as u64 != 0 && self.backs(ino, floor)? {
                let mut b = format::zeroed(BLOCK_SIZE)?;
                self.read(device, ino, floor, &mut b)?;
                b[(size - floor) as usize..].fill(0);
                Some(b)
            } else {
                None
            };
            self.remove_range(ino, floor, u64::MAX)?;
            if let Some(b) = tail {
                self.replace_extent(ino, floor, &b, false)?;
            }
        }
        inode.size = size;
        inode.mtime = at;
        inode.ctime = at;
        inode.nblocks = self
            .extents(ino)?
            .iter()
            .map(|(_, e)| { preemption_point(); u64::from(e.num_blocks) })
            .sum();
        self.put_inode(ino, inode)
    }
    /// Planned before its first change, so a memory refusal is a clean
    /// ENOMEM and not a poisoned transaction (DEV-275(2)).
    pub fn setattr(&mut self, ino: u64, attrs: &SetAttr, at: Time) -> Result<(), Error> {
        self.staged_whole(|files| files.setattr_edits(ino, attrs, at))
    }
    fn setattr_edits(&mut self, ino: u64, attrs: &SetAttr, at: Time) -> Result<(), Error> {
        self.require_writable()?;
        let mut i = self.inode(ino)?;
        apply_attrs(&mut i, attrs, at)?;
        self.put_inode(ino, i)
    }
    pub fn list_xattrs(&self, ino: u64) -> Result<Vec<Xattr>, Error> {
        self.inode(ino)?;
        let mut records = Vec::new();
        for (_, bytes) in self.range(
            ino,
            self.inode_key(ino, format::XATTR, 0),
            self.inode_key(ino, format::XATTR, u64::MAX),
        )? {
            let bucket = xattrs(&bytes)?;
            records.try_reserve(bucket.len()).map_err(|_| Error::ENOMEM)?;
            records.extend(bucket);
        }
        Ok(records)
    }
    // The live mount observes Error directly. Projected roots carry ReadError
    // through their read pass. Both retain the original metadata diagnostics.
    pub fn xattr_value<E: From<Error>>(&self, ino: u64, name: &[u8]) -> Result<Option<Vec<u8>>, E> {
        let record = |name: &[u8]| {
            let key = self.inode_key(ino, format::XATTR, siphash::hash(&self.hash_key, name));
            let Some(bytes) = self.search(ino, key)? else { return Ok::<_, Error>(None); };
            Ok(xattrs(&bytes)?.into_iter().find(|x| x.name == name).map(|x| x.value))
        };
        let Some(mut value) = record(name)? else { return Ok(None); };
        if value.len() == XATTR_PART && [b"user.".as_slice(), b"trusted.", b"security."].iter().any(|ns| name.starts_with(ns)) {
            for index in 1..XATTR_MAX / XATTR_PART {
                let part = part_name(name, index).map_err(Error::from)?;
                let Some(next) = record(&part)? else { break; };
                value.try_reserve(next.len()).map_err(|_| Error::ENOMEM)?;
                value.extend_from_slice(&next);
                if next.len() < XATTR_PART { break; }
            }
        }
        Ok(Some(value))
    }

    /// Stream listxattr names without retaining the values of other attributes.
    pub fn xattr_list<E: From<Error>>(&self, ino: u64, visible: impl Fn(&[u8]) -> bool) -> Result<Vec<u8>, E> {
        let mut out = Vec::new();
        self.visit(ino, self.inode_key(ino, format::XATTR, 0),
            self.inode_key(ino, format::XATTR, u64::MAX), &mut |_, bytes| {
                for record in xattrs(bytes)? {
                    if !record.name.starts_with(PART_PREFIX) && visible(&record.name) {
                        out.try_reserve(record.name.len() + 1).map_err(|_| Error::ENOMEM)?;
                        out.extend_from_slice(&record.name);
                        out.push(0);
                        if out.len() > XATTR_MAX { return Ok(false); }
                    }
                }
                Ok(true)
            })?;
        Ok(out)
    }

    pub fn xattr(
        &mut self,
        ino: u64,
        name: &[u8],
        value: Option<&[u8]>,
        at: Time,
    ) -> Result<(), Error> {
        // Single-record writers retain the format limit. Removal and replacement
        // also retire continuations when operating on a private release view.
        if value.is_some_and(|v| v.len() > XATTR_PART) { return Err(Error::EINVAL); }
        self.apply_xattr(ino, name, value, at)
    }

    /// Plan the inode, value, and removal of any old tail as one edit (DEV-275(2)).
    pub fn apply_xattr(
        &mut self,
        ino: u64,
        name: &[u8],
        value: Option<&[u8]>,
        at: Time,
    ) -> Result<(), Error> {
        self.require_writable()?;
        let mut i = self.inode(ino)?;
        valid_time(at)?;
        let len = value.map_or(0, <[u8]>::len);
        if name.is_empty() || name.len() > 255 || name.contains(&0) || len > XATTR_MAX {
            return Err(Error::EINVAL);
        }
        let old = self.xattr_value::<Error>(ino, name)?.map_or(0, |bytes| bytes.len());
        self.staged_whole(|files| {
            let mut edit = |name: &[u8], value: Option<&[u8]>| {
                let k = files.inode_key(ino, format::XATTR, siphash::hash(&files.hash_key, name));
                let old = files.search(ino, k)?.unwrap_or_default();
                let mut records = xattrs(&old)?;
                let found = records.iter().position(|x| x.name == name);
                if value.is_none() && found.is_none() {
                    return Err(Error::ENODATA);
                }
                if let Some(n) = found {
                    records.remove(n);
                }
                if let Some(v) = value {
                    records.try_reserve(1).map_err(|_| Error::ENOMEM)?;
                    records.push(Xattr {
                        name: format::copied(name)?,
                        value: format::copied(v)?,
                    });
                }
                let mut bytes = Vec::new();
                bytes.try_reserve_exact(records.iter().map(Xattr::encoded_len).sum())
                    .map_err(|_| Error::ENOMEM)?;
                for record in &records {
                    record.encode_into(&mut bytes);
                }
                if bytes.len() > 6144 {
                    return Err(Error::ENOSPC);
                }
                if bytes.is_empty() {
                    files.delete(ino, k)?;
                } else {
                    files.insert(ino, k, &bytes)?;
                }
                Ok(())
            };
            edit(name, value.map(|v| &v[..len.min(XATTR_PART)]))?;
            for index in 1..old.max(len).div_ceil(XATTR_PART) {
                let offset = index * XATTR_PART;
                let part = value.filter(|_| offset < len).map(|v| &v[offset..len.min(offset + XATTR_PART)]);
                edit(&part_name(name, index)?, part)?;
            }
            i.ctime = at;
            files.put_inode(ino, i)
        })
    }
    pub fn fsync(
        &mut self,
        device: &dyn BlockDevice,
        committer: &mut Committer,
    ) -> Result<Superblock, Error> {
        self.require_writable()?;
        Ok(committer.commit_files(device, self)?)
    }
    /// `fsync` without a trim batch: mount recovery's orphan commit, which
    /// leaves pending trims to the mounted writer (review M6). Recovery runs
    /// it on a volume holding more than one ROOT, where the recorded
    /// orphans are deleted whole only when that fits (DEV-268(1)): the
    /// deletion is prepared on this private view first, and a space refusal
    /// there comes before any device write and gives an empty result. The
    /// orphans then stay recorded; the mounted writer's view finds them, and
    /// its priced publications, or the bounded service once one ROOT is left,
    /// reclaim them (DEV-266(2)). Any other preparation failure is EIO, as
    /// before.
    pub(super) fn fsync_reclaiming(
        &mut self,
        device: &dyn BlockDevice,
        committer: &mut Committer,
    ) -> Result<Option<Superblock>, Error> {
        self.require_writable()?;
        for orphan in self.orphans.values_mut() {
            orphan.service = false;
            orphan.deferred = false;
        }
        let owed = self.orphans.len();
        match self.prepare_commit_trimming(u64::MAX, None, TRIM_BATCH) {
            Ok(_) => {}
            Err(Error::ENOSPC) => return Ok(None),
            Err(Error::ENOMEM) => return Err(Error::ENOMEM),
            Err(_) => return Err(Error::EIO),
        }
        // A file too large for one commit stays recorded for the writer.
        if self.orphans.len() == owed { return Ok(None); }
        Ok(Some(committer.commit_prepared_files(device, self)?))
    }
    pub(super) fn begin_preparation(&self) {
        self.txn.begin_preparation();
    }
    /// `reuse_bound` is the device's oldest pinned generation, or `u64::MAX`
    /// when no reader holds a pin (E2 design 7.1). The generation also runs
    /// one batch of the lowest pending trim (DEV-97(3)).
    pub fn prepare_commit(&mut self, reuse_bound: u64) -> Result<&mut Transaction<'a, S>, Error> {
        self.prepare_commit_trimming(reuse_bound, Some(&mut None), TRIM_BATCH)
    }
    /// Checkpoint an unedited view without copying identical ROOT records.
    #[cfg(any(test, target_os = "none", target_os = "breenix"))]
    pub(super) fn prepare_fence(&mut self, reuse_bound: u64) -> Result<&mut Transaction<'a, S>, Error> {
        self.txn.promote_pending(reuse_bound)?;
        self.txn.settle()?;
        Ok(&mut self.txn)
    }

    /// `prepare_commit`, running the service step (a trim batch, or a step
    /// of an orphan found at mount) of at most `items` only when given
    /// `trimmed`, which then names the file the step trimmed. The mount runs
    /// one when its ledger grants the batch's blocks.
    pub fn prepare_commit_trimming(&mut self, reuse_bound: u64, trimmed: Option<&mut Option<u64>>, items: usize)
        -> Result<&mut Transaction<'a, S>, Error> {
        preemption_point();
        self.require_writable()?;
        self.begin_preparation();
        self.reclaim_orphans()?;
        if let Some(trimmed) = trimmed {
            *trimmed = self.next_service();
            match *trimmed {
                // A refusal drops this view, so a large batch needs no plan,
                // whose room adds up over its edits.
                Some(ino) if self.trims.contains_key(&ino) => { self.whole(|files| files.trim_edits(ino, items))?; }
                Some(ino) => self.recovered_orphan_step(ino, items)?,
                None => {}
            }
        }
        self.txn.promote_pending(reuse_bound)?;
        self.txn.update_root(self.root_id, self.root.try_clone()?)?;
        self.changed_roots.try_insert(self.root_id).map_err(|_| Error::ENOMEM)?;
        if let Some(default) = &self.default {
            self.txn.update_root(1, default.try_clone()?)?;
            self.changed_roots.try_insert(1).map_err(|_| Error::ENOMEM)?;
        }
        if let Some((id, staging)) = &self.staging {
            self.txn.update_root(*id, staging.try_clone()?)?;
            self.changed_roots.try_insert(*id).map_err(|_| Error::ENOMEM)?;
        }
        self.txn.settle()?;
        Ok(&mut self.txn)
    }
    pub(crate) fn commit_buffers(
        &mut self,
    ) -> (&mut Transaction<'a, S>, &mut OrderedMap<u64, StagedRun>, &mut OrderedMap<u64, usize>) {
        // Reap can also release a private extent, so filter just before
        // serialization after the last settling pass.
        self.data.retain(|addr, _| {
            preemption_point();
            self.txn.data_is_live(*addr)
        });
        self.written.retain(|addr, _| {
            preemption_point();
            self.txn.data_is_live(*addr)
        });
        (&mut self.txn, &mut self.data, &mut self.written)
    }
}
pub(super) const ORPHAN_OBJECT: u64 = 0xffff_ffff_ffff_ff00;
fn root_inode(generation: u64, at: Time) -> Inode {
    Inode {
        mode: 0o40755, nlink: 2, parent: 2, next_index: 2, created_generation: generation,
        atime: at, mtime: at, ctime: at, btime: at, ..Inode::default()
    }
}
fn valid_root_name(name: &[u8]) -> Result<(), Error> {
    if name.contains(&b',') { return Err(Error::EINVAL); }
    valid_name(name).map_err(|_| Error::EINVAL)
}
pub(super) fn apply_attrs(inode: &mut Inode, attrs: &SetAttr, at: Time) -> Result<(), Error> {
    valid_time(at)?;
    for stamp in [attrs.atime, attrs.mtime].into_iter().flatten() {
        valid_time(stamp)?;
    }
    if let Some(mode) = attrs.mode {
        inode.mode = (inode.mode & 0o170000) | (mode & 0o7777);
    }
    if let Some(uid) = attrs.uid {
        inode.uid = uid;
    }
    if let Some(gid) = attrs.gid {
        inode.gid = gid;
    }
    if let Some(stamp) = attrs.atime {
        inode.atime = stamp;
    }
    if let Some(stamp) = attrs.mtime {
        inode.mtime = stamp;
    }
    if attrs.mode.is_some() || attrs.uid.is_some() || attrs.gid.is_some()
        || attrs.atime.is_some() || attrs.mtime.is_some()
    {
        inode.ctime = at;
    }
    Ok(())
}

pub(super) fn created_inode(
    mut inode: Inode, kind: u8, dir: u64, target: Option<&[u8]>, at: Time, generation: u64,
) -> Inode {
    inode.nlink = if kind == 2 { 2 } else { 1 };
    inode.parent = if kind == 2 { dir } else { 0 };
    inode.next_index = if kind == 2 { 2 } else { 0 };
    inode.size = target.map_or(0, |t| t.len() as u64);
    inode.created_generation = generation;
    inode.atime = at;
    inode.mtime = at;
    inode.ctime = at;
    inode.btime = at;
    inode
}

pub(super) fn valid_name(name: &[u8]) -> Result<(), Error> {
    if name.is_empty() {
        return Err(Error::ENOENT);
    }
    if name.len() > 255 {
        return Err(Error::ENAMETOOLONG);
    }
    if name == b"." || name == b".." || name.contains(&0) || name.contains(&b'/') {
        return Err(Error::EINVAL);
    }
    Ok(())
}
pub(super) fn inode_kind(mode: u32) -> Result<u8, Error> {
    match mode & 0o170000 {
        0o100000 => Ok(1),
        0o040000 => Ok(2),
        0o020000 => Ok(3),
        0o060000 => Ok(4),
        0o010000 => Ok(5),
        0o140000 => Ok(6),
        0o120000 => Ok(7),
        _ => Err(Error::EIO),
    }
}
fn valid_time(at: Time) -> Result<(), Error> {
    if at.nanos >= 1_000_000_000 {
        Err(Error::EINVAL)
    } else {
        Ok(())
    }
}
/// Whether a root that the space tree at `space_root` names holds a TRIM
/// item (review C2). Each root costs one lookup of its orphan object's range.
pub(super) fn any_trim<S: NodeStore>(store: &S, space_root: BlockPtr) -> Result<bool, Error> {
    let roots = btree::range(store, space_root,
        key(0xffff_ffff_ffff_ff10, format::ROOT, 0), key(0xffff_ffff_ffff_ff10, format::ROOT, u64::MAX))?;
    for (_, bytes) in roots {
        preemption_point();
        let root = Root::decode(&bytes)?;
        if !btree::range_limit(store, root.root,
            key(ORPHAN_OBJECT, format::TRIM, 0), key(ORPHAN_OBJECT, format::TRIM, u64::MAX), 1)?.is_empty() {
            return Ok(true);
        }
    }
    Ok(false)
}
/// Index `root`'s TRIM items under namespace tag `tag` (DEV-97(3)).
fn read_trims<S: NodeStore>(store: &S, root: &Root, tag: u64, trims: &mut OrderedMap<u64, u64>) -> Result<(), Error> {
    for (record, bytes) in btree::range(store, root.root,
        key(ORPHAN_OBJECT, format::TRIM, 0), key(ORPHAN_OBJECT, format::TRIM, u64::MAX))?
    {
        preemption_point();
        let end = u64::from_le_bytes(<[u8; 8]>::try_from(bytes.as_slice()).map_err(|_| Error::EIO)?);
        if record.offset >= STAGING_TREE || end > MAX_FILE_SIZE { return Err(Error::EIO); }
        trims.put(record.offset | tag, end).map_err(|_| Error::ENOMEM)?;
    }
    Ok(())
}
pub(super) fn persisted_root<S: NodeStore>(store: &S, sb: &Superblock, id: u64) -> Result<Root, Error> {
    let bytes = btree::search(store, sb.space_root, key(0xffff_ffff_ffff_ff10, format::ROOT, id))?
        .ok_or(Error::EIO)?;
    Ok(Root::decode(&bytes)?)
}

pub fn key(object: u64, item_type: u8, offset: u64) -> Key {
    Key {
        object,
        item_type,
        offset,
    }
}
/// A cookie key has exactly one record, unlike a DIR_ENTRY collision bucket.
fn dir_index_record(bytes: &[u8]) -> Result<DirRecord, Error> {
    let record = DirRecord::decode(bytes)?;
    if record.encoded_len() != bytes.len() {
        return Err(Error::EIO);
    }
    Ok(record)
}
/// `dir_index_record`'s inode number, kind byte and name, the name lent from
/// `bytes`: the same checks without the name's copy.
fn dir_index_name(bytes: &[u8]) -> Result<(u64, u8, &[u8]), Error> {
    let name = DirRecord::decode_name(bytes)?;
    if 10 + name.len() != bytes.len() {
        return Err(Error::EIO);
    }
    let mut ino = [0; 8];
    ino.copy_from_slice(&bytes[..8]);
    Ok((u64::from_le_bytes(ino), bytes[8], name))
}

pub fn dir_records(mut bytes: &[u8]) -> Result<Vec<DirRecord>, Error> {
    let mut out = Vec::new();
    while !bytes.is_empty() {
        let r = DirRecord::decode(bytes)?;
        let len = 10 + r.name.len();
        out.try_reserve(1).map_err(|_| Error::ENOMEM)?;
        out.push(r);
        bytes = bytes.get(len..).ok_or(Error::EIO)?;
    }
    Ok(out)
}
/// One DIR_ENTRY bucket's value: `records`, then `added`, back to back.
fn dir_bytes(records: &[DirRecord], added: Option<&DirRecord>) -> Result<Vec<u8>, Error> {
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(records.iter().chain(added).map(DirRecord::encoded_len).sum())
        .map_err(|_| Error::ENOMEM)?;
    for record in records.iter().chain(added) {
        record.encode_into(&mut bytes);
    }
    Ok(bytes)
}
pub fn xattrs(mut bytes: &[u8]) -> Result<Vec<Xattr>, Error> {
    let mut out = Vec::new();
    while !bytes.is_empty() {
        let x = Xattr::decode(bytes)?;
        let len = 3 + x.name.len() + x.value.len();
        out.try_reserve(1).map_err(|_| Error::ENOMEM)?;
        out.push(x);
        bytes = bytes.get(len..).ok_or(Error::EIO)?;
    }
    Ok(out)
}
pub fn items(store: &impl NodeStore, root: BlockPtr) -> Result<Vec<(Key, Vec<u8>)>, Error> {
    Ok(btree::range(
        store,
        root,
        Key::default(),
        key(u64::MAX, u8::MAX, u64::MAX),
    )?)
}
