//! E24 ledger 485(h): mapped-file properties from memory and signals, through
//! the production BreenFS VFS and file_map mutation/writeback algorithms.
//! Host bindings model user leaves; they do not execute signals or a scheduler.
use crate::{
    attrs::InodeAttrs,
    block::cache::BufferCache,
    breenfs::{commit::{Committer, DeviceStore}, format::{Superblock, Time}, ops::Files, vfs::BreenFs},
    memory::file_map::{bind_host, sync_range, HostFault},
    read_conformance::{Disk, NoWait},
    vfs::*,
};
use std::sync::{Arc, Mutex};
const PAGE: u64 = 4096;

fn fixture(bytes: &[u8]) -> (Arc<BreenFs<NoWait>>, Arc<Disk>, Arc<VNode>) {
    fixture_with_journal(bytes, false)
}

fn fixture_with_journal(bytes: &[u8], journal: bool) -> (Arc<BreenFs<NoWait>>, Arc<Disk>, Arc<VNode>) {
    let disk = Arc::new(Disk { bytes: Mutex::new(vec![0; 64 * 1024 * 1024]), writable: true });
    let sb = Superblock { fs_uuid: [0x48; 16], generation: 1, slot: 1,
        total_blocks: 16384, global_reserve: 4096, next_root_id: 2,
        ..Superblock::default() };
    let mut files = Files::format(DeviceStore(disk.as_ref()), &sb).unwrap();
    let ino = files.create(2, b"mapped", 0o600, Time::default()).unwrap();
    if !bytes.is_empty() { files.write(disk.as_ref(), ino, 0, bytes, Time::default()).unwrap(); }
    files.fsync(disk.as_ref(), &mut Committer::format(sb)).unwrap();
    drop(files);
    if journal {
        let chosen = crate::breenfs::recover::recover(disk.as_ref(), true).unwrap();
        crate::breenfs::journal_apply::add_region(disk.as_ref(), chosen, 2048).unwrap().unwrap();
    }
    let fs = BreenFs::mount_writable(disk.clone(), Arc::new(BufferCache::new(NoWait)), 71, 1).unwrap();
    let node = fs.open(ino).unwrap();
    (fs, disk, node)
}
fn read(fs: &dyn FileSystem, node: &VNode, offset: u64, length: usize) -> Vec<u8> {
    let mut bytes = vec![0xee; length];
    let n = fs.read(node, offset, &mut bytes).unwrap();
    bytes.truncate(n);
    bytes
}
fn write(fs: &dyn FileSystem, node: &VNode, offset: u64, bytes: &[u8]) {
    let result = fs.write(node, WriteReq { at: WriteAt::Offset(offset), limit: u64::MAX,
        clear_setid: false }, bytes).unwrap();
    assert_eq!(result.bytes, bytes.len());
}
fn cold(disk: Arc<Disk>, ino: u64, length: usize) -> Vec<u8> {
    let fs = BreenFs::mount(disk, Arc::new(BufferCache::new(NoWait)), 72, 1).unwrap();
    read(fs.as_ref(), &fs.open(ino).unwrap(), 0, length)
}

#[test]
fn kf_seek_sees_shared_store_before_writeback() {
    let (fs, _disk, node) = fixture(&[]);
    fs.resize(&node, 2 * PAGE, false, &|_| Ok(())).unwrap();
    let writer = bind_host(node.clone(), 2 * PAGE, true, true, true);
    writer.store(PAGE, b'x').unwrap();
    assert_eq!(read(fs.as_ref(), &node, PAGE, 1), b"x");
    assert_eq!(fs.seek_region(&node, 0, true), Ok(PAGE));
    assert_eq!(fs.seek_region(&node, PAGE, false), Ok(2 * PAGE));
    drop(writer);
    // A queued writeback has not staged the page yet.
    node.map.request_writeback();
    assert_eq!(fs.seek_region(&node, 0, true), Ok(PAGE));
    assert_eq!(fs.seek_region(&node, PAGE, false), Ok(2 * PAGE));
}

