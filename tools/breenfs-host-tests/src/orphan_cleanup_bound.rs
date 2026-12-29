//! DEV-286(c): the open transaction prices the cleanup of the orphans it
//! queues (Transaction::metadata_estimate). Twelve FS nodes per orphan per
//! level are the most one orphan's cleanup can copy, but the cleanup of many
//! orphans copies each node of an earlier generation at most once: the
//! deletions allocate only those copies. Bounded only per orphan,
//! 10,000 queued orphans price about two million blocks, more than FREE,
//! until the generation publishes. Design 2.8 bounds SPACE by its topology
//! (2 × nodes + height); the orphan cleanup's FS nodes take the same bound.
use super::*;
use super::super::commit::DeviceStore;
use alloc::format;
use alloc::vec;
use alloc::vec::Vec;
use std::sync::Mutex as HostMutex;

struct Disk {
    blocks: u64,
    bytes: HostMutex<Vec<u8>>,
}
impl Disk {
    fn new(blocks: u64) -> Self {
        Self { blocks, bytes: HostMutex::new(vec![0; blocks as usize * BLOCK_SIZE]) }
    }
}
impl BlockDevice for Disk {
    fn read_block(&self, block: u64, bytes: &mut [u8]) -> Result<(), BlockError> {
        let at = block as usize * BLOCK_SIZE;
        bytes.copy_from_slice(&self.bytes.lock().unwrap()[at..at + bytes.len()]);
        Ok(())
    }
    fn write_block(&self, block: u64, bytes: &[u8]) -> Result<(), BlockError> {
        let at = block as usize * BLOCK_SIZE;
        self.bytes.lock().unwrap()[at..at + bytes.len()].copy_from_slice(bytes);
        Ok(())
    }
    fn block_size(&self) -> usize { BLOCK_SIZE }
    fn num_blocks(&self) -> u64 { self.blocks }
    fn flush(&self) -> Result<(), BlockError> { Ok(()) }
}

fn at(tick: i64) -> Time { Time { seconds: tick, nanos: 11 } }

fn superblock(tag: u8, total_blocks: u64) -> Superblock {
    Superblock { fs_uuid: [tag; 16], generation: 1, slot: 1, total_blocks,
        global_reserve: 4096, next_root_id: 2, ..Superblock::default() }
}

/// The per-orphan estimate main prices for `orphans` at the mounted root's
/// level: twelve FS nodes per orphan per level, plus two.
fn per_orphan_nodes(files: &Files<'_, DeviceStore<'_>>, orphans: u64) -> u64 {
    orphans * 3 * 4 * (u64::from(files.root_pointer().level) + 2)
}

/// 10,000 files unlinked in one transaction. Their cleanup is priced at its
/// topology bound, so the transaction's debt stays below half of FREE (the
/// level that asks for a background publication, E24 558(x2)), where the
/// per-orphan estimate holds more than FREE.
#[test]
fn ten_thousand_orphans_do_not_reserve_all_of_free() {
    const FILES: usize = 10_000;
    let disk = Disk::new(32_768);
    let sb = superblock(0x86, disk.blocks);
    let mut committer = Committer::format(sb.clone());
    let mut files = Files::format(DeviceStore(&disk), &sb).unwrap();
    // A data block each: an unlinked closed file without data is deleted in
    // place and queues no orphan (DEV-329(2)).
    for n in 0..FILES {
        let ino = files.create(2, format!("o{n:05}").as_bytes(), 0o100644, at(1)).unwrap();
        files.write(&disk, ino, 0, &[0x6f; 64], at(1)).unwrap();
    }
    let created = files.fsync(&disk, &mut committer).unwrap();
    let mut files = Files::new(DeviceStore(&disk), &created, 1, true).unwrap();
    for n in 0..FILES {
        files.unlink(2, format!("o{n:05}").as_bytes(), at(3)).unwrap();
    }
    let free = created.free_blocks - created.global_reserve;
    let debt = files.metadata_debt().unwrap();
    let estimate = files.metadata_estimate().unwrap();
    std::println!("ORPHANS_10K free={free} debt={debt} fs_levels={} per_orphan={} level={}",
        estimate.fs_levels, per_orphan_nodes(&files, FILES as u64), files.root_pointer().level);
    assert!(debt < free / 2, "10,000 queued orphans hold {debt} of {free} free blocks");
    // The bound still publishes: the cleanup runs within it.
    files.prepare_commit(u64::MAX).unwrap();
    assert!(files.admission_allocated() <= debt,
        "the cleanup allocated {} blocks over its {debt}-block debt", files.admission_allocated());
}

