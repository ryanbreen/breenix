//! BreenFS v2 journal: entry framing, the record encoding helpers, the
//! mount's journal state and the recovery scan (docs/plans/breenfs-v2/
//! design.md sections 2, 3 and 6).
//!
//! The journal is a preallocated region named by the superblock (incompat
//! JOURNAL), used as a ring (design 3.7). An entry is one device write of
//! whole blocks: a 72-byte header, then the payload (records), padded to a
//! block boundary; an entry does not wrap, so one that does not fit before the
//! region's end starts the next lap at block 0. Positions are virtual block
//! counts that only grow; a position's block is its remainder by the
//! region's length.
//!
//! Records are sequence-addressed (design 3.7): each namespace record has a
//! record number, an entry names its first record's, and a checkpoint's
//! superblock names the first record it does not contain together with the
//! position and entry number where the entries holding it start. Recovery
//! from any durable checkpoint reads entries from that position while each
//! one has the right magic, uuid and entry number, continues the record
//! numbers, and has a valid CRC over the whole entry, skips the records the
//! checkpoint contains, and stops at the first entry that fails (the prefix
//! rule, design 2.2). fsync therefore writes entries while a checkpoint is
//! in flight; the region is reused only behind the durable checkpoint's
//! position (`retire`, which only an install's witness opens).
//!
//! The ordering rules this module encodes as types (design 3.5):
//! - `Flushed` is the only witness an fsync may return success on. Its
//!   field is private: `JournalState::complete` makes one from a `Written`,
//!   which only `JournalState::write` makes after the entry's write and the
//!   flush after it returned, and `JournalState::flushed` when the records
//!   so far are already in flushed entries and no entry is in flight.
//! - One entry is in flight at a time (`reserve` refuses while one is), so
//!   each entry's flush follows the completion of the earlier entries'
//!   writes, and the entry is written without the mount lock (group commit,
//!   design 3.8).
//! - `commit::Installed` is the only key to `JournalState::retire`, which
//!   moves the ring's tail to the installed checkpoint's position. Only
//!   `Committer::install` makes one, so no entry the durable checkpoint still
//!   needs is overwritten.
use super::commit;
use super::crc32c;
use super::format::{BLOCK_SIZE, Inode, Time};
use crate::block::BlockDevice;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

pub const ENTRY_MAGIC: [u8; 8] = *b"BFSJENT1";
pub const HEADER_BYTES: usize = 72;
/// The region a mount with the journal feature allocates: 8 MiB.
pub const DEFAULT_REGION_BLOCKS: u64 = 2048;
/// File data one entry carries inline. An fsync whose unlogged dirty data is
/// larger takes a checkpoint instead (design 3.3).
pub const INLINE_DATA_MAX: usize = 256 * 1024;
/// File data one entry carries out of line, in its run area (M2 5a, design
/// 3.3), when it is more than `INLINE_DATA_MAX`. Larger fsyncs take a
/// checkpoint. A quarter of the default region; T1 keeps room for an entry
/// with a full run area (`CHECKPOINT_ROOM_BLOCKS`, design 6).
pub const OUT_OF_LINE_MAX: usize = 2 * 1024 * 1024;
/// A flush between an entry's run area and the entry itself: the published
/// fallback to the CRC-checked tail (design 3.4). Off: the extended crash
/// mode (DEV-298(3b)) finds no failure with one flush.
pub const DATA_FLUSH: bool = false;
/// T1 (design 6): a checkpoint is requested once the region's used and
/// pending blocks reach this share of it and leave fewer than
/// `CHECKPOINT_ROOM_BLOCKS` free, whichever comes later.
pub const CHECKPOINT_AT_PERMILLE: u64 = 500;
/// The room T1 keeps free in a region that has it (DEV-330(2)): one entry
/// with a full run area and a full inline payload, so the entries written
/// while the requested checkpoint runs still fit. On the default region T1
/// asks at 1,472 of 2,048 blocks rather than at half: at half, the records
/// of one 10,000-file create burst that another process's fsync carried
/// (1,105 to 1,214 blocks on the rig) asked for a checkpoint in the middle
/// of the burst, whose freeze ended the births its unlinks would cancel.
pub const CHECKPOINT_ROOM_BLOCKS: u64 = ((OUT_OF_LINE_MAX + INLINE_DATA_MAX) / BLOCK_SIZE) as u64;

