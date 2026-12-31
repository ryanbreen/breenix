//! DEV-356(4)(i)-(ii): a journalled volume's space report and its readers
//! beside the writer. On BreenFS v2 an fsync is a journal entry, not a
//! checkpoint (design 3.2). What statfs and the state report show after an
//! acknowledged fsync must equal what a clean remount of that same durable
//! state shows, and a read-only mount beside the writer must read that state
//! and see each of the writer's later fsyncs.
use crate::fs::attrs::Kuid;
use crate::{
    attrs::InodeAttrs,
    block::cache::BufferCache,
    breenfs::{abi::*, commit::{Committer, DeviceStore}, format::Superblock, ops::Files, recover,
        vfs::{measurement, BreenFs}},
    read_conformance::{Disk, NoWait},
    vfs::*,
};
use std::sync::{Arc, Mutex};

const TOTAL: u64 = 16384;

/// An empty checkpoint, converted to a journalled volume as breenfs-convert does.
pub(crate) fn journalled() -> Arc<Disk> {
    let device = Arc::new(Disk { bytes: Mutex::new(vec![0; TOTAL as usize * 4096]), writable: true });
    let sb = Superblock { fs_uuid: [0x6b; 16], generation: 1, slot: 1, total_blocks: TOTAL, global_reserve: 4096,
        next_root_id: 2, dirhash_key: [0x31; 16], ..Superblock::default() };
    let mut files = Files::format(DeviceStore(device.as_ref()), &sb).unwrap();
    files.fsync(device.as_ref(), &mut Committer::format(sb)).unwrap();
    drop(files);
    let chosen = recover::recover(device.as_ref(), true).unwrap();
    crate::breenfs::journal_apply::add_region(device.as_ref(), chosen, 2048).unwrap().unwrap();
    device
}

fn writer(device: &Arc<Disk>, id: usize) -> Arc<BreenFs<NoWait>> {
    BreenFs::mount_writable(device.clone(), Arc::new(BufferCache::new(NoWait)), id, 1).unwrap()
}

/// The newest checkpoint's generation on the media.
fn checkpoint(device: &Arc<Disk>) -> u64 {
    recover::recover(device.as_ref(), false).unwrap().generation
}

pub(crate) fn file(fs: &BreenFs<NoWait>, name: &[u8], bytes: &[u8]) -> u64 {
    let ino = fs.create(2, name, NewNode::Regular { attrs: InodeAttrs::new(0o600, 0, 0) }).unwrap();
    let node = fs.open(ino).unwrap();
    let request = WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: false };
    assert_eq!(fs.write(&node, request, bytes).unwrap().bytes, bytes.len());
    fs.fsync(&node, false).unwrap();
    ino
}

pub(crate) fn read(fs: &BreenFs<NoWait>, name: &[u8]) -> Vec<u8> {
    let node = fs.open(fs.lookup(2, name).unwrap()).unwrap();
    let mut bytes = vec![0; 64 * 1024];
    let n = fs.read(&node, 0, &mut bytes).unwrap();
    bytes.truncate(n);
    bytes
}

/// statfs's free and available blocks, and the state row's free and
/// pending blocks (what the files-io markers sample).
fn space(fs: &BreenFs<NoWait>) -> (u64, u64, String, String) {
    let stats = fs.statfs().unwrap();
    let mut text = String::new();
    fs.report(Report::State, "home", &mut text).unwrap();
    let row = text.lines().next().unwrap();
    let field = |name: &str| row.split_whitespace().find_map(|f| f.strip_prefix(name)).unwrap().to_string();
    (stats.free_blocks, stats.available_blocks, field("free_blocks="), field("pending_blocks="))
}

/// A clean unmount and a new writable mount of the same device.
fn remount(device: &Arc<Disk>, fs: Arc<BreenFs<NoWait>>, id: usize) -> Arc<BreenFs<NoWait>> {
    fs.shutdown("home", u64::MAX).unwrap();
    drop(fs);
    writer(device, id)
}

