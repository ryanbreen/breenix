//! BreenFS v2 journal: entry framing, the record encoding helpers, the
//! mount's journal state and the recovery scan (docs/plans/breenfs-v2/
//! design.md sections 2, 3 and 6).
//!
//! The journal is a preallocated region named by the superblock (incompat
//! JOURNAL). An entry is one device write of whole blocks: a 72-byte header,
//! then the payload (records), padded to a block boundary. Entry `seq` applies on top of
//! checkpoint `base`; the superblock of `base` names the first sequence
//! number that applies to it. Recovery reads entries from the region's
//! start while each one has the right magic, uuid, base and sequence and a
//! valid CRC over the whole entry, and stops at the first that does not
//! (the prefix rule, design 2.2).
//!
//! The ordering rules this module encodes as types (design 3.5):
//! - `Flushed` is the only witness an fsync may return success on, and only
//!   `JournalState::complete_append` makes one, after the entry's write and
//!   the flush that follows it have completed.
//! - `Installed` is the only key to `JournalState::restart`, which reuses the
//!   region from its start; only the install of a durable checkpoint makes
//!   one, so no entry the durable checkpoint still needs is overwritten.
use super::crc32c;
use super::format::{BLOCK_SIZE, Inode, Time};
use alloc::vec::Vec;

pub const ENTRY_MAGIC: [u8; 8] = *b"BFSJENT1";
pub const HEADER_BYTES: usize = 72;
/// The region a mount with the journal feature allocates: 8 MiB.
pub const DEFAULT_REGION_BLOCKS: u64 = 2048;
/// File data one entry carries inline. An fsync whose unlogged dirty data is
/// larger takes a checkpoint instead (design 3.3).
pub const INLINE_DATA_MAX: usize = 256 * 1024;
/// A checkpoint is requested once the region's used and pending blocks
/// reach this share of it (design 6).
pub const CHECKPOINT_AT_PERMILLE: u64 = 500;