#[test]
fn shared_child_stores_and_msync_async_are_visible_to_read() {
    // memory shared/file-child-sees and locking/msync-async: no writeback
    // may be needed to make a shared store visible to read(2).
    let (fs, disk, node) = fixture(&[0; 4096]);
    let parent = bind_host(node.clone(), PAGE, true, true, true);
    let child = bind_host(fs.open(node.ino).unwrap(), PAGE, true, true, true);
    for (i, byte) in b"child".iter().enumerate() { child.store(100 + i as u64, *byte).unwrap(); }
    assert_eq!((100..105).map(|i| parent.load(i).unwrap()).collect::<Vec<_>>(), b"child");
    assert_eq!(read(fs.as_ref(), &node, 100, 5), b"child");
    let expected: Vec<_> = (0..4096).map(|i| (i % 239) as u8).collect();
    for (i, byte) in expected.iter().enumerate() { child.store(i as u64, *byte).unwrap(); }
    node.map.request_writeback(); // MS_ASYNC queues; read must already see it.
    assert_eq!(read(fs.as_ref(), &fs.open(node.ino).unwrap(), 0, 4096), expected);
    assert_eq!(cold(disk.clone(), node.ino, 4096), vec![0; 4096]);
    fs.fsync(&node, false).unwrap();
    assert_eq!(cold(disk, node.ino, 4096), expected);
}

#[test]
fn file_writes_update_cached_aliases_and_bound_holes_before_msync_invalidate() {
    // memory shared/file-write-seen and locking/msync-invalidate; the sparse
    // second page also requires prepare_write before any file bytes change.
    let (fs, disk, node) = fixture(&[b'o'; 4096]);
    fs.resize(&node, 2 * PAGE, false, &|_| Ok(())).unwrap();
    let cached = bind_host(node.clone(), 2 * PAGE, true, true, true);
    assert_eq!(cached.load(0), Ok(b'o'));
    write(fs.as_ref(), &node, 0, b"new");
    assert_eq!((0..3).map(|i| cached.load(i).unwrap()).collect::<Vec<_>>(), b"new");
    sync_range(&node, 0, 2).unwrap(); // MS_SYNC|MS_INVALIDATE writes current bytes.
    assert_eq!((0..3).map(|i| cached.load(i).unwrap()).collect::<Vec<_>>(), b"new");
    // A fresh empty file's existing binding has no resident frame at all.
    let ino = fs.create(2, b"hole", NewNode::Regular { attrs: InodeAttrs::new(0o600, 0, 0) }).unwrap();
    let hole_node = fs.open(ino).unwrap();
    fs.resize(&hole_node, PAGE, false, &|_| Ok(())).unwrap();
    let hole = bind_host(hole_node.clone(), PAGE, true, false, false);
    write(fs.as_ref(), &hole_node, 50, b"fresh");
    assert_eq!((50..55).map(|i| hole.load(i).unwrap()).collect::<Vec<_>>(), b"fresh");
    fs.fsync(&hole_node, false).unwrap();
    assert_eq!(&cold(disk, ino, 4096)[50..55], b"fresh");
}