/// Why an fsync took a checkpoint instead of an entry, counted per reason
/// for the simulator (design 11).
pub mod fallback {
    use core::sync::atomic::{AtomicU64, Ordering};
    pub const MAPPED_DIRTY: usize = 0;
    pub const FAILED: usize = 1;
    pub const FROZEN: usize = 2;
    pub const OVERLAY: usize = 3;
    pub const STALE_BASE: usize = 4;
    pub const PENDING_TIMES: usize = 5;
    pub const COMMITTER: usize = 6;
    pub const RECORDS_FAILED: usize = 7;
    pub const TOO_LARGE: usize = 8;
    pub const REGION_FULL: usize = 9;
    pub const ALLOCATION: usize = 10;
    /// A read-only mount of the device is live beside the writer: it reads
    /// checkpoints, so the fsync publishes one (DEV-356(4)(ii)).
    pub const READERS: usize = 11;
    pub const NAMES: [&str; 12] = ["mapped-dirty", "failed", "frozen", "overlay", "stale-base",
        "pending-times", "committer", "records-failed", "too-large", "region-full", "allocation", "readers"];
    pub static COUNTS: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];
    pub fn note(reason: usize) {
        COUNTS[reason].fetch_add(1, Ordering::Relaxed);
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        crate::profile::work_count(crate::profile::WORK_SF + crate::profile::SF_FB + reason);
    }
}

/// Entries written with a run area and their run blocks (M2 5a), and scans
/// that ended at a run area missing its data (`ScanEnd::Data`).
pub mod runs {
    use core::sync::atomic::{AtomicU64, Ordering};
    pub static ENTRIES: AtomicU64 = AtomicU64::new(0);
    pub static BLOCKS: AtomicU64 = AtomicU64::new(0);
    pub static DATA_ENDS: AtomicU64 = AtomicU64::new(0);
    pub fn note(counter: &AtomicU64, n: u64) {
        counter.fetch_add(n, Ordering::Relaxed);
    }
}

