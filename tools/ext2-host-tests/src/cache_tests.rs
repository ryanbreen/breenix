use super::*;
use crate::block::{BlockDevice, BlockError};
use std::sync::{Arc, Mutex};

#[cfg(test)]
#[path = "../../test-support/own_process.rs"]
mod own_process;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Request { Read, Write, Flush }

struct CountingDisk {
    inner: Box<dyn BlockDevice>,
    requests: Arc<Mutex<Vec<Request>>>,
}
impl BlockDevice for CountingDisk {
    fn read_block(&self, block: u64, out: &mut [u8]) -> Result<(), BlockError> {
        self.requests.lock().unwrap().push(Request::Read);
        self.inner.read_block(block, out)
    }
    fn write_block(&self, block: u64, bytes: &[u8]) -> Result<(), BlockError> {
        self.inner.write_block(block, bytes)?;
        self.requests.lock().unwrap().push(Request::Write);
        Ok(())
    }
    fn flush(&self) -> Result<(), BlockError> {
        self.inner.flush()?;
        self.requests.lock().unwrap().push(Request::Flush);
        Ok(())
    }
    fn block_size(&self) -> usize { self.inner.block_size() }
    fn num_blocks(&self) -> u64 { self.inner.num_blocks() }
}

fn claimed_mount(
    inner: Box<dyn BlockDevice>, stopped: Arc<Stopped>, cached: bool,
) -> mount_device::MountDevice {
    let claim = crate::block::claims::Claim::mount(inner.extent()).unwrap();
    mount_device::MountDevice::new(inner, claim, stopped, cached)
}

fn counted_mount(mut fs: Ext2Fs) -> (Ext2Fs, Arc<Mutex<Vec<Request>>>) {
    let requests = Arc::new(Mutex::new(Vec::new()));
    fs.device = HostDevice::Mount(Box::new(claimed_mount(
        Box::new(CountingDisk { inner: fs.device.into_inner(), requests: requests.clone() }),
        host_stopped(), true)));
    (fs, requests)
}

#[test]
fn ext2_reread_of_a_directory_issues_no_device_reads() {
    own_process::in_own_process(module_path!(), "ext2_reread_of_a_directory_issues_no_device_reads", reread_a_directory);
}

fn reread_a_directory() {
    let (mut fs, data, _) = reclaim_checks::directory_fixture();
    // A 1 MiB directory fits the shared cache's minimum memory budget.
    let mut inode = fs.read_inode(2).unwrap();
    inode.i_size = 256 * 4096;
    inode.i_blocks = 257 * 8;
    for i in 0..12 { inode.i_block[i] = 100 + i as u32; }
    inode.i_block[12] = 40;
    {
        let mut bytes = data.lock().unwrap();
        for i in 12..256 {
            let at = 40 * 4096 + (i - 12) * 4;
            bytes[at..at + 4].copy_from_slice(&(100 + i as u32).to_le_bytes());
        }
        for i in 0..256 {
            let mut dir = vec![0; 4096];
            dir[4..6].copy_from_slice(&4096u16.to_le_bytes());
            dir::add_directory_entry(&mut dir, 2, &format!("entry-{i}"), dir::EXT2_FT_DIR).unwrap();
            bytes[(100+i)*4096..(101+i)*4096].copy_from_slice(&dir);
        }
    }
    fs.write_inode(2, &inode).unwrap();
    let (fs, requests) = counted_mount(fs);
    let first = fs.read_directory(&inode).unwrap();
    assert!(requests.lock().unwrap().contains(&Request::Read));
    requests.lock().unwrap().clear();
    assert_eq!(fs.read_directory(&inode).unwrap(), first);
    assert_eq!(requests.lock().unwrap().iter().filter(|r| **r == Request::Read).count(), 0);
}