#[test]
fn eof_tail_is_zeroed_and_truncated_leaves_are_revoked() {
    // memory shared/eof-zero-tail and eof-truncated: stores outside EOF are
    // discarded on extension or shrink/regrowth.
    let (fs, disk, node) = fixture(&[b'e'; 100]);
    let map = bind_host(node.clone(), 2 * PAGE, true, true, true);
    assert!((100..PAGE).all(|i| map.load(i) == Ok(0)));
    map.store(200, b'z').unwrap();
    sync_range(&node, 0, 2).unwrap();
    assert_eq!(fs.getattr(node.ino).unwrap().size, 100);
    assert_eq!(cold(disk.clone(), node.ino, 4096), vec![b'e'; 100]);
    fs.resize(&node, 2 * PAGE, false, &|_| Ok(())).unwrap();
    assert_eq!(map.load(200), Ok(0));
    assert_eq!(read(fs.as_ref(), &node, 100, (2 * PAGE - 100) as usize), vec![0; (2 * PAGE - 100) as usize]);
    write(fs.as_ref(), &node, PAGE, &[b't'; 4096]);
    assert_eq!(map.load(PAGE + 8), Ok(b't'));
    assert!(map.has_leaf(1));
    fs.resize(&node, 100, false, &|_| Ok(())).unwrap();
    assert!(!map.has_leaf(1), "truncate must revoke an already-present leaf");
    assert_eq!(map.load(PAGE + 8), Err(HostFault::Sigbus));
    assert_eq!(map.load(50), Ok(b'e'));
    fs.resize(&node, 2 * PAGE, false, &|_| Ok(())).unwrap();
    assert_eq!(map.load(PAGE + 8), Ok(0));
    assert_eq!(map.load(200), Ok(0));
    fs.fsync(&node, false).unwrap();
    let mut expected = vec![0; 8192]; expected[..100].fill(b'e');
    assert_eq!(cold(disk, node.ino, 8192), expected);
}

#[test]
fn bound_empty_private_file_grows_for_owner_and_clone_vm_sibling() {
    // signals frames/cache-hole and the file-backed part of frames/clone-vm:
    // mmap precedes ftruncate, then an untouched private stack takes a frame.
    // Also cover cached private bytes, as clone-vm calls fresh_file_frame twice.
    for cached in [false, true] {
        let contents = vec![if cached { 0x6b } else { 0 }; 3 * 4096];
        let (fs, disk, node) = fixture(if cached { &contents } else { &[] });
        let owner = bind_host(node.clone(), 3 * PAGE, false, true, cached);
        let sibling = owner.clone(); // CLONE_VM uses the owner's binding.
        if !cached { fs.resize(&node, 3 * PAGE, false, &|_| Ok(())).unwrap(); }
        assert_eq!(node.size.load(core::sync::atomic::Ordering::Acquire), 3 * PAGE);
        assert_eq!(node.map.mapped_size.load(core::sync::atomic::Ordering::Acquire), 3 * PAGE,
            "fault delivery must not retry a finished bound EOF transition forever");
        for i in 2 * PAGE - 128..2 * PAGE + 128 { sibling.store(i, 0xa7).unwrap(); }
        assert!((2 * PAGE - 128..2 * PAGE + 128).all(|i| owner.load(i) == Ok(0xa7)));
        assert_eq!(read(fs.as_ref(), &node, 0, contents.len()), contents);
        fs.fsync(&node, false).unwrap();
        assert_eq!(cold(disk, node.ino, contents.len()), contents);
    }
}

// E3-2 (docs/plans/e3-page-cache.md 5.3 and 18): the #3208 interleaving. A
// population's claim is released before its binding is published, the
// eviction pass retires the populated pages, and the binding then faults page
// 0, the ELF header. The page's bytes are unknown, not 00: the fault is
// SIGBUS, counted in absent_bound, and read() still returns the file's bytes.
#[test]
fn an_absent_bound_page_is_sigbus_and_read_keeps_the_file_bytes() {
    use crate::memory::file_map::{absent_bound, bind_populated, populate, EVICT_BUDGET};
    let elf: Vec<u8> = (0..2 * PAGE as usize).map(|i| [0x7f, b'E', b'L', b'F'][i % 4]).collect();
    let (fs, _disk, node) = fixture(&elf);
    let Ok(population) = populate(&node, 0, 2) else { panic!("population failed") };
    // The seam: the claim goes before the binding is published.
    drop(population);
    let mut budget = EVICT_BUDGET;
    node.map.evict(&mut budget);
    assert_eq!(node.map.cache_counts().0, 0, "the eviction pass left populated pages");
    let io = node.filesystem.mapping_io(&node).unwrap();
    let before = absent_bound();
    let binding = bind_populated(node.clone(), &*io, 2 * PAGE);
    assert_eq!(binding.load(0), Err(HostFault::Sigbus), "the fault mapped an absent page as 00 bytes");
    assert_eq!(absent_bound() - before, 1);
    assert_eq!(read(fs.as_ref(), &node, 0, 4), b"\x7fELF", "read() returned the fault's 00 bytes");
}

