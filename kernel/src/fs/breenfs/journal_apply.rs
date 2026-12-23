//! BreenFS v2 journal records: their encoding, their application to a Files
//! view, the recovery replay and the region's creation on a v1 volume
//! (docs/plans/breenfs-v2/design.md sections 2.3, 3.2 and 4).
//!
//! Records are logical: each names one Files operation with the arguments
//! and results (inode numbers, root ids) that make its replay exact. They
//! are the persistent form of the mount's open-generation change log
//! (vfs.rs `Change`), plus DATA, which carries a file page's bytes.
use super::btree::NodeStore;
use super::commit::{self, Committer};
use super::format::{self, Inode, JournalFields, Superblock, Time, BLOCK_SIZE};
use alloc::{boxed::Box, vec::Vec};
use super::journal::{self, tag, Reader, Writer};
use super::ops::{self, Files, SetAttr};
use crate::block::BlockDevice;
use crate::sync::SpinLock;
use core::sync::atomic::{AtomicBool, Ordering};

/// The simulator can measure checkpoint-only fsync on the same image.
/// Recovery always replays an existing journal, even in that mode.
pub static FEATURE: AtomicBool = AtomicBool::new(true);

pub fn feature() -> bool {
    FEATURE.load(Ordering::Relaxed)
}

/// DEV-297(5c): an fsync's entry carries the fsynced file's pages and those
/// of each file a buffered rename moved, not each dirty file's. The
/// recovered state is then a prefix of the namespace operations, with each
/// file's data at least its last fsync's and no newer than that prefix
/// (design 3.1's statement, which the crash checker applies to these entries,
/// design 3.9). On with the journal; off gives M1's entries.
pub static PER_FILE: AtomicBool = AtomicBool::new(true);

pub fn per_file() -> bool {
    PER_FILE.load(Ordering::Relaxed)
}

/// The files whose pages a per-file entry carries: `ino`, and the file each
/// buffered RENAME record moved, found at its target name in `lookup`'s
/// view (design 3.6: a rename's entry holds its source's bytes), and both
/// files each EXCHANGE record moved.
pub fn entry_files(ino: u64, records: &[u8], lookup: impl Fn(u64, &[u8]) -> Option<u64>) -> Option<Vec<u64>> {
    let mut files = Vec::new();
    files.try_reserve(1).ok()?;
    files.push(ino);
    let mut reader = Reader::new(records);
    while !reader.done() {
        let (record, body) = reader.record()?;
        if record != tag::RENAME && record != tag::EXCHANGE {
            continue;
        }
        let moved = match Record::decode(record, body) {
            Some(Record::Rename { to_dir, to, .. }) => [lookup(to_dir, to), None],
            Some(Record::Exchange { from_dir, from, to_dir, to, .. }) => [lookup(to_dir, to), lookup(from_dir, from)],
            _ => continue,
        };
        for moved in moved.into_iter().flatten() {
            if !files.contains(&moved) {
                files.try_reserve(1).ok()?;
                files.push(moved);
            }
        }
    }
    Some(files)
}

