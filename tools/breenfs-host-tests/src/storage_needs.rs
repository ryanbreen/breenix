//! DEV-618 K35, K36 and K46: BreenFS keeps inode flags (ioctl_iflags(2))
//! across a remount and in its journal's INODE records, marks a volume that
//! holds them with incompat INODE_FLAGS, maps a file's blocks for FIEMAP
//! (ioctl_fiemap(2)), and exchanges two names as one unit (renameat2(2)
//! RENAME_EXCHANGE).
use super::*;
use super::fill_interface::{superblock, Disk, YieldWait};
use super::super::commit::DeviceStore;
use super::super::journal::{tag, Reader, Writer};
use super::super::journal_apply::{entry_files, merge_inode, Record};

const ROOT_DIR: u64 = 2;
const IMMUTABLE: u32 = 0x10;
const APPEND: u32 = 0x20;
const NODUMP: u32 = 0x40;
const SYNC: u32 = 8;
const NOATIME: u32 = 0x80;
const DIRSYNC: u32 = 0x1_0000;

fn formatted(id: u8) -> Arc<Disk> {
    let disk = Arc::new(Disk::new());
    let sb = superblock(id);
    let mut files = Files::format(DeviceStore(disk.as_ref()), &sb).unwrap();
    files.fsync(disk.as_ref(), &mut Committer::format(sb)).unwrap();
    drop(files);
    disk
}

fn mount(disk: &Arc<Disk>, id: usize) -> Arc<BreenFs<YieldWait>> {
    BreenFs::mount_writable(disk.clone(), Arc::new(BufferCache::new(YieldWait)), id, 1).unwrap()
}

fn write_at(fs: &BreenFs<YieldWait>, node: &VNode, offset: u64, bytes: &[u8]) {
    let req = WriteReq { at: WriteAt::Offset(offset), limit: u64::MAX, clear_setid: false };
    assert_eq!(fs.write(node, req, bytes).unwrap().bytes, bytes.len());
}

#[test]
fn inode_flags_survive_a_remount_and_mark_the_volume() {
    let disk = formatted(0x61);
    let fs = mount(&disk, 3_618_001);
    let ino = fs.create(ROOT_DIR, b"kept", NewNode::Regular { attrs: InodeAttrs::new(0o644, 0, 0) }).unwrap();
    assert_eq!(fs.inode_flags(), IMMUTABLE | APPEND | NODUMP | NOATIME | SYNC | DIRSYNC);
    assert_eq!(fs.getattr(ino).unwrap().flags, 0);
    // A stale expectation leaves the flags as they were; an unknown flag is refused.
    assert_eq!(fs.set_inode_flags(ino, APPEND, IMMUTABLE), Err(Errno(EAGAIN)));
    assert_eq!(fs.set_inode_flags(ino, 0, 0x100), Err(Errno(EINVAL)));
    assert_eq!(fs.getattr(ino).unwrap().flags, 0);
    let before = fs.getattr(ino).unwrap().times.ctime;
    fs.set_inode_flags(ino, 0, APPEND | NODUMP).unwrap();
    let attrs = fs.getattr(ino).unwrap();
    assert_eq!(attrs.flags, APPEND | NODUMP);
    assert!((attrs.times.ctime.sec, attrs.times.ctime.nsec) >= (before.sec, before.nsec));
    assert_eq!(fs.inner.state.lock().durable.incompat & format::INCOMPAT_INODE_FLAGS, 0);
    fs.sync().unwrap();
    fs.sync().unwrap();
    drop(fs);

    let fs = mount(&disk, 3_618_002);
    assert_eq!(fs.getattr(ino).unwrap().flags, APPEND | NODUMP);
    assert_ne!(fs.inner.state.lock().durable.incompat & format::INCOMPAT_INODE_FLAGS, 0,
        "a checkpoint holding a flagged inode must set incompat INODE_FLAGS");
    // Clearing the flags keeps the bit: an older reader still refuses.
    fs.set_inode_flags(ino, APPEND | NODUMP, 0).unwrap();
    fs.sync().unwrap();
    fs.sync().unwrap();
    drop(fs);
    let fs = mount(&disk, 3_618_003);
    assert_eq!(fs.getattr(ino).unwrap().flags, 0);
    assert_ne!(fs.inner.state.lock().durable.incompat & format::INCOMPAT_INODE_FLAGS, 0);
}