// E3-2: an extension makes the bound pages it adds valid. A fault on one reads
// 00 bytes through its Hole entry; an absent page would be the SIGBUS refusal.
// This guards existing behaviour, so it is not red on the old tree.
#[test]
fn a_bound_page_made_valid_by_extension_reads_zeros() {
    let (fs, _disk, node) = fixture(&[b'x'; 4096]);
    let map = bind_host(node.clone(), 3 * PAGE, true, false, true);
    fs.resize(&node, 3 * PAGE, false, &|_| Ok(())).unwrap();
    assert!((PAGE..3 * PAGE).step_by(1021).all(|i| map.load(i) == Ok(0)));
    assert_eq!(map.load(7), Ok(b'x'));
}

// E3-2: aliases of a Hole. Mappings made before an extension cover the page
// it adds. Process A (shared read-only) and a private reader read it as 00;
// process B then stores through a shared writable mapping, and both readers'
// next loads return B's byte. On the old tree the fault inserts one fresh
// frame that all of them share, so this is not red there.
#[test]
fn a_hole_page_shows_a_later_shared_store_to_every_mapping() {
    let (fs, _disk, node) = fixture(&[b'x'; 4096]);
    let reader = bind_host(node.clone(), 3 * PAGE, true, false, true);
    let private = bind_host(fs.open(node.ino).unwrap(), 3 * PAGE, false, false, true);
    let writer = bind_host(fs.open(node.ino).unwrap(), 3 * PAGE, true, true, true);
    fs.resize(&node, 3 * PAGE, false, &|_| Ok(())).unwrap();
    let late = 2 * PAGE + 9;
    assert_eq!(reader.load(late), Ok(0));
    assert_eq!(private.load(late), Ok(0));
    writer.store(late, 0x42).unwrap();
    assert_eq!(reader.load(late), Ok(0x42), "a shared reader kept the hole's zeros");
    assert_eq!(private.load(late), Ok(0x42), "a private reader kept the hole's zeros");
    assert_eq!(read(fs.as_ref(), &node, late, 1), [0x42]);
}

// E3-2 review: mmap's population returns before the binding is published,
// and a mutation that grows the file can run in that gap. The pages it makes
// valid lie in the population's claim, not yet in any binding. Once the
// binding is published, a page the growth left as a hole reads 00 and a page
// the write reached reads the written byte. Neither is the absent page's SIGBUS.
#[test]
fn a_growth_before_the_binding_is_published_reads_the_grown_bytes() {
    use crate::memory::file_map::{bind_populated, populate};
    let (fs, _disk, node) = fixture(&[b'x'; 4096]);
    let Ok(population) = populate(&node, 0, 3) else { panic!("population failed") };
    fs.resize(&node, 2 * PAGE, false, &|_| Ok(())).unwrap();
    write(fs.as_ref(), &node, 2 * PAGE + 5, b"w");
    let binding = bind_populated(node.clone(), &*population, 3 * PAGE);
    assert_eq!(binding.load(7), Ok(b'x'));
    assert_eq!(binding.load(PAGE + 7), Ok(0), "the page the resize made valid was absent");
    assert_eq!(binding.load(2 * PAGE + 5), Ok(b'w'), "the page the write reached was absent");
    drop(binding);
    drop(population);
}

