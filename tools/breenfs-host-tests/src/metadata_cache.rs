//! Device and B-tree observations through the production BreenFS mount.
use super::super::{
    btree::{self, NodeStore},
    commit::DeviceStore,
    format::{BlockPtr, Key, NodeHeader},
};
use super::*;
use alloc::{format, vec};
use std::sync::Mutex as HostMutex;

struct NoWait;
impl Wait for NoWait {
    fn generation(&self) -> u64 {
        0
    }
    fn wait(&self, _: u64) {
        panic!("synchronous metadata cache test waited")
    }
    fn wake_all(&self) {}
}

struct Disk {
    bytes: HostMutex<Vec<u8>>,
    reads: AtomicU64,
    flush_hook: HostMutex<Option<Box<FlushHook>>>,
}

type FlushHook = dyn FnMut(&Disk) -> Result<(), BlockError> + Send;

impl Disk {
    fn new(bytes: Vec<u8>) -> Self {
        Self {
            bytes: HostMutex::new(bytes),
            reads: AtomicU64::new(0),
            flush_hook: HostMutex::new(None),
        }
    }
}

impl BlockDevice for Disk {
    fn block_size(&self) -> usize {
        BLOCK_SIZE
    }
    fn num_blocks(&self) -> u64 {
        (self.bytes.lock().unwrap().len() / BLOCK_SIZE) as u64
    }
    fn read_block(&self, start: u64, out: &mut [u8]) -> Result<(), BlockError> {
        self.read_blocks(start, 1, out)
    }
    fn read_blocks(&self, start: u64, count: usize, out: &mut [u8]) -> Result<(), BlockError> {
        assert_eq!(out.len(), count * BLOCK_SIZE);
        let start = start as usize * BLOCK_SIZE;
        out.copy_from_slice(
            self.bytes
                .lock()
                .unwrap()
                .get(start..start + out.len())
                .ok_or(BlockError::OutOfBounds)?,
        );
        self.reads.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
    fn write_block(&self, start: u64, bytes: &[u8]) -> Result<(), BlockError> {
        let start = start as usize * BLOCK_SIZE;
        self.bytes
            .lock()
            .unwrap()
            .get_mut(start..start + bytes.len())
            .ok_or(BlockError::OutOfBounds)?
            .copy_from_slice(bytes);
        Ok(())
    }
    fn flush(&self) -> Result<(), BlockError> {
        match self.flush_hook.lock().unwrap().as_mut() {
            Some(hook) => hook(self),
            None => Ok(()),
        }
    }
}

fn name(index: usize) -> alloc::string::String {
    format!("file-{index:05}")
}

fn fixture(count: usize) -> (Arc<BreenFs<NoWait>>, Arc<Disk>, Vec<u64>) {
    let disk = Arc::new(Disk::new(vec![0; 64 * 1024 * 1024]));
    let sb = Superblock {
        fs_uuid: [0x29; 16],
        generation: 1,
        slot: 1,
        total_blocks: 16384,
        global_reserve: 4096,
        next_root_id: 2,
        dirhash_key: [0x71; 16],
        ..Superblock::default()
    };
    let mut files = Files::format(DeviceStore(disk.as_ref()), &sb).unwrap();
    let inodes = (0..count)
        .map(|index| {
            files
                .create(2, name(index).as_bytes(), 0o600, Time::default())
                .unwrap()
        })
        .collect();
    files
        .fsync(disk.as_ref(), &mut Committer::format(sb))
        .unwrap();
    let fs =
        BreenFs::mount_writable(disk.clone(), Arc::new(BufferCache::new(NoWait)), 197, 1).unwrap();
    fs.init_service().unwrap();
    (fs, disk, inodes)
}

fn leaf(disk: &Disk, mut ptr: BlockPtr, ino: u64) -> BlockPtr {
    let key = Key {
        object: ino,
        item_type: format::INODE,
        offset: 0,
    };
    while ptr.level != 0 {
        let node = DeviceStore(disk).read_node(ptr).unwrap();
        let child = node
            .children
            .partition_point(|entry| entry.key <= key)
            .saturating_sub(1);
        ptr = node.child(child);
    }
    ptr
}

fn chmod(fs: &BreenFs<NoWait>, ino: u64, mode: u16) {
    fs.setattr(
        ino,
        SetAttr {
            mode: Some(mode),
            ..SetAttr::default()
        },
    )
    .unwrap();
}

#[test]
fn d4_wakes_fsync_before_starting_adoption() {
    use super::super::node_cache::test_adoption;

    let (fs, disk, inodes) = fixture(2);
    chmod(&fs, inodes[0], 0o644);
    let waiter = measurement::publication_waiter(&fs);
    assert_eq!(waiter.result(), None);
    let mount = fs.clone();
    test_adoption::on_start(move |prepared| {
        let durable = mount.inner.state.lock().durable.clone();
        assert_eq!(waiter.result(), Some(Ok(())), "fsync still waiting at adoption");
        assert_eq!(durable.generation, waiter.generation());
        let ptr = prepared.superblock().space_root;

        // The actual installed view can read the new node, but neither its
        // pending encoder buffers nor an adopted entry can supply the bytes.
        let reads = disk.reads.load(Ordering::Relaxed);
        let state = mount.inner.state.lock();
        let node = state.files.read_node_for_test(ptr).unwrap();
        assert_eq!(node.header.generation, durable.generation);
        assert_eq!(disk.reads.load(Ordering::Relaxed) - reads, 1);
    });
    fs.sync().unwrap();
}

#[test]
fn d4_reports_a_written_node_rejected_by_the_decoder() {
    use super::failed_mount_teardown::{init_log, messages};
    use super::super::node_cache::test_adoption;

    init_log();
    let (fs, disk, inodes) = fixture(2);
    test_adoption::on_start(|prepared| test_adoption::reject(prepared.superblock().space_root));
    chmod(&fs, inodes[0], 0o644);
    fs.sync().unwrap();

    let durable = fs.inner.state.lock().durable.clone();
    let ptr = durable.space_root;
    assert_eq!(fs.inner.decoded.adoption_decode_errors.load(Ordering::Relaxed), 1);
    let reports: Vec<_> = messages().into_iter().filter(|line| line.contains("adoption decode")).collect();
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert!(reports[0].contains(&format!("node={} generation={}", ptr.addr, ptr.generation)));
    let store = fs.inner.cache.store(disk.clone(), &durable, &fs.inner.decoded);
    let reads = disk.reads.load(Ordering::Relaxed);
    assert_eq!(store.read_node(ptr).unwrap().encode().unwrap().0, ptr);
    assert_eq!(disk.reads.load(Ordering::Relaxed) - reads, 1);
}

#[test]
fn d4_delayed_adoption_cannot_resurrect_a_reused_block() {
    use super::super::commit::PreparedCommit;

    let disk = Arc::new(Disk::new(vec![0; 16384 * BLOCK_SIZE]));
    let mut durable = Superblock {
        fs_uuid: [43; 16],
        generation: 1,
        total_blocks: 16384,
        ..Superblock::default()
    };
    let encoding = |addr, generation, payload| {
        btree::Node::leaf(
            NodeHeader { fs_uuid: durable.fs_uuid, addr, generation, tree: 1, ..NodeHeader::default() },
            vec![(Key::default(), btree::Value::copy(payload).unwrap())],
        ).encode().unwrap()
    };
    let (old, old_bytes) = encoding(20, 1, b"old");
    let (untouched, untouched_bytes) = encoding(30, 1, b"untouched");
    let (new, new_bytes) = encoding(20, 4, b"new");
    let a = PreparedCommit::adoption_fixture(1, [(old, old_bytes), (untouched, untouched_bytes)]);
    let b = PreparedCommit::adoption_fixture(4, [(new, new_bytes.clone())]);
    let cache = BufferCache::new(NoWait);
    let decoded = Arc::new(DecodedNodes::new(512 << 20));

    // Drive the retirement and adoption paths in the contested order, with
    // the generations in between represented by the commit gap.
    decoded.retire_overwritten(&a);
    for (ptr, bytes) in a.encoded_nodes() {
        disk.write_block(ptr.addr, bytes).unwrap();
    }
    decoded.retire_overwritten(&b);
    disk.write_block(new.addr, &new_bytes).unwrap();
    durable.generation = new.generation;
    decoded.adopt_committed(&a);

    let probe = CachedNodeStore::with_device(&cache, Arc::new(Disk::new(Vec::new())), &durable, decoded.clone());
    assert!(probe.read_node(old).is_err(), "adoption resurrected the reused block");
    assert!(probe.read_node(untouched).is_ok(), "adoption lost an unrelated block");
    let store = CachedNodeStore::with_device(&cache, disk, &durable, decoded);
    assert_eq!(store.read_node(new).unwrap().encode().unwrap(), (new, new_bytes));
}

#[test]
fn d4_commit_adopts_nodes_without_device_reads() {
    let (fs, disk, inodes) = fixture(2);
    let previous = fs.inner.state.lock().durable.generation;
    chmod(&fs, inodes[0], 0o644);
    fs.sync().unwrap();

    let durable = fs.inner.state.lock().durable.clone();
    let ptr = durable.space_root;
    assert_eq!(ptr.generation, previous + 1);
    // Use a fresh raw-cache keyspace with the mount's decoded cache.
    let store = fs.inner.cache.store(disk.clone(), &durable, &fs.inner.decoded);
    let reads = disk.reads.load(Ordering::Relaxed);
    store.read_node(ptr).unwrap();
    assert_eq!(disk.reads.load(Ordering::Relaxed) - reads, 0);
}

#[test]
fn d4_adopted_nodes_match_device_decoding_byte_for_byte() {
    let (fs, disk, inodes) = fixture(256);
    chmod(&fs, inodes[0], 0o644);
    fs.sync().unwrap();

    let state = fs.inner.state.lock();
    let durable = state.durable.clone();
    let root = state.files.root_pointer();
    drop(state);
    assert!(root.level > 0);
    let store = fs.inner.cache.store(disk.clone(), &durable, &fs.inner.decoded);
    let device = DeviceStore(disk.as_ref());
    for ptr in [durable.space_root, root, leaf(&disk, root, inodes[0])] {
        assert_eq!(ptr.generation, durable.generation);
        let from_disk = device.read_node(ptr).unwrap();
        let bytes = device.get(ptr.addr).unwrap();
        let reads = disk.reads.load(Ordering::Relaxed);
        let adopted = store.read_node(ptr).unwrap();
        assert_eq!(adopted.header, from_disk.header);
        assert_eq!(adopted.items, from_disk.items);
        assert_eq!(adopted.encode().unwrap(), (ptr, bytes), "node {ptr:?}");
        assert_eq!(disk.reads.load(Ordering::Relaxed), reads, "node was read back");
    }
}

fn written_pointer(disk: &Disk, addr: u64) -> BlockPtr {
    let bytes = DeviceStore(disk).get(addr).unwrap();
    let header = NodeHeader::decode(&bytes).unwrap();
    BlockPtr {
        addr: header.addr,
        generation: header.generation,
        level: header.level,
        csum: u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
    }
}

#[test]
fn d4_failed_and_rolled_back_commit_keeps_its_nodes_out_of_the_cache() {
    use super::super::commit::publication_measurement;

    let (fs, disk, inodes) = fixture(2);
    chmod(&fs, inodes[0], 0o644);
    fs.sync().unwrap();
    let durable = fs.inner.state.lock().durable.clone();
    // Sample the successful case before preparing the failed one, which
    // would itself read the previous root and could warm it on old code.
    let control = fs.inner.cache.store(Arc::new(Disk::new(Vec::new())), &durable, &fs.inner.decoded)
        .read_node(durable.space_root);

    // Keep the successfully flushed nodes. Roll back the superblock writes
    // when their flush fails, so the written nodes cannot be found via recovery.
    let mut stable = None;
    *disk.flush_hook.lock().unwrap() = Some(Box::new(move |disk| {
        let mut bytes = disk.bytes.lock().unwrap();
        match stable.take() {
            None => {
                stable = Some(bytes.clone());
                Ok(())
            }
            Some(first_flush) => {
                *bytes = first_flush;
                Err(BlockError::IoError)
            }
        }
    }));
    chmod(&fs, inodes[0], 0o640);
    publication_measurement::start();
    assert_eq!(fs.sync(), Err(Errno(EIO)));
    let writes = publication_measurement::take().staged;
    assert!(!writes.is_empty());
    assert_eq!(recover::recover(disk.as_ref(), false).unwrap().generation, durable.generation);
    assert_eq!(fs.inner.state.lock().durable.generation, durable.generation);

    // Widen only this probe's generation ceiling to expose an accidental
    // cache admission even though recovery will never name these pointers.
    let mut probe = durable.clone();
    probe.generation += 1;
    let store = fs.inner.cache.store(disk.clone(), &probe, &fs.inner.decoded);
    for (addr, _) in writes {
        let ptr = written_pointer(&disk, addr);
        assert_eq!(ptr.generation, probe.generation);
        let reads = disk.reads.load(Ordering::Relaxed);
        store.read_node(ptr).unwrap();
        assert_eq!(disk.reads.load(Ordering::Relaxed) - reads, 1, "failed commit node was adopted");
    }
    assert!(control.is_ok(), "successful commit control was not adopted");
}

#[test]
fn d4_first_flush_crash_cannot_expose_new_nodes_to_the_old_generation() {
    use super::super::commit::publication_measurement;

    let (fs, disk, inodes) = fixture(2);
    let old = fs.inner.state.lock().durable.clone();
    let mut writer = Some(Arc::clone(&fs));
    *disk.flush_hook.lock().unwrap() = Some(Box::new(move |disk| {
        let Some(writer) = writer.take() else { return Ok(()) };
        // This image has all the node writes and neither superblock write.
        let crash = Arc::new(Disk::new(disk.bytes.lock().unwrap().clone()));
        let previous = recover::recover(crash.as_ref(), false).unwrap();
        assert_eq!(previous.generation, old.generation);
        assert_eq!(previous.space_root, old.space_root);
        assert_eq!(writer.inner.state.lock().durable.generation, old.generation);

        let writes = publication_measurement::take().staged;
        assert!(!writes.is_empty());
        let older = writer.inner.cache.store(crash.clone(), &previous, &writer.inner.decoded);
        older.read_node(previous.space_root).unwrap();
        let mut next = previous;
        next.generation += 1;
        // An empty device ensures this probe can only succeed on a decoded hit.
        let probe = writer.inner.cache.store(Arc::new(Disk::new(Vec::new())), &next, &writer.inner.decoded);
        for (addr, _) in writes {
            let ptr = written_pointer(&crash, addr);
            assert_eq!(ptr.generation, next.generation);
            assert!(older.read_node(ptr).is_err(), "old view recognized a future node");
            assert!(probe.read_node(ptr).is_err(), "node was admitted before publication");
        }
        Ok(())
    }));

    chmod(&fs, inodes[0], 0o644);
    publication_measurement::start();
    fs.sync().unwrap();
    let durable = fs.inner.state.lock().durable.clone();
    let store = fs.inner.cache.store(Arc::new(Disk::new(Vec::new())), &durable, &fs.inner.decoded);
    assert!(store.read_node(durable.space_root).is_ok(), "successful publication did not admit its root");
}

#[test]
fn d4_decoded_budget_scales_with_ram_and_evicts_cold_nodes() {
    let durable = Superblock {
        fs_uuid: [42; 16],
        generation: 1,
        total_blocks: 16384,
        ..Superblock::default()
    };
    let disk = Arc::new(Disk::new(vec![0; 64 * 1024 * 1024]));
    let mut node = btree::Node::leaf(
        NodeHeader { fs_uuid: durable.fs_uuid, generation: 1, tree: 1, ..NodeHeader::default() },
        vec![(Key::default(), btree::Value::copy(b"payload").unwrap())],
    );
    // A decoded leaf retains its payload buffer, so these nodes consume
    // more than 4 MiB. The same working set goes through both budgets.
    let pointers: Vec<_> = (0..300).map(|i| {
        node.header.addr = 20 + 4 * i;
        let (ptr, bytes) = node.encode().unwrap();
        disk.write_block(ptr.addr, &bytes).unwrap();
        ptr
    }).collect();

    for (ram_mib, cold_reads) in [(512, 1), (2048, 0)] {
        let cache = BufferCache::new(NoWait);
        let decoded = Arc::new(DecodedNodes::new(ram_mib << 20));
        let store = CachedNodeStore::with_device(&cache, disk.clone(), &durable, decoded.clone());
        for (i, &ptr) in pointers.iter().enumerate() {
            store.read_node(ptr).unwrap();
            if i % 32 == 0 {
                store.read_node(pointers[0]).unwrap();
            }
        }
        let probe = CachedNodeStore::with_device(&cache, disk.clone(), &durable, decoded);
        let reads = disk.reads.load(Ordering::Relaxed);
        probe.read_node(pointers[0]).unwrap();
        probe.read_node(*pointers.last().unwrap()).unwrap();
        assert_eq!(disk.reads.load(Ordering::Relaxed), reads, "hot nodes on {ram_mib} MiB");
        probe.read_node(pointers[1]).unwrap();
        assert_eq!(disk.reads.load(Ordering::Relaxed) - reads, cold_reads, "cold node on {ram_mib} MiB");
    }
}

#[test]
fn metadata_cache_keeps_an_unchanged_leaf_across_install() {
    let (fs, disk, inodes) = fixture(256);
    let unchanged = inodes[129];
    let ptr = {
        let state = fs.inner.state.lock();
        let ptr = leaf(&disk, state.files.root_pointer(), unchanged);
        state.files.read_node_for_test(ptr).unwrap();
        ptr
    };

    chmod(&fs, inodes[0], 0o644);
    fs.sync().unwrap();
    let state = fs.foreground_lock().unwrap();
    assert_eq!(leaf(&disk, state.files.root_pointer(), unchanged), ptr);
    let reads = disk.reads.load(Ordering::Relaxed);
    btree::measurement::take_decodes();
    state.files.read_node_for_test(ptr).unwrap();
    assert_eq!(
        (
            disk.reads.load(Ordering::Relaxed) - reads,
            btree::measurement::take_decodes()
        ),
        (0, 0),
        "unchanged leaf missed the decoded cache after install",
    );
}

#[test]
fn metadata_cache_rejects_a_reclaimed_pointer() {
    let (fs, disk, inodes) = fixture(2);
    let ptr = {
        let state = fs.inner.state.lock();
        let ptr = state.durable.space_root;
        state.files.read_node_for_test(ptr).unwrap();
        ptr
    };
    chmod(&fs, inodes[0], 0o644);
    fs.sync().unwrap();
    let released = fs.inner.state.lock().durable.generation;

    chmod(&fs, inodes[0], 0o640);
    fs.sync().unwrap();
    let quarantined_reads = {
        let state = fs.foreground_lock().unwrap();
        assert_eq!(state.durable.generation, released + 1);
        let reads = disk.reads.load(Ordering::Relaxed);
        state.files.read_node_for_test(ptr).unwrap();
        disk.reads.load(Ordering::Relaxed) - reads
    };

    // Nodes follow the mount's last node (design 2.5), so the released
    // address is taken again once the node cursor has used the free space
    // after it and returns to the range the releases rebuilt behind it, and
    // no earlier than G+2 (reuse rule). Each sync writes at least one node.
    let mut syncs = 0;
    let (state, bytes, header) = loop {
        chmod(&fs, inodes[0], [0o660, 0o640][syncs % 2]);
        fs.sync().unwrap();
        syncs += 1;
        let state = fs.foreground_lock().unwrap();
        let bytes = DeviceStore(disk.as_ref()).get(ptr.addr).unwrap();
        if let Ok(header) = NodeHeader::decode(&bytes) {
            if header.generation != ptr.generation {
                break (state, bytes, header);
            }
        }
        drop(state);
        assert!(syncs < 16384 / 4, "address {} was not reclaimed in {syncs} syncs", ptr.addr);
    };
    println!("RECLAIMED address {} at generation {} after {syncs} syncs (released at {released})",
        ptr.addr, header.generation);
    assert_eq!(header.addr, ptr.addr);
    assert!(header.generation >= released + 2,
        "address {} reused at generation {}, before {} (G+2)", ptr.addr, header.generation, released + 2);
    let new_ptr = BlockPtr {
        addr: header.addr,
        generation: header.generation,
        csum: u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
        level: header.level,
    };
    assert!(
        state.files.read_node_for_test(ptr).is_err(),
        "recycled address returned the old node"
    );
    state.files.read_node_for_test(new_ptr).unwrap();
    assert_eq!(quarantined_reads, 0, "quarantined node was evicted");
}

#[test]
fn metadata_cache_keeps_an_unrelated_inode_through_write_and_install() {
    let (fs, _, inodes) = fixture(2);
    let expected = fs.getattr(inodes[0]).unwrap();
    let writer = fs.open(inodes[1]).unwrap();
    let write = WriteReq {
        at: WriteAt::Offset(0),
        limit: u64::MAX,
        clear_setid: false,
    };
    fs.write(&writer, write, b"new data").unwrap();
    let check = || {
        btree::measurement::take_mutations();
        assert_eq!(fs.getattr(inodes[0]).unwrap(), expected);
        assert_eq!(
            btree::measurement::take_mutations()[6],
            0,
            "cached inode traversed the tree"
        );
    };
    check();
    fs.sync().unwrap();
    // Process the writer's bounded install refresh before measuring the
    // unrelated lookup. The refresh reads its newly allocated block count.
    let attrs = fs.getattr(inodes[1]).unwrap();
    assert_eq!((attrs.size, attrs.blocks), (8, 8));
    check();
}

#[test]
fn metadata_cache_stat_10000() {
    let (fs, disk, inodes) = fixture(10_000);
    let pass = || {
        let reads = disk.reads.load(Ordering::Relaxed);
        for (index, &expected) in inodes.iter().enumerate() {
            let ino = fs.lookup(2, name(index).as_bytes()).unwrap();
            assert_eq!(ino, expected);
            assert_eq!(fs.getattr(ino).unwrap().size, 0);
        }
        disk.reads.load(Ordering::Relaxed) - reads
    };
    let cold = pass();
    let warm = pass();
    chmod(&fs, inodes[0], 0o644);
    fs.sync().unwrap();
    let after_commit = pass();
    std::println!("STAT_10000 device_requests cold={cold} warm={warm} after_commit={after_commit}");
    assert!(cold > 0);
    assert!(
        after_commit < cold,
        "the commit cold-started the metadata working set"
    );
}