/// Why an fsync took a checkpoint instead of an entry, counted per reason
/// for the simulator (design 11).
pub mod fallback {
    use core::sync::atomic::{AtomicU64, Ordering};
    pub const NAMES: [&str; 12] = ["mapped-dirty", "failed", "frozen", "overlay", "tainted", "stale-base",
        "pending-times", "committer", "records-failed", "too-large", "region-full", "allocation"];
    pub static COUNTS: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];
    pub fn note(reason: usize) {
        COUNTS[reason].fetch_add(1, Ordering::Relaxed);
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
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Header {
    pub uuid: [u8; 16],
    pub base: u64,
    pub seq: u64,
    pub blocks: u32,
    pub payload: u32,
    pub records: u32,
    /// The ROOT the records apply to (the mounted root).
    pub root: u64,
}

impl Header {
    pub fn parse(block: &[u8]) -> Option<Self> {
        if block.len() < HEADER_BYTES || block[..8] != ENTRY_MAGIC || u32le(block, 12) != 1 {
            return None;
        }
        let mut uuid = [0; 16];
        uuid.copy_from_slice(&block[16..32]);
        let header = Self {
            uuid,
            base: u64le(block, 32),
            seq: u64le(block, 40),
            blocks: u32le(block, 48),
            payload: u32le(block, 52),
            records: u32le(block, 56),
            root: u64le(block, 64),
        };
        let fits = (header.payload as usize + HEADER_BYTES).div_ceil(BLOCK_SIZE) == header.blocks as usize;
        (header.blocks >= 1 && fits).then_some(header)
    }
}

/// Blocks an entry with `payload` bytes of records occupies.
pub fn entry_blocks(payload: usize) -> u64 {
    (payload + HEADER_BYTES).div_ceil(BLOCK_SIZE) as u64
}

/// Encode one entry: header, payload, padding to whole blocks, and the
/// CRC-32C of bytes 12.. of the whole entry at offset 8.
pub fn encode_entry(uuid: [u8; 16], base: u64, seq: u64, root: u64, records: u32, payload: &[u8]) -> Option<Vec<u8>> {
    let blocks = entry_blocks(payload.len());
    let len = blocks as usize * BLOCK_SIZE;
    let mut entry = Vec::new();
    entry.try_reserve_exact(len).ok()?;
    entry.resize(len, 0);
    entry[..8].copy_from_slice(&ENTRY_MAGIC);
    entry[12..16].copy_from_slice(&1u32.to_le_bytes());
    entry[16..32].copy_from_slice(&uuid);
    entry[32..40].copy_from_slice(&base.to_le_bytes());
    entry[40..48].copy_from_slice(&seq.to_le_bytes());
    entry[48..52].copy_from_slice(&(blocks as u32).to_le_bytes());
    entry[52..56].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    entry[56..60].copy_from_slice(&records.to_le_bytes());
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
    /// The region's end.
    Full,
    /// A block that is not an entry header for this base and sequence.
    Header,
    /// An entry whose CRC fails (torn or partly persisted).
    Checksum,
}

/// Read the entries that apply on top of checkpoint `base`, from the
/// region's start and `first_seq`, calling `apply` with each one's header
/// and payload in order. Returns why the scan stopped and the next sequence
/// number. `read(block, bytes)` reads whole region-relative blocks.
pub fn scan<E>(
    blocks: u64,
    uuid: [u8; 16],
    base: u64,
    first_seq: u64,
    mut read: impl FnMut(u64, &mut [u8]) -> Result<(), E>,
    mut apply: impl FnMut(&Header, &[u8]) -> Result<(), E>,
) -> Result<(ScanEnd, u64), E> {
    let mut at = 0u64;
    let mut seq = first_seq;
    let mut first = [0u8; BLOCK_SIZE];
    let mut entry = Vec::new();
    loop {
        if at >= blocks {
            return Ok((ScanEnd::Full, seq));
        }
        read(at, &mut first)?;
        let Some(header) = Header::parse(&first)
            .filter(|h| h.uuid == uuid && h.base == base && h.seq == seq && at + u64::from(h.blocks) <= blocks)
        else {
            return Ok((ScanEnd::Header, seq));
        };
        let len = header.blocks as usize * BLOCK_SIZE;
        if entry.try_reserve_exact(len.saturating_sub(entry.len())).is_err() {
            return Ok((ScanEnd::Header, seq));
        }
        entry.resize(len, 0);
        entry[..BLOCK_SIZE].copy_from_slice(&first);
        if header.blocks > 1 {
            read(at + 1, &mut entry[BLOCK_SIZE..])?;
        }
        if !entry_valid(&entry) {
            return Ok((ScanEnd::Checksum, seq));
        }
        apply(&header, &entry[HEADER_BYTES..HEADER_BYTES + header.payload as usize])?;
        at += u64::from(header.blocks);
        seq += 1;
    }
}

/// Witness that the records before `seq` are durable: the entry
/// holding it was written and a flush after it completed.
#[derive(Clone, Copy, Debug)]
pub struct Flushed {
    pub through: u64,
}

/// Witness that checkpoint `generation` is durable (its superblock and the
/// flush after it completed) and installed.
pub struct Installed {
    generation: u64,
}
impl Installed {
    /// Made only by a checkpoint's install, from the durable superblock.
    pub fn new(generation: u64) -> Self {
        Self { generation }
    }
}

/// The mount's journal: where the next entry goes and what it applies to.
#[derive(Debug)]
pub struct JournalState {
    pub start: u64,
    pub blocks: u64,
    /// The durable checkpoint entries apply on top of.
    pub base: u64,
    /// The next entry's sequence number.
    pub next_seq: u64,
    /// Region-relative block of the next entry.
    pub head: u64,
    /// A change the journal cannot express was made since `base`: fsync
    /// takes a checkpoint until the next install.
    pub tainted: bool,
    /// Counters (design 10): entries, bytes, data bytes, fallbacks.
    pub entries: u64,
    pub entry_bytes: u64,
    pub fallbacks: u64,
}

impl JournalState {
    pub fn new(start: u64, blocks: u64, base: u64, next_seq: u64) -> Self {
        Self { start, blocks, base, next_seq, head: 0, tainted: false, entries: 0, entry_bytes: 0, fallbacks: 0 }
    }
    /// Whether an entry of `blocks` blocks fits after the head.
    pub fn fits(&self, blocks: u64) -> bool {
        self.head + blocks <= self.blocks
    }
    /// Whether the region, with `pending` more bytes of records, has reached
    /// the checkpoint threshold.
    pub fn wants_checkpoint(&self, pending: usize) -> bool {
        (self.head + entry_blocks(pending)) * 1000 >= self.blocks * CHECKPOINT_AT_PERMILLE
    }
    /// The device block of the next entry.
    pub fn head_block(&self) -> u64 {
        self.start + self.head
    }
    /// Record a completed entry write and the flush after it.
    pub fn complete_append(&mut self, blocks: u64, bytes: usize) -> Flushed {
        self.head += blocks;
        self.next_seq += 1;
        self.entries += 1;
        self.entry_bytes += bytes as u64;
        Flushed { through: self.next_seq }
    }
    /// Reuse the region from its start for entries on top of the installed
    /// checkpoint. Entries left in the region name an older base and stop
    /// the scan.
    pub fn restart(&mut self, installed: Installed) {
        self.base = installed.generation;
        self.head = 0;
        self.tainted = false;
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