// E3-11 (docs/plans/e3-page-cache.md 9.1-9.4): lazy mappings. Each file page
// below holds its page number plus one in every byte, so a page of 00 bytes,
// or another page's bytes, is told from the file's own.
// claim-lint:ok: normative E3-11 behaviour (docs/plans/e3-page-cache.md 9.1-9.4), checked by tools/vfs-host-tests/tests/mapped_coherence.rs.
fn numbered(pages: u64, tail: usize) -> Vec<u8> {
    let mut bytes: Vec<u8> = (0..pages * PAGE).map(|i| (i / PAGE + 1) as u8).collect();
    bytes.extend(std::iter::repeat_n(pages as u8 + 1, tail));
    bytes
}
fn read_only() -> crate::memory::file_map::Protection {
    crate::memory::file_map::Protection::from_bits_truncate(1)
}
/// A private mapping of the first `pages` pages as mmap makes one, with no
/// population of its own (`populate_for_mmap`, not eager).
fn lazy_binding(node: &Arc<VNode>, pages: u64) -> crate::memory::file_map::HostBinding {
    use crate::memory::file_map::{bind_populated, populate_for_mmap};
    let Ok(population) = populate_for_mmap(node, 0, pages, None, false) else { panic!("population failed") };
    bind_populated(node.clone(), &*population, pages * PAGE)
}
fn entry_page(table: &crate::memory::file_map::HostTable) -> Vec<u64> {
    use crate::memory::file_map::FAULT_VA;
    table.entries.keys().map(|va| (va - FAULT_VA) / PAGE).collect()
}

// E3-11 (9.1): mmap of a 64-page file creates the mapping only. Its
// population reads no page into the cache. Red before E3-11, which populated
// all 64. A MAP_POPULATE or MAP_LOCKED mapping (`eager`) still populates.
// claim-lint:ok: normative E3-11 behaviour (docs/plans/e3-page-cache.md 9.1-9.4), checked by tools/vfs-host-tests/tests/mapped_coherence.rs.
#[test]
fn a_lazy_mmap_populates_no_page() {
    use crate::memory::file_map::populate_for_mmap;
    let (_fs, _disk, node) = fixture(&numbered(64, 0));
    let Ok(population) = populate_for_mmap(&node, 0, 64, None, false) else { panic!("population failed") };
    assert_eq!(node.map.cache_counts().0, 0, "mmap populated the file's pages");
    assert_eq!(node.map.population_claims(), 0, "lazy mmap took a population claim");
    drop(population);
    let Ok(population) = populate_for_mmap(&node, 0, 64, None, true) else { panic!("population failed") };
    assert_eq!(node.map.cache_counts().0, 64, "an eager mmap left pages absent");
    assert_eq!(node.map.population_claims(), 1, "eager mmap lost its claim before publication");
    drop(population);
}

#[test]
fn a_lazy_private_mmap_uses_the_open_inode_after_journal_recovery() {
    use crate::memory::file_map::{bind_unpopulated, HostTable};

    let (fs, _disk, node) = fixture_with_journal(&numbered(2, 0), true);
    let mut binding = None;
    assert_eq!(fs.try_publish_lazy_private(&node, &mut |append_only| {
        assert!(!append_only);
        binding = Some(bind_unpopulated(node.clone(), 2 * PAGE));
        Ok(())
    }), Ok(true));
    assert_eq!(node.map.cache_counts().0, 0);
    let binding = binding.unwrap();
    assert!(binding.fault(&mut HostTable::default(), PAGE, read_only(), 2).is_ok());
    assert_eq!(binding.load(PAGE), Ok(2));
}