#[test]
fn space_reported_after_a_journalled_fsync_equals_a_clean_remount() {
    let device = journalled();
    let fs = writer(&device, 191);
    let base = checkpoint(&device);
    file(&fs, b"kept", &[0x5a; 8192]);
    let gone = file(&fs, b"gone", &[0xa5; 12288]);
    assert_eq!(checkpoint(&device), base, "the fsyncs were journal entries, not checkpoints");
    let written = space(&fs);
    let fs = remount(&device, fs, 192);
    assert_eq!(space(&fs), written, "after fsyncs of two new files");

    let base = checkpoint(&device);
    fs.remove(2, b"gone", Remove { directory: false, expected: gone, owner: Kuid::ROOT,
        parent: fs.getattr(2).unwrap().attrs }).unwrap();
    fs.fsync(&fs.open(2).unwrap(), false).unwrap();
    assert_eq!(checkpoint(&device), base, "the directory fsync was a journal entry");
    let removed = space(&fs);
    let fs = remount(&device, fs, 193);
    assert_eq!(space(&fs), removed, "after an fsynced unlink");
}

/// files-io's memory check on a BreenFS root: once the mount's caches are
/// released (test control's RELEASE_CACHES, DEV-139), a thousand more files
/// created, fsynced and unlinked leave no heap behind. Before the release
/// existed, the inode cache's chunks and the decoded nodes stayed allocated
/// up to their budgets, a few hundred bytes for each new inode number.
///
/// The host-only tree-geometry recorder (`btree::measurement::node`) adds
/// each decoded node's address to a set on the heap this test reads, so each
/// reading empties it first: the set grew with the tree's new node
/// addresses (a few hundred bytes per thousand files), which the kernel does
/// not allocate.
#[test]
fn released_caches_leave_no_heap_per_file() {
    let device = journalled();
    let cache = Arc::new(BufferCache::new(NoWait));
    let fs = BreenFs::mount_writable(device.clone(), cache.clone(), 197, 1).unwrap();
    let cycle = |i: usize| {
        let name = format!("f{i}");
        let ino = file(&fs, name.as_bytes(), &[0x5a; 16384]);
        fs.remove(2, name.as_bytes(), Remove { directory: false, expected: ino, owner: Kuid::ROOT,
            parent: fs.getattr(2).unwrap().attrs }).unwrap();
        fs.fsync(&fs.open(2).unwrap(), false).unwrap();
    };
    let retained = || {
        FileSystem::sync(fs.as_ref()).unwrap();
        FileSystem::release_caches(fs.as_ref()).unwrap();
        cache.release_clean();
        crate::breenfs::btree::measurement::take_geometry();
        crate::breenfs::vfs::measurement::heap_live() - cache.resident_bytes() as isize
    };
    (0..250).for_each(cycle);
    let before = retained();
    (250..1250).for_each(cycle);
    let after = retained();
    assert!(after <= before, "a thousand files left {} heap bytes after the release", after - before);
}

/// DEV-357(3f): what files-io's memory check counted on a BreenFS root after
/// the cache release, held by the mount itself. The journal record buffer
/// keeps its high-water capacity after a checkpoint retires its records,
/// the short-write join buffer stays allocated after its first use, the
/// NodeState map keeps the spare chunks its inserts reserved, and a closed
/// file's NodeState, whose Weak<VNode> keeps the VNode's allocation, stays
/// until a refresh after a later checkpoint prunes it, and that refresh runs
/// only when an operation next takes the mount lock.
/// The release gives back each buffer that holds no live bytes, the spare
/// chunks and each NodeState no open file, dirty page or pending touch holds.
#[test]
fn released_caches_give_back_the_mounts_buffers_and_closed_node_states() {
    let device = journalled();
    let fs = writer(&device, 199);
    FileSystem::sync(fs.as_ref()).unwrap();
    let (nodes, _) = measurement::node_states(&fs);
    // Records accumulate with no fsync to take them; the sync's checkpoint
    // retires them.
    for i in 0..200 {
        let name = format!("d{i}");
        let dir = fs.create(2, name.as_bytes(), NewNode::Directory { attrs: InodeAttrs::new(0o700, 0, 0) }).unwrap();
        fs.remove(2, name.as_bytes(), Remove { directory: true, expected: dir, owner: Kuid::ROOT,
            parent: fs.getattr(2).unwrap().attrs }).unwrap();
    }
    for i in 0..6 {
        file(&fs, format!("kept{i}").as_bytes(), &[0x5a; 3000]);
    }
    // An open file's NodeState stays.
    let open = fs.open(fs.lookup(2, b"kept0").unwrap()).unwrap();
    // The checkpoint leaves the closed files' NodeStates for the refresh,
    // which the next operation under the mount lock runs; the release runs
    // on an idle mount, with no such operation.
    FileSystem::sync(fs.as_ref()).unwrap();
    let (join, journal) = measurement::kept_buffers(&fs);
    assert!(join != 0 && journal != 0, "the fixture must leave both buffers allocated: {join} {journal}");
    assert!(measurement::node_states(&fs).0 >= nodes + 6, "the fixture must leave the closed files' NodeStates");
    FileSystem::release_caches(fs.as_ref()).unwrap();
    assert_eq!(measurement::kept_buffers(&fs), (0, 0));
    assert_eq!(measurement::node_states(&fs), (nodes + 1, 0), "closed files' NodeStates outlived the release");
    drop(open);
    // Both buffers come back on demand.
    file(&fs, b"later", &[0x5b; 3000]);
    assert_eq!(read(&fs, b"later"), vec![0x5b; 3000]);
    assert_eq!(read(&fs, b"kept5"), vec![0x5a; 3000]);
}

