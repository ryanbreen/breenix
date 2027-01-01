//! Packed breenfs v1 disk structures, with structure-relative offsets.
use super::crc32c;
use alloc::vec::Vec;

pub const BLOCK_SIZE: usize = 4096;
pub const NODE_SIZE: usize = 16384;
pub const INODE: u8 = 1;
pub const DIR_ENTRY: u8 = 0x10;
pub const DIR_INDEX: u8 = 0x11;
pub const EXTENT: u8 = 0x20;
pub const INLINE: u8 = 0x21;
pub const XATTR: u8 = 0x30;
pub const ORPHAN: u8 = 0x40;
/// A pending trim (DEV-97(3)): (ORPHAN_OBJECT, TRIM, ino), whose 8-byte payload
/// is the file's new size. Extents at or past that size rounded up to a block
/// wait for their trim batches.
pub const TRIM: u8 = 0x41;
/// ro_compat bit 0: some root holds a TRIM item. A writer that does not know
/// TRIM would grow a file over the extents still to trim, so it may mount the
/// filesystem read-only only (offset 72's rule for unknown bits).
pub const RO_COMPAT_TRIM: u64 = 1;
/// The ro_compat bits this writer implements.
pub const RO_COMPAT_KNOWN: u64 = RO_COMPAT_TRIM;
/// incompat bit 0: the v1 base format.
pub const INCOMPAT_BASE: u64 = 1;
/// incompat bit 1 (BreenFS v2, docs/plans/breenfs-v2/design.md 2): the
/// volume has a journal region. Its records apply on top of the checkpoint
/// this superblock names, so a reader that ignored them could lose an
/// acknowledged fsync: a v1 reader refuses the volume.
pub const INCOMPAT_JOURNAL: u64 = 2;
/// incompat bit 2: some inode a checkpoint stored carried
/// inode flags (bytes 112..116, ioctl_iflags(2)). A reader that ignored them
/// would let an immutable or append-only file change: an older reader
/// refuses the volume. Once set it stays set. A journal record holding such
/// an inode before that checkpoint does not decode for an older reader.
pub const INCOMPAT_INODE_FLAGS: u64 = 4;
/// The inode flags the format stores: FS_IMMUTABLE_FL, FS_APPEND_FL, FS_NODUMP_FL,
/// FS_NOATIME_FL, FS_SYNC_FL, and FS_DIRSYNC_FL, ext2 i_flags values (ioctl_iflags(2)).
pub const INODE_FLAGS_KNOWN: u32 = 0x10 | 0x20 | 0x40 | 0x80 | 8 | 0x1_0000;
/// incompat bit 3: some inode a checkpoint stored has a POSIX ACL (bytes
/// 116..120, acl(5)). A reader that ignored the marker would decide access
/// on the mode bits alone and grant what an ACL entry denies: an older
/// reader refuses the volume. Once set it stays set.
pub const INCOMPAT_POSIX_ACL: u64 = 8;
/// The inode's ACL marker bits: an access ACL (`system.posix_acl_access`)
/// and a default ACL (`system.posix_acl_default`) are stored as xattrs:
/// `attrs::posix_acl::ACCESS` (1) and `DEFAULT` (2). The offline tools
/// build this file without the kernel's attrs module, so the values are
/// spelled here; the codec test checks both against it.
pub const INODE_ACL_KNOWN: u32 = 1 | 2;
/// The incompat bits this writer implements.
pub const INCOMPAT_KNOWN: u64 = INCOMPAT_BASE | INCOMPAT_JOURNAL | INCOMPAT_INODE_FLAGS | INCOMPAT_POSIX_ACL;
/// REF kind 4: the journal region (one REF, refcount 1, no CRCs).
pub const REF_KIND_JOURNAL: u8 = 4;
/// The largest journal region one REF describes (256 MiB).
pub const JOURNAL_MAX_BLOCKS: u64 = 65536;
pub const REF: u8 = 0x80;
pub const FREE: u8 = 0x81;
pub const PENDING: u8 = 0x82;
pub const DEAD: u8 = 0x83;
pub const ROOT: u8 = 0x90;
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Truncated,
    Invalid,
    Checksum,
    /// The heap refused an owned copy (E1-15). The bytes are not corrupt.
    NoMemory,
}
/// Appends report text with fallible growth, so a refused allocation is a
/// `fmt::Error` the renderer reports as ENOMEM (E1-15, #3357's renderer rows).
pub struct Appender<'a>(pub &'a mut alloc::string::String);
impl core::fmt::Write for Appender<'_> {
    fn write_str(&mut self, part: &str) -> core::fmt::Result {
        self.0.try_reserve(part.len()).map_err(|_| core::fmt::Error)?;
        self.0.push_str(part);
        Ok(())
    }
}
/// An owned copy of `b`, or NoMemory.
pub fn copied(b: &[u8]) -> Result<Vec<u8>, Error> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(b.len()).map_err(|_| Error::NoMemory)?;
    copy.extend_from_slice(b);
    Ok(copy)
}
/// A zeroed buffer of `len` bytes, or NoMemory.
pub fn zeroed(len: usize) -> Result<Vec<u8>, Error> {
    let mut b = Vec::new();
    b.try_reserve_exact(len).map_err(|_| Error::NoMemory)?;
    b.resize(len, 0);
    Ok(b)
}
/// The bytes of a staged run, which a fill writes front to back without a
/// copy between (#3639's review Minor). Safe code can add only initialized
/// bytes: `put_with` accepts the next bytes only when its closure hands them
/// back as `&mut [u8]` at the same address and length, which only
/// initialized memory can be. `finish` zeroes whatever the fill left, so no
/// byte nobody wrote can be read through a run.
pub struct RunFill<'a> {
    out: &'a mut [core::mem::MaybeUninit<u8>],
    filled: usize,
}
impl<'a> RunFill<'a> {
    /// A fill of `out`, whose bytes need not be initialized.
    pub fn new(out: &'a mut [core::mem::MaybeUninit<u8>]) -> Self {
        Self { out, filled: 0 }
    }
    /// Bytes the fill has not reached.
    pub fn remaining(&self) -> usize {
        self.out.len() - self.filled
    }
    /// Offer the next `len` bytes (at most what remains) to `write`, which
    /// initializes them and returns them. Returns the bytes accepted, which
    /// is 0 when `write` returned other memory.
    pub fn put_with(
        &mut self,
        len: usize,
        write: impl for<'x> FnOnce(&'x mut [core::mem::MaybeUninit<u8>]) -> &'x mut [u8],
    ) -> usize {
        let len = len.min(self.remaining());
        let chunk = &mut self.out[self.filled..self.filled + len];
        let at = chunk.as_ptr().cast::<u8>();
        let back = write(chunk);
        if !core::ptr::eq(back.as_ptr(), at) || back.len() != len {
            return 0;
        }
        self.filled += len;
        len
    }
    /// Offer the next `len` bytes (at most what remains) to `fill` as a run
    /// of their own, whose bytes `fill` does not reach are 0. Returns the
    /// bytes accepted.
    pub fn put_fill(&mut self, len: usize, fill: &dyn Fn(&mut RunFill<'_>)) -> usize {
        self.put_with(len, |chunk| {
            let mut inner = RunFill::new(chunk);
            fill(&mut inner);
            inner.finish()
        })
    }
    /// Write 0 over the bytes no `put_with` accepted, then return the run.
    pub fn finish(self) -> &'a mut [u8] {
        for byte in &mut self.out[self.filled..] {
            byte.write(0);
        }
        // SAFETY: each byte below `filled` was handed back as a `&mut [u8]`
        // over itself, so it is initialized, and the loop above wrote the rest.
        unsafe { &mut *(self.out as *mut [core::mem::MaybeUninit<u8>] as *mut [u8]) }
    }
}
/// `buffer` holding the `len` bytes `fill` writes, each byte a `put_with`
/// did not reach zeroed; its capacity is reused, or NoMemory.
pub fn filled_into(buffer: &mut Vec<u8>, len: usize, fill: impl FnOnce(&mut RunFill<'_>)) -> Result<(), Error> {
    buffer.clear();
    buffer.try_reserve_exact(len).map_err(|_| Error::NoMemory)?;
    let mut run = RunFill::new(&mut buffer.spare_capacity_mut()[..len]);
    fill(&mut run);
    run.finish();
    // SAFETY: `finish` initialized the first `len` bytes of the capacity.
    unsafe { buffer.set_len(len) };
    Ok(())
}
fn need(b: &[u8], n: usize) -> Result<(), Error> {
    if b.len() < n {
        Err(Error::Truncated)
    } else {
        Ok(())
    }
}
fn u16at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn u32at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn u64at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}
fn put(b: &mut [u8], o: usize, v: &[u8]) {
    b[o..o + v.len()].copy_from_slice(v);
}
/// Packed to 12 bytes: an in-memory `Inode` holds four, and `vfs::Change`
/// keeps two inodes per record in replay pages of `REPLAY_PAGE_RECORDS`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(C, packed(4))]
pub struct Time {
    pub seconds: i64,
    pub nanos: u32,
}
fn get_time(b: &[u8], o: usize) -> Result<Time, Error> {
    let t = Time {
        seconds: u64at(b, o) as i64,
        nanos: u32at(b, o + 8),
    };
    if t.nanos >= 1_000_000_000 {
        return Err(Error::Invalid);
    }
    Ok(t)
}
fn put_time(b: &mut [u8], o: usize, t: Time) {
    put(b, o, &t.seconds.to_le_bytes());
    put(b, o + 8, &t.nanos.to_le_bytes());
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct BlockPtr {
    pub addr: u64,
    pub generation: u64,
    pub csum: u32,
    pub level: u8,
}
impl BlockPtr {
    pub fn encode(&self) -> [u8; 24] {
        let mut b = [0; 24];
        put(&mut b, 0, &self.addr.to_le_bytes());
        put(&mut b, 8, &self.generation.to_le_bytes());
        put(&mut b, 16, &self.csum.to_le_bytes());
        b[20] = self.level;
        b
    }
    pub fn decode(b: &[u8]) -> Result<Self, Error> {
        need(b, 24)?;
        if b[21..24] != [0; 3] {
            return Err(Error::Invalid);
        }
        Ok(Self {
            addr: u64at(b, 0),
            generation: u64at(b, 8),
            csum: u32at(b, 16),
            level: b[20],
        })
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub struct Key {
    pub object: u64,
    pub item_type: u8,
    pub offset: u64,
}
impl Key {
    pub fn encode(&self) -> [u8; 17] {
        let mut b = [0; 17];
        put(&mut b, 0, &self.object.to_le_bytes());
        b[8] = self.item_type;
        put(&mut b, 9, &self.offset.to_le_bytes());
        b
    }
    pub fn decode(b: &[u8]) -> Result<Self, Error> {
        need(b, 17)?;
        Ok(Self {
            object: u64at(b, 0),
            item_type: b[8],
            offset: u64at(b, 9),
        })
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Extent {
    pub phys_start: u64,
    pub phys_len: u32,
    pub extent_offset: u32,
    pub num_blocks: u32,
    pub flags: u32,
}
impl Extent {
    pub fn encode(&self) -> [u8; 24] {
        let mut b = [0; 24];
        put(&mut b, 0, &self.phys_start.to_le_bytes());
        put(&mut b, 8, &self.phys_len.to_le_bytes());
        put(&mut b, 12, &self.extent_offset.to_le_bytes());
        put(&mut b, 16, &self.num_blocks.to_le_bytes());
        put(&mut b, 20, &self.flags.to_le_bytes());
        b
    }
    pub fn decode(b: &[u8]) -> Result<Self, Error> {
        need(b, 24)?;
        Ok(Self {
            phys_start: u64at(b, 0),
            phys_len: u32at(b, 8),
            extent_offset: u32at(b, 12),
            num_blocks: u32at(b, 16),
            flags: u32at(b, 20),
        })
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Free {
    pub length: u64,
}
impl Free {
    pub fn encode(&self) -> [u8; 8] {
        let mut b = [0; 8];
        put(&mut b, 0, &self.length.to_le_bytes());
        b
    }
    pub fn decode(b: &[u8]) -> Result<Self, Error> {
        need(b, 8)?;
        Ok(Self {
            length: u64at(b, 0),
        })
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Pending {
    pub length: u64,
    pub released_generation: u64,
}
impl Pending {
    pub fn encode(&self) -> [u8; 16] {
        let mut b = [0; 16];
        put(&mut b, 0, &self.length.to_le_bytes());
        put(&mut b, 8, &self.released_generation.to_le_bytes());
        b
    }
    pub fn decode(b: &[u8]) -> Result<Self, Error> {
        need(b, 16)?;
        Ok(Self {
            length: u64at(b, 0),
            released_generation: u64at(b, 8),
        })
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct LeafItemHeader {
    pub key: Key,
    pub data_off: u16,
    pub data_len: u16,
}
impl LeafItemHeader {
    pub fn encode(&self) -> [u8; 21] {
        let mut b = [0; 21];
        put(&mut b, 0, &self.key.encode());
        put(&mut b, 17, &self.data_off.to_le_bytes());
        put(&mut b, 19, &self.data_len.to_le_bytes());
        b
    }
    pub fn decode(b: &[u8]) -> Result<Self, Error> {
        need(b, 21)?;
        Ok(Self {
            key: Key::decode(b)?,
            data_off: u16at(b, 17),
            data_len: u16at(b, 19),
        })
    }
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct InternalEntry {
    pub key: Key,
    pub child_addr: u64,
    pub child_generation: u64,
    pub child_csum: u32,
}
impl InternalEntry {
    pub fn encode(&self) -> [u8; 37] {
        let mut b = [0; 37];
        put(&mut b, 0, &self.key.encode());
        put(&mut b, 17, &self.child_addr.to_le_bytes());
        put(&mut b, 25, &self.child_generation.to_le_bytes());
        put(&mut b, 33, &self.child_csum.to_le_bytes());
        b
    }
    pub fn decode(b: &[u8]) -> Result<Self, Error> {
        need(b, 37)?;
        Ok(Self {
            key: Key::decode(b)?,
            child_addr: u64at(b, 17),
            child_generation: u64at(b, 25),
            child_csum: u32at(b, 33),
        })
    }
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Inode {
    pub mode: u32,
    pub nlink: u32,
    pub uid: u32,
    pub gid: u32,
    pub size: u64,
    pub nblocks: u64,
    pub parent: u64,
    pub rdev: u64,
    pub next_index: u64,
    pub created_generation: u64,
    pub atime: Time,
    pub mtime: Time,
    pub ctime: Time,
    pub btime: Time,
    /// Inode flags (`attrs::inode_flags`, ioctl_iflags(2)); nonzero only with
    /// INCOMPAT_INODE_FLAGS.
    pub flags: u32,
    /// ACL markers (`INODE_ACL_KNOWN`); nonzero only with INCOMPAT_POSIX_ACL.
    /// The ACLs themselves are the inode's `system.posix_acl_*` xattrs.
    pub acl: u32,
}
impl Inode {
    pub fn encode(&self) -> [u8; 128] {
        let mut b = [0; 128];
        put(&mut b, 0, &self.mode.to_le_bytes());
        put(&mut b, 4, &self.nlink.to_le_bytes());
        put(&mut b, 8, &self.uid.to_le_bytes());
        put(&mut b, 12, &self.gid.to_le_bytes());
        put(&mut b, 16, &self.size.to_le_bytes());
        put(&mut b, 24, &self.nblocks.to_le_bytes());
        put(&mut b, 32, &self.parent.to_le_bytes());
        put(&mut b, 40, &self.rdev.to_le_bytes());
        put(&mut b, 48, &self.next_index.to_le_bytes());
        put(&mut b, 56, &self.created_generation.to_le_bytes());
        put_time(&mut b, 64, self.atime);
        put_time(&mut b, 76, self.mtime);
        put_time(&mut b, 88, self.ctime);
        put_time(&mut b, 100, self.btime);
        put(&mut b, 112, &self.flags.to_le_bytes());
        put(&mut b, 116, &self.acl.to_le_bytes());
        b
    }
    /// The incompat bits a checkpoint storing this inode needs.
    pub fn incompat(&self) -> u64 {
        (if self.flags != 0 { INCOMPAT_INODE_FLAGS } else { 0 })
            | if self.acl != 0 { INCOMPAT_POSIX_ACL } else { 0 }
    }
    pub fn decode(b: &[u8]) -> Result<Self, Error> {
        need(b, 128)?;
        if b[120..128] != [0; 8] || u32at(b, 112) & !INODE_FLAGS_KNOWN != 0 || u32at(b, 116) & !INODE_ACL_KNOWN != 0 {
            return Err(Error::Invalid);
        }
        Ok(Self {
            mode: u32at(b, 0),
            nlink: u32at(b, 4),
            uid: u32at(b, 8),
            gid: u32at(b, 12),
            size: u64at(b, 16),
            nblocks: u64at(b, 24),
            parent: u64at(b, 32),
            rdev: u64at(b, 40),
            next_index: u64at(b, 48),
            created_generation: u64at(b, 56),
            atime: get_time(b, 64)?,
            mtime: get_time(b, 76)?,
            ctime: get_time(b, 88)?,
            btime: get_time(b, 100)?,
            flags: u32at(b, 112),
            acl: u32at(b, 116),
        })
    }
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Superblock {
    pub fs_uuid: [u8; 16],
    pub generation: u64,
    pub ring: u8,
    pub slot: u8,
    pub total_blocks: u64,
    pub compat: u64,
    pub ro_compat: u64,
    pub incompat: u64,
    pub space_root: BlockPtr,
    pub free_blocks: u64,
    pub global_reserve: u64,
    pub next_root_id: u64,
    pub dirhash_key: [u8; 16],
    pub commit_time: Time,
    pub mkfs_time: Time,
    pub last_scrub_generation: u64,
    pub last_scrub_errors: u64,
    pub label: [u8; 64],
    pub writer: [u8; 32],
    /// With INCOMPAT_JOURNAL: the region's first block and length, the
    /// entry number of the first entry that applies on top of this
    /// generation, the ring position where it starts, and the first record
    /// number this generation does not contain (design 3.7). Offsets 296,
    /// 304, 312, 320 and 328; 0 otherwise.
    pub journal_start: u64,
    pub journal_blocks: u64,
    pub journal_seq: u64,
    pub journal_head: u64,
    pub journal_record: u64,
}

/// A superblock's journal fields (design 3.7).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct JournalFields {
    pub start: u64,
    pub blocks: u64,
    pub seq: u64,
    pub head: u64,
    pub record: u64,
}

impl JournalFields {
    fn valid_region(self, total_blocks: u64) -> bool {
        (1..=JOURNAL_MAX_BLOCKS).contains(&self.blocks)
            && self.start >= 20
            && self.start.checked_add(self.blocks)
                .is_some_and(|end| end <= total_blocks.saturating_sub(4))
    }

    pub fn ref_key(self) -> Key {
        Key { object: self.start, item_type: REF, offset: self.blocks }
    }

    pub fn matches_ref(value: &[u8], generation: u64) -> bool {
        // A journal REF has only the fixed header, without data checksums.
        value.len() == 16
            && u32at(value, 0) == 1
            && value[4..8] == [REF_KIND_JOURNAL, 0, 0, 0]
            && (1..=generation).contains(&u64at(value, 8))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SlotError {
    Invalid(Error),
    JournalBounds { generation: u64 },
}
impl Default for Superblock {
    fn default() -> Self {
        Self {
            fs_uuid: [0; 16],
            generation: 0,
            ring: 0,
            slot: 0,
            total_blocks: 0,
            compat: 0,
            ro_compat: 0,
            incompat: 1,
            space_root: BlockPtr::default(),
            free_blocks: 0,
            global_reserve: 0,
            next_root_id: 0,
            dirhash_key: [0; 16],
            commit_time: Time::default(),
            mkfs_time: Time::default(),
            last_scrub_generation: 0,
            last_scrub_errors: 0,
            label: [0; 64],
            writer: [0; 32],
            journal_start: 0,
            journal_blocks: 0,
            journal_seq: 0,
            journal_head: 0,
            journal_record: 0,
        }
    }
}
impl Superblock {
    pub fn encode(&self) -> [u8; BLOCK_SIZE] {
        let mut b = [0; BLOCK_SIZE];
        put(&mut b, 0, b"BREENFSS");
        put(&mut b, 12, &1u32.to_le_bytes());
        put(&mut b, 16, &self.fs_uuid);
        put(&mut b, 32, &self.generation.to_le_bytes());
        b[40] = self.ring;
        b[41] = self.slot;
        put(&mut b, 44, &4096u32.to_le_bytes());
        put(&mut b, 48, &16384u32.to_le_bytes());
        for (o, v) in [
            (56, self.total_blocks),
            (64, self.compat),
            (72, self.ro_compat),
            (80, self.incompat),
            (112, self.free_blocks),
            (120, self.global_reserve),
            (128, self.next_root_id),
            (184, self.last_scrub_generation),
            (192, self.last_scrub_errors),
        ] {
            put(&mut b, o, &v.to_le_bytes());
        }
        put(&mut b, 88, &self.space_root.encode());
        put(&mut b, 136, &self.dirhash_key);
        put_time(&mut b, 152, self.commit_time);
        put_time(&mut b, 168, self.mkfs_time);
        put(&mut b, 200, &self.label);
        put(&mut b, 264, &self.writer);
        if self.incompat & INCOMPAT_JOURNAL != 0 {
            put(&mut b, 296, &self.journal_start.to_le_bytes());
            put(&mut b, 304, &self.journal_blocks.to_le_bytes());
            put(&mut b, 312, &self.journal_seq.to_le_bytes());
            put(&mut b, 320, &self.journal_head.to_le_bytes());
            put(&mut b, 328, &self.journal_record.to_le_bytes());
        }
        let c = crc32c::checksum(&b[12..]);
        put(&mut b, 8, &c.to_le_bytes());
        b
    }
    pub fn decode(b: &[u8]) -> Result<Self, Error> {
        let s = Self::decode_fields(b)?;
        if s.journal().is_some_and(|j| !j.valid_region(s.total_blocks)) {
            return Err(Error::Invalid);
        }
        Ok(s)
    }
    fn decode_fields(b: &[u8]) -> Result<Self, Error> {
        need(b, BLOCK_SIZE)?;
        if &b[0..8] != b"BREENFSS"
            || u32at(b, 12) != 1
            || u32at(b, 44) != 4096
            || u32at(b, 48) != 16384
            || b[42..44] != [0; 2]
            || b[52..56] != [0; 4]
            || b[164..168] != [0; 4]
            || b[180..184] != [0; 4]
            || b[if u64at(b, 80) & INCOMPAT_JOURNAL != 0 { 336 } else { 296 }..BLOCK_SIZE]
                .iter().any(|&x| x != 0)
        {
            return Err(Error::Invalid);
        }
        if crc32c::checksum(&b[12..BLOCK_SIZE]) != u32at(b, 8) {
            return Err(Error::Checksum);
        }
        let mut s = Self::default();
        s.fs_uuid.copy_from_slice(&b[16..32]);
        s.generation = u64at(b, 32);
        s.ring = b[40];
        s.slot = b[41];
        s.total_blocks = u64at(b, 56);
        s.compat = u64at(b, 64);
        s.ro_compat = u64at(b, 72);
        s.incompat = u64at(b, 80);
        s.space_root = BlockPtr::decode(&b[88..112])?;
        s.free_blocks = u64at(b, 112);
        s.global_reserve = u64at(b, 120);
        s.next_root_id = u64at(b, 128);
        s.dirhash_key.copy_from_slice(&b[136..152]);
        s.commit_time = get_time(b, 152)?;
        s.mkfs_time = get_time(b, 168)?;
        s.last_scrub_generation = u64at(b, 184);
        s.last_scrub_errors = u64at(b, 192);
        s.label.copy_from_slice(&b[200..264]);
        s.writer.copy_from_slice(&b[264..296]);
        if s.incompat & INCOMPAT_JOURNAL != 0 {
            s.journal_start = u64at(b, 296);
            s.journal_blocks = u64at(b, 304);
            s.journal_seq = u64at(b, 312);
            s.journal_head = u64at(b, 320);
            s.journal_record = u64at(b, 328);
        }
        Ok(s)
    }
    /// The journal fields, with INCOMPAT_JOURNAL.
    pub fn journal(&self) -> Option<JournalFields> {
        (self.incompat & INCOMPAT_JOURNAL != 0).then_some(JournalFields {
            start: self.journal_start,
            blocks: self.journal_blocks,
            seq: self.journal_seq,
            head: self.journal_head,
            record: self.journal_record,
        })
    }
}
pub fn valid_superblock_slot(b: &[u8], partition_blocks: u64, ring: u8, slot: u8) -> bool {
    decode_superblock_slot(b, partition_blocks, ring, slot).is_ok()
}

/// Distinguish a CRC-verified slot with invalid journal bounds from a torn slot.
pub fn decode_superblock_slot(
    b: &[u8], partition_blocks: u64, ring: u8, slot: u8,
) -> Result<Superblock, SlotError> {
    let s = Superblock::decode_fields(b).map_err(SlotError::Invalid)?;
    if s.generation == 0
        || ring >= 2
        || slot >= 4
        || s.ring != ring
        || s.slot != slot
        || u64::from(slot) != s.generation % 4
        || s.incompat & INCOMPAT_BASE == 0
        || s.incompat & !INCOMPAT_KNOWN != 0
        || !(16384..=1u64 << 48).contains(&s.total_blocks)
        || s.total_blocks > partition_blocks
    {
        return Err(SlotError::Invalid(Error::Invalid));
    }
    if s.journal().is_some_and(|j| !j.valid_region(s.total_blocks)) {
        return Err(SlotError::JournalBounds { generation: s.generation });
    }
    Ok(s)
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct NodeHeader {
    pub tree: u8,
    pub level: u8,
    pub nitems: u16,
    pub fs_uuid: [u8; 16],
    pub addr: u64,
    pub generation: u64,
}
impl NodeHeader {
    pub fn encode(&self, b: &mut [u8]) -> Result<(), Error> {
        need(b, NODE_SIZE)?;
        put(b, 0, b"BREENFSN");
        b[12] = self.tree;
        b[13] = self.level;
        put(b, 14, &self.nitems.to_le_bytes());
        put(b, 16, &self.fs_uuid);
        put(b, 32, &self.addr.to_le_bytes());
        put(b, 40, &self.generation.to_le_bytes());
        #[cfg(test)] super::btree::measurement::edit_cost(|c| c.checksum_bytes += (NODE_SIZE - 12) as u64);
        let c = crc32c::checksum(&b[12..NODE_SIZE]);
        put(b, 8, &c.to_le_bytes());
        Ok(())
    }
    pub fn decode(b: &[u8]) -> Result<Self, Error> {
        let header = Self::decode_verified(b)?;
        #[cfg(test)] super::btree::measurement::edit_cost(|c| c.checksum_bytes += (NODE_SIZE - 12) as u64);
        if crc32c::checksum(&b[12..NODE_SIZE]) != u32at(b, 8) {
            return Err(Error::Checksum);
        }
        Ok(header)
    }

    pub(super) fn decode_verified(b: &[u8]) -> Result<Self, Error> {
        need(b, NODE_SIZE)?;
        if &b[..8] != b"BREENFSN" {
            return Err(Error::Invalid);
        }
        let mut fs_uuid = [0; 16];
        fs_uuid.copy_from_slice(&b[16..32]);
        Ok(Self {
            tree: b[12],
            level: b[13],
            nitems: u16at(b, 14),
            fs_uuid,
            addr: u64at(b, 32),
            generation: u64at(b, 40),
        })
    }
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DirRecord {
    pub ino: u64,
    pub kind: u8,
    pub name: Vec<u8>,
}
impl DirRecord {
    pub fn encoded_len(&self) -> usize {
        10 + self.name.len()
    }
    /// Append the record to `out`, whose capacity the caller reserved.
    pub fn encode_into(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.ino.to_le_bytes());
        out.extend_from_slice(&[self.kind, self.name.len() as u8]);
        out.extend_from_slice(&self.name);
    }
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        let mut b = Vec::new();
        b.try_reserve_exact(self.encoded_len()).map_err(|_| Error::NoMemory)?;
        self.encode_into(&mut b);
        Ok(b)
    }
    pub fn decode(b: &[u8]) -> Result<Self, Error> {
        let name = copied(Self::decode_name(b)?)?;
        Ok(Self {
            ino: u64at(b, 0),
            kind: b[8],
            name,
        })
    }
    pub(super) fn decode_name(b: &[u8]) -> Result<&[u8], Error> {
        need(b, 10)?;
        let n = b[9] as usize;
        need(b, 10 + n)?;
        let name = &b[10..10 + n];
        if n == 0
            || !(1..=7).contains(&b[8])
            || name.contains(&0)
            || name.contains(&b'/')
            || name == b"."
            || name == b".."
        {
            return Err(Error::Invalid);
        }
        Ok(name)
    }
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Root {
    pub root: BlockPtr,
    pub next_inode: u64,
    pub source_root: u64,
    pub created_generation: u64,
    pub ctime: Time,
    pub flags: u32,
    pub name: Vec<u8>,
}
impl Root {
    /// A copy, or NoMemory for the name's copy.
    pub fn try_clone(&self) -> Result<Self, Error> {
        Ok(Self {
            root: self.root,
            next_inode: self.next_inode,
            source_root: self.source_root,
            created_generation: self.created_generation,
            ctime: self.ctime,
            flags: self.flags,
            name: copied(&self.name)?,
        })
    }
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        let mut b = zeroed(65 + self.name.len())?;
        put(&mut b, 0, &self.root.encode());
        put(&mut b, 24, &self.next_inode.to_le_bytes());
        put(&mut b, 32, &self.source_root.to_le_bytes());
        put(&mut b, 40, &self.created_generation.to_le_bytes());
        put_time(&mut b, 48, self.ctime);
        put(&mut b, 60, &self.flags.to_le_bytes());
        b[64] = self.name.len() as u8;
        put(&mut b, 65, &self.name);
        Ok(b)
    }
    pub fn decode(b: &[u8]) -> Result<Self, Error> {
        need(b, 65)?;
        let n = b[64] as usize;
        need(b, 65 + n)?;
        if n == 0 || b.len() != 65 + n {
            return Err(Error::Invalid);
        }
        Ok(Self {
            root: BlockPtr::decode(b)?,
            next_inode: u64at(b, 24),
            source_root: u64at(b, 32),
            created_generation: u64at(b, 40),
            ctime: get_time(b, 48)?,
            flags: u32at(b, 60),
            name: copied(&b[65..65 + n])?,
        })
    }
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Ref {
    pub refcount: u32,
    pub kind: u8,
    pub alloc_generation: u64,
    pub crcs: Vec<u32>,
}
impl Ref {
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        let mut b = zeroed(16 + self.crcs.len() * 4)?;
        put(&mut b, 0, &self.refcount.to_le_bytes());
        b[4] = self.kind;
        put(&mut b, 8, &self.alloc_generation.to_le_bytes());
        for (i, c) in self.crcs.iter().enumerate() {
            put(&mut b, 16 + i * 4, &c.to_le_bytes());
        }
        Ok(b)
    }
    pub fn decode(b: &[u8]) -> Result<Self, Error> {
        need(b, 16)?;
        if b[5..8] != [0; 3]
            || !(1..=REF_KIND_JOURNAL).contains(&b[4])
            || (b.len() - 16) % 4 != 0
            || (b[4] != 3 && b.len() != 16)
            || b.len() > 16 + 256 * 4
        {
            return Err(Error::Invalid);
        }
        let mut crcs = Vec::new();
        crcs.try_reserve_exact((b.len() - 16) / 4).map_err(|_| Error::NoMemory)?;
        for i in (16..b.len()).step_by(4) {
            crcs.push(u32at(b, i));
        }
        Ok(Self {
            refcount: u32at(b, 0),
            kind: b[4],
            alloc_generation: u64at(b, 8),
            crcs,
        })
    }
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Xattr {
    pub name: Vec<u8>,
    pub value: Vec<u8>,
}
impl Xattr {
    pub fn encoded_len(&self) -> usize {
        3 + self.name.len() + self.value.len()
    }
    /// Append the record to `out`, whose capacity the caller reserved.
    pub fn encode_into(&self, out: &mut Vec<u8>) {
        out.push(self.name.len() as u8);
        out.extend_from_slice(&(self.value.len() as u16).to_le_bytes());
        out.extend_from_slice(&self.name);
        out.extend_from_slice(&self.value);
    }
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        let mut b = Vec::new();
        b.try_reserve_exact(self.encoded_len()).map_err(|_| Error::NoMemory)?;
        self.encode_into(&mut b);
        Ok(b)
    }
    pub fn decode(b: &[u8]) -> Result<Self, Error> {
        need(b, 3)?;
        let n = b[0] as usize;
        let v = u16at(b, 1) as usize;
        need(b, 3 + n + v)?;
        if n == 0 || v > 4096 {
            return Err(Error::Invalid);
        }
        Ok(Self {
            name: copied(&b[3..3 + n])?,
            value: copied(&b[3 + n..3 + n + v])?,
        })
    }
}