// #3624: a mount charges its inode cache to a budget. When that budget was
// the process's, a mount on another test thread that filled it left this
// mount's inode uncached, and the lazy publication declined (Ok(false)).
#[test]
fn a_lazy_private_mmap_publishes_while_another_thread_fills_the_inode_budget() {
    use crate::breenfs::vfs::measurement::with_inode_budget_full;
    use crate::memory::file_map::bind_unpopulated;
    use std::sync::mpsc::channel;

    let (filled, full) = channel();
    let (release, released) = channel::<()>();
    let holder = std::thread::spawn(move || with_inode_budget_full(|| {
        filled.send(()).unwrap();
        released.recv().unwrap();
    }));
    full.recv().unwrap();
    let (fs, _disk, node) = fixture(&numbered(2, 0));
    let mut binding = None;
    let published = fs.try_publish_lazy_private(&node, &mut |_| {
        binding = Some(bind_unpopulated(node.clone(), 2 * PAGE));
        Ok(())
    });
    release.send(()).unwrap();
    holder.join().unwrap();
    assert_eq!(published, Ok(true), "another thread's mounts took this mount's inode cache");
    assert!(binding.is_some());
}

// E3-11 (9.2, 9.4): a fault on an absent page below EOF fills it, with the
// aligned 16-page cluster around it, and maps the file's bytes. Before E3-11
// the fault was absent_bound's SIGBUS, which is red.
#[test]
fn a_fault_on_an_absent_page_fills_its_cluster_and_maps_the_file_bytes() {
    use crate::memory::file_map::{FAULT_VA, HostTable};
    let (_fs, _disk, node) = fixture(&numbered(40, 0));
    let binding = lazy_binding(&node, 40);
    let mut table = HostTable::default();
    assert!(binding.fault(&mut table, 21 * PAGE + 7, read_only(), 40).is_ok(), "the absent page was SIGBUS");
    let (frame, _) = table.entries[&(FAULT_VA + 21 * PAGE)];
    // SAFETY: a host frame of the cache, which the binding keeps.
    let bytes = unsafe { core::slice::from_raw_parts(frame.0 as *const u8, PAGE as usize) };
    assert!(bytes.iter().all(|byte| *byte == 22), "the fault mapped other bytes than the file's page 21");
    assert_eq!(node.map.cache_counts().0, 16, "the fill read other than the cluster [16, 32)");
}

// E3-11 (9.3): one fault maps every resident neighbour in its aligned
// 16-page window, and nothing past EOF or the VMA's end; a Hole is left to its
// own fault. Before E3-11 a fault mapped its own page only, which is red.
// claim-lint:ok: normative E3-11 behaviour (docs/plans/e3-page-cache.md 9.1-9.4), checked by tools/vfs-host-tests/tests/mapped_coherence.rs.
#[test]
fn one_fault_maps_the_resident_neighbourhood_within_eof_and_the_vma() {
    use crate::memory::file_map::{bind_host, HostTable};
    // 20 pages and 100 bytes: EOF is in page 20. The VMA is 32 pages long.
    let (_fs, _disk, node) = fixture(&numbered(20, 100));
    let binding = bind_host(node.clone(), 21 * PAGE + 100, false, false, true);
    let mut table = HostTable::default();
    assert_eq!(binding.fault(&mut table, 17 * PAGE, read_only(), 32), Ok(4));
    assert_eq!(entry_page(&table), vec![16, 17, 18, 19, 20], "fault-around crossed EOF or missed a page");
    // A 6-page VMA ends the window at its end.
    let (_fs, _disk, node) = fixture(&numbered(16, 0));
    let binding = bind_host(node.clone(), 16 * PAGE, false, false, true);
    let mut table = HostTable::default();
    assert_eq!(binding.fault(&mut table, 3 * PAGE, read_only(), 6), Ok(5));
    assert_eq!(entry_page(&table), vec![0, 1, 2, 3, 4, 5], "fault-around crossed the VMA's end");
    // Page 6 is a Hole: no frame of the cache holds it, so it gets none here.
    // claim-lint:ok: normative E3-11 behaviour (docs/plans/e3-page-cache.md 9.1-9.4), checked by tools/vfs-host-tests/tests/mapped_coherence.rs.
    let (fs, _disk, node) = fixture(&numbered(6, 0));
    write(fs.as_ref(), &node, 7 * PAGE, &numbered(16, 0)[7 * PAGE as usize..]);
    fs.fsync(&node, false).unwrap();
    let node = fs.open(node.ino).unwrap();
    drop(fs);
    let binding = lazy_binding(&node, 16);
    let mut table = HostTable::default();
    binding.fault(&mut table, 2 * PAGE, read_only(), 16).unwrap();
    assert_eq!(entry_page(&table), vec![0, 1, 2, 3, 4, 5, 7, 8, 9, 10, 11, 12, 13, 14, 15]);
}

