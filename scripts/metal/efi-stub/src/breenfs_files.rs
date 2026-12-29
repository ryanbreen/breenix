//! Bounded, read-only access to the default system tree, from the BreenFS
//! on-disk format (docs/fs/breenfs-format.md). `node` checks a tree node
//! against its parent pointer and CRC before use. Files used by the manager
//! must be dense and root-controlled.
//!
//! BreenFS v2 (incompat JOURNAL, docs/plans/breenfs-v2/design.md sections 2
//! and 3.1): an fsync can be durable only as a journal entry written after
//! the newest checkpoint, so a reader of the checkpoint alone can miss an
//! acknowledged fsync. `open` reads the journal region into memory the
//! caller provides and finds its committed prefix by the kernel's own rules
//! (kernel/src/fs/breenfs/journal.rs `scan`, journal_apply.rs `runs_present`,
//! `apply_payload` and `replay_view`). Each query then answers for the
//! checkpoint with that prefix's records applied in order, as the kernel's
//! read-only mount replays them: names, the inode fields the manager checks
//! and file bytes. `open` checks each prefix entry's structure only: a record
//! that does not parse, names a tagged tree or carries a DATA_REF longer than
//! a block, a record count or contained-record count that does not match its
//! header, or a first ROOT the checkpoint lacks makes it return a named error
//! rather than skip the entry. It does not apply the records, so an entry the
//! kernel's replay refuses only while applying it is not refused by `open`.

// The kernel's CRC source, of which the stub uses the single-buffer checksum;
// the kernel's multi-block loop and its preemption point go unused here.
#[allow(dead_code)]
#[path = "breenfs_crc32c.rs"]
mod crc32c;
#[allow(dead_code)]
#[path = "breenfs_preempt.rs"]
mod preempt;
#[path = "breenfs_siphash.rs"]
mod siphash;

pub const BLOCK: usize = 4096;
pub const NODE: usize = 4 * BLOCK;
type Ptr = [u8; 24];
type Key = (u64, u8, u64);
const ROOT_OBJECT: u64 = 0xffff_ffff_ffff_ff10;
const ROOT_ITEM: u8 = 0x90;
const REF_ITEM: u8 = 0x80;
const INCOMPAT_BASE: u64 = 1;
const INCOMPAT_JOURNAL: u64 = 2;
// Format section 2.1: INODE bytes 112..116 hold the inode flags
// (`fs::attrs::inode_flags` in the kernel); the reader ignores them.
const INCOMPAT_INODE_FLAGS: u64 = 4;
const INODE_FLAGS_KNOWN: u32 = 0x10 | 0x20 | 0x40 | 8 | 0x1_0000;
// Format section 2.1: INODE bytes 116..120 mark the POSIX ACLs the inode
// has (ACCESS 1, DEFAULT 2), kept as attributes; the reader ignores them.
const INCOMPAT_POSIX_ACL: u64 = 8;
const INODE_ACL_KNOWN: u32 = 1 | 2;
// Format section 2.5 step 4 and design 2.1: the region and its SPACE REF.
const JOURNAL_MAX_BLOCKS: u64 = 65_536;
const JOURNAL_REF_KIND: u8 = 4;
// Design 2.2: the entry header.
const ENTRY_MAGIC: &[u8; 8] = b"BFSJENT1";
const HEADER: usize = 72;
const VERSION_RUNS: u32 = 2;
// The namespace tags of the kernel's in-memory views (ops.rs TREE_TAGS). A
// replay view of one ROOT has no tagged tree, so a record naming one fails
// the kernel's replay.
const TREE_TAGS: u64 = 3 << 62;
// One query visits at most this many records, and nests at most this many
// name lookups (a chain of renames), before it refuses with `JournalBound`.
const WORK_LIMIT: u64 = 1 << 26;
const DEPTH_LIMIT: u32 = 64;

/// Record tags (design 2.3; journal.rs `tag`).
mod tag {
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
    pub const DATA: u8 = 15;
    pub const DATA_REF: u8 = 16;
    pub const EXCHANGE: u8 = 17;
}

/// Why the reader refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    /// A device read failed.
    Read,
    /// No usable superblock, or superblocks that disagree.
    Superblock,
    /// The newest superblock sets an incompat bit this reader does not know.
    Incompat,
    /// A tree node or item failed its checks.
    Corrupt,
    /// The name does not exist.
    NotFound,
    /// The file or a directory above it is not root-controlled and dense.
    Unsafe,
    /// The output buffer does not reach the file's last block.
    Buffer,
    /// The journal's region or its SPACE reference is invalid.
    JournalRegion,
    /// The journal region needs this many bytes of memory.
    JournalMemory(usize),
    /// An entry of the committed prefix does not decode, or would fail the
    /// kernel's replay.
    JournalMalformed,
    /// A query needed more replay work than the reader allows.
    JournalBound,
}

impl Error {
    pub fn name(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Superblock => "superblock",
            Self::Incompat => "unknown-incompat",
            Self::Corrupt => "corrupt",
            Self::NotFound => "not-found",
            Self::Unsafe => "unsafe",
            Self::Buffer => "buffer",
            Self::JournalRegion => "journal-region",
            Self::JournalMemory(_) => "journal-memory",
            Self::JournalMalformed => "journal-malformed",
            Self::JournalBound => "journal-bound",
        }
    }
}

fn short(bytes: &[u8]) -> usize { u16::from_le_bytes(bytes.try_into().unwrap()) as usize }
fn word(bytes: &[u8]) -> u32 { u32::from_le_bytes(bytes.try_into().unwrap()) }
fn wide(bytes: &[u8]) -> u64 { u64::from_le_bytes(bytes.try_into().unwrap()) }
fn key(bytes: &[u8]) -> Key { (wide(&bytes[..8]), bytes[8], wide(&bytes[9..17])) }
fn crc(bytes: &[u8]) -> bool { word(&bytes[8..12]) == crc32c::checksum(&bytes[12..]) }