/// The cleanup at its worst case under the bound: each leaf of the tree
/// holds a queued orphan's items, so the cleanup copies each node of the
/// earlier generation the unlinks left. Each file carries six 4000-byte
/// attributes (about a leaf and a half), so no two orphans' attributes share
/// a leaf with anything the unlinks copied. The publication's whole
/// preparation (cleanup, SPACE settlement, the ROOT update) allocates no
/// more than the transaction's debt, which its grants retain.
#[test]
fn orphan_cleanup_in_distinct_leaves_fits_its_topology_bound() {
    const FILES: usize = 200;
    const ATTRS: usize = 6;
    let disk = Disk::new(65_536);
    let sb = superblock(0x87, disk.blocks);
    let mut committer = Committer::format(sb.clone());
    let mut files = Files::format(DeviceStore(&disk), &sb).unwrap();
    let value = vec![0x5a; 4000];
    let mut inodes = Vec::new();
    for n in 0..FILES {
        let ino = files.create(2, format!("x{n:04}").as_bytes(), 0o100644, at(1)).unwrap();
        for a in 0..ATTRS {
            files.xattr(ino, format!("user.a{a}").as_bytes(), Some(&value), at(1)).unwrap();
        }
        inodes.push(ino);
    }
    let created = files.fsync(&disk, &mut committer).unwrap();
    let mut files = Files::new(DeviceStore(&disk), &created, 1, true).unwrap();
    for n in 0..FILES {
        files.unlink(2, format!("x{n:04}").as_bytes(), at(3)).unwrap();
    }
    let estimate = files.metadata_estimate().unwrap();
    let per_orphan = per_orphan_nodes(&files, FILES as u64);
    let debt = files.metadata_debt().unwrap();
    let before = files.admission_allocated();
    std::println!("ORPHANS_WORST debt={debt} allocated={before} fs_levels={} per_orphan={per_orphan} level={}",
        estimate.fs_levels, files.root_pointer().level);
    assert!(estimate.fs_levels < per_orphan,
        "the cleanup is priced per orphan ({} FS nodes), not by the tree", estimate.fs_levels);
    files.prepare_commit(u64::MAX).unwrap();
    let spent = files.admission_allocated();
    std::println!("ORPHANS_WORST cleanup={} blocks spent={spent}", spent - before);
    assert!(spent <= debt, "the publication allocated {spent} blocks over its {debt}-block debt");
    // This publication reclaimed each of the 200 orphans.
    for ino in inodes {
        assert_eq!(files.stored_inode(ino).err(), Some(ops::Error::ENOENT), "orphan {ino} was not reclaimed");
    }
}