/// Record tags (design 2.3). Tag values are part of the on-disk format.
pub mod tag {
    pub const INODE: u8 = 1;
    pub const TOUCH: u8 = 2;
    pub const SNAPSHOT: u8 = 3;
    pub const CREATE_ROOT: u8 = 4;
    pub const RENAME_ROOT: u8 = 5;
    pub const DELETE_ROOT: u8 = 6;
    pub const SETATTR: u8 = 7;
    pub const CREATE: u8 = 8;
    pub const LINK: u8 = 9;
    pub const REMOVE: u8 = 10;
    pub const RENAME: u8 = 11;
    pub const TRIM: u8 = 12;
    pub const TRIM_STEP: u8 = 13;
    pub const XATTR: u8 = 14;
    /// File data: ino, byte offset, mtime, ctime, bytes (at most one block).
    pub const DATA: u8 = 15;
    /// File data in the entry's run area (M2 5a): ino, byte offset, mtime,
    /// ctime, length (u32), the block's index in the run area (u32) and the
    /// CRC-32C of that whole block (u32).
    pub const DATA_REF: u8 = 16;
    /// renameat2(2) RENAME_EXCHANGE: as RENAME, the two names swapping inodes.
    pub const EXCHANGE: u8 = 17;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Header {
    pub uuid: [u8; 16],
    /// The record number of the entry's first namespace record (design 3.7).
    pub first_record: u64,
    pub seq: u64,
    pub blocks: u32,
    pub payload: u32,
    /// Records in the payload: the namespace records first, then `data`
    /// DATA records.
    pub records: u32,
    pub data: u32,
    /// The ROOT the records apply to (the mounted root).
    pub root: u64,
}

/// Header versions: 1 is an entry alone; 2 (M2 5a, design 3.3) is an entry
/// followed by a run area of out-of-line data blocks. `blocks` then counts
/// both, and the entry's CRC covers only the entry's own blocks; each
/// DATA_REF record carries the CRC-32C of its block (design 3.4).
pub const VERSION_RUNS: u32 = 2;

impl Header {
    /// Blocks of the entry itself (header, payload, padding).
    pub fn entry_blocks(&self) -> u32 {
        entry_blocks(self.payload as usize) as u32
    }
    /// Blocks of the run area after the entry.
    pub fn run_blocks(&self) -> u32 {
        self.blocks - self.entry_blocks()
    }
    pub fn parse(block: &[u8]) -> Option<Self> {
        if block.len() < HEADER_BYTES || block[..8] != ENTRY_MAGIC {
            return None;
        }
        let version = u32le(block, 12);
        if version != 1 && version != VERSION_RUNS {
            return None;
        }
        let mut uuid = [0; 16];
        uuid.copy_from_slice(&block[16..32]);
        let header = Self {
            uuid,
            first_record: u64le(block, 32),
            seq: u64le(block, 40),
            blocks: u32le(block, 48),
            payload: u32le(block, 52),
            records: u32le(block, 56),
            data: u32le(block, 60),
            root: u64le(block, 64),
        };
        let own = (header.payload as usize + HEADER_BYTES).div_ceil(BLOCK_SIZE);
        // A version 1 entry is exactly its own blocks; a version 2 entry has
        // at least one run block after them.
        let fits = if version == 1 { own == header.blocks as usize } else { own < header.blocks as usize };
        (header.blocks >= 1 && fits && header.data <= header.records).then_some(header)
    }
    /// Namespace records in the entry: they carry record numbers.
    pub fn named(&self) -> u64 {
        u64::from(self.records - self.data)
    }
}

/// Blocks an entry with `payload` bytes of records occupies.
pub fn entry_blocks(payload: usize) -> u64 {
    (payload + HEADER_BYTES).div_ceil(BLOCK_SIZE) as u64
}

/// Encode one entry: header, payload, padding to whole blocks, and the
/// CRC-32C of bytes 12.. of the whole entry at offset 8. `records` counts
/// the payload's records, of which the last `data` are DATA records.
/// `run_blocks` is the run area that follows the entry (a version 2 header
/// when it holds blocks); the returned bytes are the entry's own blocks only.
pub fn encode_entry(uuid: [u8; 16], first_record: u64, seq: u64, root: u64, (records, data): (u32, u32),
    payload: &[u8], run_blocks: u64) -> Option<Vec<u8>> {
    let blocks = entry_blocks(payload.len());
    let len = blocks as usize * BLOCK_SIZE;
    let total = u32::try_from(blocks + run_blocks).ok()?;
    let version = if run_blocks == 0 { 1u32 } else { VERSION_RUNS };
    let mut entry = Vec::new();
    entry.try_reserve_exact(len).ok()?;
    entry.resize(len, 0);
    entry[..8].copy_from_slice(&ENTRY_MAGIC);
    entry[12..16].copy_from_slice(&version.to_le_bytes());
    entry[16..32].copy_from_slice(&uuid);
    entry[32..40].copy_from_slice(&first_record.to_le_bytes());
    entry[40..48].copy_from_slice(&seq.to_le_bytes());
    entry[48..52].copy_from_slice(&total.to_le_bytes());
    entry[52..56].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    entry[56..60].copy_from_slice(&records.to_le_bytes());
    entry[60..64].copy_from_slice(&data.to_le_bytes());
    entry[64..72].copy_from_slice(&root.to_le_bytes());
    entry[HEADER_BYTES..HEADER_BYTES + payload.len()].copy_from_slice(payload);
    let crc = crc32c::checksum(&entry[12..]);
    entry[8..12].copy_from_slice(&crc.to_le_bytes());
    Some(entry)
}

/// Whether a whole entry's CRC matches.
pub fn entry_valid(entry: &[u8]) -> bool {
    entry.len() >= HEADER_BYTES && crc32c::checksum(&entry[12..]) == u32le(entry, 8)
}

/// Why a recovery scan stopped. Each is a legal end of the prefix.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScanEnd {
    /// A whole region's length of entries was read.
    Full,
    /// A block that is not an entry header for this uuid, entry number and
    /// record number, at the position or at the next lap's start.
    Header,
    /// An entry whose CRC fails (torn or partly persisted).
    Checksum,
    /// A valid entry whose run area does not hold the data its DATA_REF
    /// records name (a data block's CRC fails, design 3.4).
    Data,
}