fn tick(work: &mut u64) -> Result<(), Error> {
    *work += 1;
    if *work > WORK_LIMIT { Err(Error::JournalBound) } else { Ok(()) }
}

/// The inode fields the reader checks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Attrs {
    mode: u32,
    nlink: u32,
    uid: u32,
    size: u64,
}

impl Attrs {
    /// A stored inode, with format.rs `Inode::decode`'s checks.
    fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != 128 || bytes[120..] != [0; 8] || word(&bytes[112..116]) & !INODE_FLAGS_KNOWN != 0
            || word(&bytes[116..120]) & !INODE_ACL_KNOWN != 0
            || [64, 76, 88, 100].iter().any(|&at| word(&bytes[at + 8..at + 12]) >= 1_000_000_000)
        {
            return None;
        }
        Some(Self { mode: word(&bytes[..4]), nlink: word(&bytes[4..8]), uid: word(&bytes[8..12]),
            size: wide(&bytes[16..24]) })
    }
    fn directory(&self) -> bool {
        self.mode & 0o170000 == 0o040000
    }
}

/// One record (journal_apply.rs `Record`), with the fields the reader uses.
#[derive(Clone, Copy)]
enum Record<'j> {
    Inode { ino: u64, before: Attrs, after: Attrs },
    Snapshot { name: &'j [u8], read_only: bool },
    CreateRoot { name: &'j [u8] },
    RenameRoot { from: &'j [u8], to: &'j [u8] },
    DeleteRoot { name: &'j [u8] },
    Setattr { ino: u64, mode: Option<u32>, uid: Option<u32> },
    Create { dir: u64, name: &'j [u8], attrs: Attrs, target: Option<&'j [u8]>, ino: u64 },
    Link { ino: u64, dir: u64, name: &'j [u8] },
    Remove { dir: u64, name: &'j [u8], directory: bool },
    Rename { from_dir: u64, from: &'j [u8], to_dir: u64, to: &'j [u8] },
    /// renameat2(2) RENAME_EXCHANGE: each name takes the other's inode.
    Exchange { from_dir: u64, from: &'j [u8], to_dir: u64, to: &'j [u8] },
    Trim { ino: u64, size: u64 },
    /// TOUCH, TRIM_STEP and XATTR: no field the reader checks.
    Other { ino: u64 },
    Data { ino: u64, offset: u64, bytes: &'j [u8] },
    DataRef { ino: u64, offset: u64, len: u32, block: u32, crc: u32 },
}

/// Little-endian fields, as journal.rs `Reader`; a field past the end misses.
struct Fields<'j> {
    bytes: &'j [u8],
    at: usize,
}

impl<'j> Fields<'j> {
    fn done(&self) -> bool { self.at == self.bytes.len() }
    fn take(&mut self, n: usize) -> Option<&'j [u8]> {
        let end = self.at.checked_add(n).filter(|&end| end <= self.bytes.len())?;
        let out = &self.bytes[self.at..end];
        self.at = end;
        Some(out)
    }
    fn u8(&mut self) -> Option<u8> { self.take(1).map(|b| b[0]) }
    fn u32(&mut self) -> Option<u32> { self.take(4).map(word) }
    fn u64(&mut self) -> Option<u64> { self.take(8).map(wide) }
    fn time(&mut self) -> Option<()> { self.take(12).map(drop) }
    fn blob(&mut self) -> Option<&'j [u8]> {
        let len = self.u32()? as usize;
        self.take(len)
    }
    fn flag(&mut self) -> Option<bool> {
        match self.u8()? { 0 => Some(false), 1 => Some(true), _ => None }
    }
    fn opt_u32(&mut self) -> Option<Option<u32>> {
        if self.flag()? { self.u32().map(Some) } else { Some(None) }
    }
    fn opt_time(&mut self) -> Option<()> {
        if self.flag()? { self.time() } else { Some(()) }
    }
    fn opt_blob(&mut self) -> Option<Option<&'j [u8]>> {
        if self.flag()? { self.blob().map(Some) } else { Some(None) }
    }
    fn inode(&mut self) -> Option<Attrs> { Attrs::decode(self.take(128)?) }

    /// The next record: tag, length and body, decoded as `Record::decode`.
    fn record(&mut self) -> Option<Record<'j>> {
        let record = self.u8()?;
        let mut r = Fields { bytes: self.blob()?, at: 0 };
        let decoded = match record {
            tag::INODE => Record::Inode { ino: r.u64()?, before: r.inode()?, after: r.inode()? },
            tag::TOUCH => {
                let ino = r.u64()?;
                r.time()?;
                r.time()?;
                r.time()?;
                Record::Other { ino }
            }
            tag::SNAPSHOT => {
                let name = r.blob()?;
                let read_only = r.u8()? != 0;
                r.u64()?;
                Record::Snapshot { name, read_only }
            }
            tag::CREATE_ROOT => {
                let name = r.blob()?;
                r.time()?;
                r.u64()?;
                Record::CreateRoot { name }
            }
            tag::RENAME_ROOT => Record::RenameRoot { from: r.blob()?, to: r.blob()? },
            tag::DELETE_ROOT => Record::DeleteRoot { name: r.blob()? },
            tag::SETATTR => {
                let ino = r.u64()?;
                let mode = r.opt_u32()?;
                let uid = r.opt_u32()?;
                r.opt_u32()?;
                r.opt_time()?;
                r.opt_time()?;
                r.time()?;
                Record::Setattr { ino, mode, uid }
            }
            tag::CREATE => {
                let dir = r.u64()?;
                let name = r.blob()?;
                let attrs = r.inode()?;
                let target = r.opt_blob()?;
                r.time()?;
                Record::Create { dir, name, attrs, target, ino: r.u64()? }
            }
            tag::LINK => {
                let record = Record::Link { ino: r.u64()?, dir: r.u64()?, name: r.blob()? };
                r.time()?;
                record
            }
            tag::REMOVE => {
                let record = Record::Remove { dir: r.u64()?, name: r.blob()?, directory: r.u8()? != 0 };
                r.time()?;
                record
            }
            tag::RENAME => {
                let record = Record::Rename { from_dir: r.u64()?, from: r.blob()?, to_dir: r.u64()?, to: r.blob()? };
                r.time()?;
                record
            }
            tag::EXCHANGE => {
                let record = Record::Exchange { from_dir: r.u64()?, from: r.blob()?, to_dir: r.u64()?, to: r.blob()? };
                r.time()?;
                record
            }
            tag::TRIM => Record::Trim { ino: r.u64()?, size: r.u64()? },
            tag::TRIM_STEP => Record::Other { ino: r.u64()? },
            tag::XATTR => {
                let ino = r.u64()?;
                r.blob()?;
                r.opt_blob()?;
                r.time()?;
                Record::Other { ino }
            }
            tag::DATA => {
                let (ino, offset) = (r.u64()?, r.u64()?);
                r.time()?;
                r.time()?;
                Record::Data { ino, offset, bytes: r.blob()? }
            }
            tag::DATA_REF => {
                let (ino, offset) = (r.u64()?, r.u64()?);
                r.time()?;
                r.time()?;
                Record::DataRef { ino, offset, len: r.u32()?, block: r.u32()?, crc: r.u32()? }
            }
            _ => return None,
        };
        r.done().then_some(decoded)
    }
}