#[test]
fn ext2_fsync_flush_follows_the_files_last_write() {
    let (fs, _, _) = reclaim_checks::directory_fixture();
    let (mut fs, requests) = counted_mount(fs);
    let ino = fs.create_node(2, "written", 0o100600, 0, 0, 0).unwrap();
    requests.lock().unwrap().clear();
    assert_eq!(fs.write_file_range(ino, 0, b"durable bytes").unwrap(), 13);
    assert_eq!(requests.lock().unwrap().last(), Some(&Request::Write));
    fs.sync().unwrap();
    let requests = requests.lock().unwrap();
    let last_write = requests.iter().rposition(|r| *r == Request::Write).unwrap();
    let flush = requests.iter().position(|r| *r == Request::Flush).unwrap();
    assert!(flush > last_write, "{requests:?}");
    assert_eq!(flush, requests.len() - 1);
}

/// Ends a write or a flush of a killed thread that is in no section but its
/// syscall's, as a driver does while the request waits for its turn.
struct QueuedDisk(Box<dyn BlockDevice>);
impl QueuedDisk {
    fn turn(&self) -> Result<(), BlockError> {
        if crate::task::thread::kill_ends_wait() { Err(BlockError::KillClaimed) } else { Ok(()) }
    }
}
impl BlockDevice for QueuedDisk {
    fn read_block(&self, block: u64, out: &mut [u8]) -> Result<(), BlockError> { self.0.read_block(block, out) }
    fn write_block(&self, block: u64, bytes: &[u8]) -> Result<(), BlockError> {
        self.turn()?;
        self.0.write_block(block, bytes)
    }
    fn flush(&self) -> Result<(), BlockError> {
        self.turn()?;
        self.0.flush()
    }
    fn block_size(&self) -> usize { self.0.block_size() }
    fn num_blocks(&self) -> u64 { self.0.num_blocks() }
}

#[test]
fn a_kill_ends_no_write_or_flush_of_the_mount() {
    let (mut fs, _, _) = reclaim_checks::directory_fixture();
    fs.device = HostDevice::Mount(Box::new(claimed_mount(
        Box::new(QueuedDisk(fs.device.into_inner())), host_stopped(), true)));
    crate::task::thread::KILLED.set(true);
    let ino = fs.create_node(2, "killed", 0o100600, 0, 0, 0);
    let written = ino.and_then(|ino| fs.write_file_range(ino, 0, b"whole"));
    let blocks = fs.device.as_ref().write_blocks(100, 2, &[0x5a; 2 * 512]);
    let synced = fs.sync();
    crate::task::thread::KILLED.set(false);
    assert_eq!((written, blocks, synced), (Ok(5), Ok(()), Ok(())));
}

#[test]
fn remount_read_only_preserves_cached_bytes_and_refuses_backend_writes() {
    let (fs, _, _) = reclaim_checks::directory_fixture();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let disk = claimed_mount(
        Box::new(CountingDisk { inner: fs.device.into_inner(), requests: requests.clone() }),
        host_stopped(), true);
    let mut before = [0; 512];
    disk.read_block(0, &mut before).unwrap();
    disk.set_read_only(true);
    assert_eq!(disk.write_block(0, &[0xff; 512]), Err(BlockError::IoError));
    assert_eq!(disk.write_blocks(0, 2, &[0xff; 1024]), Err(BlockError::IoError));
    let mut after = [0; 512];
    disk.read_block(0, &mut after).unwrap();
    assert_eq!(before, after);
    assert_eq!(*requests.lock().unwrap(), vec![Request::Read]);
}

/// Store `pointers` from entry 0 of pointer block `block` (4 KiB blocks).
fn put_pointers(data: &Mutex<Vec<u8>>, block: usize, pointers: &[(usize, u32)]) {
    let mut bytes = data.lock().unwrap();
    for &(index, pointer) in pointers {
        let at = block * 4096 + index * 4;
        bytes[at..at + 4].copy_from_slice(&pointer.to_le_bytes());
    }
}

