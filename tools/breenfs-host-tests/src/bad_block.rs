//! #3052: a block that cannot be read costs the file it is in. What other files
//! have pending reaches the disk before the mount turns read-only.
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
    /// A block that fails each read; block 0 stands for none.
    unreadable: AtomicU64,
}
impl Disk {
    fn new(bytes: Vec<u8>) -> Arc<Self> {
        Arc::new(Self { bytes: HostMutex::new(bytes), log: HostMutex::new(Vec::new()), last_read: AtomicU64::new(0),
            unreadable: AtomicU64::new(0) })
    }
}
impl BlockDevice for Disk {
    fn block_size(&self) -> usize { BLOCK_SIZE }
    fn num_blocks(&self) -> u64 { 16384 }
    fn read_block(&self, block: u64, bytes: &mut [u8]) -> Result<(), BlockError> {
        self.last_read.store(block, Ordering::Relaxed);
        if block != 0 && block == self.unreadable.load(Ordering::Relaxed) {
            return Err(BlockError::IoError);
        }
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
/// A new file `name`, open.
fn create(fs: &BreenFs<YieldWait>, name: &[u8]) -> Arc<VNode> {
    let ino = fs.create(2, name, NewNode::Regular { attrs: InodeAttrs::new(0o644, 0, 0) }).unwrap();
    fs.open(ino).unwrap()
}
/// `run` on a thread of its own, which it must not hang.
fn in_time<T: Send + 'static>(run: impl FnOnce() -> T + Send + 'static) -> T {
    let (done, ended) = std::sync::mpsc::channel();
    std::thread::spawn(move || done.send(run()));
    ended.recv_timeout(std::time::Duration::from_secs(20)).expect("it hangs")
}
/// A volume with many files, one of them, and the block of its inode's node.
fn volume() -> (Vec<u8>, u64, usize) {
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
    let bytes = disk.bytes.lock().unwrap().clone();
    drop(healthy);
    (bytes, cold, node)
}
/// A mounted volume, the inode of a file whose node has a bad byte, and a new
/// file on it, durable and empty.
fn fixture() -> (Arc<BreenFs<YieldWait>>, Arc<Disk>, u64, Arc<VNode>) {
    let (mut bytes, cold, node) = volume();
    bytes[node * BLOCK_SIZE + BLOCK_SIZE - 1] ^= 1;
    let disk = Disk::new(bytes);
    let fs = mount(&disk);
    let file = create(&fs, b"healthy");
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

/// The last page of a mapped file is written together with the rest of its
/// block, which is read for that. A block that no longer reads costs no other
/// file anything, in a pass of the worker or in a shutdown.
#[test]
fn a_bad_data_block_costs_no_other_file_its_pending_writes() {
    for shutdown in [false, true] {
        let (fs, disk, _, file) = fixture();
        let short = create(&fs, b"short");
        write(&fs, &short, b"short").unwrap();
        fs.sync().unwrap();
        let block = fs.map_extents(&short, 0, 1).unwrap().1[0].physical.unwrap() / BLOCK_SIZE as u64;
        let binding = crate::memory::file_map::bind_host(short.clone(), BLOCK_SIZE as u64, true, true, true);
        binding.store(0, b'!').unwrap();
        write(&fs, &file, TEXT).unwrap();
        disk.unreadable.store(block, Ordering::Relaxed);
        let branch = if shutdown {
            fs.shutdown("bad-block", u64::MAX).unwrap();
            "shutdown-sync"
        } else {
            short.map.request_writeback();
            let _ = measurement::service(&fs);
            "service-mappings"
        };
        assert_eq!(fs.failure(), Some((branch, EIO)));
        assert_eq!(after_restart(disk.bytes.lock().unwrap().clone()), TEXT, "shutdown {shutdown}");
        drop(binding);
    }
}

/// An ordinary checkpoint is the first to meet the bad node, for a read's
/// access time. It goes on without that time, and then the mount fails.
#[test]
fn a_bad_node_under_a_file_time_costs_no_pending_write() {
    let (bytes, cold, node) = volume();
    let disk = Disk::new(bytes);
    let fs = mount(&disk);
    let (file, held) = (create(&fs, b"healthy"), fs.open(cold).unwrap());
    fs.sync().unwrap();
    fs.release_caches().unwrap();
    disk.last_read.store(0, Ordering::Relaxed);
    fs.getattr(cold).unwrap();
    assert_eq!(disk.last_read.load(Ordering::Relaxed), node as u64);
    disk.bytes.lock().unwrap()[node * BLOCK_SIZE + BLOCK_SIZE - 1] ^= 1;
    fs.release_caches().unwrap();
    write(&fs, &file, TEXT).unwrap();
    fs.touch(&held, true);
    assert_eq!(fs.sync(), Ok(()));
    let _ = measurement::service(&fs);
    assert_eq!(fs.failure(), Some(("apply-touches", EIO)));
    disk.bytes.lock().unwrap()[node * BLOCK_SIZE + BLOCK_SIZE - 1] ^= 1;
    assert_eq!(after_restart(disk.bytes.lock().unwrap().clone()), TEXT);
}

/// The node of a file whose data is in memory can no longer be read when a time
/// is due for the file, whether or not its inode is in memory. A read gives its
/// data, drops its access time, and the mount goes on. A stat that finds the time
/// of a mapping or a listing fails as on any bad node: what waits reaches the disk.
#[test]
fn a_bad_node_under_a_due_access_time_costs_no_pending_write() {
    const AT: u64 = 4_000_000_000;
    for (inode_cached, read) in [(true, true), (false, true), (true, false)] {
        let (bytes, cold, _) = volume();
        let disk = Disk::new(bytes);
        let fs = mount(&disk);
        let (file, held) = (create(&fs, b"healthy"), fs.open(cold).unwrap());
        write(&fs, &held, b"cold").unwrap();
        fs.sync().unwrap();
        fs.release_caches().unwrap();
        fs.getattr(cold).unwrap();
        let node = disk.last_read.load(Ordering::Relaxed);
        let read_at = |at| crate::time::with_unix_time(at, || {
            let mut data = [0; 8];
            assert_eq!(fs.read(&held, 0, &mut data), Ok(4), "inode cached {inode_cached}");
            assert_eq!(data[..4], *b"cold");
        });
        read_at(0);
        write(&fs, &file, TEXT).unwrap();
        if !inode_cached { fs.inner.state.lock().inodes.clear(); }
        fs.inner.decoded.clear();
        fs.inner.cache.buffers().shrink(usize::MAX);
        disk.unreadable.store(node, Ordering::Relaxed);
        if read {
            read_at(AT);
            assert_eq!(fs.read_only(), Ok(false), "inode cached {inode_cached}");
            write(&fs, &file, TEXT).unwrap();
            fs.sync().unwrap();
            assert_eq!(fs.failure(), None);
            disk.unreadable.store(0, Ordering::Relaxed);
            assert_ne!(fs.getattr(cold).unwrap().times.atime.sec as u64, AT);
            read_at(AT);
            assert_eq!(fs.getattr(cold).unwrap().times.atime.sec as u64, AT);
        } else {
            fs.touch(&held, true);
            assert_eq!(fs.getattr(cold).map(|_| ()), Err(Errno(EIO)));
            let _ = measurement::service(&fs);
            assert!(fs.failure().is_some());
            disk.unreadable.store(0, Ordering::Relaxed);
        }
        assert_eq!(after_restart(disk.bytes.lock().unwrap().clone()), TEXT, "inode cached {inode_cached}, read {read}");
    }
}

/// A generation waits for memory, and holds what is left of a full volume, when
/// the worker gets a mapped store to write. Only the worker can install that
/// generation, so it does not wait for the space, on a damaged mount or not.
#[test]
fn the_worker_installs_a_parked_generation_before_it_needs_its_space() {
    for damaged in [true, false] {
        let (fs, disk, cold, file) = fixture();
        let mapped = create(&fs, b"mapped");
        write(&fs, &mapped, &[b'.'; BLOCK_SIZE]).unwrap();
        fs.sync().unwrap();
        write(&fs, &file, TEXT).unwrap();
        super::memory::hold(true);
        let (parked, _) = super::dirty_heap_bound::refuse_allocation(Inode::default().encode().len(), 1, || {
            measurement::as_worker(&fs, || fs.commit_generation_up_to(0, u64::MAX, true))
        });
        super::memory::hold(false);
        assert_eq!(parked, Err(Errno(ENOMEM)));
        assert!(fs.inner.state.lock().parked.is_some());
        let binding = crate::memory::file_map::bind_host(mapped.clone(), BLOCK_SIZE as u64, true, true, true);
        binding.store(0, b'!').unwrap();
        let [charged, _, free, reserve] = measurement::ledger(&fs);
        measurement::leak_grant(&fs, free - reserve - charged);
        mapped.map.request_writeback();
        if damaged {
            assert_eq!(fs.getattr(cold).map(|_| ()), Err(Errno(EIO)));
        }
        let worker = fs.clone();
        in_time(move || for _ in 0..4 { let _ = measurement::service(&worker); });
        assert!(fs.inner.state.lock().parked.is_none());
        assert_eq!(fs.failure(), damaged.then_some(("observed-metadata", EIO)));
        assert_eq!(after_restart(disk.bytes.lock().unwrap().clone()), TEXT, "damaged {damaged}");
        drop(binding);
    }
}
