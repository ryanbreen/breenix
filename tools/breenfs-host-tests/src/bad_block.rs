//! #3052: a metadata node that cannot be read costs the file it is in. What
//! other files have pending reaches the disk before the mount turns read-only.
use super::fill_interface::YieldWait;
use super::super::commit::DeviceStore;
use super::*;
use std::sync::Mutex as HostMutex;

const FILES: u64 = 256;
const TEXT: &[u8] = b"written before the bad block was met";

/// A disk that keeps the order of its writes and flushes, for power cuts.
struct Disk {
    bytes: HostMutex<Vec<u8>>,
    /// Writes in order; `None` is a flush.
    log: HostMutex<Vec<Option<(u64, Vec<u8>)>>>,
    last_read: AtomicU64,
}
impl Disk {
    fn new(bytes: Vec<u8>) -> Arc<Self> {
        Arc::new(Self { bytes: HostMutex::new(bytes), log: HostMutex::new(Vec::new()), last_read: AtomicU64::new(0) })
    }
}
impl BlockDevice for Disk {
    fn block_size(&self) -> usize { BLOCK_SIZE }
    fn num_blocks(&self) -> u64 { 16384 }
    fn read_block(&self, block: u64, bytes: &mut [u8]) -> Result<(), BlockError> {
        self.last_read.store(block, Ordering::Relaxed);
        let start = block as usize * BLOCK_SIZE;
        bytes.copy_from_slice(&self.bytes.lock().unwrap()[start..start + bytes.len()]);
        Ok(())
    }
    fn write_block(&self, block: u64, bytes: &[u8]) -> Result<(), BlockError> {
        let start = block as usize * BLOCK_SIZE;
        self.bytes.lock().unwrap()[start..start + bytes.len()].copy_from_slice(bytes);
        self.log.lock().unwrap().push(Some((block, bytes.to_vec())));
        Ok(())
    }
    fn flush(&self) -> Result<(), BlockError> {
        self.log.lock().unwrap().push(None);
        Ok(())
    }
}
fn mount(disk: &Arc<Disk>) -> Arc<BreenFs<YieldWait>> {
    let fs = BreenFs::mount_writable(disk.clone(), Arc::new(BufferCache::new(YieldWait)), 305_200, 1).unwrap();
    fs.init_service().unwrap();
    fs
}
/// A mounted volume, the inode of a file whose node has a bad byte, and a new
/// file on it, durable and empty.
fn fixture() -> (Arc<BreenFs<YieldWait>>, Arc<Disk>, u64, Arc<VNode>) {
    let disk = Disk::new(vec![0; 64 * 1024 * 1024]);
    let sb = Superblock { fs_uuid: [0x52; 16], generation: 1, slot: 1, total_blocks: 16384,
        global_reserve: 4096, next_root_id: 2, ..Superblock::default() };
    let mut files = Files::format(DeviceStore(disk.as_ref()), &sb).unwrap();
    let mut cold = 0;
    for i in 0..FILES {
        let ino = files.create(2, alloc::format!("populated-{i:04}").as_bytes(), 0o644, Time::default()).unwrap();
        // The mount itself reads the first and the last leaf.
        if i == FILES / 2 { cold = ino; }
    }
    files.fsync(disk.as_ref(), &mut Committer::format(sb)).unwrap();
    drop(files);
    let healthy = mount(&disk);
    healthy.getattr(cold).unwrap();
    let node = disk.last_read.load(Ordering::Relaxed) as usize;
    let mut bytes = disk.bytes.lock().unwrap().clone();
    drop(healthy);
    bytes[node * BLOCK_SIZE + BLOCK_SIZE - 1] ^= 1;
    let disk = Disk::new(bytes);
    let fs = mount(&disk);
    let ino = fs.create(2, b"healthy", NewNode::Regular { attrs: InodeAttrs::new(0o644, 0, 0) }).unwrap();
    let file = fs.open(ino).unwrap();
    fs.sync().unwrap();
    disk.log.lock().unwrap().clear();
    (fs, disk, cold, file)
}
fn write(fs: &BreenFs<YieldWait>, node: &VNode, bytes: &[u8]) -> Result<WriteResult, Errno> {
    fs.write(node, WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: false }, bytes)
        .map_err(WriteError::errno)
}
/// What a mount of `bytes` finds in the healthy file.
fn after_restart(bytes: Vec<u8>) -> Vec<u8> {
    let fs = mount(&Disk::new(bytes));
    let node = fs.open(fs.lookup(2, b"healthy").unwrap()).unwrap();
    let mut found = vec![0; 2 * BLOCK_SIZE];
    let len = fs.read(&node, 0, &mut found).unwrap();
    found.truncate(len);
    found
}