impl Record<'_> {
    fn is_data(&self) -> bool {
        matches!(self, Self::Data { .. } | Self::DataRef { .. })
    }
    /// The inode numbers a record names; the kernel's view of one ROOT has
    /// no namespace tag, so a tagged number fails its replay.
    fn tagged(&self) -> bool {
        let inos: [u64; 2] = match *self {
            Self::Inode { ino, .. } | Self::Setattr { ino, .. } | Self::Trim { ino, .. } | Self::Other { ino }
            | Self::Data { ino, .. } | Self::DataRef { ino, .. } => [ino, 0],
            Self::Create { dir, ino, .. } | Self::Link { ino, dir, .. } => [dir, ino],
            Self::Remove { dir, .. } => [dir, 0],
            Self::Rename { from_dir, to_dir, .. } | Self::Exchange { from_dir, to_dir, .. } => [from_dir, to_dir],
            Self::Snapshot { .. } | Self::CreateRoot { .. } | Self::RenameRoot { .. } | Self::DeleteRoot { .. } => [0, 0],
        };
        inos.iter().any(|ino| ino & TREE_TAGS != 0)
    }
}

/// An entry header (journal.rs `Header::parse`).
struct Header {
    uuid: [u8; 16],
    first_record: u64,
    seq: u64,
    blocks: u32,
    payload: u32,
    records: u32,
    data: u32,
    root: u64,
}

impl Header {
    fn parse(block: &[u8]) -> Option<Self> {
        if block[..8] != *ENTRY_MAGIC {
            return None;
        }
        let version = word(&block[12..16]);
        if version != 1 && version != VERSION_RUNS {
            return None;
        }
        let header = Self {
            uuid: block[16..32].try_into().unwrap(),
            first_record: wide(&block[32..40]),
            seq: wide(&block[40..48]),
            blocks: word(&block[48..52]),
            payload: word(&block[52..56]),
            records: word(&block[56..60]),
            data: word(&block[60..64]),
            root: wide(&block[64..72]),
        };
        let own = header.own();
        let fits = if version == 1 { own == header.blocks as usize } else { own < header.blocks as usize };
        (header.blocks >= 1 && fits && header.data <= header.records).then_some(header)
    }
    /// Blocks of the entry itself; the rest of `blocks` is its run area.
    fn own(&self) -> usize {
        (self.payload as usize + HEADER).div_ceil(BLOCK)
    }
    fn named(&self) -> u64 {
        u64::from(self.records - self.data)
    }
}

/// Where a checkpoint's entries start (design 3.7).
#[derive(Clone, Copy)]
struct Cursor {
    head: u64,
    seq: u64,
    record: u64,
}

/// The journal region in memory and its committed prefix.
#[derive(Clone, Copy)]
struct Journal<'j> {
    region: &'j [u8],
    blocks: u64,
    uuid: [u8; 16],
    from: Cursor,
    /// Entries in the committed prefix.
    entries: u64,
    /// The ROOT the prefix's records apply to: its first entry's.
    root: u64,
}