/// DEV-359(3)(c): after files-io on a BreenFS root the open transaction's
/// edit pool kept the shells and spares its last plan sized (up to 16
/// shells and 7 spares with room for their nodes' growth), which the
/// cache release left. An idle pool holds no live data: the release gives
/// it back, and the next operation's plan allocates again.
#[test]
fn released_caches_give_back_the_idle_edit_pool() {
    let device = journalled();
    let fs = writer(&device, 196);
    FileSystem::sync(fs.as_ref()).unwrap();
    // Creates plan in the open transaction; the unlinks after them are held
    // by the front end.
    for i in 0..40 {
        file(&fs, format!("p{i}").as_bytes(), &[0x5a; 3000]);
    }
    for i in 0..20 {
        let name = format!("p{i}");
        let ino = fs.lookup(2, name.as_bytes()).unwrap();
        fs.remove(2, name.as_bytes(), Remove { directory: false, expected: ino, owner: Kuid::ROOT,
            parent: fs.getattr(2).unwrap().attrs }).unwrap();
    }
    // As at the suite's reading: the open generation's operations are not
    // yet published, so its transaction holds the pool its plans filled.
    assert!(measurement::edit_pool_kept(&fs) != 0, "the fixture must leave the edit pool's kept shells");
    FileSystem::release_caches(fs.as_ref()).unwrap();
    assert_eq!(measurement::edit_pool_kept(&fs), 0, "the release kept the idle edit pool");
    file(&fs, b"later", &[0x5b; 3000]);
    FileSystem::sync(fs.as_ref()).unwrap();
    assert_eq!(read(&fs, b"later"), vec![0x5b; 3000]);
    assert_eq!(read(&fs, b"p39"), vec![0x5a; 3000]);
}

/// DEV-359(3)(e): the filesystem suite's buffer-cache/fsync-flush reads the
/// buffer cache's device-write and flush counters (/proc/block/cache). A
/// journalled fsync writes its entry and flushes the device directly
/// (journal::write, design 3.2), so neither counter moves for it; a
/// checkpoint writes and flushes through the cache. On a BreenFS root the
/// case therefore reads the root's own count of device flushes instead
/// (`volatile_cache::the_flush_count_follows_the_disk_with_and_without_a_journal`).
#[test]
fn a_journalled_fsync_bypasses_the_buffer_cache_counters() {
    let device = journalled();
    let cache = Arc::new(BufferCache::new(NoWait));
    let fs = BreenFs::mount_writable(device.clone(), cache.clone(), 195, 1).unwrap();
    FileSystem::sync(fs.as_ref()).unwrap();
    let ino = fs.create(2, b"fsynced", NewNode::Regular { attrs: InodeAttrs::new(0o600, 0, 0) }).unwrap();
    let node = fs.open(ino).unwrap();
    let request = WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: false };
    assert_eq!(fs.write(&node, request, &[0x37; 4096]).unwrap().bytes, 4096);
    let journal = checkpoint(&device);
    let before = cache.counters();
    fs.fsync(&node, false).unwrap();
    let after = cache.counters();
    assert_eq!(checkpoint(&device), journal, "the fsync must be a journal entry, not a checkpoint");
    assert_eq!((after.device_writes.count, after.flushes.count), (before.device_writes.count, before.flushes.count),
        "a journalled fsync moved the buffer cache's counters");
    FileSystem::sync(fs.as_ref()).unwrap();
    let synced = cache.counters();
    assert!(synced.device_writes.count > after.device_writes.count && synced.flushes.sequence > synced.device_writes.sequence,
        "a checkpoint writes and then flushes through the cache");
}

