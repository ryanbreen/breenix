//! DEV-264(3): bbench disk.fsync through the production filesystem and
//! buffer cache, sample after sample, as one rig sitting runs it.
//!
//! On the rig, Breenix's device writes per fsync sample roughly doubled
//! within a sitting while its flushes stayed at 64. Each sample's file is
//! unlinked after its last close, so its blocks should come back once the
//! commit worker reclaims its orphan, and each sample should cost what the
//! first one did.
use super::*;
use super::fill_interface::{superblock, YieldWait};
use super::super::commit::DeviceStore;
use crate::block::cache::bound_for_memory;
use std::sync::Mutex as HostMutex;

const SECTOR: usize = 512;
const ROOT_DIR: u64 = 2;
/// bbench's `fsync 32`: 32 appends of one page, each followed by fsync.
const CALLS: usize = 32;
const SAMPLES: usize = 64;
/// Commit-worker passes between samples, each at a later commit interval.
const WORKER_PASSES: u64 = 8;

/// A RAM disk of 512-byte sectors that counts write requests and blocks, the
/// figures `/proc/block/cache` reports as device_writes.
struct CountingDisk {
    bytes: HostMutex<Vec<u8>>,
    writes: HostMutex<(usize, usize)>,
}

impl BlockDevice for CountingDisk {
    fn block_size(&self) -> usize { SECTOR }
    fn num_blocks(&self) -> u64 { (self.bytes.lock().unwrap().len() / SECTOR) as u64 }
    fn max_single_write_bytes(&self) -> usize { 484 * 1024 }
    fn max_write_window_bytes(&self) -> usize { 16 * self.max_single_write_bytes() }
    fn read_block(&self, block: u64, bytes: &mut [u8]) -> Result<(), BlockError> {
        self.read_blocks(block, 1, bytes)
    }
    fn read_blocks(&self, first: u64, count: usize, bytes: &mut [u8]) -> Result<(), BlockError> {
        let start = first as usize * SECTOR;
        assert_eq!(bytes.len(), count * SECTOR);
        bytes.copy_from_slice(&self.bytes.lock().unwrap()[start..start + bytes.len()]);
        Ok(())
    }
    fn write_block(&self, block: u64, bytes: &[u8]) -> Result<(), BlockError> {
        self.write_blocks(block, 1, bytes)
    }
    fn write_blocks(&self, first: u64, count: usize, bytes: &[u8]) -> Result<(), BlockError> {
        let start = first as usize * SECTOR;
        assert_eq!(bytes.len(), count * SECTOR);
        self.bytes.lock().unwrap()[start..start + bytes.len()].copy_from_slice(bytes);
        let mut writes = self.writes.lock().unwrap();
        writes.0 += 1;
        writes.1 += count * SECTOR / BLOCK_SIZE;
        Ok(())
    }
    fn flush(&self) -> Result<(), BlockError> { Ok(()) }
}

fn mount() -> (Arc<BreenFs<YieldWait>>, Arc<CountingDisk>) {
    let mut sb = superblock(0x64);
    sb.total_blocks = 64 * 1024;
    let disk = Arc::new(CountingDisk {
        bytes: HostMutex::new(alloc::vec![0; sb.total_blocks as usize * BLOCK_SIZE]),
        writes: HostMutex::new((0, 0)),
    });
    let mut formatted = Files::format(DeviceStore(disk.as_ref()), &sb).unwrap();
    formatted.fsync(disk.as_ref(), &mut Committer::format(sb)).unwrap();
    drop(formatted);
    let cache = Arc::new(BufferCache::with_capacity(YieldWait, bound_for_memory(2 << 30)));
    let fs = BreenFs::mount_writable(disk.clone(), cache, 0x264_0003, 1).unwrap();
    (fs, disk)
}

fn directory() -> NewNode<'static> {
    NewNode::Directory { attrs: InodeAttrs::new(0o755, 0, 0) }
}

fn open_new(fs: &BreenFs<YieldWait>, dir: u64, name: &[u8]) -> Arc<VNode> {
    let mut opened = None;
    fs.create_open(dir, name, NodeKind::Regular, &|_| Ok(InodeAttrs::new(0o644, 0, 0)),
        &mut |node| { opened = Some(node); Ok(()) }).unwrap();
    opened.unwrap()
}

fn write_at(fs: &BreenFs<YieldWait>, node: &VNode, offset: u64, bytes: &[u8]) {
    let req = WriteReq { at: WriteAt::Offset(offset), limit: u64::MAX, clear_setid: false };
    assert_eq!(fs.write(node, req, bytes).unwrap().bytes, bytes.len());
}

