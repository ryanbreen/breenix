//! DEV-334(3)A: a point search's reads do not grow with the FS tree's height.
//! A transaction keeps search fingers (`btree::Fingers`): the lowest internal
//! node a search passed through, followed only while no node the view
//! resolves has changed since.
use super::super::btree::{self, measurement, NodeStore};
use super::super::format::{BlockPtr, Key, EXTENT};
use super::super::txn::Transaction;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

struct Store(BTreeMap<u64, Vec<u8>>);
impl NodeStore for Store {
    fn get(&self, addr: u64) -> Result<Vec<u8>, btree::Error> {
        self.0.get(&addr).cloned().ok_or(btree::Error::Store)
    }
    fn put(&mut self, addr: u64, bytes: Vec<u8>) -> Result<(), btree::Error> {
        self.0.insert(addr, bytes);
        Ok(())
    }
    fn alloc(&mut self) -> Result<u64, btree::Error> {
        Err(btree::Error::Store)
    }
}

const UUID: [u8; 16] = [0x34; 16];

fn key(object: u64) -> Key {
    // Any item type but EXTENT, which transfers a data reference.
    Key { object, item_type: EXTENT - 1, offset: 0 }
}

fn value(object: u64, round: u8) -> Vec<u8> {
    let mut bytes = alloc::vec![round; 200];
    bytes[..8].copy_from_slice(&object.to_le_bytes());
    bytes
}

/// A transaction holding one FS tree of `items` items with 200-byte values.
fn tree(items: u64) -> (Transaction<'static, Store>, BlockPtr) {
    let mut txn = Transaction::format(Store(BTreeMap::new()), UUID, 1 << 22).unwrap();
    let mut root = txn.create_tree(UUID).unwrap();
    for object in 0..items {
        txn.insert(&mut root, key(object), &value(object, 0)).unwrap();
    }
    (txn, root)
}

/// Node reads of `n` point searches for consecutive keys from `first`, after
/// one untimed search of `first`.
fn reads(txn: &Transaction<'static, Store>, root: BlockPtr, first: u64, n: u64) -> u64 {
    let view = txn.view();
    assert!(btree::search(&view, root, key(first)).unwrap().is_some());
    measurement::take_mutations();
    for object in first..first + n {
        assert_eq!(btree::search(&view, root, key(object)).unwrap(), Some(value(object, 0)));
    }
    measurement::take_mutations()[6]
}

/// The keys of `model` in `range`, as point searches and a range visit see them.
fn agrees(txn: &Transaction<'static, Store>, root: BlockPtr, model: &BTreeMap<u64, Vec<u8>>, range: core::ops::Range<u64>) {
    let view = txn.view();
    for object in range.clone() {
        assert_eq!(btree::search(&view, root, key(object)).unwrap().as_ref(), model.get(&object), "search {object}");
    }
    let mut seen = Vec::new();
    btree::visit_range(&view, root, key(range.start), key(range.end - 1), &mut |k, bytes| {
        seen.push((k.object, bytes.to_vec()));
        Ok::<_, btree::Error>(true)
    }).unwrap();
    let expected: Vec<_> = model.range(range).map(|(k, v)| (*k, v.clone())).collect();
    assert_eq!(seen, expected);
}

/// The first key of each level-1 node under a three-level tree's root.
fn separators(txn: &Transaction<'static, Store>, root: BlockPtr) -> Vec<u64> {
    let node = txn.view().read_node(root).unwrap();
    assert_eq!(node.header.level, 2, "three levels");
    node.children.iter().map(|entry| entry.key.object).collect()
}

/// The items a range visit of `first..=last` returns, by object.
fn visited(txn: &Transaction<'static, Store>, root: BlockPtr, first: u64, last: u64) -> Vec<(u64, Vec<u8>)> {
    let mut seen = Vec::new();
    btree::visit_range(&txn.view(), root, key(first), key(last), &mut |k, bytes| {
        seen.push((k.object, bytes.to_vec()));
        Ok::<_, btree::Error>(true)
    }).unwrap();
    seen
}

/// A range visit inside a finger's bounds starts at the finger's node
/// (#3688 review): it follows the finger and reads one node less than the
/// walk from the root. A range that ends at the next level-1 node's first
/// key is not inside those bounds (`upper` is exclusive), so it walks from
/// the root and returns that key's item.
#[test]
fn a_range_inside_a_finger_starts_at_its_node() {
    let (txn, root) = tree(40_000);
    let separators = separators(&txn, root);
    let middle = separators.len() / 2;
    let (start, next) = (separators[middle], separators[middle + 1]);
    assert!(next - start > 40, "the middle level-1 node holds more than 40 keys");
    // A point search records the finger of the middle level-1 node.
    assert!(btree::search(&txn.view(), root, key(start + 10)).unwrap().is_some());
    measurement::take_fingers();
    measurement::take_mutations();
    let inside = visited(&txn, root, start + 20, next - 1);
    let expected: Vec<_> = (start + 20..next).map(|object| (object, value(object, 0))).collect();
    assert_eq!(inside, expected);
    assert_eq!(measurement::take_fingers(), [1, 0], "the contained range followed the finger");
    let inside_reads = measurement::take_mutations()[6];
    let across = visited(&txn, root, start + 20, next);
    let expected: Vec<_> = (start + 20..=next).map(|object| (object, value(object, 0))).collect();
    assert_eq!(across, expected, "the range ending at the separator returns the separator's item");
    assert_eq!(measurement::take_fingers(), [0, 1], "a range ending at the separator takes no finger");
    // The root, the next level-1 node and its first leaf.
    assert_eq!(measurement::take_mutations()[6], inside_reads + 3);
}