/// Where a scan starts or ended: the virtual position of the next entry,
/// its entry number and the next record number.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Cursor {
    pub head: u64,
    pub seq: u64,
    pub record: u64,
}

/// The virtual position where an entry of `blocks` blocks goes when the
/// next free position is `head`: there, or the next lap's start when it
/// would cross the region's end.
pub fn place(head: u64, blocks: u64, region: u64) -> u64 {
    let offset = head % region;
    if offset + blocks <= region { head } else { head + (region - offset) }
}

/// Read the entries a checkpoint needs from its cursor `from` (its
/// superblock's journal position, entry number and first record number not
/// in it), calling `apply` with each one's header, payload, the count of
/// its leading namespace records the checkpoint already contains, and the
/// region-relative block where its run area starts. `apply` returns false
/// when the run area does not hold the entry's data, which ends the prefix
/// before that entry (`ScanEnd::Data`). Returns why the scan stopped and the
/// cursor after the last entry applied.
/// `read(block, bytes)` reads whole region-relative blocks. A refused entry
/// buffer is `nomem()`, not an end of the prefix: the entries after it may
/// hold acknowledged fsyncs (review Minor 3 on #3594).
pub fn scan<E>(
    blocks: u64,
    uuid: [u8; 16],
    from: Cursor,
    nomem: impl Fn() -> E,
    mut read: impl FnMut(u64, &mut [u8]) -> Result<(), E>,
    mut apply: impl FnMut(&Header, &[u8], u64, u64) -> Result<bool, E>,
) -> Result<(ScanEnd, Cursor), E> {
    let mut at = from;
    // The first entry may start before `from.record` (it holds records the
    // checkpoint contains); each later one continues the record numbers.
    let mut first = true;
    // On the heap: mount recovery scans on the boot stack.
    let mut block = Vec::new();
    if block.try_reserve_exact(BLOCK_SIZE).is_err() {
        return Err(nomem());
    }
    block.resize(BLOCK_SIZE, 0u8);
    let mut entry = Vec::new();
    loop {
        if at.head - from.head >= blocks {
            return Ok((ScanEnd::Full, at));
        }
        let wanted = |h: &Header| {
            h.uuid == uuid && h.seq == at.seq && u64::from(h.blocks) <= blocks
                && if first { h.first_record <= at.record } else { h.first_record == at.record }
                && h.first_record + h.named() >= at.record
        };
        // The entry is at the position or, when it did not fit before the
        // region's end, at the next lap's start.
        let lap = at.head + (blocks - at.head % blocks);
        let mut found = None;
        for position in [Some(at.head), (at.head % blocks != 0).then_some(lap)].into_iter().flatten() {
            read(position % blocks, &mut block)?;
            if let Some(header) = Header::parse(&block).filter(|h| wanted(h)
                && place(at.head, u64::from(h.blocks), blocks) == position)
            {
                found = Some((position, header));
                break;
            }
        }
        let Some((position, header)) = found else {
            return Ok((ScanEnd::Header, at));
        };
        let own = header.entry_blocks();
        let len = own as usize * BLOCK_SIZE;
        if entry.try_reserve_exact(len.saturating_sub(entry.len())).is_err() {
            return Err(nomem());
        }
        entry.resize(len, 0);
        entry[..BLOCK_SIZE].copy_from_slice(&block);
        if own > 1 {
            read(position % blocks + 1, &mut entry[BLOCK_SIZE..])?;
        }
        if !entry_valid(&entry) {
            return Ok((ScanEnd::Checksum, at));
        }
        let contained = at.record - header.first_record;
        let runs = position % blocks + u64::from(own);
        if !apply(&header, &entry[HEADER_BYTES..HEADER_BYTES + header.payload as usize], contained, runs)? {
            runs::note(&runs::DATA_ENDS, 1);
            return Ok((ScanEnd::Data, at));
        }
        at = Cursor {
            head: position + u64::from(header.blocks),
            seq: at.seq + 1,
            record: header.first_record + header.named(),
        };
        first = false;
    }
}