/// #3586 review: while generation N is frozen, N+1's unlinks run on a
/// scratch fork of frozen N's trees, but their queued cleanup runs on N's
/// installed trees, where the mount replays the same unlinks
/// (vfs.rs Change::Remove calls Files::unlink). N's preparation can add
/// nodes to those trees first: its drain inserts the EXTENT items of N's
/// dirty pages. Here it adds 1,000 to each of the four files N+1 unlinks,
/// so each file spans leaves its unlink does not copy, and both trees keep
/// one level. What the scratch prices for the cleanup's FS nodes must cover
/// what the installed trees price for the same orphans by their own nodes.
#[test]
fn scratch_unlink_prices_the_cleanup_of_the_installed_trees() {
    const FILES: usize = 300;
    const EXTENTS: u64 = 1_000;
    let disk = Disk::new(32_768);
    let sb = superblock(0x89, disk.blocks);
    let mut committer = Committer::format(sb.clone());
    let mut files = Files::format(DeviceStore(&disk), &sb).unwrap();
    let mut victims = Vec::new();
    for n in 0..FILES {
        let ino = files.create(2, format!("f{n:03}").as_bytes(), 0o100644, at(1)).unwrap();
        if n < 4 { victims.push(ino); }
    }
    let created = files.fsync(&disk, &mut committer).unwrap();
    let mut frozen = Files::new(DeviceStore(&disk), &created, 1, true).unwrap();
    let (mut scratch, mut preparation) =
        frozen.fork_restartable(DeviceStore(&disk), DeviceStore(&disk)).unwrap();
    for n in 0..4 {
        scratch.unlink(2, format!("f{n:03}").as_bytes(), at(3)).unwrap();
    }
    let priced = scratch.metadata_estimate().unwrap().fs_levels;
    // N's drain: alternate pages, so each page is its own EXTENT.
    let page = vec![0x65; BLOCK_SIZE];
    for &ino in &victims {
        for p in 1..=EXTENTS {
            preparation.write(&disk, ino, 2 * p * BLOCK_SIZE as u64, &page, at(2)).unwrap();
        }
    }
    let installed = preparation.fsync(&disk, &mut committer).unwrap();
    let mut replayed = Files::new(DeviceStore(&disk), &installed, 1, true).unwrap();
    for n in 0..4 {
        replayed.unlink(2, format!("f{n:03}").as_bytes(), at(3)).unwrap();
    }
    let needed = replayed.metadata_estimate().unwrap().fs_levels;
    let levels = (scratch.root_pointer().level, replayed.root_pointer().level);
    std::println!("SCRATCH_CLEANUP priced={priced} installed={needed} levels={levels:?}");
    assert_eq!(levels, (1, 1));
    assert!(needed > 0, "the installed trees hold no earlier node for the cleanup to copy");
    assert!(priced >= needed,
        "the scratch priced {priced} FS nodes of cleanup; the installed trees price {needed}");
}

/// #3586 review: an unlink's settlement after its edit must not fail where
/// its admission did not. Pricing the queued cleanup by the trees' topology
/// reads their internal nodes; a read the heap refuses after the name went
/// would report ENOMEM for an unlink that happened, with its grant released.
/// Each unlink here runs with each such count refused, so its result and its
/// effect must agree: a refusal leaves the name, a success removes it.
#[test]
fn refused_topology_count_never_splits_unlink_from_its_result() {
    use super::fill_interface::YieldWait;
    let disk = Arc::new(Disk::new(16_384));
    let sb = superblock(0x88, disk.blocks);
    {
        let mut files = Files::format(DeviceStore(&*disk), &sb).unwrap();
        // With data, so their unlinks queue orphans (DEV-329(2)).
        for n in 0..64 {
            let ino = files.create(2, format!("u{n:02}").as_bytes(), 0o100644, at(1)).unwrap();
            files.write(&*disk, ino, 0, &[0x75; 64], at(1)).unwrap();
        }
        files.fsync(&*disk, &mut Committer::format(sb.clone())).unwrap();
    }
    let fs = BreenFs::mount_writable(disk, Arc::new(BufferCache::new(YieldWait)), 0x3586, 1).unwrap();
    let remove = |name: &[u8]| -> Result<(), Errno> {
        let expected = fs.lookup(2, name)?;
        fs.remove(2, name, Remove { directory: false, expected, owner: Kuid::ROOT, parent: fs.getattr(2)?.attrs })
    };
    for name in [b"u00", b"u01"] {
        super::super::btree::measurement::refuse_earlier_walks(true);
        let result = remove(name);
        super::super::btree::measurement::refuse_earlier_walks(false);
        let removed = fs.lookup(2, name).is_err();
        assert!(matches!(result, Ok(()) | Err(Errno(ENOMEM))), "{name:?}: {result:?}");
        assert_eq!(removed, result.is_ok(), "{name:?}: the unlink reported {result:?} but removed={removed}");
        assert_eq!(fs.failure(), None);
        if result.is_err() {
            assert_eq!(remove(name), Ok(()));
        }
    }
    let generation = fs.inner.state.lock().durable.generation + 1;
    assert_eq!(fs.commit_generation_up_to(0, generation, true), Ok(true));
}