#[path = "../../../userspace/programs/src/breenfs_flushes.rs"]
pub(crate) mod guest_flushes;

use crate::block::{BlockDevice, BlockError};

/// The host disk, counting the device flushes that reach it.
struct CountingDisk {
    disk: Arc<Disk>,
    flushes: std::sync::atomic::AtomicU64,
}
impl BlockDevice for CountingDisk {
    fn read_block(&self, block: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        self.disk.read_block(block, buf)
    }
    fn write_block(&self, block: u64, buf: &[u8]) -> Result<(), BlockError> {
        self.disk.write_block(block, buf)
    }
    fn block_size(&self) -> usize { self.disk.block_size() }
    fn num_blocks(&self) -> u64 { self.disk.num_blocks() }
    fn flush(&self) -> Result<(), BlockError> {
        self.disk.flush()?;
        self.flushes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }
}

/// The journal's count of flushes in /proc/breenix/fs-mutation-costs. A
/// journalled fsync's one entry ends with one device flush, and the counter
/// counts exactly the flushes that reached the device. The guest's
/// buffer-cache/fsync-flush reads device_flushes, which has the checkpoints'
/// flushes too (volatile_cache.rs).
#[test]
fn a_journalled_fsync_counts_its_device_flush() {
    use std::sync::atomic::Ordering;
    let device = journalled();
    let counting = Arc::new(CountingDisk { disk: device.clone(), flushes: Default::default() });
    let fs = BreenFs::mount_writable(counting.clone(), Arc::new(BufferCache::new(NoWait)), 201, 1).unwrap();
    FileSystem::sync(fs.as_ref()).unwrap();
    let ino = fs.create(2, b"fsynced", NewNode::Regular { attrs: InodeAttrs::new(0o600, 0, 0) }).unwrap();
    let node = fs.open(ino).unwrap();
    let request = WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: false };
    assert_eq!(fs.write(&node, request, &[0x37; 4096]).unwrap().bytes, 4096);
    let row = |fs: &BreenFs<NoWait>| {
        let mut text = String::new();
        fs.mutation_costs("root", &mut text).unwrap();
        guest_flushes::root_flushes(&text, "journal_flushes").unwrap()
    };
    let journal = checkpoint(&device);
    let (before, device_before) = (row(&fs), counting.flushes.load(Ordering::Relaxed));
    fs.fsync(&node, false).unwrap();
    let (after, device_after) = (row(&fs), counting.flushes.load(Ordering::Relaxed));
    assert_eq!(checkpoint(&device), journal, "the fsync must be a journal entry, not a checkpoint");
    assert_eq!(after - before, 1, "the journalled fsync's flush was not counted");
    assert_eq!(device_after - device_before, 1, "the journalled fsync issued other than one device flush");
    // A checkpoint flushes through the cache, not the journal.
    FileSystem::sync(fs.as_ref()).unwrap();
    assert_eq!(row(&fs), after, "a checkpoint's flushes were counted as the journal's");
}