/// ioctl_iflags(2): the write itself refuses what the flags forbid, for a
/// system call no longer asks for the attributes before each one.
#[test]
fn a_write_refuses_what_the_flags_forbid() {
    let disk = formatted(0x63);
    let fs = mount(&disk, 3_618_005);
    assert!(fs.write_checks_flags());
    let ino = fs.create(ROOT_DIR, b"log", NewNode::Regular { attrs: InodeAttrs::new(0o644, 0, 0) }).unwrap();
    let node = fs.open(ino).unwrap();
    let write = |at| fs.write(&node, WriteReq { at, limit: u64::MAX, clear_setid: false }, b"more").map_err(|e| e.errno());
    // The first write of a new file has a path of its own.
    fs.set_inode_flags(ino, 0, IMMUTABLE).unwrap();
    assert_eq!((write(WriteAt::Offset(0)), write(WriteAt::Append)), (Err(Errno(EPERM)), Err(Errno(EPERM))));
    fs.set_inode_flags(ino, IMMUTABLE, APPEND).unwrap();
    assert_eq!(write(WriteAt::Offset(0)), Err(Errno(EPERM)));
    assert_eq!(write(WriteAt::Append).unwrap().bytes, 4);
    assert_eq!(write(WriteAt::Offset(0)), Err(Errno(EPERM)));
    fs.set_inode_flags(ino, APPEND, 0).unwrap();
    assert_eq!(write(WriteAt::Offset(0)).unwrap().bytes, 4);
    assert_eq!(fs.getattr(ino).unwrap().size, 4);
}

/// mmap(2): a shared writable mapping of an append-only file is refused
/// (EACCES), so both mapping publications report the file's APPEND flag.
#[test]
fn mapping_publication_reports_an_append_only_file() {
    let disk = formatted(0x62);
    let fs = mount(&disk, 3_618_004);
    let ino = fs.create(ROOT_DIR, b"log", NewNode::Regular { attrs: InodeAttrs::new(0o644, 0, 0) }).unwrap();
    let node = fs.open(ino).unwrap();
    write_at(&fs, &node, 0, &[7; 4096]);
    fs.set_inode_flags(ino, 0, APPEND).unwrap();
    fs.sync().unwrap();
    fs.sync().unwrap();
    let mut shared = None;
    fs.mapping_io(&node).unwrap().publish(&mut |append_only| { shared = Some(append_only); Ok(()) }).unwrap();
    assert_eq!(shared, Some(true), "MappingIo::publish must report APPEND");
    let mut private = None;
    let published = fs.try_publish_lazy_private(&node, &mut |append_only| { private = Some(append_only); Ok(()) });
    assert_eq!(published, Ok(true), "a settled regular file takes the lazy private path");
    assert_eq!(private, Some(true), "a lazy private publication must report APPEND");
}

/// The format stores flags at INODE bytes 112..116, refuses flags it does
/// not define, and a journal INODE record replays a flags change.
#[test]
fn the_inode_codec_and_journal_merge_carry_flags() {
    let inode = Inode { mode: 0o100644, nlink: 1, flags: IMMUTABLE | NODUMP, ..Inode::default() };
    let bytes = inode.encode();
    assert_eq!(bytes[112..116], (IMMUTABLE | NODUMP).to_le_bytes());
    assert_eq!(Inode::decode(&bytes), Ok(inode));
    let mut unknown = bytes;
    unknown[112] |= 0x01;
    assert!(Inode::decode(&unknown).is_err(), "an undefined flag must not decode");
    let mut padding = bytes;
    padding[120] = 1;
    assert!(Inode::decode(&padding).is_err(), "bytes 120..128 stay zero");

    let before = Inode { flags: 0, ..inode };
    let after = Inode { flags: APPEND, ..inode };
    let mut current = before;
    merge_inode(&mut current, &before, &after);
    assert_eq!(current.flags, APPEND, "replay of an INODE record must carry its flags change");
    // The frozen-generation replay onto N+1 (vfs.rs Change::Inode) too.
    let mut replayed = before;
    super::merge_inode(&mut replayed, &before, &after);
    assert_eq!(replayed.flags, APPEND, "N+1 replay must carry a flags change made while N was frozen");
}

/// FIEMAP's runs: stored blocks map to device bytes, a dirty page not yet
/// allocated has no device byte, holes have no run, and the limit bounds the list.
#[test]
fn map_extents_reports_stored_runs_dirty_pages_and_holes() {
    let disk = formatted(0x62);
    let fs = mount(&disk, 3_618_004);
    let ino = fs.create(ROOT_DIR, b"mapped", NewNode::Regular { attrs: InodeAttrs::new(0o644, 0, 0) }).unwrap();
    let file = fs.open(ino).unwrap();
    let block = BLOCK_SIZE as u64;
    write_at(&fs, &file, 0, &[b'a'; 2 * BLOCK_SIZE]);
    fs.fsync(&file, false).unwrap();
    // A hole at blocks 2..5, then a dirty page at block 5.
    write_at(&fs, &file, 5 * block, &[b'b'; BLOCK_SIZE]);

    let (unit, runs) = fs.map_extents(&file, 0, usize::MAX).unwrap();
    assert_eq!(unit, BLOCK_SIZE as u32);
    let stored: u64 = runs.iter().filter(|run| run.physical.is_some()).map(|run| run.length).sum();
    assert_eq!(stored, 2 * block, "the fsynced blocks are mapped: {runs:?}");
    assert!(runs.iter().all(|run| run.physical.is_none_or(|byte| byte % block == 0 && byte > 0)));
    assert_eq!(runs.first().map(|run| run.logical), Some(0));
    assert_eq!(runs.last(), Some(&FileExtent { logical: 5 * block, physical: None, length: block, flags: 0 }));
    assert!(runs.iter().all(|run| run.logical + run.length <= 2 * block || run.logical >= 5 * block),
        "a hole has no run: {runs:?}");

    // From inside the hole, only the dirty page; past the end, no run.
    assert_eq!(fs.map_extents(&file, 3 * block, usize::MAX).unwrap().1,
        [FileExtent { logical: 5 * block, physical: None, length: block, flags: 0 }]);
    assert_eq!(fs.map_extents(&file, 6 * block, usize::MAX).unwrap().1, []);
    assert_eq!(fs.map_extents(&file, 0, 1).unwrap().1.len(), 1);

    // Once written back, the page has its device byte.
    fs.fsync(&file, false).unwrap();
    let (_, runs) = fs.map_extents(&file, 3 * block, usize::MAX).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!((runs[0].logical, runs[0].length), (5 * block, block));
    assert!(runs[0].physical.is_some(), "{runs:?}");

    // Dirty pages side by side are one run, which a stored block or a hole ends.
    for page in [3, 4, 6, 7, 9] {
        write_at(&fs, &file, page * block, &[b'c'; BLOCK_SIZE]);
    }
    let (_, runs) = fs.map_extents(&file, 2 * block, usize::MAX).unwrap();
    assert_eq!(runs.iter().map(|run| (run.logical / block, run.length / block, run.physical.is_some())).collect::<Vec<_>>(),
        [(3, 2, false), (5, 1, true), (6, 2, false), (9, 1, false)]);
}