/// A 1041-block file over the direct, single- and double-indirect ranges,
/// with holes in each, and a run that crosses from the single- to the
/// double-indirect range.
fn mapped_file(data: &Mutex<Vec<u8>>) -> Ext2Inode {
    let mut inode = Ext2Inode::new_regular_file(0o644, 0, 0);
    inode.i_size = 1041 * 4096;
    for i in 0..12 { inode.i_block[i] = 100 + i as u32; }
    inode.i_block[5] = 0;
    inode.i_block[8] = 300;
    inode.i_block[12] = 40;
    inode.i_block[13] = 41;
    let mut single: Vec<(usize, u32)> = (0..20).map(|k| (k, 120 + k as u32)).collect();
    single.push((1023, 200));
    put_pointers(data, 40, &single);
    put_pointers(data, 41, &[(0, 42)]);
    put_pointers(data, 42, &[(0, 201), (1, 202), (2, 203), (4, 205)]);
    inode
}

/// The walk's runs, laid end to end, are the blocks `get_block_num` maps one
/// by one over the same range, in file order, and each run is maximal.
#[test]
fn data_runs_are_the_blocks_get_block_num_maps() {
    let (fs, data, _) = reclaim_checks::directory_fixture();
    let inode = mapped_file(&data);
    let device = fs.device.as_ref();
    for (offset, len) in [(0, 0), (3 * 4096 + 10, 1030 * 4096), (1034 * 4096, 0), (2000 * 4096, 0)] {
        let mut runs = Vec::new();
        file::for_each_data_run(device, &inode, &fs.superblock, offset, len, |first, count| runs.push((first, count)))
            .unwrap();
        let end = if len == 0 { 1041 * 4096 } else { (offset + len).min(1041 * 4096) };
        let expected: Vec<u32> = (offset / 4096..end.div_ceil(4096).max(offset / 4096))
            .filter_map(|logical| file::get_block_num(device, &inode, &fs.superblock, logical as u32).unwrap())
            .collect();
        let walked: Vec<u32> = runs.iter().flat_map(|&(first, count)| first..first + count).collect();
        assert_eq!(walked, expected, "range {offset}+{len}");
        for pair in runs.windows(2) {
            assert_ne!(pair[0].0 + pair[0].1, pair[1].0, "runs {pair:?} were not joined");
        }
    }
    // The run that crosses into the double-indirect range is one run.
    let mut runs = Vec::new();
    file::for_each_data_run(device, &inode, &fs.superblock, 1035 * 4096, 0, |first, count| runs.push((first, count)))
        .unwrap();
    assert_eq!(runs, vec![(200, 4), (205, 1)]);
}

/// A 1 TiB sparse file (2^28 logical blocks) with one block in each of the
/// direct, double- and triple-indirect ranges: the walk skips each absent
/// pointer subtree rather than visiting its holes one by one, so DONTNEED
/// over it is bounded by the blocks and pointer tables it has (Sol review of
/// #3539). Red before the skip: 268,435,456 visits, past the bound. An inode
/// whose size passes the addressable extent ends the walk there.
#[test]
fn a_sparse_walk_skips_absent_pointer_subtrees() {
    let (fs, data, _) = reclaim_checks::directory_fixture();
    let device = fs.device.as_ref();
    let mut inode = Ext2Inode::new_regular_file(0o644, 0, 0);
    inode.i_size = 0;
    inode.i_dir_acl = 1 << 8; // size high bits: 2^40 bytes
    inode.i_block[0] = 100;
    inode.i_block[13] = 41;
    inode.i_block[14] = 43;
    put_pointers(&data, 41, &[(5, 42)]);
    put_pointers(&data, 42, &[(7, 205)]);
    put_pointers(&data, 43, &[(2, 44)]);
    put_pointers(&data, 44, &[(3, 45)]);
    put_pointers(&data, 45, &[(9, 210)]);
    let (p, single) = (1024u32, 12 + 1024u32);
    let double_logical = single + 5 * p + 7;
    let triple_logical = single + p * p + 2 * p * p + 3 * p + 9;
    for (logical, block) in [(0, 100), (double_logical, 205), (triple_logical, 210)] {
        assert_eq!(file::get_block_num(device, &inode, &fs.superblock, logical).unwrap(), Some(block));
    }
    let started = std::time::Instant::now();
    let mut runs = Vec::new();
    file::for_each_data_run(device, &inode, &fs.superblock, 0, 0, |first, count| runs.push((first, count))).unwrap();
    assert_eq!(runs, vec![(100, 1), (205, 1), (210, 1)]);
    // A size past the triple-indirect extent: the same blocks, in bounded time.
    inode.i_dir_acl = u32::MAX;
    runs.clear();
    file::for_each_data_run(device, &inode, &fs.superblock, 0, 0, |first, count| runs.push((first, count))).unwrap();
    assert_eq!(runs, vec![(100, 1), (205, 1), (210, 1)]);
    let elapsed = started.elapsed();
    assert!(elapsed < std::time::Duration::from_secs(2), "the sparse walks took {elapsed:?}");
}