#[test]
fn a_bad_node_costs_no_other_file_its_pending_writes() {
    let (fs, disk, cold, file) = fixture();
    let before = disk.bytes.lock().unwrap().clone();
    write(&fs, &file, TEXT).unwrap();
    assert_eq!(fs.getattr(cold).map(|_| ()), Err(Errno(EIO)));
    // Read-only at once for changes, and the reader does not wait for the disk.
    assert_eq!(write(&fs, &file, b"later").map(|_| ()), Err(Errno(EROFS)));
    assert_eq!(fs.create(2, b"later", NewNode::Regular { attrs: InodeAttrs::new(0o644, 0, 0) }), Err(Errno(EROFS)));
    assert_eq!(fs.read_only(), Ok(true));
    assert!(disk.log.lock().unwrap().is_empty());
    let _ = measurement::service(&fs);
    assert_eq!(fs.failure(), Some(("observed-metadata", EIO)));
    assert_eq!(after_restart(disk.bytes.lock().unwrap().clone()), TEXT);
    // Its data reached the disk, so an fsync has nothing to report.
    assert_eq!(fs.fsync_seen(&file, Some(&AtomicU64::new(0))), Ok(()));

    // The power fails at each write and each flush of that last checkpoint,
    // with none, all, or every other one of the writes since the last flush.
    let log = disk.log.lock().unwrap().clone();
    let mut seen = [false; 2];
    for cut in 0..=log.len() {
        let flushed = log[..cut].iter().rposition(Option::is_none).unwrap_or(0);
        for kept in [0, 1, 2] {
            let mut image = before.clone();
            for (n, event) in log[..cut].iter().enumerate() {
                let Some((block, bytes)) = event else { continue };
                if n < flushed || kept == 1 || kept == 2 && n % 2 == 0 {
                    let start = *block as usize * BLOCK_SIZE;
                    image[start..start + bytes.len()].copy_from_slice(bytes);
                }
            }
            let found = after_restart(image);
            assert!(found.is_empty() || found == TEXT, "cut {cut} of {}, kept {kept}: {found:?}", log.len());
            seen[usize::from(!found.is_empty())] = true;
        }
    }
    assert_eq!(seen, [true; 2], "the cuts cover the file before and after");
}

/// Stores through a shared mapping wait in memory with no commit under way,
/// and here a shutdown is the next thing to come.
#[test]
fn a_bad_node_costs_no_other_file_its_mapped_stores() {
    let (fs, disk, cold, file) = fixture();
    write(&fs, &file, &[b'.'; BLOCK_SIZE]).unwrap();
    fs.sync().unwrap();
    let binding = crate::memory::file_map::bind_host(file.clone(), BLOCK_SIZE as u64, true, true, true);
    binding.store(0, b'!').unwrap();
    assert_eq!(fs.getattr(cold).map(|_| ()), Err(Errno(EIO)));
    drop(binding);
    fs.shutdown("bad-block", u64::MAX).unwrap();
    assert_eq!(fs.failure(), Some(("observed-metadata", EIO)));
    assert_eq!(after_restart(disk.bytes.lock().unwrap().clone())[..2], *b"!.");
}