/// Recoveries that applied at least one entry, and the entries applied.
pub static REPLAYS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
pub static REPLAYED_ENTRIES: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
/// Superseded DATA records replays skipped (design 4.1).
pub static REPLAY_SKIPPED_DATA: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
/// Free blocks of the last replay's base checkpoint and of the checkpoint it
/// committed, so the replay reserve (design 4) can be measured.
pub static REPLAY_FREE_BEFORE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
pub static REPLAY_FREE_AFTER: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// One record, borrowing its names and bytes.
#[derive(Clone)]
pub enum Record<'a> {
    Inode { ino: u64, before: Inode, after: Inode },
    Times { ino: u64, atime: Time, mtime: Time, ctime: Time },
    Snapshot { name: &'a [u8], read_only: bool, id: u64 },
    CreateRoot { name: &'a [u8], at: Time, id: u64 },
    RenameRoot { from: &'a [u8], to: &'a [u8] },
    DeleteRoot { name: &'a [u8] },
    Setattr { ino: u64, attrs: SetAttr, at: Time },
    Create { dir: u64, name: &'a [u8], inode: Inode, target: Option<&'a [u8]>, at: Time, ino: u64 },
    Link { ino: u64, dir: u64, name: &'a [u8], at: Time },
    Remove { dir: u64, name: &'a [u8], directory: bool, at: Time },
    Rename { from_dir: u64, from: &'a [u8], to_dir: u64, to: &'a [u8], at: Time },
    Exchange { from_dir: u64, from: &'a [u8], to_dir: u64, to: &'a [u8], at: Time },
    Trim { ino: u64, size: u64 },
    TrimStep { ino: u64 },
    Xattr { ino: u64, name: &'a [u8], value: Option<&'a [u8]>, at: Time },
    Data { ino: u64, offset: u64, mtime: Time, ctime: Time, bytes: &'a [u8] },
    /// DATA whose bytes are block `block` of the entry's run area (M2 5a,
    /// design 3.3), `len` bytes of it, with that block's CRC-32C.
    DataRef { ino: u64, offset: u64, mtime: Time, ctime: Time, len: u32, block: u32, crc: u32 },
}

fn opt_u32(w: &mut Writer<'_>, v: Option<u32>) {
    match v {
        Some(v) => {
            w.u8(1);
            w.u32(v);
        }
        None => w.u8(0),
    }
}
fn opt_time(w: &mut Writer<'_>, v: Option<Time>) {
    match v {
        Some(v) => {
            w.u8(1);
            w.time(v);
        }
        None => w.u8(0),
    }
}
fn get_opt_u32(r: &mut Reader<'_>) -> Option<Option<u32>> {
    match r.u8()? {
        0 => Some(None),
        1 => r.u32().map(Some),
        _ => None,
    }
}
fn get_opt_time(r: &mut Reader<'_>) -> Option<Option<Time>> {
    match r.u8()? {
        0 => Some(None),
        1 => r.time().map(Some),
        _ => None,
    }
}

impl<'a> Record<'a> {
    /// Append the record (tag, length, body).
    pub fn encode(&self, w: &mut Writer<'_>) {
        let at = match self {
            Self::Inode { ino, before, after } => {
                let at = w.begin(tag::INODE);
                w.u64(*ino);
                w.inode(before);
                w.inode(after);
                at
            }
            Self::Times { ino, atime, mtime, ctime } => {
                let at = w.begin(tag::TOUCH);
                w.u64(*ino);
                w.time(*atime);
                w.time(*mtime);
                w.time(*ctime);
                at
            }
            Self::Snapshot { name, read_only, id } => {
                let at = w.begin(tag::SNAPSHOT);
                w.blob(name);
                w.u8(u8::from(*read_only));
                w.u64(*id);
                at
            }
            Self::CreateRoot { name, at: time, id } => {
                let at = w.begin(tag::CREATE_ROOT);
                w.blob(name);
                w.time(*time);
                w.u64(*id);
                at
            }
            Self::RenameRoot { from, to } => {
                let at = w.begin(tag::RENAME_ROOT);
                w.blob(from);
                w.blob(to);
                at
            }
            Self::DeleteRoot { name } => {
                let at = w.begin(tag::DELETE_ROOT);
                w.blob(name);
                at
            }
            Self::Setattr { ino, attrs, at: time } => {
                let at = w.begin(tag::SETATTR);
                w.u64(*ino);
                opt_u32(w, attrs.mode);
                opt_u32(w, attrs.uid);
                opt_u32(w, attrs.gid);
                opt_time(w, attrs.atime);
                opt_time(w, attrs.mtime);
                w.time(*time);
                at
            }
            Self::Create { dir, name, inode, target, at: time, ino } => {
                let at = w.begin(tag::CREATE);
                w.u64(*dir);
                w.blob(name);
                w.inode(inode);
                w.opt_blob(*target);
                w.time(*time);
                w.u64(*ino);
                at
            }
            Self::Link { ino, dir, name, at: time } => {
                let at = w.begin(tag::LINK);
                w.u64(*ino);
                w.u64(*dir);
                w.blob(name);
                w.time(*time);
                at
            }
            Self::Remove { dir, name, directory, at: time } => {
                let at = w.begin(tag::REMOVE);
                w.u64(*dir);
                w.blob(name);
                w.u8(u8::from(*directory));
                w.time(*time);
                at
            }
            Self::Rename { from_dir, from, to_dir, to, at: time } | Self::Exchange { from_dir, from, to_dir, to, at: time } => {
                let at = w.begin(if matches!(self, Self::Exchange { .. }) { tag::EXCHANGE } else { tag::RENAME });
                w.u64(*from_dir);
                w.blob(from);
                w.u64(*to_dir);
                w.blob(to);
                w.time(*time);
                at
            }
            Self::Trim { ino, size } => {
                let at = w.begin(tag::TRIM);
                w.u64(*ino);
                w.u64(*size);
                at
            }
            Self::TrimStep { ino } => {
                let at = w.begin(tag::TRIM_STEP);
                w.u64(*ino);
                at
            }
            Self::Xattr { ino, name, value, at: time } => {
                let at = w.begin(tag::XATTR);
                w.u64(*ino);
                w.blob(name);
                w.opt_blob(*value);
                w.time(*time);
                at
            }
            Self::Data { ino, offset, mtime, ctime, bytes } => {
                let at = w.begin(tag::DATA);
                w.u64(*ino);
                w.u64(*offset);
                w.time(*mtime);
                w.time(*ctime);
                w.blob(bytes);
                at
            }
            Self::DataRef { ino, offset, mtime, ctime, len, block, crc } => {
                let at = w.begin(tag::DATA_REF);
                w.u64(*ino);
                w.u64(*offset);
                w.time(*mtime);
                w.time(*ctime);
                w.u32(*len);
                w.u32(*block);
                w.u32(*crc);
                at
            }
        };
        w.end(at);
    }

    /// Decode one record body; a malformed body is an `Option` miss.
    pub fn decode(record: u8, mut r: Reader<'a>) -> Option<Self> {
        let decoded = match record {
            tag::INODE => Self::Inode { ino: r.u64()?, before: r.inode()?, after: r.inode()? },
            tag::TOUCH => Self::Times { ino: r.u64()?, atime: r.time()?, mtime: r.time()?, ctime: r.time()? },
            tag::SNAPSHOT => Self::Snapshot { name: r.blob()?, read_only: r.u8()? != 0, id: r.u64()? },
            tag::CREATE_ROOT => Self::CreateRoot { name: r.blob()?, at: r.time()?, id: r.u64()? },
            tag::RENAME_ROOT => Self::RenameRoot { from: r.blob()?, to: r.blob()? },
            tag::DELETE_ROOT => Self::DeleteRoot { name: r.blob()? },
            tag::SETATTR => Self::Setattr {
                ino: r.u64()?,
                attrs: SetAttr {
                    mode: get_opt_u32(&mut r)?,
                    uid: get_opt_u32(&mut r)?,
                    gid: get_opt_u32(&mut r)?,
                    atime: get_opt_time(&mut r)?,
                    mtime: get_opt_time(&mut r)?,
                },
                at: r.time()?,
            },
            tag::CREATE => Self::Create {
                dir: r.u64()?,
                name: r.blob()?,
                inode: r.inode()?,
                target: r.opt_blob()?,
                at: r.time()?,
                ino: r.u64()?,
            },
            tag::LINK => Self::Link { ino: r.u64()?, dir: r.u64()?, name: r.blob()?, at: r.time()? },
            tag::REMOVE => Self::Remove { dir: r.u64()?, name: r.blob()?, directory: r.u8()? != 0, at: r.time()? },
            tag::RENAME => Self::Rename {
                from_dir: r.u64()?,
                from: r.blob()?,
                to_dir: r.u64()?,
                to: r.blob()?,
                at: r.time()?,
            },
            tag::EXCHANGE => Self::Exchange {
                from_dir: r.u64()?,
                from: r.blob()?,
                to_dir: r.u64()?,
                to: r.blob()?,
                at: r.time()?,
            },
            tag::TRIM => Self::Trim { ino: r.u64()?, size: r.u64()? },
            tag::TRIM_STEP => Self::TrimStep { ino: r.u64()? },
            tag::XATTR => Self::Xattr { ino: r.u64()?, name: r.blob()?, value: r.opt_blob()?, at: r.time()? },
            tag::DATA => Self::Data {
                ino: r.u64()?,
                offset: r.u64()?,
                mtime: r.time()?,
                ctime: r.time()?,
                bytes: r.blob()?,
            },
            tag::DATA_REF => Self::DataRef {
                ino: r.u64()?,
                offset: r.u64()?,
                mtime: r.time()?,
                ctime: r.time()?,
                len: r.u32()?,
                block: r.u32()?,
                crc: r.u32()?,
            },
            _ => return None,
        };
        r.done().then_some(decoded)
    }

    /// Apply the record to `files` through the same Files operation the
    /// open generation ran, checking the results it recorded.
    pub fn apply<S: NodeStore>(&self, files: &mut Files<'_, S>, device: &dyn BlockDevice) -> Result<(), ops::Error> {
        match *self {
            Self::Inode { ino, ref before, ref after } => {
                if after.size > before.size {
                    while files.pending_trim(ino).is_some_and(|recorded| after.size > recorded) {
                        files.trim_step(ino)?;
                    }
                }
                let mut inode = files.stored_inode(ino)?;
                merge_inode(&mut inode, before, after);
                files.put_inode(ino, inode)
            }
            Self::Times { ino, atime, mtime, ctime } => {
                let mut inode = files.stored_inode(ino)?;
                inode.atime = atime;
                inode.mtime = mtime;
                inode.ctime = ctime;
                files.put_inode(ino, inode)
            }
            Self::Snapshot { name, read_only, id } => {
                if files.snapshot(name, read_only)? == id { Ok(()) } else { Err(ops::Error::EIO) }
            }
            Self::CreateRoot { name, at, id } => {
                if files.create_empty_root(name, at)? == id { Ok(()) } else { Err(ops::Error::EIO) }
            }
            Self::RenameRoot { from, to } => files.rename_root(from, to),
            Self::DeleteRoot { name } => files.delete_root(name),
            Self::Setattr { ino, ref attrs, at } => files.setattr(ino, attrs, at),
            Self::Create { dir, name, inode, target, at, ino } => {
                let created = files.create_node_prepared(dir, name, inode, target, at, |_, _| Ok(()))?;
                if created == ino { Ok(()) } else { Err(ops::Error::EIO) }
            }
            Self::Link { ino, dir, name, at } => files.link(ino, dir, name, at),
            Self::Remove { dir, name, directory: true, at } => files.rmdir(dir, name, at),
            Self::Remove { dir, name, directory: false, at } => files.unlink(dir, name, at),
            Self::Rename { from_dir, from, to_dir, to, at } => files.rename(from_dir, from, to_dir, to, at),
            Self::Exchange { from_dir, from, to_dir, to, at } => files.exchange(from_dir, from, to_dir, to, at),
            Self::Trim { ino, size } => {
                let nblocks = files.trim(ino, size)?;
                let mut inode = files.stored_inode(ino)?;
                inode.nblocks = nblocks;
                files.put_inode(ino, inode)
            }
            Self::TrimStep { ino } => files.trim_step(ino).map(|_| ()),
            Self::Xattr { ino, name, value, at } => files.apply_xattr(ino, name, value, at),
            Self::Data { ino, offset, mtime, ctime, bytes } => apply_data(files, device, ino, offset, mtime, ctime, bytes),
            // Its bytes are in the run area: `apply_payload` reads them.
            Self::DataRef { .. } => Err(ops::Error::EIO),
        }
    }
}

fn apply_data<S: NodeStore>(files: &mut Files<'_, S>, device: &dyn BlockDevice, ino: u64, offset: u64, mtime: Time,
    ctime: Time, bytes: &[u8]) -> Result<(), ops::Error> {
    files.write(device, ino, offset, bytes, mtime)?;
    if ctime != mtime {
        let mut inode = files.stored_inode(ino)?;
        inode.ctime = ctime;
        files.put_inode(ino, inode)?;
    }
    Ok(())
}

/// Whether each DATA_REF record of `payload` finds its block in the run area
/// starting at device block `runs` with the CRC it recorded (design 3.4).
/// Run blocks are read one at a time into one buffer.
pub fn runs_present(device: &dyn BlockDevice, runs: u64, run_blocks: u32, payload: &[u8]) -> Result<bool, commit::Error> {
    if run_blocks == 0 {
        return Ok(true);
    }
    let mut block = Vec::new();
    block.try_reserve_exact(BLOCK_SIZE).map_err(|_| nomem())?;
    block.resize(BLOCK_SIZE, 0);
    let mut reader = Reader::new(payload);
    while !reader.done() {
        let (record, body) = reader.record().ok_or(commit::Error::EIO)?;
        if record != tag::DATA_REF {
            continue;
        }
        let Some(Record::DataRef { block: index, crc, .. }) = Record::decode(record, body) else {
            return Err(commit::Error::EIO);
        };
        if index >= run_blocks {
            return Ok(false);
        }
        commit::read_into(device, runs + u64::from(index), &mut block)?;
        if super::crc32c::checksum(&block) != crc {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The fields an INODE record changed; nblocks follows the extents.
pub fn merge_inode(current: &mut Inode, before: &Inode, after: &Inode) {
    macro_rules! merge {
        ($($field:ident),*) => { $(if after.$field != before.$field { current.$field = after.$field; })* };
    }
    merge!(mode, nlink, uid, gid, size, parent, rdev, next_index, created_generation,
        atime, mtime, ctime, btime, flags, acl);
}

/// The DATA records a replay skips (design 4.1): each one a later DATA
/// record of the same file page supersedes with no change of that file's
/// size, and no create of its inode number, between them. The later
/// record carries the page's bytes at its own time, which cover the
/// earlier record's (the size did not shrink), and sets mtime and ctime
/// itself, so applying only the later one leaves the same file. Records
/// are numbered by their position in the prefix (ordinals).
pub struct Supersede {
    ordinals: Vec<u64>,
    next: usize,
    at: u64,
}

impl Supersede {
    /// Whether the record at the next ordinal is skipped.
    fn skip(&mut self) -> bool {
        let at = self.at;
        self.at += 1;
        while self.ordinals.get(self.next).is_some_and(|&o| o < at) {
            self.next += 1;
        }
        self.ordinals.get(self.next) == Some(&at)
    }
}

fn nomem() -> commit::Error {
    commit::Error::BlockRead(crate::block::BlockError::OutOfMemory)
}

fn ops_error(error: ops::Error) -> commit::Error {
    if error == ops::Error::ENOMEM { nomem() } else { commit::Error::EIO }
}

/// The first replay pass: read the prefix and find the superseded DATA
/// records. Allocation refusal is ENOMEM.
fn supersede(device: &dyn BlockDevice, chosen: &Superblock) -> Result<Supersede, commit::Error> {
    // (ino, page, ordinal) per DATA record; (ino, ordinal, first page) per
    // record that ends the runs of the file's pages from `first page` on: a
    // shrink (an INODE size decrease or a TRIM) from the page it cuts, and a
    // trim step or a create of the ino number from page 0. Growth ends no
    // run: it cannot make a later record of a page shorter than an earlier.
    let mut data: Vec<(u64, u64, u64)> = Vec::new();
    let mut barriers: Vec<(u64, u64, u64)> = Vec::new();
    let page_of = |size: u64| size / BLOCK_SIZE as u64;
    let mut ordinal = 0u64;
    journal::scan(
        chosen.journal_blocks,
        chosen.fs_uuid,
        cursor(chosen),
        nomem,
        |block, bytes| commit::read_into(device, chosen.journal_start + block, bytes),
        |header, payload, _, runs| {
            // The prefix ends where replay's ends (a run area missing data).
            if !runs_present(device, chosen.journal_start + runs, header.run_blocks(), payload)? {
                return Ok(false);
            }
            let mut reader = Reader::new(payload);
            while !reader.done() {
                let (record, body) = reader.record().ok_or(commit::Error::EIO)?;
                let barrier = match Record::decode(record, body).ok_or(commit::Error::EIO)? {
                    Record::Data { ino, offset, .. } | Record::DataRef { ino, offset, .. } => {
                        data.try_reserve(1).map_err(|_| nomem())?;
                        data.push((ino, offset / BLOCK_SIZE as u64, ordinal));
                        None
                    }
                    Record::Inode { ino, before, after } if after.size < before.size => Some((ino, page_of(after.size))),
                    Record::Trim { ino, size } => Some((ino, page_of(size))),
                    Record::TrimStep { ino } | Record::Create { ino, .. } => Some((ino, 0)),
                    _ => None,
                };
                if let Some((ino, first)) = barrier {
                    barriers.try_reserve(1).map_err(|_| nomem())?;
                    barriers.push((ino, ordinal, first));
                }
                ordinal += 1;
            }
            Ok(true)
        },
    )?;
    data.sort_unstable();
    barriers.sort_unstable();
    let mut ordinals = Vec::new();
    ordinals.try_reserve_exact(data.len()).map_err(|_| nomem())?;
    for pair in data.windows(2) {
        let ((ino, page, earlier), (next_ino, next_page, later)) = (pair[0], pair[1]);
        if (ino, page) != (next_ino, next_page) {
            continue;
        }
        // The barriers of `ino` between the two records, in ordinal order.
        let from = barriers.partition_point(|&(b, at, _)| (b, at) <= (ino, earlier));
        let ended = barriers[from..].iter()
            .take_while(|&&(b, at, _)| (b, at) < (ino, later))
            .any(|&(_, _, first)| first <= page);
        if !ended {
            ordinals.push(earlier);
        }
    }
    ordinals.sort_unstable();
    Ok(Supersede { ordinals, next: 0, at: 0 })
}

/// What one entry's application did: records applied, DATA records
/// superseded (design 4.1), and leading namespace records the checkpoint
/// already contained (design 3.7).
#[derive(Clone, Copy, Debug, Default)]
pub struct Applied {
    pub applied: usize,
    pub skipped: usize,
    pub contained: usize,
}

/// Apply one entry's payload: its records, in order, without the first
/// `contained` namespace records (the checkpoint holds them) and without the
/// DATA records `skip` supersedes.
pub fn apply_payload<S: NodeStore>(
    files: &mut Files<'_, S>,
    device: &dyn BlockDevice,
    payload: &[u8],
    skip: &mut Supersede,
    contained: u64,
    runs: u64,
) -> Result<Applied, ops::Error> {
    let mut reader = Reader::new(payload);
    let mut done = Applied::default();
    let mut block = Vec::new();
    while !reader.done() {
        let (record, body) = reader.record().ok_or(ops::Error::EIO)?;
        let record = Record::decode(record, body).ok_or(ops::Error::EIO)?;
        let superseded = skip.skip();
        if !matches!(record, Record::Data { .. } | Record::DataRef { .. }) && (done.contained as u64) < contained {
            done.contained += 1;
            continue;
        }
        if superseded {
            done.skipped += 1;
            continue;
        }
        match record {
            Record::DataRef { ino, offset, mtime, ctime, len, block: index, .. } => {
                if block.is_empty() {
                    block.try_reserve_exact(BLOCK_SIZE).map_err(|_| ops::Error::ENOMEM)?;
                    block.resize(BLOCK_SIZE, 0);
                }
                let len = len as usize;
                if len > BLOCK_SIZE {
                    return Err(ops::Error::EIO);
                }
                commit::read_into(device, runs + u64::from(index), &mut block).map_err(|_| ops::Error::EIO)?;
                apply_data(files, device, ino, offset, mtime, ctime, &block[..len])?;
            }
            _ => record.apply(files, device)?,
        }
        done.applied += 1;
    }
    Ok(done)
}

/// Where a checkpoint's entries start (design 3.7).
fn cursor(chosen: &Superblock) -> journal::Cursor {
    journal::Cursor { head: chosen.journal_head, seq: chosen.journal_seq, record: chosen.journal_record }
}

/// What a recovery replay did (design 3.2).
#[derive(Clone, Copy, Debug, Default)]
pub struct Replayed {
    pub entries: u64,
    pub records: u64,
    /// Superseded DATA records not applied (design 4.1).
    pub skipped: u64,
    pub end: Option<journal::ScanEnd>,
    /// The cursor after the last entry applied.
    pub next: journal::Cursor,
}

/// A writable view of `chosen`'s ROOT `root`, on the heap. Out of line:
/// built in place, the view would stay in the replay's frames, which run on
/// the boot stack during mount recovery.
#[inline(never)]
fn heap_view<'d>(device: &'d dyn BlockDevice, chosen: &Superblock, root: u64)
    -> Result<Box<Files<'d, commit::DeviceStore<'d>>>, commit::Error>
{
    let mut files = Files::new(commit::DeviceStore(device), chosen, root, true).map_err(ops_error)?;
    files.set_journal_replay();
    Box::try_new(files).map_err(|_| nomem())
}

/// Apply the journal of the durable checkpoint `chosen` to a writable view
/// of it, in memory. There is no view when no entry applies.
#[allow(clippy::type_complexity)]
pub fn replay_view<'d>(
    device: &'d dyn BlockDevice,
    chosen: &Superblock,
) -> Result<(Option<Box<Files<'d, commit::DeviceStore<'d>>>>, Replayed), commit::Error> {
    let mut done = Replayed { next: cursor(chosen), ..Replayed::default() };
    if chosen.incompat & format::INCOMPAT_JOURNAL == 0 {
        return Ok((None, done));
    }
    let mut skip = supersede(device, chosen)?;
    let mut files: Option<Box<Files<'d, commit::DeviceStore<'d>>>> = None;
    let (end, next) = journal::scan(
        chosen.journal_blocks,
        chosen.fs_uuid,
        cursor(chosen),
        nomem,
        |block, bytes| commit::read_into(device, chosen.journal_start + block, bytes),
        |header, payload, contained, runs| {
            let runs = chosen.journal_start + runs;
            if !runs_present(device, runs, header.run_blocks(), payload)? {
                return Ok(false);
            }
            if files.is_none() {
                files = Some(heap_view(device, chosen, header.root)?);
            }
            let view = files.as_mut().ok_or(commit::Error::EIO)?;
            let applied = apply_payload(view, device, payload, &mut skip, contained, runs).map_err(ops_error)?;
            if (applied.applied + applied.skipped + applied.contained) as u64 != u64::from(header.records)
                || applied.contained as u64 != contained
            {
                return Err(commit::Error::EIO);
            }
            done.entries += 1;
            done.records += applied.applied as u64;
            done.skipped += applied.skipped as u64;
            Ok(true)
        },
    )?;
    done.end = Some(end);
    done.next = next;
    Ok((files, done))
}

/// Replay the journal of the durable checkpoint `chosen` onto it and, when
/// any entry applied, commit the result as checkpoint `chosen + 1` (whose
/// superblock names the cursor after the last entry applied), so the mount
/// starts from a checkpoint with an empty journal. Without a journal, or with no entry,
/// `chosen` is returned unchanged.
pub fn replay(device: &dyn BlockDevice, chosen: Superblock) -> Result<(Superblock, Replayed), commit::Error> {
    let (files, done) = replay_view(device, &chosen)?;
    let Some(mut files) = files else { return Ok((chosen, done)) };
    REPLAYS.fetch_add(1, Ordering::Relaxed);
    REPLAYED_ENTRIES.fetch_add(done.entries, Ordering::Relaxed);
    REPLAY_SKIPPED_DATA.fetch_add(done.skipped, Ordering::Relaxed);
    let mut committer = Committer::new(chosen.clone());
    committer.set_journal(JournalFields {
        start: chosen.journal_start,
        blocks: chosen.journal_blocks,
        seq: done.next.seq,
        head: done.next.head,
        record: done.next.record,
    });
    let sb = files.fsync(device, &mut committer).map_err(|_| commit::Error::EIO)?;
    REPLAY_FREE_BEFORE.store(chosen.free_blocks, Ordering::Relaxed);
    REPLAY_FREE_AFTER.store(sb.free_blocks, Ordering::Relaxed);
    Ok((sb, done))
}

/// A read-only mount's view of a device after a replay in memory (design
/// 3.1, review Minor 7 on #3594): writes land in RAM, reads return a written
/// sector or else the device's. Writes do not reach the device. The overlay has
/// its own identity, so its cache entries and mount registry are its own;
/// `hold` keeps what the mount must keep alive with it (a pin of the
/// replay's base generation on the device's registry, so no writer reuses
/// a block the overlay still reads through to).
pub struct MemoryOverlay {
    inner: alloc::sync::Arc<dyn BlockDevice>,
    sectors: SpinLock<super::ordered::OrderedMap<u64, alloc::boxed::Box<[u8]>>>,
    hold: SpinLock<Option<alloc::boxed::Box<dyn Send + Sync>>>,
}

impl MemoryOverlay {
    pub fn new(inner: alloc::sync::Arc<dyn BlockDevice>) -> Self {
        Self { inner, sectors: SpinLock::new(super::ordered::OrderedMap::new()), hold: SpinLock::new(None) }
    }
    pub fn hold(&self, keep: alloc::boxed::Box<dyn Send + Sync>) {
        // A replaced hold is dropped after the guard: a pin takes its registry lock.
        let replaced = self.hold.lock().replace(keep);
        drop(replaced);
    }
    /// Sectors held in memory.
    pub fn sectors(&self) -> usize {
        self.sectors.lock().len()
    }
}

impl BlockDevice for MemoryOverlay {
    fn stacked(&self) -> bool {
        self.inner.stacked()
    }
    fn read_block(&self, block_num: u64, buf: &mut [u8]) -> Result<(), crate::block::BlockError> {
        let size = self.inner.block_size();
        if let Some(sector) = self.sectors.lock().get(&block_num) {
            buf.get_mut(..size).ok_or(crate::block::BlockError::IoError)?.copy_from_slice(sector);
            return Ok(());
        }
        self.inner.read_block(block_num, buf)
    }
    fn read_blocks(&self, start_block: u64, block_count: usize, buf: &mut [u8]) -> Result<(), crate::block::BlockError> {
        let size = self.inner.block_size();
        let end = start_block.checked_add(block_count as u64).ok_or(crate::block::BlockError::IoError)?;
        if buf.len() < block_count.saturating_mul(size) {
            return Err(crate::block::BlockError::IoError);
        }
        let any = self.sectors.lock().range(start_block..end).next().is_some();
        if !any {
            return self.inner.read_blocks(start_block, block_count, buf);
        }
        for i in 0..block_count {
            self.read_block(start_block + i as u64, &mut buf[i * size..(i + 1) * size])?;
        }
        Ok(())
    }
    fn write_block(&self, block_num: u64, buf: &[u8]) -> Result<(), crate::block::BlockError> {
        let size = self.inner.block_size();
        let bytes = buf.get(..size).ok_or(crate::block::BlockError::IoError)?;
        if block_num >= self.inner.num_blocks() {
            return Err(crate::block::BlockError::OutOfBounds);
        }
        let mut copy = Vec::new();
        copy.try_reserve_exact(size).map_err(|_| crate::block::BlockError::OutOfMemory)?;
        copy.extend_from_slice(bytes);
        self.sectors.lock().put(block_num, copy.into_boxed_slice()).map_err(|_| crate::block::BlockError::OutOfMemory)?;
        Ok(())
    }
    fn block_size(&self) -> usize {
        self.inner.block_size()
    }
    fn num_blocks(&self) -> u64 {
        self.inner.num_blocks()
    }
    fn flush(&self) -> Result<(), crate::block::BlockError> {
        Ok(())
    }
}

/// Convert an offline v1 volume (design 2.1): one JOURNAL extent
/// allocated like any other, published by one checkpoint whose superblock
/// sets incompat JOURNAL and names the region. No superblock is returned when
/// the free space holds no contiguous run of `blocks` (review Minor 4 on
/// #3594): the volume stays v1, unwritten.
pub fn add_region(device: &dyn BlockDevice, chosen: Superblock, blocks: u64) -> Result<Option<Superblock>, commit::Error> {
    use super::txn::Error as TxnError;
    if chosen.journal().is_some() || chosen.ro_compat & !format::RO_COMPAT_KNOWN != 0 {
        return Err(commit::Error::ReadOnly);
    }
    let store = commit::DeviceStore(device);
    let generation = chosen.generation.checked_add(1).ok_or(commit::Error::InvalidGeneration)?;
    let mut txn = super::txn::Transaction::new(&store, chosen.space_root, generation)
        .map_err(|_| commit::Error::EIO)?;
    let start = match txn.allocate_journal(blocks) {
        Ok(start) => start,
        Err(TxnError::Invalid | TxnError::Space(super::space::Error::ENOSPC)) => return Ok(None),
        Err(_) => return Err(commit::Error::EIO),
    };
    let fields = JournalFields { start, blocks, seq: 1, head: 0, record: 0 };
    initialize_region(device, fields)?;
    let mut committer = Committer::new(chosen);
    committer.set_journal(fields);
    let data: alloc::collections::BTreeMap<u64, Vec<u8>> = alloc::collections::BTreeMap::new();
    committer.commit(device, &mut txn, &data).map(Some)
}

/// Clear stale records before publishing a journal over previously used blocks.
pub fn initialize_region(device: &dyn BlockDevice, fields: JournalFields) -> Result<(), commit::Error> {
    let zero = [0; BLOCK_SIZE];
    for block in fields.start..fields.start + fields.blocks {
        commit::write_run(device, block, &zero)?;
    }
    Ok(())
}

/// The bytes of one page of a file for a DATA record: the page cut at the
/// file's size.
pub fn page_extent(offset: u64, size: u64) -> usize {
    (size.saturating_sub(offset)).min(BLOCK_SIZE as u64) as usize
}
