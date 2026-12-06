//! A namespace operation's plan holds, before its first change, an empty
//! shell for each node its changes can write and a spare node for each
//! split and merge they can need (btree::plan, DEV-79(3b)). What the plan
//! held stays for the next operation to reuse. These check that a create
//! and an unlink of the same shape as the operations before them take no new
//! shell or spare: in the guest's disk.create and disk.unlink rows, making
//! and growing spares was the largest single cost in openat and unlinkat
//! (lane J, DEV-289(4)). They also check that the idle nodes are one set
//! shared by the mounts and transactions, and that reclaim can give them
//! back (review of #3590).
use super::*;
use crate::btree::{self, measurement as tree};
use std::sync::Mutex;

// Enough files that the FS tree has an internal root, so each change also
// plans internal spares.
fn mount() -> Arc<BreenFs<outstanding_grants::NoWait>> {
    let disk = Arc::new(incremental_files_view::Disk(Mutex::new(
        incremental_files_view::populated_image(2_000, 1, 16_384),
    )));
    BreenFs::mount_writable(
        disk,
        Arc::new(BufferCache::new(outstanding_grants::NoWait)),
        2_183_001,
        1,
    ).unwrap()
}

// One create and unlink of `name` in the root: the shells and spares the
// plans made, and the nodes the changes wrote, each of which took a shell
// into the node map.
fn pair(fs: &BreenFs<outstanding_grants::NoWait>, name: &[u8]) -> (u64, u64, usize) {
    let mut open = None;
    tree::take_pool_allocations();
    tree::take_changes();
    fs.create_open(2, name, NodeKind::Regular,
        &|_| Ok(InodeAttrs { mode: 0o644, uid: 0, gid: 0 }),
        &mut |node| { open = Some(node); Ok(()) },
    ).unwrap();
    drop(open);
    fs.remove_entry(2, name, false, |_, _, _| Ok(())).unwrap();
    let [shells, spares] = tree::take_pool_allocations();
    let written: usize = tree::take_changes().iter().map(|change| change.writes).sum();
    (shells, spares, written)
}

#[test]
fn repeated_creates_and_unlinks_take_no_new_shells_or_spares() {
    btree::release_idle_nodes();
    let fs = mount();
    let first = pair(&fs, b"pool-0");
    let later: Vec<_> = [b"pool-1", b"pool-2", b"pool-3"].iter().map(|name| pair(&fs, *name)).collect();
    std::eprintln!("(shells, spares, nodes written) per create and unlink: first {first:?}, later {later:?}");
    // The first pair fills the empty pool.
    assert!(first.1 > 0, "first pair {first:?}");
    for (shells, spares, written) in later {
        assert_eq!(spares, 0, "spares made or grown");
        // Only the shells the changes used are made again.
        assert_eq!(shells, written as u64, "shells made, nodes written");
    }
}

#[test]
fn idle_shells_and_spares_are_one_set_that_reclaim_gives_back() {
    btree::release_idle_nodes();
    let (a, b) = (mount(), mount());
    let warm = pair(&a, b"warm-0");
    assert!(warm.1 > 0, "first pair {warm:?}");
    // B's transaction has not planned yet. Its first pair finds the spares A's
    // operations left, rather than each transaction keeping a set of its own.
    let other = pair(&b, b"other-0");
    assert_eq!(other.1, 0, "second mount's first pair {other:?}");
    // Reclaim reaches the idle set, which no plan holds, and gives it
    // back, so the next pair makes its spares again.
    let released = btree::release_idle_nodes();
    assert!(released > 0, "bytes given back");
    assert_eq!(btree::release_idle_nodes(), 0, "a second release finds nothing");
    let after = pair(&a, b"after-release");
    assert!(after.1 > 0, "pair after release {after:?}");
}