/// Witness that the records before `through` are durable: each entry
/// holding them was written and a flush after it completed. Only
/// `JournalState::append`, after its write and flush return, and
/// `JournalState::flushed` make one; fsync acknowledges success with it.
#[derive(Debug)]
#[must_use = "an fsync acknowledges success with its Flushed witness"]
pub struct Flushed {
    through: u64,
}
impl Flushed {
    /// The first sequence number the witness does not cover.
    pub fn through(&self) -> u64 {
        self.through
    }
    /// fsync's success: consumes the witness.
    pub fn acknowledge(self) {}
}

/// The place reserved for one entry: its first device block, its sequence
/// number and its length. Only `JournalState::reserve_entry` makes one.
#[derive(Debug)]
#[must_use = "a reserved entry must be completed"]
pub struct Slot {
    at: u64,
    seq: u64,
    blocks: u64,
}
impl Slot {
    pub fn seq(&self) -> u64 {
        self.seq
    }
}

/// Witness that a slot's entry was written and a flush after it returned.
/// Only `JournalState::write` makes one.
#[derive(Debug)]
pub struct Written {
    seq: u64,
}

/// The mount's journal ring: where the next entry goes and how much of the
/// region the durable checkpoint still needs.
#[derive(Debug)]
pub struct JournalState {
    pub start: u64,
    pub blocks: u64,
    /// The next entry's sequence number.
    next_seq: u64,
    /// Virtual position of the next entry.
    head: u64,
    /// Virtual position of the first entry the durable checkpoint needs.
    tail: u64,
    /// An entry is reserved and its write or flush has not returned.
    writing: bool,
    /// The first sequence number not yet in a flushed entry.
    durable: u64,
    /// The frozen checkpoint's dirty pages are in an entry (design 3.7):
    /// cleared at each freeze, set by the first entry after it.
    pub frozen_logged: bool,
    /// Counters (design 10): entries, bytes, fallbacks.
    pub entries: u64,
    pub entry_bytes: u64,
    pub fallbacks: u64,
}

