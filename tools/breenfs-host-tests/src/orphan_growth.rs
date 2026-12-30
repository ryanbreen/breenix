//! DEV-273(2): an admitted namespace edit that adds an FS root level while
//! orphans are queued in the open transaction.
//!
//! Settlement prices each queued orphan's cleanup at the resulting root
//! height (twelve FS nodes per level, Transaction::metadata_estimate), so an
//! edit that adds a level raises the transaction's debt by twelve nodes per
//! queued orphan. An admission that does not include that rise can be
//! outgrown by its own edit: finish_metadata then fails the edit for space
//! and latches the mount read-only (branch=edited errno=28).
use super::*;
use super::fill_interface::{at, during_publication, superblock, Disk, Fs, YieldWait};
use super::super::commit::DeviceStore;
use alloc::vec::Vec;

const ROOT_DIR: u64 = 2;
/// Unlinked files whose cleanup the open transaction queues before the
/// growing edits: enough that their growth charge exceeds any one edit's own
/// split allowance.
const ORPHANS: usize = 32;
/// Upper bound on growing edits before the root has to add a level: each
/// adds two items of a long name to a one-leaf root.
const EDITS: usize = 400;

fn long_name(prefix: &str, i: usize) -> Vec<u8> {
    let mut name = alloc::format!("{prefix}-{i:04}-").into_bytes();
    name.resize(240, b'n');
    name
}

/// A committed image holding `t` and the files `o-0000`.. in the root.
fn volume(tag: u8, id: usize) -> (Arc<Fs>, u64) {
    let disk = Arc::new(Disk::new());
    let sb = superblock(tag);
    let mut files = Files::format(DeviceStore(disk.as_ref()), &sb).unwrap();
    let target = files.create(ROOT_DIR, b"t", 0o100644, at(1)).unwrap();
    // With data, so their unlinks queue orphans (DEV-329(2)).
    for i in 0..ORPHANS {
        let ino = files.create(ROOT_DIR, alloc::format!("o-{i:04}").as_bytes(), 0o100644, at(1)).unwrap();
        files.write(disk.as_ref(), ino, 0, &[0x6f; 64], at(1)).unwrap();
    }
    files.fsync(disk.as_ref(), &mut Committer::format(sb)).unwrap();
    drop(files);
    let fs = BreenFs::mount_writable(disk, Arc::new(BufferCache::new(YieldWait)), id, 1).unwrap();
    (fs, target)
}

fn root_level(fs: &Fs) -> u8 {
    fs.inner.state.lock().files.root_pointer().level
}

fn unlink_orphans(fs: &Fs) {
    for i in 0..ORPHANS {
        let name = alloc::format!("o-{i:04}");
        let expected = fs.lookup(ROOT_DIR, name.as_bytes()).unwrap();
        fs.remove(ROOT_DIR, name.as_bytes(), Remove { directory: false, expected, owner: Kuid::ROOT,
            parent: fs.getattr(ROOT_DIR).unwrap().attrs }).unwrap();
    }
}

/// Apply `edit` until the root adds a level; each must succeed and the mount
/// must stay writable. Returns the number of edits.
fn grow_root(fs: &Fs, mut edit: impl FnMut(usize) -> Result<(), Errno>) -> usize {
    let level = root_level(fs);
    for i in 0..EDITS {
        let result = edit(i);
        let latched = fs.inner.state.lock().failed;
        assert_eq!((result, latched), (Ok(()), false), "growing edit {i} at root level {level}: (result, latched)");
        if root_level(fs) > level { return i + 1; }
    }
    panic!("{EDITS} growing edits did not add a root level");
}

fn assert_writable(fs: &Fs) {
    let state = fs.inner.state.lock();
    assert!(!state.failed, "the mount latched: {:?}", state.failure.get());
}

/// link prices its own item edits (reserve_metadata). The root split it
/// makes also reprices the queued orphans' cleanup at the new height.
#[test]
fn a_link_that_adds_a_root_level_keeps_queued_orphan_cleanup_funded() {
    let (fs, target) = volume(0x73, 2_730_201);
    unlink_orphans(&fs);
    assert_eq!(root_level(&fs), 0, "the orphans' unlinks left a multi-level root");
    let edits = grow_root(&fs, |i| fs.link(target, ROOT_DIR, &long_name("l", i), &|_, _| Ok(())));
    std::println!("LINK_GROWTH edits={edits} level={}", root_level(&fs));
    assert_writable(&fs);
    // The grown generation still publishes, its orphans' cleanup included.
    let generation = fs.inner.state.lock().durable.generation + 1;
    assert_eq!(fs.commit_generation_up_to(0, generation, true), Ok(true));
    assert_writable(&fs);
}

/// A create during a publication runs in the scratch generation and is
/// admitted by reserve_metadata there, without the queued orphans' growth.
#[test]
fn a_create_during_publication_that_adds_a_root_level_keeps_queued_orphan_cleanup_funded() {
    let (fs, _) = volume(0x75, 2_730_203);
    let live = fs.clone();
    let edits = during_publication(&fs, move || {
        unlink_orphans(&live);
        grow_root(&live, |i| live.create(ROOT_DIR, &long_name("c", i),
            NewNode::Regular { attrs: InodeAttrs::new(0o644, 0, 0) }).map(|_| ()))
    });
    std::println!("CREATE_GROWTH edits={edits} level={}", root_level(&fs));
    assert_writable(&fs);
}