/// files-io leaves 65-page writeback fixtures on a BreenFS root for the
/// host to read back. A closed file's clean pages stay in the mount's cache
/// index for its next open (e3-page-cache 4.2), as an inactive ext2 inode's
/// stay until its finalize pass. The cache release gives them back, and the
/// next read refills them from storage.
#[test]
fn released_caches_drop_a_closed_files_clean_pages() {
    use crate::memory::file_map::live_host_frames;
    let device = journalled();
    let fs = writer(&device, 198);
    let frames = live_host_frames();
    file(&fs, b"kept", &[0x5a; 65 * 4096]);
    FileSystem::sync(fs.as_ref()).unwrap();
    assert!(live_host_frames() - frames >= 65, "the closed file's pages were not kept for its next open");
    FileSystem::release_caches(fs.as_ref()).unwrap();
    assert_eq!(live_host_frames() - frames, 0, "the release kept the closed file's clean pages");
    assert_eq!(read(&fs, b"kept"), vec![0x5a; 64 * 1024]);
}

#[test]
fn a_read_only_mount_beside_the_writer_reads_its_fsynced_state() {
    let device = journalled();
    let fs = writer(&device, 194);
    let base = checkpoint(&device);
    file(&fs, b"data", b"original bytes\n");
    assert_eq!(checkpoint(&device), base, "the fsync was a journal entry");
    let cache = || Arc::new(BufferCache::new(NoWait));
    let reader = BreenFs::mount(device.clone(), cache(), 195, 1).unwrap();
    assert_eq!(read(&reader, b"data"), b"original bytes\n");
    // The writer's next fsync must reach the reader, which runs no replay
    // of its own.
    file(&fs, b"later", b"after the reader mounted\n");
    assert_eq!(read(&reader, b"later"), b"after the reader mounted\n");
    drop(reader);

    // A read-only snapshot root beside the writer (filesystem suite
    // snapshots/readonly-snapshot-frozen).
    let mut request = SnapshotRequest { flags: SNAPSHOT_READ_ONLY, name_len: 6, name: [0; 256] };
    request.name[..6].copy_from_slice(b"frozen");
    fs.ioctl(&fs.open(2).unwrap(), SNAPSHOT_CREATE, &request as *const _ as u64).unwrap();
    let node = fs.open(fs.lookup(2, b"data").unwrap()).unwrap();
    let rewrite = WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: false };
    fs.write(&node, rewrite, b"changed bytes!!\n").unwrap();
    fs.fsync(&node, false).unwrap();
    let snapshot = BreenFs::mount_named(device.clone(), cache(), 196, Some(b"root=frozen"), false).unwrap();
    assert_eq!(read(&snapshot, b"data"), b"original bytes\n");
    drop(snapshot);
    assert_eq!(read(&fs, b"data"), b"changed bytes!!\n");
}

#[path = "../../../userspace/programs/src/breenfs_statfs_space.rs"]
mod guest_space;

/// DEV-357(3a): files-io's statfs cases compute f_bavail from the inputs the
/// state row reports and require equality. On this one-ROOT volume some free
/// blocks hold no node once files are written, so what is free less the
/// reserve, the charge, and what a small change needs is not the reported count.
#[test]
fn the_state_row_reports_statfs_inputs() {
    let device = journalled();
    let fs = writer(&device, 199);
    let check = |fs: &BreenFs<NoWait>, when: &str, binds: bool| {
        let stats = fs.statfs().unwrap();
        let mut text = String::new();
        fs.report(Report::State, "root", &mut text).unwrap();
        let space = guest_space::SpaceInputs::parse(guest_space::root_row(&text).unwrap()).unwrap();
        assert!(space.single_root.is_some(), "{when}: one ROOT: {text}");
        let free = space.free + space.pending;
        assert_eq!((free, space.reserve), (stats.free_blocks, 4096), "{when}: {text}");
        assert_eq!(space.available().unwrap(), stats.available_blocks, "{when}: {text}");
        assert_eq!(stats.available_blocks < free - space.reserve - space.charged - space.beside, binds,
            "{when}: whether some free blocks hold no node: {text}");
    };
    check(&fs, "fresh mount", false);
    let gone = file(&fs, b"gone", &[0xa5; 12288]);
    file(&fs, b"kept", &[0x5a; 8192]);
    check(&fs, "after two journalled fsyncs", true);
    fs.remove(2, b"gone", Remove { directory: false, expected: gone, owner: Kuid::ROOT,
        parent: fs.getattr(2).unwrap().attrs }).unwrap();
    FileSystem::sync(fs.as_ref()).unwrap();
    check(&fs, "after an unlink and sync", true);
    let fs = remount(&device, fs, 200);
    check(&fs, "after a clean remount", true);
}

