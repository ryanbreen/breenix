//! A namespace operation's plan holds, before its first change, an empty
//! shell for every node its changes can write and a spare node for every
//! split and merge they can need (btree::plan, DEV-79(3b)). The plan's pool
//! outlives the operation, so the next operation reuses what it holds. This
//! checks that a create and an unlink of the same shape as the operations
//! before them take no new shell or spare: in the guest's disk.create and
//! disk.unlink rows, making and growing spares was the largest single cost in
//! openat and unlinkat (lane J, DEV-289(4)).
use super::*;
use crate::btree::measurement as tree;
use std::sync::Mutex;

#[test]
fn repeated_creates_and_unlinks_take_no_new_shells_or_spares() {
    // Enough files that the FS tree has an internal root, so each change also
    // plans internal spares.
    let disk = Arc::new(incremental_files_view::Disk(Mutex::new(
        incremental_files_view::populated_image(2_000, 1, 16_384),
    )));
    let fs = BreenFs::mount_writable(
        disk,
        Arc::new(BufferCache::new(outstanding_grants::NoWait)),
        2_183_001,
        1,
    ).unwrap();
    // Each pair: shells and spares the pool made, and the nodes the pair's
    // changes wrote, each of which took a shell into the node map.
    let pair = |name: &[u8]| {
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
    };
    let first = pair(b"pool-0");
    let later: Vec<_> = [b"pool-1", b"pool-2", b"pool-3"].iter().map(|name| pair(*name)).collect();
    std::eprintln!("(shells, spares, nodes written) per create and unlink: first {first:?}, later {later:?}");
    // The first pair fills the empty pool.
    assert!(first.1 > 0, "first pair {first:?}");
    for (shells, spares, written) in later {
        assert_eq!(spares, 0, "spares made or grown");
        // Only the shells the changes used are made again.
        assert_eq!(shells, written as u64, "shells made, nodes written");
    }
}
