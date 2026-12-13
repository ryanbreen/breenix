//! DEV-357(3d): the power-cut scorer's cold readback (breenfs-extract cat,
//! through tools/breenfs/src/journal_readback.rs) on a v2 volume the
//! production VFS wrote. The writer's records are durable as journal entries
//! (fsyncs after the last checkpoint, then the cut), so a reader of the
//! checkpoint alone misses them. The readback must read what the kernel's
//! next mount reads after its journal replay, without writing the image.
use crate::{
    attrs::InodeAttrs,
    block::cache::BufferCache,
    breenfs::{commit::{Committer, DeviceStore}, format::Superblock, ops::Files, recover, vfs::BreenFs},
    read_conformance::{Disk, NoWait},
    vfs::*,
};
use std::sync::{Arc, Mutex};

mod deps {
    pub use crate::block::BlockDevice;
    pub use crate::breenfs::format::Superblock;
    pub use crate::breenfs::{journal_apply, recover};
    pub use std::sync::Arc;
}
#[path = "../../breenfs/src/journal_readback.rs"]
mod journal_readback;

const TOTAL: u64 = 16384;
const RECORD: usize = 4096;

/// An empty checkpoint, converted to a journalled volume as breenfs-convert does.
fn journalled() -> Arc<Disk> {
    let device = Arc::new(Disk { bytes: Mutex::new(vec![0; TOTAL as usize * 4096]), writable: true });
    let sb = Superblock { fs_uuid: [0x3d; 16], generation: 1, slot: 1, total_blocks: TOTAL, global_reserve: 4096,
        next_root_id: 2, dirhash_key: [0x57; 16], ..Superblock::default() };
    let mut files = Files::format(DeviceStore(device.as_ref()), &sb).unwrap();
    files.fsync(device.as_ref(), &mut Committer::format(sb)).unwrap();
    drop(files);
    let chosen = recover::recover(device.as_ref(), true).unwrap();
    crate::breenfs::journal_apply::add_region(device.as_ref(), chosen, 2048).unwrap().unwrap();
    device
}

fn record(seq: usize) -> Vec<u8> {
    (0..RECORD).map(|i| (seq * 31 + i) as u8).collect()
}

/// The power-cut writer's pattern: /crash/log grows by one record per
/// fsync. Returns the cut image and the log's inode.
fn cut_after(records: usize) -> (Vec<u8>, u64) {
    let device = journalled();
    let fs = BreenFs::mount_writable(device.clone(), Arc::new(BufferCache::new(NoWait)), 3571, 1).unwrap();
    let dir = fs.create(2, b"crash", NewNode::Directory { attrs: InodeAttrs::new(0o700, 0, 0) }).unwrap();
    let ino = fs.create(dir, b"log", NewNode::Regular { attrs: InodeAttrs::new(0o600, 0, 0) }).unwrap();
    let node = fs.open(ino).unwrap();
    for seq in 1..=records {
        let request = WriteReq { at: WriteAt::Offset(((seq - 1) * RECORD) as u64), limit: u64::MAX, clear_setid: false };
        assert_eq!(fs.write(&node, request, &record(seq)).unwrap().bytes, RECORD);
        fs.fsync(&node, false).unwrap();
    }
    let image = device.bytes.lock().unwrap().clone();
    drop(node);
    drop(fs);
    (image, ino)
}

fn read_log(device: &dyn deps::BlockDevice, sb: &Superblock, ino: u64) -> Option<Vec<u8>> {
    let files = Files::new(DeviceStore(device), sb, 1, false).unwrap();
    let size = files.inode(ino).ok()?.size as usize;
    let mut bytes = vec![0; size];
    let mut at = 0;
    while at < size {
        let n = files.read(device, ino, at as u64, &mut bytes[at..]).unwrap();
        assert_ne!(n, 0, "short read of the log at {at}");
        at += n;
    }
    Some(bytes)
}