fn remove(fs: &BreenFs<YieldWait>, dir: u64, name: &[u8], directory: bool) {
    let expected = fs.lookup(dir, name).unwrap();
    fs.remove(dir, name, Remove { directory, expected, owner: 0,
        parent: fs.getattr(dir).unwrap().attrs }).unwrap();
}

fn orphans(fs: &BreenFs<YieldWait>) -> usize {
    let state = fs.inner.state.lock();
    state.files.items().unwrap().iter().filter(|(key, _)| key.item_type == format::ORPHAN).count()
}

/// One sample as bbench and the rig run it (userland/bbench/src/main.rs
/// `run`, io_work.rs `sync_latency`): the sample directory, the 32 timed
/// appends and fsyncs, the file's close, the directory's removal, then the
/// receipt's write, fsync, rename and directory fsync, then the commit
/// worker. Returns the timed fsyncs' device write requests and blocks, and
/// the FS and SPACE root levels they committed at.
fn sample(fs: &BreenFs<YieldWait>, disk: &CountingDisk, data: u64, reports: u64, n: usize) -> Sample {
    let name = alloc::format!("run-fsync-{n}");
    let dir = fs.create(data, name.as_bytes(), directory()).unwrap();
    let file = open_new(fs, dir, b"sync");
    let before = *disk.writes.lock().unwrap();
    for i in 0..CALLS {
        write_at(fs, &file, (i * BLOCK_SIZE) as u64, &[i as u8; BLOCK_SIZE]);
        fs.fsync(&file, false).unwrap();
    }
    let after = *disk.writes.lock().unwrap();
    let levels = {
        let state = fs.inner.state.lock();
        usize::from(state.files.root_pointer().level) + usize::from(state.durable.space_root.level)
    };
    drop(file);
    remove(fs, dir, b"sync", false);
    remove(fs, data, name.as_bytes(), true);
    let partial = alloc::format!("{name}.partial");
    let receipt = open_new(fs, reports, partial.as_bytes());
    write_at(fs, &receipt, 0, &[b'r'; 1500]);
    fs.fsync(&receipt, false).unwrap();
    drop(receipt);
    let done = alloc::format!("{name}.json");
    fs.rename(reports, partial.as_bytes(), reports, done.as_bytes(), RenameMode::Replace,
        &|_, _, _, _| Ok(())).unwrap();
    fs.fsync(&fs.open(reports).unwrap(), false).unwrap();
    for pass in 0..WORKER_PASSES {
        let now = (n as u64 * WORKER_PASSES + pass) * crate::commit_policy::COMMIT_INTERVAL_NS;
        if !measurement::service_at(fs, now).unwrap().0 { break; }
    }
    Sample { requests: after.0 - before.0, blocks: after.1 - before.1, levels }
}

#[derive(Clone, Copy, Debug)]
struct Sample {
    requests: usize,
    blocks: usize,
    levels: usize,
}

/// The last close of an unlinked file reaches the open-inode set even when
/// an install's refresh has already pruned the file's node state, so the
/// commit worker reclaims the orphan; then a sitting's 64th sample costs the
/// device what its first did.
#[test]
fn a_sittings_fsync_samples_keep_their_device_writes() {
    let (fs, disk) = mount();
    let data = fs.create(ROOT_DIR, b"data", directory()).unwrap();
    let reports = fs.create(ROOT_DIR, b"reports", directory()).unwrap();
    let mut seen = Vec::new();
    let mut left = Vec::new();
    for n in 1..=SAMPLES {
        seen.push(sample(&fs, &disk, data, reports, n));
        left.push(orphans(&fs));
    }
    let (first, last) = (seen[0], seen[SAMPLES - 1]);
    println!("FSYNC_GROWTH sample 1 {first:?}, sample {SAMPLES} {last:?}; orphans left {:?}",
        [left[0], left[SAMPLES - 1]]);
    assert_eq!(left[SAMPLES - 1], 0, "closed, unlinked sample files were never reclaimed");
    // The receipts the sitting keeps may add a level to the FS or SPACE tree,
    // and each level is one more node in each commit's copy-on-write path.
    // Allow each fsync that node per level gained, plus one leaf for a SPACE
    // edit that lands in a second leaf.
    let nodes = CALLS * (last.levels.saturating_sub(first.levels) + 1);
    let node_blocks = format::NODE_SIZE / BLOCK_SIZE;
    assert!(last.requests <= first.requests + nodes && last.blocks <= first.blocks + nodes * node_blocks,
        "device writes per sample grew: sample 1 {first:?}, sample {SAMPLES} {last:?}");
}