/// DEV-363(3b), #3724 review Minor 1: the statfs cases compare f_bavail with
/// the count computed from the state row's own charged_blocks, so a leaked
/// grant inflates both sides alike and passes that comparison. After sync(2)
/// on an idle mount the charge must be 0 or the cleanup service's grant,
/// which the ledger counts apart from the total (`SpaceInputs::idle_charge`).
#[test]
fn an_idle_charge_refuses_a_leaked_grant() {
    let device = journalled();
    let fs = writer(&device, 202);
    let space = |fs: &BreenFs<NoWait>| {
        let mut text = String::new();
        fs.report(Report::State, "root", &mut text).unwrap();
        (guest_space::SpaceInputs::parse(guest_space::root_row(&text).unwrap()).unwrap(), fs.statfs().unwrap())
    };
    // The cases' sequence: a written, fsynced fixture, then sync(2).
    let gone = file(&fs, b"gone", &[0xa5; 12288]);
    file(&fs, b"stats", b"stats");
    fs.remove(2, b"gone", Remove { directory: false, expected: gone, owner: Kuid::ROOT,
        parent: fs.getattr(2).unwrap().attrs }).unwrap();
    FileSystem::sync(fs.as_ref()).unwrap();
    let (idle, stats) = space(&fs);
    assert_eq!(idle.available().unwrap(), stats.available_blocks);
    idle.idle_charge().unwrap();
    measurement::leak_grant(&fs, 8);
    FileSystem::sync(fs.as_ref()).unwrap();
    let (leaked, stats) = space(&fs);
    assert_eq!(leaked.charged, idle.charged + 8, "the leaked grant is charged");
    assert_eq!(leaked.available().unwrap(), stats.available_blocks,
        "the computed count agrees with statfs on the leaked charge, as #3724's check did");
    assert!(leaked.idle_charge().is_err(), "the idle charge accepted a leaked grant: {leaked:?}");
}

/// DEV-357(3e): filesystem's snapshots/readonly-snapshot-frozen on ARM64
/// returned ENOSPC after 32 ms. It runs on the scratch volume that
/// enospc/bavail-excludes-reserve has just filled, emptied and unmounted, so
/// the remount finds the fill's blocks PENDING in the reuse quarantine,
/// FREE only two checkpoints on. A metadata admission waits through that
/// quarantine (`reserve_with_pressure`); the snapshot request's ROOT grant
/// returned the first refusal instead.
#[test]
fn a_snapshot_waits_for_space_the_reuse_quarantine_holds() {
    let device = journalled();
    let fs = writer(&device, 189);
    let regular = || NewNode::Regular { attrs: InodeAttrs::new(0o600, 0, 0) };
    let ino = fs.create(2, b"fill", regular()).unwrap();
    let node = fs.open(ino).unwrap();
    let mut at = 0u64;
    while fs.write(&node, WriteReq { at: WriteAt::Offset(at), limit: u64::MAX, clear_setid: false }, &[0x5a; 4096])
        .is_ok_and(|written| written.bytes == 4096)
    {
        at += 4096;
    }
    drop(node);
    fs.remove(2, b"fill", Remove { directory: false, expected: ino, owner: Kuid::ROOT,
        parent: fs.getattr(2).unwrap().attrs }).unwrap();
    let fs = remount(&device, fs, 188);
    let (_, available, _, pending) = space(&fs);
    assert!(at >= 32 << 20 && pending.parse::<u64>().unwrap() * 4096 >= at / 2,
        "the fixture must leave the fill's blocks quarantined: {at} bytes written, {pending} pending, {available} available");
    file(&fs, b"data", b"original snapshot bytes\n");
    let dir = fs.open(2).unwrap();
    let mut request = SnapshotRequest { flags: SNAPSHOT_READ_ONLY, name_len: 6, name: [0; 256] };
    request.name[..6].copy_from_slice(b"frozen");
    assert_eq!(fs.ioctl(&dir, SNAPSHOT_CREATE, &request as *const _ as u64), Ok(0));
}
