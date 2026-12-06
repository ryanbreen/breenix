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
use super::format::{self, Inode, Superblock, Time, BLOCK_SIZE};
use super::journal::{self, tag, Reader, Writer};
use super::ops::{self, Files, SetAttr};
use crate::block::BlockDevice;
use core::sync::atomic::{AtomicBool, Ordering};

/// The mount feature (design 2.1): a writable mount gives a v1 volume a
/// journal region and uses it for fsync. Off in the kernel until M1 lands.
pub static FEATURE: AtomicBool = AtomicBool::new(false);

pub fn feature() -> bool {
    FEATURE.load(Ordering::Relaxed)
}

/// Recoveries that applied at least one entry, and the entries applied.
pub static REPLAYS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
pub static REPLAYED_ENTRIES: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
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
    Trim { ino: u64, size: u64 },
    TrimStep { ino: u64 },
    Xattr { ino: u64, name: &'a [u8], value: Option<&'a [u8]>, at: Time },
    Data { ino: u64, offset: u64, mtime: Time, ctime: Time, bytes: &'a [u8] },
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
            Self::Rename { from_dir, from, to_dir, to, at: time } => {
                let at = w.begin(tag::RENAME);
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
            Self::Trim { ino, size } => {
                let nblocks = files.trim(ino, size)?;
                let mut inode = files.stored_inode(ino)?;
                inode.nblocks = nblocks;
                files.put_inode(ino, inode)
            }
            Self::TrimStep { ino } => files.trim_step(ino).map(|_| ()),
            Self::Xattr { ino, name, value, at } => files.xattr(ino, name, value, at),
            Self::Data { ino, offset, mtime, ctime, bytes } => {
                files.write(device, ino, offset, bytes, mtime)?;
                if ctime != mtime {
                    let mut inode = files.stored_inode(ino)?;
                    inode.ctime = ctime;
                    files.put_inode(ino, inode)?;
                }
                Ok(())
            }
        }
    }
}

/// The fields an INODE record changed; nblocks follows the extents.
pub fn merge_inode(current: &mut Inode, before: &Inode, after: &Inode) {
    macro_rules! merge {
        ($($field:ident),*) => { $(if after.$field != before.$field { current.$field = after.$field; })* };
    }
    merge!(mode, nlink, uid, gid, size, parent, rdev, next_index, created_generation,
        atime, mtime, ctime, btime);
}

/// Apply one entry's payload: its records, in order.
pub fn apply_payload<S: NodeStore>(
    files: &mut Files<'_, S>,
    device: &dyn BlockDevice,
    payload: &[u8],
) -> Result<usize, ops::Error> {
    let mut reader = Reader::new(payload);
    let mut applied = 0;
    while !reader.done() {
        let (record, body) = reader.record().ok_or(ops::Error::EIO)?;
        Record::decode(record, body).ok_or(ops::Error::EIO)?.apply(files, device)?;
        applied += 1;
    }
    Ok(applied)
}

/// What a recovery replay did (design 3.2).
#[derive(Clone, Copy, Debug, Default)]
pub struct Replayed {
    pub entries: u64,
    pub records: u64,
    pub end: Option<journal::ScanEnd>,
}


/// Replay the journal of the durable checkpoint `chosen` onto it and, when
/// any entry applied, commit the result as checkpoint `chosen + 1` (whose
/// superblock names the next sequence number), so the mount starts from a
/// checkpoint with an empty journal. Without a journal, or with no entry,
/// `chosen` is returned unchanged.
pub fn replay(device: &dyn BlockDevice, chosen: Superblock) -> Result<(Superblock, Replayed), commit::Error> {
    let mut done = Replayed::default();
    if chosen.incompat & format::INCOMPAT_JOURNAL == 0 {
        return Ok((chosen, done));
    }
    let mut files: Option<Files<'_, commit::DeviceStore<'_>>> = None;
    let mut failed = None;
    let (end, next_seq) = journal::scan(
        chosen.journal_blocks,
        chosen.fs_uuid,
        chosen.generation,
        chosen.journal_seq,
        |block, bytes| commit::read_into(device, chosen.journal_start + block, bytes),
        |header, payload| {
            if failed.is_some() {
                return Ok(());
            }
            if files.is_none() {
                match Files::new(commit::DeviceStore(device), &chosen, header.root, true) {
                    Ok(view) => files = Some(view),
                    Err(error) => {
                        failed = Some(error);
                        return Ok(());
                    }
                }
            }
            match apply_payload(files.as_mut().expect("replay view"), device, payload) {
                Ok(records) => {
                    done.entries += 1;
                    done.records += records as u64;
                }
                Err(error) => failed = Some(error),
            }
            Ok(())
        },
    )?;
    done.end = Some(end);
    if failed.is_some() {
        return Err(commit::Error::EIO);
    }
    let Some(mut files) = files else { return Ok((chosen, done)) };
    REPLAYS.fetch_add(1, Ordering::Relaxed);
    REPLAYED_ENTRIES.fetch_add(done.entries, Ordering::Relaxed);
    let mut committer = Committer::new(chosen.clone());
    committer.set_journal(chosen.journal_start, chosen.journal_blocks, next_seq);
    let sb = files.fsync(device, &mut committer).map_err(|_| commit::Error::EIO)?;
    REPLAY_FREE_BEFORE.store(chosen.free_blocks, Ordering::Relaxed);
    REPLAY_FREE_AFTER.store(sb.free_blocks, Ordering::Relaxed);
    Ok((sb, done))
}

/// Give a v1 volume its journal region (design 2.1): one JOURNAL extent
/// allocated like any other, published by one checkpoint whose superblock
/// sets incompat JOURNAL and names the region.
pub fn add_region(device: &dyn BlockDevice, chosen: Superblock, blocks: u64) -> Result<Superblock, commit::Error> {
    let store = commit::DeviceStore(device);
    let mut txn = super::txn::Transaction::new(&store, chosen.space_root, chosen.generation + 1)
        .map_err(|_| commit::Error::EIO)?;
    let start = txn.allocate_journal(blocks).map_err(|_| commit::Error::EIO)?;
    let mut committer = Committer::new(chosen.clone());
    committer.set_journal(start, blocks, 1);
    let data: alloc::collections::BTreeMap<u64, alloc::vec::Vec<u8>> = alloc::collections::BTreeMap::new();
    committer.commit(device, &mut txn, &data)
}

/// The bytes of one page of a file for a DATA record: the page cut at the
/// file's size.
pub fn page_extent(offset: u64, size: u64) -> usize {
    (size.saturating_sub(offset)).min(BLOCK_SIZE as u64) as usize
}