impl<'j> Journal<'j> {
    fn block(&self, position: u64) -> &'j [u8] {
        let at = (position % self.blocks) as usize * BLOCK;
        &self.region[at..at + BLOCK]
    }

    /// journal.rs `scan`: the entries from the checkpoint's cursor while each
    /// one has the magic, uuid, entry number, record numbering and CRC, at
    /// most one region's length and at most `limit` entries. `entry` gets
    /// each one's header, payload, the leading namespace records the
    /// checkpoint contains and the region block where its run area starts;
    /// false ends the prefix before that entry. Returns the entries passed.
    fn scan(&self, limit: u64,
        mut entry: impl FnMut(&Header, &'j [u8], u64, u64) -> Result<bool, Error>) -> Result<u64, Error>
    {
        let blocks = self.blocks;
        let mut at = self.from;
        let mut first = true;
        let mut count = 0;
        while count < limit && at.head - self.from.head < blocks {
            let wanted = |h: &Header| {
                h.uuid == self.uuid && h.seq == at.seq && u64::from(h.blocks) <= blocks
                    && if first { h.first_record <= at.record } else { h.first_record == at.record }
                    && h.first_record.checked_add(h.named()).is_some_and(|end| end >= at.record)
            };
            let place = |blocks_needed: u64| {
                let offset = at.head % blocks;
                if offset + blocks_needed <= blocks { at.head } else { at.head + (blocks - offset) }
            };
            let lap = at.head + (blocks - at.head % blocks);
            let found = [Some(at.head), (at.head % blocks != 0).then_some(lap)].into_iter().flatten()
                .find_map(|position| Header::parse(self.block(position))
                    .filter(|h| wanted(h) && place(u64::from(h.blocks)) == position)
                    .map(|h| (position, h)));
            let Some((position, header)) = found else { break };
            let start = (position % blocks) as usize * BLOCK;
            let own = &self.region[start..start + header.own() * BLOCK];
            if !crc(own) {
                break;
            }
            let payload = &own[HEADER..HEADER + header.payload as usize];
            let contained = at.record - header.first_record;
            if !entry(&header, payload, contained, position % blocks + header.own() as u64)? {
                break;
            }
            count += 1;
            at = Cursor { head: position + u64::from(header.blocks), seq: at.seq + 1,
                record: header.first_record + header.named() };
            first = false;
        }
        Ok(count)
    }

    /// journal_apply.rs `runs_present`: whether each DATA_REF record finds
    /// its run block with the CRC it recorded.
    fn runs_present(&self, header: &Header, payload: &[u8], runs: u64) -> Result<bool, Error> {
        let run_blocks = u64::from(header.blocks) - header.own() as u64;
        let mut fields = Fields { bytes: payload, at: 0 };
        while !fields.done() {
            if let Record::DataRef { block, crc, .. } = fields.record().ok_or(Error::JournalMalformed)? {
                // The kernel reads a version 1 entry's DATA_REF block past the
                // entry without a CRC; such an entry is refused here.
                if run_blocks == 0 {
                    return Err(Error::JournalMalformed);
                }
                if u64::from(block) >= run_blocks
                    || crc32c::checksum(self.block(runs + u64::from(block))) != crc
                {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    /// Find the committed prefix and check each of its entries as
    /// `replay_view` and `apply_payload` do before applying it.
    fn validate(&mut self) -> Result<(), Error> {
        let mut root = None;
        let journal = *self;
        self.entries = journal.scan(u64::MAX, |header, payload, contained, runs| {
            if !journal.runs_present(header, payload, runs)? {
                return Ok(false);
            }
            root.get_or_insert(header.root);
            let mut fields = Fields { bytes: payload, at: 0 };
            let (mut count, mut skipped) = (0u64, 0u64);
            while !fields.done() {
                let record = fields.record().ok_or(Error::JournalMalformed)?;
                count += 1;
                if !record.is_data() && skipped < contained {
                    skipped += 1;
                    continue;
                }
                if record.tagged() || matches!(record, Record::DataRef { len, .. } if len as usize > BLOCK) {
                    return Err(Error::JournalMalformed);
                }
            }
            if count != u64::from(header.records) || skipped != contained {
                return Err(Error::JournalMalformed);
            }
            Ok(true)
        })?;
        self.root = root.unwrap_or(1);
        Ok(())
    }

    /// The prefix's applied records with ordinals below `upto`, in order: a
    /// checkpoint's contained namespace records are left out, and a
    /// DATA_REF reads as DATA with its run block's bytes.
    fn each(&self, upto: u64, mut f: impl FnMut(u64, Record<'j>) -> Result<(), Error>) -> Result<(), Error> {
        let mut ordinal = 0;
        self.scan(self.entries, |_, payload, contained, runs| {
            let mut fields = Fields { bytes: payload, at: 0 };
            let mut skipped = 0;
            while !fields.done() {
                if ordinal >= upto {
                    return Ok(false);
                }
                let record = fields.record().ok_or(Error::JournalMalformed)?;
                if !record.is_data() && skipped < contained {
                    skipped += 1;
                    continue;
                }
                let record = match record {
                    Record::DataRef { ino, offset, len, block, .. } => Record::Data { ino, offset,
                        bytes: self.block(runs + u64::from(block)).get(..len as usize).ok_or(Error::JournalMalformed)? },
                    record => record,
                };
                f(ordinal, record)?;
                ordinal += 1;
            }
            Ok(true)
        })?;
        Ok(())
    }
}

/// A record's effect on one name: bound to an inode, removed, or the
/// target of a rename whose source decides it.
#[derive(Clone, Copy)]
enum Event<'j> {
    Bound(u64),
    Absent,
    Renamed { from_dir: u64, from: &'j [u8], to_dir: u64, to: &'j [u8] },
    /// An exchange: the name holds what `other` held just before it.
    Exchanged { other_dir: u64, other: &'j [u8] },
}

pub struct Reader<'a, Read> {
    total: u64,
    uuid: [u8; 16],
    generation: u64,
    space: Ptr,
    hash_key: [u8; 16],
    scratch: &'a mut [u8; NODE],
    read: Read,
    journal: Option<Journal<'a>>,
    work: u64,
}

pub struct File {
    tree: Ptr,
    inode: u64,
    pub size: usize,
    /// The file's size in the checkpoint, when it is there.
    base: Option<u64>,
}

impl<'a, Read: FnMut(u64, &mut [u8]) -> Result<(), ()>> Reader<'a, Read> {
    /// The bytes of memory `open` needs for the journal region: 0 without a
    /// journal.
    pub fn journal_bytes(total: u64, scratch: &mut [u8; NODE], read: Read) -> Result<usize, Error> {
        match Reader::open(total, scratch, &mut [], read) {
            Ok(_) => Ok(0),
            Err(Error::JournalMemory(bytes)) => Ok(bytes),
            Err(error) => Err(error),
        }
    }

    /// Open the newest checkpoint and, with incompat JOURNAL, read its
    /// region into `memory` (`journal_bytes` long) and check its prefix.
    pub fn open(total: u64, scratch: &'a mut [u8; NODE], memory: &'a mut [u8], mut read: Read) -> Result<Self, Error> {
        if total < 28 { return Err(Error::Superblock); }
        let mut latest = None;
        for (ring, first) in [16, total - 4].into_iter().enumerate() {
            for slot in 0..4 {
                let sb = &mut scratch[..BLOCK];
                if read(first + slot, sb).is_err() { continue; }
                let generation = wide(&sb[32..40]);
                if &sb[..8] != b"BREENFSS" || !crc(sb) || word(&sb[12..16]) != 1
                    || generation == 0 || sb[40] as usize != ring || u64::from(sb[41]) != slot
                    || generation % 4 != slot || word(&sb[44..48]) != BLOCK as u32
                    || word(&sb[48..52]) != NODE as u32 || wide(&sb[56..64]) != total
                { continue; }
                // A valid newer slot with unknown incompatibility must not be
                // bypassed in favor of a potentially retired older tree.
                let found: (u64, [u8; 16], Ptr, [u8; 16], u64, [u8; 40]) = (generation,
                    sb[16..32].try_into().unwrap(), sb[88..112].try_into().unwrap(),
                    sb[136..152].try_into().unwrap(), wide(&sb[80..88]), sb[296..336].try_into().unwrap());
                if let Some(previous) = latest {
                    let (old_generation, old_uuid, _, _, _, _) = previous;
                    if old_uuid != found.1 || (old_generation == generation && previous != found) {
                        return Err(Error::Superblock);
                    }
                    if old_generation >= generation { continue; }
                }
                latest = Some(found);
            }
        }
        let (generation, uuid, space, hash_key, features, fields) = latest.ok_or(Error::Superblock)?;
        let known = INCOMPAT_BASE | INCOMPAT_JOURNAL | INCOMPAT_INODE_FLAGS | INCOMPAT_POSIX_ACL;
        if features & INCOMPAT_BASE == 0 || features & !known != 0 {
            return Err(Error::Incompat);
        }
        let mut reader = Self { total, uuid, generation, space, hash_key, scratch, read, journal: None, work: 0 };
        if features & INCOMPAT_JOURNAL != 0 {
            reader.load_journal(&fields, memory)?;
        }
        Ok(reader)
    }

    fn load_journal(&mut self, fields: &[u8; 40], memory: &'a mut [u8]) -> Result<(), Error> {
        let (start, blocks) = (wide(&fields[..8]), wide(&fields[8..16]));
        let from = Cursor { seq: wide(&fields[16..24]), head: wide(&fields[24..32]), record: wide(&fields[32..40]) };
        if !(1..=JOURNAL_MAX_BLOCKS).contains(&blocks) || start < 20
            || start.checked_add(blocks).is_none_or(|end| end > self.total.saturating_sub(4))
        {
            return Err(Error::JournalRegion);
        }
        let target = (start, REF_ITEM, blocks);
        let generation = self.generation;
        let Some((found, reference)) = self.find(self.space, 2, target, false)? else {
            return Err(Error::JournalRegion);
        };
        if found != target || reference.len() != 16 || word(&reference[..4]) != 1
            || reference[4..8] != [JOURNAL_REF_KIND, 0, 0, 0]
            || !(1..=generation).contains(&wide(&reference[8..16]))
        {
            return Err(Error::JournalRegion);
        }
        let bytes = blocks as usize * BLOCK;
        if memory.len() < bytes {
            return Err(Error::JournalMemory(bytes));
        }
        let region = &mut memory[..bytes];
        (self.read)(start, region).map_err(|_| Error::Read)?;
        let mut journal = Journal { region, blocks, uuid: self.uuid, from, entries: 0, root: 1 };
        journal.validate()?;
        // replay_view opens its view of the first entry's ROOT, which must exist.
        if journal.entries != 0 && journal.root != 1
            && self.find(self.space, 2, (ROOT_OBJECT, ROOT_ITEM, journal.root), false)?
                .is_none_or(|(found, _)| found != (ROOT_OBJECT, ROOT_ITEM, journal.root))
        {
            return Err(Error::JournalMalformed);
        }
        self.journal = (journal.entries != 0).then_some(journal);
        Ok(())
    }

    /// The journal, when its records apply to the default tree.
    fn default_journal(&self) -> Option<Journal<'a>> {
        self.journal.filter(|journal| journal.root == 1)
    }

    fn item(&mut self, ptr: Ptr, tree: u8, target: Key) -> Result<(Key, &[u8]), Error> {
        self.find(ptr, tree, target, false)?.ok_or(Error::Corrupt)
    }

    fn find(&mut self, mut ptr: Ptr, tree: u8, target: Key, ceiling: bool) -> Result<Option<(Key, &[u8])>, Error> {
        let mut upper = self.generation;
        let mut sibling = None;
        loop {
            let address = wide(&ptr[..8]);
            let generation = wide(&ptr[8..16]);
            let level = ptr[20];
            if address < 20 || address > self.total - 8 || generation == 0
                || generation > upper || level >= 8 || ptr[21..] != [0; 3]
            { return Err(Error::Corrupt); }
            (self.read)(address, self.scratch).map_err(|_| Error::Read)?;
            let node = &*self.scratch;
            if &node[..8] != b"BREENFSN" || !crc(node) || ptr[16..20] != node[8..12]
                || node[12] != tree || node[13] != level || node[16..32] != self.uuid
                || wide(&node[32..40]) != address || wide(&node[40..48]) != generation
            { return Err(Error::Corrupt); }
            let stride = if level == 0 { 21 } else { 37 };
            let count = short(&node[14..16]);
            let end = 48 + count * stride;
            let headers = node.get(48..end).ok_or(Error::Corrupt)?;
            let mut previous = None;
            let mut selected = None;
            let mut successor = None;
            for header in headers.chunks_exact(stride) {
                let here = key(header);
                if previous.is_some_and(|old| old >= here) { return Err(Error::Corrupt); }
                previous = Some(here);
                if here <= target { selected = Some((here, header)); }
                if successor.is_none() && here >= target {
                    successor = Some((here, header));
                }
            }
            if level == 0 {
                let candidate = if ceiling { successor } else { selected };
                if let Some((found, entry)) = candidate {
                    let offset = short(&entry[17..19]);
                    let len = short(&entry[19..21]);
                    if offset < end || len > 6144 { return Err(Error::Corrupt); }
                    return Ok(Some((found, self.scratch.get(offset..offset + len).ok_or(Error::Corrupt)?)));
                }
                let Some(next) = sibling.take() else { return Ok(None) };
                (ptr, upper) = next;
                continue;
            }
            let pointer = |entry: &[u8]| {
                let mut child = [0; 24];
                child[..20].copy_from_slice(&entry[17..37]);
                child[20] = level - 1;
                child
            };
            let entry = if let Some((here, entry)) = selected {
                if ceiling && here < target {
                    if let Some((_, next)) = successor {
                        sibling = Some((pointer(next), generation));
                    }
                }
                entry
            } else if ceiling {
                successor.ok_or(Error::Corrupt)?.1
            } else {
                // The leftmost key at this level is above the target.
                return Ok(None);
            };
            ptr = pointer(entry);
            upper = generation;
        }
    }

    fn exact(&mut self, ptr: Ptr, tree: u8, target: Key) -> Result<&[u8], Error> {
        let (found, bytes) = self.item(ptr, tree, target)?;
        if found != target { return Err(Error::Corrupt); }
        Ok(bytes)
    }

    /// The checkpoint's entry for `name` in directory `dir`: its inode and
    /// directory-entry kind.
    fn base_child(&mut self, tree: Ptr, dir: u64, name: &[u8]) -> Result<Option<(u64, Option<u8>)>, Error> {
        let hash = siphash::hash(&self.hash_key, name);
        let target = (dir, 0x10, hash);
        let Some((found, mut entries)) = self.find(tree, 1, target, false)? else { return Ok(None) };
        if found != target {
            return Ok(None);
        }
        let mut child = None;
        while !entries.is_empty() {
            let len = usize::from(*entries.get(9).ok_or(Error::Corrupt)?);
            let candidate = entries.get(10..10 + len).ok_or(Error::Corrupt)?;
            if candidate == name {
                if child.is_some() { return Err(Error::Corrupt); }
                child = Some((wide(&entries[..8]), Some(entries[8])));
            }
            entries = &entries[10 + len..];
        }
        Ok(child)
    }

    /// The inode `name` in `dir` of the default tree names once the journal
    /// records before `upto` are applied (`u64::MAX`: the whole prefix), with its
    /// directory-entry kind when the checkpoint holds the entry.
    fn lookup(&mut self, tree: Ptr, dir: u64, name: &[u8], mut upto: u64, depth: u32)
        -> Result<Option<(u64, Option<u8>)>, Error>
    {
        let Some(journal) = self.default_journal() else { return self.base_child(tree, dir, name) };
        if depth > DEPTH_LIMIT {
            return Err(Error::JournalBound);
        }
        loop {
            let mut last = None;
            let work = &mut self.work;
            journal.each(upto, |ordinal, record| {
                tick(work)?;
                let event = match record {
                    Record::Create { dir: d, name: n, ino, .. } | Record::Link { ino, dir: d, name: n }
                        if (d, n) == (dir, name) => Event::Bound(ino),
                    Record::Remove { dir: d, name: n, .. } if (d, n) == (dir, name) => Event::Absent,
                    Record::Rename { from_dir, from, to_dir, to }
                        if (from_dir, from) != (to_dir, to) && ((from_dir, from) == (dir, name) || (to_dir, to) == (dir, name))
                        => Event::Renamed { from_dir, from, to_dir, to },
                    // ops.rs exchange: a name exchanged with itself stays bound as before.
                    Record::Exchange { from_dir, from, to_dir, to } if (from_dir, from) != (to_dir, to)
                        && (from_dir, from) == (dir, name) => Event::Exchanged { other_dir: to_dir, other: to },
                    Record::Exchange { from_dir, from, to_dir, to } if (from_dir, from) != (to_dir, to)
                        && (to_dir, to) == (dir, name) => Event::Exchanged { other_dir: from_dir, other: from },
                    _ => return Ok(()),
                };
                last = Some((ordinal, event));
                Ok(())
            })?;
            match last {
                None => return self.base_child(tree, dir, name),
                Some((_, Event::Bound(ino))) => return Ok(Some((ino, None))),
                Some((_, Event::Absent)) => return Ok(None),
                Some((ordinal, Event::Renamed { from_dir, from, to_dir, to })) => {
                    let source = self.lookup(tree, from_dir, from, ordinal, depth + 1)?.map(|(ino, _)| ino);
                    let target = self.lookup(tree, to_dir, to, ordinal, depth + 1)?.map(|(ino, _)| ino);
                    // ops.rs rename_edits: a rename onto another name of the
                    // same inode is a no-op.
                    if source.is_some() && source == target {
                        upto = ordinal;
                        continue;
                    }
                    if (to_dir, to) == (dir, name) {
                        return source.map(|ino| Some((ino, None))).ok_or(Error::JournalMalformed);
                    }
                    return Ok(None);
                }
                Some((ordinal, Event::Exchanged { other_dir, other })) => {
                    // Both names were bound (the kernel refuses ENOENT otherwise).
                    return self.lookup(tree, other_dir, other, ordinal, depth + 1)?
                        .map(|(ino, _)| Some((ino, None))).ok_or(Error::JournalMalformed);
                }
            }
        }
    }

    /// The checkpoint's inode `ino`.
    fn base_attrs(&mut self, tree: Ptr, ino: u64) -> Result<Option<Attrs>, Error> {
        let target = (ino, 1, 0);
        match self.find(tree, 1, target, false)? {
            Some((found, bytes)) if found == target => Attrs::decode(bytes).map(Some).ok_or(Error::Corrupt),
            _ => Ok(None),
        }
    }

    /// Inode `ino` of the default tree with the journal applied, as the
    /// kernel's Files operations change the fields the reader checks.
    fn attrs(&mut self, tree: Ptr, ino: u64) -> Result<Option<Attrs>, Error> {
        let mut state = self.base_attrs(tree, ino)?;
        let Some(journal) = self.default_journal() else { return Ok(state) };
        // ops.rs drop_inode_link: a directory's last link deletes it.
        let drop_link = |state: &mut Option<Attrs>, rmdir: bool| -> Result<(), Error> {
            match state {
                Some(attrs) if !rmdir && !attrs.directory() => {
                    attrs.nlink = attrs.nlink.checked_sub(1).ok_or(Error::JournalMalformed)?;
                }
                _ => *state = None,
            }
            Ok(())
        };
        journal.each(u64::MAX, |ordinal, record| {
            tick(&mut self.work)?;
            match record {
                // ops.rs created_inode.
                Record::Create { ino: created, attrs, target, .. } if created == ino => {
                    state = Some(Attrs { nlink: if attrs.directory() { 2 } else { 1 },
                        size: target.map_or(0, |t| t.len() as u64), ..attrs });
                }
                // journal_apply.rs merge_inode.
                Record::Inode { ino: changed, before, after } if changed == ino => {
                    let attrs = state.as_mut().ok_or(Error::JournalMalformed)?;
                    if after.mode != before.mode { attrs.mode = after.mode; }
                    if after.nlink != before.nlink { attrs.nlink = after.nlink; }
                    if after.uid != before.uid { attrs.uid = after.uid; }
                    if after.size != before.size { attrs.size = after.size; }
                }
                // ops.rs apply_attrs.
                Record::Setattr { ino: changed, mode, uid } if changed == ino => {
                    let attrs = state.as_mut().ok_or(Error::JournalMalformed)?;
                    if let Some(mode) = mode { attrs.mode = (attrs.mode & 0o170000) | (mode & 0o7777); }
                    if let Some(uid) = uid { attrs.uid = uid; }
                }
                Record::Link { ino: linked, .. } if linked == ino => {
                    let attrs = state.as_mut().ok_or(Error::JournalMalformed)?;
                    attrs.nlink = attrs.nlink.checked_add(1).ok_or(Error::JournalMalformed)?;
                }
                // ops.rs write_edits: a write grows the size to its end.
                Record::Data { ino: written, offset, bytes } if written == ino && !bytes.is_empty() => {
                    let attrs = state.as_mut().ok_or(Error::JournalMalformed)?;
                    let end = offset.checked_add(bytes.len() as u64).ok_or(Error::JournalMalformed)?;
                    attrs.size = attrs.size.max(end);
                }
                Record::Remove { dir, name, directory } if state.is_some() => {
                    if self.lookup(tree, dir, name, ordinal, 0)?.map(|(victim, _)| victim) == Some(ino) {
                        drop_link(&mut state, directory)?;
                    }
                }
                Record::Rename { from_dir, from, to_dir, to } if state.is_some() && (from_dir, from) != (to_dir, to) => {
                    let target = self.lookup(tree, to_dir, to, ordinal, 0)?.map(|(ino, _)| ino);
                    if target == Some(ino)
                        && self.lookup(tree, from_dir, from, ordinal, 0)?.map(|(ino, _)| ino) != target
                    {
                        drop_link(&mut state, false)?;
                    }
                }
                _ => {}
            }
            Ok(())
        })?;
        Ok(state)
    }

    /// `name`'s inode in `dir`, which must be of `kind` (1 file, 2 directory).
    fn child(&mut self, tree: Ptr, dir: u64, name: &[u8], kind: u8) -> Result<u64, Error> {
        match self.lookup(tree, dir, name, u64::MAX, 0)? {
            None => Err(Error::NotFound),
            Some((_, Some(found))) if found != kind => Err(Error::Unsafe),
            Some((ino, _)) => Ok(ino),
        }
    }

    /// A root-controlled inode of `file_type`: no group or other write, uid
    /// 0, linked.
    fn checked(&mut self, tree: Ptr, ino: u64, file_type: u32) -> Result<Attrs, Error> {
        let attrs = self.attrs(tree, ino)?.ok_or(Error::Corrupt)?;
        if attrs.mode & 0o170022 != file_type || attrs.uid != 0 || attrs.nlink == 0 {
            return Err(Error::Unsafe);
        }
        Ok(attrs)
    }

    /// The checkpoint's ROOT named `name`: its flags.
    fn base_root_flags(&mut self, name: &[u8]) -> Result<Option<u32>, Error> {
        // The persistent default ROOT (id 1) exists. Scan from it up to the
        // first item outside the ROOT key range.
        let mut id = 1;
        loop {
            let Some((key, root)) = self.find(self.space, 2, (ROOT_OBJECT, ROOT_ITEM, id), true)? else {
                return Ok(None);
            };
            if (key.0, key.1) != (ROOT_OBJECT, ROOT_ITEM) {
                return Ok(None);
            }
            let (&length, root_name) = root.get(64..).and_then(|tail| tail.split_first()).ok_or(Error::Corrupt)?;
            if length == 0 || root_name.len() != usize::from(length) {
                return Err(Error::Corrupt);
            }
            if root_name == name {
                return Ok(Some(word(&root[60..64])));
            }
            let Some(next) = key.2.checked_add(1) else { return Ok(None) };
            id = next;
        }
    }

    /// The flags of ROOT `name` once the journal records before `upto` are
    /// applied (ops.rs snapshot, create_empty_root, rename_root, delete_root).
    fn root_lookup(&mut self, name: &[u8], mut name_upto: (u64, u32)) -> Result<Option<u32>, Error> {
        let Some(journal) = self.journal else { return self.base_root_flags(name) };
        let mut name = name;
        loop {
            let (upto, depth) = name_upto;
            if depth > DEPTH_LIMIT {
                return Err(Error::JournalBound);
            }
            let mut last = None;
            let work = &mut self.work;
            journal.each(upto, |ordinal, record| {
                tick(work)?;
                let event = match record {
                    Record::CreateRoot { name: n } if n == name => Event::Bound(0),
                    Record::Snapshot { name: n, read_only } if n == name => Event::Bound(u64::from(read_only)),
                    Record::DeleteRoot { name: n } if n == name => Event::Absent,
                    Record::RenameRoot { from, to } if to == name => Event::Renamed { from_dir: 0, from, to_dir: 0, to },
                    Record::RenameRoot { from, .. } if from == name => Event::Absent,
                    _ => return Ok(()),
                };
                last = Some((ordinal, event));
                Ok(())
            })?;
            match last {
                None => return self.base_root_flags(name),
                Some((_, Event::Bound(flags))) => return Ok(Some(flags as u32)),
                Some((_, Event::Absent)) => return Ok(None),
                Some((ordinal, Event::Renamed { from, .. })) => {
                    name = from;
                    name_upto = (ordinal, depth + 1);
                }
                // An EXCHANGE names two files, not a ROOT.
                Some((_, Event::Exchanged { .. })) => return Err(Error::JournalMalformed),
            }
        }
    }

    /// Searches the ROOT key range without assuming root IDs are dense.
    pub fn root_flags(&mut self, name: &[u8]) -> Result<Option<u32>, Error> {
        self.work = 0;
        self.root_lookup(name, (u64::MAX, 0))
    }

    pub fn file(&mut self, name: &[u8]) -> Result<File, Error> {
        self.work = 0;
        let root = self.exact(self.space, 2, (ROOT_OBJECT, ROOT_ITEM, 1))?;
        let tree: Ptr = root.get(..24).ok_or(Error::Corrupt)?.try_into().unwrap();
        self.checked(tree, 2, 0o040000)?;
        let home = self.child(tree, 2, b"root", 2)?;
        self.checked(tree, home, 0o040000)?;
        let staged = self.child(tree, home, b".breenix-flash", 2)?;
        self.checked(tree, staged, 0o040000)?;
        let inode = self.child(tree, staged, name, 1)?;
        let attrs = self.checked(tree, inode, 0o100000)?;
        if attrs.nlink != 1 { return Err(Error::Unsafe); }
        let base = match self.journal {
            Some(_) => self.base_attrs(tree, inode)?.map(|attrs| attrs.size),
            None => Some(attrs.size),
        };
        Ok(File { tree, inode, size: usize::try_from(attrs.size).map_err(|_| Error::Unsafe)?, base })
    }

    /// Output must have space through the end of the last disk block.
    pub fn read_file(&mut self, file: File, output: &mut [u8]) -> Result<(), Error> {
        self.work = 0;
        let capacity = file.size.div_ceil(BLOCK).checked_mul(BLOCK).ok_or(Error::Buffer)?;
        let output = output.get_mut(..capacity).ok_or(Error::Buffer)?;
        let Some(journal) = self.default_journal() else {
            return self.read_extents(&file, output);
        };
        // The checkpoint's bytes, then the records in order: a write
        // replaces its bytes (ops.rs write_edits keeps the rest of a page),
        // a trim unmaps the blocks past its size (ops.rs extent_batch).
        output.fill(0);
        if let Some(base) = file.base {
            let stored = usize::try_from(base).map_err(|_| Error::Corrupt)?.div_ceil(BLOCK) * BLOCK;
            self.read_extents(&file, &mut output[..stored.min(capacity)])?;
        }
        let work = &mut self.work;
        journal.each(u64::MAX, |_, record| {
            tick(work)?;
            match record {
                Record::Data { ino, offset, bytes } if ino == file.inode => {
                    let start = usize::try_from(offset).unwrap_or(usize::MAX).min(capacity);
                    let end = start.saturating_add(bytes.len()).min(capacity);
                    output[start..end].copy_from_slice(&bytes[..end - start]);
                }
                Record::Trim { ino, size } if ino == file.inode => {
                    let kept = usize::try_from(size.div_ceil(BLOCK as u64)).unwrap_or(usize::MAX)
                        .saturating_mul(BLOCK).min(capacity);
                    output[kept..].fill(0);
                }
                _ => {}
            }
            Ok(())
        })
    }

    /// Read the checkpoint's extents of `file` into `output`, which must
    /// reach the file's last block.
    fn read_extents(&mut self, file: &File, output: &mut [u8]) -> Result<(), Error> {
        let mut offset = 0;
        while offset < output.len() {
            let (found, extent) = self.item(file.tree, 1, (file.inode, 0x20, offset as u64))?;
            if found.0 != file.inode || found.1 != 0x20 || found.2 % BLOCK as u64 != 0
                || extent.len() != 24 || word(&extent[20..24]) != 0
            { return Err(Error::Corrupt); }
            let address = wide(&extent[..8]);
            let length = word(&extent[8..12]) as usize;
            let start = word(&extent[12..16]) as usize;
            let count = word(&extent[16..20]) as usize;
            let skip = (offset - found.2 as usize) / BLOCK;
            if length > 256 || address < 20 || address > self.total - 4
                || length as u64 > self.total - 4 - address || start > length || count > length - start
                || skip >= count
            { return Err(Error::Corrupt); }
            let blocks = (count - skip).min((output.len() - offset) / BLOCK);
            let mut checksums = [0u32; 256];
            let reference = self.exact(self.space, 2, (address, REF_ITEM, length as u64))?;
            if reference.len() != 16 + 4 * length || reference[4] != 3 { return Err(Error::Corrupt); }
            let from = start + skip;
            for (i, checksum) in checksums[..blocks].iter_mut().enumerate() {
                let at = 16 + (from + i) * 4;
                *checksum = word(&reference[at..at + 4]);
            }
            let bytes = &mut output[offset..offset + blocks * BLOCK];
            (self.read)(address + from as u64, bytes).map_err(|_| Error::Read)?;
            for (block, expected) in bytes.chunks_exact(BLOCK).zip(checksums) {
                if crc32c::checksum(block) != expected { return Err(Error::Corrupt); }
            }
            offset += bytes.len();
        }
        Ok(())
    }
}