// E3-11 (9.3): fault-around maps a private writable mapping's neighbours
// read-only and copy-on-write, so the first store to one still faults and
// copies, and the cache's frame is never writable. A shared writable mapping
// maps no neighbour: its pages become writable only through a store's fault
// (9.5). Before E3-11 no neighbour had an entry, which is red.
// claim-lint:ok: normative E3-11 behaviour (docs/plans/e3-page-cache.md 9.1-9.4), checked by tools/vfs-host-tests/tests/mapped_coherence.rs.
#[test]
fn fault_around_keeps_private_writes_copy_on_write() {
    use crate::memory::file_map::{bind_host, HostTable, PageTableFlags, Protection, COW_FLAG, FAULT_VA};
    let read_write = Protection::from_bits_truncate(3);
    let (_fs, _disk, node) = fixture(&numbered(16, 0));
    let binding = bind_host(node.clone(), 16 * PAGE, false, false, true);
    let mut table = HostTable::default();
    assert_eq!(binding.fault(&mut table, 0, read_write, 16), Ok(15));
    let (_, flags) = table.entries.get(&(FAULT_VA + PAGE)).copied().expect("no entry for the neighbour");
    assert!(!flags.contains(PageTableFlags::WRITABLE), "a private neighbour was mapped writable");
    assert!(flags.contains(COW_FLAG), "a private writable neighbour was not copy-on-write");
    let (_fs, _disk, node) = fixture(&numbered(16, 0));
    let shared = bind_host(node.clone(), 16 * PAGE, true, true, true);
    let mut table = HostTable::default();
    assert_eq!(shared.fault(&mut table, 0, read_write, 16), Ok(0));
    assert_eq!(entry_page(&table), vec![0]);
}

// E3-11, review of #3406: under mlockall(MCL_FUTURE) without MCL_ONFAULT a
// new file mapping is locked, so mmap reads its 64 pages before it
// publishes the mapping, as for MAP_LOCKED, and a failed read refuses the
// mmap. Red when the lock state is ignored: mmap then publishes with no page
// read, and the population after publication cannot refuse it.
#[test]
fn a_future_locked_mmap_populates_before_it_publishes() {
    use crate::memory::file_map::{mmap_populates, populate_for_mmap};
    const MAP_PRIVATE: u32 = 0x02;
    let (_fs, _disk, node) = fixture(&numbered(64, 0));
    let eager = mmap_populates(MAP_PRIVATE, true);
    let Ok(population) = populate_for_mmap(&node, 0, 64, None, eager) else { panic!("population failed") };
    assert_eq!(node.map.cache_counts().0, 64, "a future-locked mmap left pages to its faults");
    drop(population);
    // MCL_ONFAULT, or no MCL_FUTURE: the pages wait for their faults.
    let (_fs, _disk, node) = fixture(&numbered(64, 0));
    let Ok(population) = populate_for_mmap(&node, 0, 64, None, mmap_populates(MAP_PRIVATE, false)) else {
        panic!("population failed")
    };
    assert_eq!(node.map.cache_counts().0, 0, "an unlocked mmap populated its pages");
    drop(population);
}