fn allow(_: NodeAttrs, _: NodeAttrs, _: NodeAttrs, _: Option<NodeAttrs>) -> Result<(), Errno> {
    Ok(())
}

/// A file in one directory and a directory in another trade names: each
/// parent's link count follows the directory, the directory's parent is
/// its new one, and the swap survives a remount. Red before K46: the
/// exchange was EINVAL.
#[test]
fn exchange_swaps_a_file_and_a_directory_across_parents() {
    let disk = formatted(0x63);
    let fs = mount(&disk, 3_618_005);
    let directory = || NewNode::Directory { attrs: InodeAttrs::new(0o755, 0, 0) };
    let regular = || NewNode::Regular { attrs: InodeAttrs::new(0o644, 0, 0) };
    let left = fs.create(ROOT_DIR, b"left", directory()).unwrap();
    let right = fs.create(ROOT_DIR, b"right", directory()).unwrap();
    let file = fs.create(left, b"a", regular()).unwrap();
    let sub = fs.create(right, b"b", directory()).unwrap();
    let inner = fs.create(sub, b"inner", regular()).unwrap();
    let links = |ino| fs.getattr(ino).unwrap().nlink;
    let (left_links, right_links) = (links(left), links(right));

    // RENAME_EXCHANGE needs both names; a directory may not go beneath itself.
    assert_eq!(fs.rename(left, b"a", right, b"missing", RenameMode::Exchange, &allow), Err(Errno(ENOENT)));
    assert_eq!(fs.rename(right, b"b", sub, b"inner", RenameMode::Exchange, &allow), Err(Errno(EINVAL)));
    assert_eq!((fs.lookup(left, b"a"), fs.lookup(right, b"b")), (Ok(file), Ok(sub)));

    fs.rename(left, b"a", right, b"b", RenameMode::Exchange, &allow).unwrap();
    let check = |fs: &BreenFs<YieldWait>| {
        assert_eq!((fs.lookup(left, b"a"), fs.lookup(right, b"b")), (Ok(sub), Ok(file)));
        assert_eq!(fs.lookup(sub, b"inner"), Ok(inner));
        assert_eq!(fs.getattr(left).unwrap().nlink, left_links + 1);
        assert_eq!(fs.getattr(right).unwrap().nlink, right_links - 1);
        assert_eq!(fs.inner.state.lock().files.inode(sub).unwrap().parent, left);
    };
    check(&fs);
    fs.sync().unwrap();
    fs.sync().unwrap();
    drop(fs);
    check(&mount(&disk, 3_618_006));
}

/// The journal's EXCHANGE record round-trips, and a per-file entry carries
/// both files it moved.
#[test]
fn an_exchange_record_round_trips_and_names_both_files() {
    let at = Time { seconds: 7, nanos: 9 };
    let mut bytes = Vec::new();
    Record::Exchange { from_dir: 2, from: b"a", to_dir: 16, to: b"b", at }.encode(&mut Writer::new(&mut bytes));
    let mut reader = Reader::new(&bytes);
    let (record, body) = reader.record().unwrap();
    assert_eq!(record, tag::EXCHANGE);
    match Record::decode(record, body) {
        Some(Record::Exchange { from_dir: 2, from: b"a", to_dir: 16, to: b"b", at: decoded }) => assert_eq!(decoded, at),
        _ => panic!("the EXCHANGE record did not decode"),
    }
    let lookup = |dir: u64, name: &[u8]| match (dir, name) {
        (2, b"a") => Some(30),
        (16, b"b") => Some(31),
        _ => None,
    };
    assert_eq!(entry_files(5, &bytes, lookup), Some(vec![5, 31, 30]));
}