/// A merge that retires the level-1 node a finger names (#3688 review): each
/// key of the middle level-1 node is removed, with searches through the
/// fingers between removals, until the node falls under a quarter full and
/// merges with a neighbour. The searches and a range visit must agree with
/// the model, and the root must end with fewer level-1 nodes.
#[test]
fn a_finger_is_not_followed_after_a_merge_retires_its_node() {
    let mut txn = Transaction::format(Store(BTreeMap::new()), UUID, 1 << 22).unwrap();
    let mut root = txn.create_tree(UUID).unwrap();
    let mut model = BTreeMap::new();
    for object in 0..40_000 {
        txn.insert(&mut root, key(object), &value(object, 0)).unwrap();
        model.insert(object, value(object, 0));
    }
    let before = separators(&txn, root);
    let middle = before.len() / 2;
    let (start, next) = (before[middle], before[middle + 1]);
    agrees(&txn, root, &model, start - 100..next + 100);
    measurement::take_fingers();
    for object in start..next {
        txn.delete(&mut root, key(object)).unwrap();
        model.remove(&object);
        let view = txn.view();
        for probe in [object, start - 1, next] {
            assert_eq!(btree::search(&view, root, key(probe)).unwrap().as_ref(), model.get(&probe), "search {probe}");
        }
    }
    let after = separators(&txn, root);
    assert!(after.len() < before.len(), "a level-1 node was retired: {} then {}", before.len(), after.len());
    agrees(&txn, root, &model, start - 2_000..next + 2_000);
    let [hits, _] = measurement::take_fingers();
    assert!(hits > 0, "the searches between removals followed fingers");
}

/// The private root keeps its pointer while its nodes are edited in place, so
/// a finger is followed only at the node stamp it was taken at. Edits that
/// split and merge the level-1 nodes under a cluster of fingers, with a
/// search between each edit, must leave each search and range visit agreeing
/// with the model.
#[test]
fn a_finger_is_not_followed_after_the_tree_changes() {
    let mut txn = Transaction::format(Store(BTreeMap::new()), UUID, 1 << 22).unwrap();
    let mut root = txn.create_tree(UUID).unwrap();
    let mut model = BTreeMap::new();
    for object in (0..80_000).step_by(2) {
        txn.insert(&mut root, key(object), &value(object, 0)).unwrap();
        model.insert(object, value(object, 0));
    }
    assert_eq!(root.level, 2, "three levels");
    let cluster = 60_000..66_000;
    agrees(&txn, root, &model, cluster.clone());
    measurement::take_fingers();
    // Fill the cluster's odd keys, then remove most of it, searching a
    // neighbour of each edited key through the fingers in between.
    for object in cluster.clone().filter(|o| o % 2 == 1) {
        txn.insert(&mut root, key(object), &value(object, 1)).unwrap();
        model.insert(object, value(object, 1));
        let view = txn.view();
        assert_eq!(btree::search(&view, root, key(object - 1)).unwrap().as_ref(), model.get(&(object - 1)));
        assert_eq!(btree::search(&view, root, key(object)).unwrap().as_ref(), model.get(&object));
    }
    agrees(&txn, root, &model, cluster.clone());
    for object in cluster.clone().filter(|o| o % 5 != 0) {
        txn.delete(&mut root, key(object)).unwrap();
        model.remove(&object);
        let view = txn.view();
        assert_eq!(btree::search(&view, root, key(object + 1)).unwrap().as_ref(), model.get(&(object + 1)));
    }
    agrees(&txn, root, &model, 0..80_000);
    let [hits, _] = measurement::take_fingers();
    assert!(hits > 0, "the searches between edits followed fingers");
}

/// Check first: on main a search of a three-level tree reads three nodes and
/// one of a two-level tree two, so the teardown's thousands of searches read
/// a third more once the volume's FS tree gains its third level (the walk
/// teardown on an aged volume). With fingers both read two.
#[test]
fn a_point_search_reads_as_many_nodes_on_a_taller_tree() {
    let (short, short_root) = tree(2_000);
    let (tall, tall_root) = tree(40_000);
    assert_eq!(short_root.level, 1, "the short tree has two levels");
    assert_eq!(tall_root.level, 2, "the tall tree has three levels");
    measurement::take_mutations();
    let n = 200;
    let short_reads = reads(&short, short_root, 1_500, n);
    let tall_reads = reads(&tall, tall_root, 39_500, n);
    assert_eq!(short_reads, 2 * n, "two levels: the root and a leaf per search");
    // The keys can straddle two level-1 nodes, whose first search descends from the root.
    assert!(tall_reads <= short_reads + 1, "three levels read {tall_reads} nodes against {short_reads}");
}