impl JournalState {
    /// A ring whose durable checkpoint's entries start at `head` with entry
    /// number `next_seq` (no entry after them yet: recovery replayed any).
    pub fn new(start: u64, blocks: u64, next_seq: u64, head: u64) -> Self {
        Self { start, blocks, next_seq, head, tail: head, writing: false, durable: next_seq, frozen_logged: true,
            entries: 0, entry_bytes: 0, fallbacks: 0 }
    }
    pub fn next_seq(&self) -> u64 {
        self.next_seq
    }
    /// The virtual position of the next entry.
    pub fn head(&self) -> u64 {
        self.head
    }
    /// Whether an entry of `blocks` blocks fits before the durable
    /// checkpoint's entries.
    pub fn fits(&self, blocks: u64) -> bool {
        blocks <= self.blocks && place(self.head, blocks, self.blocks) + blocks - self.tail <= self.blocks
    }
    /// Whether the ring, with `pending` more bytes of records, has reached
    /// the checkpoint threshold.
    pub fn wants_checkpoint(&self, pending: usize) -> bool {
        let used = self.head - self.tail + entry_blocks(pending);
        let half = self.blocks * CHECKPOINT_AT_PERMILLE / 1000;
        used >= half.max(self.blocks.saturating_sub(CHECKPOINT_ROOM_BLOCKS))
    }
    /// Whether the region holds entries that no installed checkpoint
    /// contains: their changes are durable, and a remount would replay them.
    pub fn holds_entries(&self) -> bool {
        self.head != self.tail
    }
    /// Whether an entry is in flight: an fsync with changes waits for it and
    /// then writes the next entry, which holds the changes made meanwhile.
    pub fn writing(&self) -> bool {
        self.writing
    }
    /// Reserve the place for an entry of `blocks` blocks, encoded for
    /// `next_seq`. Refused while another entry is in flight or when the
    /// entry does not fit. The caller then writes it without the mount lock
    /// (`write`) and ends it with `complete`.
    pub fn reserve_entry(&mut self, blocks: u64) -> Option<Slot> {
        if self.writing || !self.fits(blocks) {
            return None;
        }
        let at = place(self.head, blocks, self.blocks);
        let slot = Slot { at: self.start + at % self.blocks, seq: self.next_seq, blocks };
        self.head = at + blocks;
        self.next_seq += 1;
        self.writing = true;
        Some(slot)
    }
    /// Write a reserved slot's entry and flush. Runs without the mount
    /// lock; the witness exists only once the write and the flush after it
    /// returned.
    ///
    /// With a run area (M2 5a, design 3.3), the data blocks are written
    /// first, after the entry's place, and the entry only once their write
    /// completed, so a DATA_REF record reaches the device only after the
    /// data it names was written. One flush follows both (design 3.4: a
    /// record whose data did not persist fails its CRC and ends the prefix);
    /// `DATA_FLUSH` adds the published fallback's flush between them.
    ///
    /// `flushes` counts each device flush here that returned success: the
    /// mount's journal flush counter (DEV-363(3a)), which the buffer
    /// cache's counters cannot see.
    pub fn write(device: &dyn BlockDevice, slot: &Slot, entry: &[u8], runs: &[u8], flushes: &AtomicU64)
        -> Result<Written, commit::Error>
    {
        if entry.len() + runs.len() != slot.blocks as usize * BLOCK_SIZE || entry.len() % BLOCK_SIZE != 0 {
            return Err(commit::Error::EIO);
        }
        let flush = || {
            device.flush().map_err(commit::Error::BlockRead)?;
            flushes.fetch_add(1, Ordering::Relaxed);
            Ok::<(), commit::Error>(())
        };
        if !runs.is_empty() {
            runs::note(&runs::ENTRIES, 1);
            runs::note(&runs::BLOCKS, (runs.len() / BLOCK_SIZE) as u64);
            commit::write_run(device, slot.at + (entry.len() / BLOCK_SIZE) as u64, runs)?;
            if DATA_FLUSH {
                flush()?;
            }
        }
        commit::write_run(device, slot.at, entry)?;
        flush()?;
        Ok(Written { seq: slot.seq })
    }
    /// End a slot's write: the next entry may start. On success the records
    /// through the slot's entry are durable and the witness says so; a
    /// failure returns the error (the mount then fails, as the records the
    /// slot held are no longer pending).
    pub fn complete(&mut self, slot: Slot, written: Result<Written, commit::Error>) -> Result<Flushed, commit::Error> {
        self.writing = false;
        let written = written?;
        if written.seq != slot.seq {
            return Err(commit::Error::EIO);
        }
        self.durable = self.durable.max(slot.seq + 1);
        self.entries += 1;
        self.entry_bytes += slot.blocks * BLOCK_SIZE as u64;
        Ok(Flushed { through: self.durable })
    }
    /// The witness for an fsync with no new records to write, when no entry
    /// is in flight: `durable` advances only in `complete`, after the
    /// slot's write and flush returned, so the records before it are durable.
    pub fn flushed(&self) -> Flushed {
        debug_assert!(!self.writing);
        Flushed { through: self.durable }
    }
    /// Move the ring's tail to the installed checkpoint's position: the
    /// entries before it are no longer needed by any durable checkpoint.
    pub fn retire(&mut self, installed: commit::Installed) {
        self.tail = self.tail.max(installed.journal_head()).min(self.head);
    }
}