/// `POSIX_FADV_DONTNEED` on an ext2 file gives back the cache's clean copies
/// of its data, so the next read of it reaches the device, while an entry in
/// use stays cached. Without it, a re-read is served from the cache.
#[test]
fn released_file_data_is_read_from_the_device_again() {
    let (fs, data, _) = reclaim_checks::directory_fixture();
    let superblock = fs.superblock;
    let mut inode = Ext2Inode::new_regular_file(0o644, 0, 0);
    inode.i_size = 20 * 4096;
    for i in 0..12 { inode.i_block[i] = 100 + i as u32; }
    inode.i_block[12] = 40;
    put_pointers(&data, 40, &(0..8).map(|k| (k, 112 + k as u32)).collect::<Vec<_>>());
    {
        let mut bytes = data.lock().unwrap();
        for block in 100..120 { bytes[block * 4096..(block + 1) * 4096].fill(block as u8); }
    }
    let requests = Arc::new(Mutex::new(Vec::new()));
    let disk = claimed_mount(
        Box::new(CountingDisk { inner: fs.device.into_inner(), requests: requests.clone() }),
        host_stopped(), true);
    let reads = || requests.lock().unwrap().iter().filter(|r| **r == Request::Read).count();
    let first = file::read_file_range(&disk, &inode, &superblock, 0, 20 * 4096).unwrap();
    assert!(first.chunks(4096).enumerate().all(|(i, block)| block.iter().all(|&b| b == 100 + i as u8)));
    requests.lock().unwrap().clear();
    assert_eq!(file::read_file_range(&disk, &inode, &superblock, 0, 20 * 4096).unwrap(), first);
    assert_eq!(reads(), 0, "the re-read was not served from the cache");

    // Block 100's first sector is in use: it stays.
    let pin = crate::block::cache_kernel::system_cache().pin(disk.uncached(), 800).unwrap();
    assert_eq!(disk.release_clean_data(&inode, &superblock, 4096 * 20, 0).unwrap(), 0, "past the end");
    assert_eq!(disk.release_clean_data(&inode, &superblock, 0, 0).unwrap(), 20 * 8 - 1);
    assert_eq!(file::read_file_range(&disk, &inode, &superblock, 0, 20 * 4096).unwrap(), first);
    assert_eq!(reads(), 20 * 8 - 1, "the released data was not read from the device");
    drop(pin);

    // The pointer block the walk read stays cached: a partial release and
    // re-read read only the released range's data.
    requests.lock().unwrap().clear();
    assert_eq!(disk.release_clean_data(&inode, &superblock, 12 * 4096, 4096).unwrap(), 8);
    assert_eq!(file::read_file_range(&disk, &inode, &superblock, 0, 20 * 4096).unwrap(), first);
    assert_eq!(reads(), 8);
}