/// The bit-flip probe (userspace/programs/src/filesystem_power_cut.rs
/// probe_record) after a fault lands on record 2's checkpointed block. The
/// kernel flips the block only in a checkpoint's data write (commit_faults:
/// the armed publication), so record 2 must reach a checkpoint, by sync(2):
/// its fsync is a journal entry. Then the read must go past the page cache,
/// which still holds the clean page, to the device; DONTNEED drops it.
#[test]
fn the_bit_flip_probe_meets_the_flipped_block_only_past_the_page_cache() {
    let device = journalled();
    let fs = BreenFs::mount_writable(device.clone(), Arc::new(BufferCache::new(NoWait)), 3573, 1).unwrap();
    let ino = fs.create(2, b"log", NewNode::Regular { attrs: InodeAttrs::new(0o600, 0, 0) }).unwrap();
    let node = fs.open(ino).unwrap();
    for seq in 1..=2 {
        let request = WriteReq { at: WriteAt::Offset(((seq - 1) * RECORD) as u64), limit: u64::MAX, clear_setid: false };
        assert_eq!(fs.write(&node, request, &record(seq)).unwrap().bytes, RECORD);
        fs.fsync(&node, false).unwrap();
    }
    fs.sync().unwrap();
    // The flip, on each copy of record 2 the device holds.
    let copies = {
        let mut bytes = device.bytes.lock().unwrap();
        let copies: Vec<usize> = (0..TOTAL as usize).filter(|block| bytes[block * RECORD..(block + 1) * RECORD] == record(2)[..]).collect();
        for block in &copies {
            bytes[block * RECORD + 100] ^= 1 << 3;
        }
        copies
    };
    assert!(!copies.is_empty(), "record 2 never reached the device");
    let mut bytes = vec![0; RECORD];
    // What the probe read before DEV-357(3d): the page cache's clean page.
    assert_eq!(fs.read(&node, RECORD as u64, &mut bytes), Ok(RECORD));
    assert_eq!(bytes, record(2));
    // POSIX_FADV_DONTNEED, as the syscall gives it.
    crate::memory::file_map::advise_dontneed(&node, 1, 2);
    fs.advise_dontneed(&node, RECORD as u64, RECORD as u64);
    assert_eq!(fs.read(&node, RECORD as u64, &mut bytes), Err(crate::errno::Errno(crate::syscall_errno::EIO)));
}

/// The aimed cut's recovery check (scripts/metal/metal-boot): a cut between
/// the rings leaves checkpoint M in ring A only, the cold readback names M's
/// slot and generation, and the recovery boot must report repairing that
/// ring B copy. On v2 the recovery then replays the journal and commits
/// M+1, so the report must name M, the checkpoint repaired, not M+1.
#[test]
fn the_ring_repair_report_names_the_checkpoint_it_repaired() {
    let (mut image, _) = cut_after(3);
    let disk = Arc::new(Disk { bytes: Mutex::new(image.clone()), writable: false });
    let m = recover::recover(disk.as_ref(), false).unwrap();
    // M's ring B copy, gone as the cut between the rings leaves it.
    let block = crate::breenfs::commit::slot_block(TOTAL, 1, m.slot) as usize;
    image[block * 4096..(block + 1) * 4096].fill(0);
    let disk = Arc::new(Disk { bytes: Mutex::new(image), writable: true });
    recover::measurement::take_repairs();
    let recovered = recover::recover(disk.as_ref(), true).unwrap();
    assert!(recovered.generation > m.generation, "the fixture needs a journal replay that commits M+1");
    assert_eq!(recover::measurement::take_repairs(), vec![('B', m.slot, m.generation)]);
}

#[test]
fn the_cold_readback_reads_the_journalled_records_the_next_mount_reads() {
    let (image, ino) = cut_after(3);
    let expected: Vec<u8> = (1..=3).flat_map(record).collect();
    let disk = Arc::new(Disk { bytes: Mutex::new(image.clone()), writable: false });

    // The v1 readback (the checkpoint alone) misses the acknowledged records:
    // each fsync was a journal entry, and no checkpoint followed.
    let checkpoint = recover::recover(disk.as_ref(), false).unwrap();
    assert_ne!(read_log(disk.as_ref(), &checkpoint, ino).as_deref(), Some(expected.as_slice()),
        "the fixture needs records the checkpoint does not hold");

    let read = journal_readback::readback(disk.clone()).unwrap();
    assert_eq!(read_log(read.device.as_ref(), &read.superblock, ino).as_deref(), Some(expected.as_slice()));

    // The kernel's next mount reads the same bytes.
    let mount = BreenFs::mount(Arc::new(Disk { bytes: Mutex::new(image.clone()), writable: false }),
        Arc::new(BufferCache::new(NoWait)), 3572, 1).unwrap();
    let node = mount.open(ino).unwrap();
    let mut bytes = vec![0; expected.len() + RECORD];
    let n = mount.read(&node, 0, &mut bytes).unwrap();
    assert_eq!(&bytes[..n], expected.as_slice());

    // The image is as the cut left it.
    assert!(*disk.bytes.lock().unwrap() == image, "the readback wrote the image");
}
