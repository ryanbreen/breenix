use super::*;
use crate::btree::measurement as tree;
use crate::preempt::context::{self, Event};
use std::{cell::Cell, rc::Rc, sync::Mutex};

#[test]
fn create_and_unlink_do_not_scan_leaf_occupancy() {
    let disk = Arc::new(incremental_files_view::Disk(Mutex::new(
        incremental_files_view::populated_image(250, 1, 16_384),
    )));
    let fs = BreenFs::mount_writable(
        disk,
        Arc::new(BufferCache::new(outstanding_grants::NoWait)),
        2_183_001,
        1,
    ).unwrap();
    let mount = &fs.inner.state as *const _ as usize;
    let acquisitions = Rc::new(Cell::new(0));
    let observed = acquisitions.clone();
    context::observer(Some(Box::new(move |event| {
        if matches!(event, Event::Acquire(lock) if lock == mount) {
            observed.set(observed.get() + 1);
        }
    })));

    let mut open = None;
    tree::start_edit_cost();
    fs.create_open(2, b"new-name", NodeKind::Regular,
        &|_| Ok(InodeAttrs { mode: 0o644, uid: 0, gid: 0 }),
        &mut |node| { open = Some(node); Ok(()) },
    ).unwrap();
    let create = tree::take_edit_cost();
    let create_acquisitions = acquisitions.replace(0);
    tree::start_edit_cost();
    fs.remove_entry(2, b"new-name", false, |_, _, _| Ok(())).unwrap();
    let unlink = tree::take_edit_cost();
    let unlink_acquisitions = acquisitions.get();
    context::observer(None);

    std::eprintln!(
        "create: {} leaf weights, {create_acquisitions} mount acquisitions, {} encodes; unlink: {} leaf weights, {unlink_acquisitions} mount acquisitions, {} encodes",
        create.leaf_weight_slots, create.encoded.values().sum::<u64>(),
        unlink.leaf_weight_slots, unlink.encoded.values().sum::<u64>(),
    );
    assert_eq!((create_acquisitions, unlink_acquisitions), (1, 1));
    assert!(create.encoded.is_empty() && unlink.encoded.is_empty());
    // Four create and five unlink item edits. A planned shrink can read
    // its edited leaf slot at both sides of the descent. This fixture
    // leaves enough room that neither operation splits a leaf.
    assert!(create.leaf_weight_slots <= 8 && unlink.leaf_weight_slots <= 10,
        "create {:?}, unlink {:?}", create, unlink);
}