/// Appends record fields to a buffer with fallible growth.
pub struct Writer<'a> {
    pub out: &'a mut Vec<u8>,
    pub failed: bool,
}

impl<'a> Writer<'a> {
    pub fn new(out: &'a mut Vec<u8>) -> Self {
        Self { out, failed: false }
    }
    pub fn bytes(&mut self, bytes: &[u8]) {
        if self.failed || self.out.try_reserve(bytes.len()).is_err() {
            self.failed = true;
            return;
        }
        self.out.extend_from_slice(bytes);
    }
    pub fn u8(&mut self, v: u8) {
        self.bytes(&[v]);
    }
    pub fn u32(&mut self, v: u32) {
        self.bytes(&v.to_le_bytes());
    }
    pub fn u64(&mut self, v: u64) {
        self.bytes(&v.to_le_bytes());
    }
    pub fn time(&mut self, t: Time) {
        self.bytes(&t.seconds.to_le_bytes());
        self.u32(t.nanos);
    }
    pub fn inode(&mut self, inode: &Inode) {
        self.bytes(&inode.encode());
    }
    /// A length-prefixed byte string.
    pub fn blob(&mut self, bytes: &[u8]) {
        self.u32(bytes.len() as u32);
        self.bytes(bytes);
    }
    pub fn opt_blob(&mut self, bytes: Option<&[u8]>) {
        match bytes {
            Some(bytes) => {
                self.u8(1);
                self.blob(bytes);
            }
            None => self.u8(0),
        }
    }
    /// Start a record: tag and a length placeholder; `end` fills it in.
    pub fn begin(&mut self, tag: u8) -> usize {
        self.u8(tag);
        let at = self.out.len();
        self.u32(0);
        at
    }
    pub fn end(&mut self, at: usize) {
        if self.failed {
            return;
        }
        let len = (self.out.len() - at - 4) as u32;
        self.out[at..at + 4].copy_from_slice(&len.to_le_bytes());
    }
}

/// Reads record fields; a getter past the end fails (an `Option` miss).
pub struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }
    pub fn done(&self) -> bool {
        self.at == self.bytes.len()
    }
    pub fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(n).filter(|&end| end <= self.bytes.len())?;
        let out = &self.bytes[self.at..end];
        self.at = end;
        Some(out)
    }
    pub fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }
    pub fn u32(&mut self) -> Option<u32> {
        self.take(4).map(|b| u32le(b, 0))
    }
    pub fn u64(&mut self) -> Option<u64> {
        self.take(8).map(|b| u64le(b, 0))
    }
    pub fn time(&mut self) -> Option<Time> {
        let seconds = i64::from_le_bytes(self.take(8)?.try_into().ok()?);
        Some(Time { seconds, nanos: self.u32()? })
    }
    pub fn inode(&mut self) -> Option<Inode> {
        Inode::decode(self.take(128)?).ok()
    }
    pub fn blob(&mut self) -> Option<&'a [u8]> {
        let len = self.u32()? as usize;
        self.take(len)
    }
    pub fn opt_blob(&mut self) -> Option<Option<&'a [u8]>> {
        match self.u8()? {
            0 => Some(None),
            1 => self.blob().map(Some),
            _ => None,
        }
    }
    /// The next record: its tag and body.
    pub fn record(&mut self) -> Option<(u8, Reader<'a>)> {
        let tag = self.u8()?;
        let body = self.blob()?;
        Some((tag, Reader::new(body)))
    }
}

fn u32le(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn u64le(b: &[u8], at: usize) -> u64 {
    let mut v = [0; 8];
    v.copy_from_slice(&b[at..at + 8]);
    u64::from_le_bytes(v)
}
