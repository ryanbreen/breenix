//! DEV-336(2): a batch's group of changes in one leaf moves each of the
//! leaf's items at most once, rather than shifting the rest of the leaf for
//! every insert and delete, and leaves the tree its changes one at a time
//! leave.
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

const UUID: [u8; 16] = [0x36; 16];

fn key(object: u64) -> Key {
    // Any item type but EXTENT, which transfers a data reference.
    Key { object, item_type: EXTENT - 1, offset: 0 }
}

fn value(object: u64, round: u8, len: usize) -> Vec<u8> {
    let mut bytes = alloc::vec![round; len.max(8)];
    bytes[..8].copy_from_slice(&object.to_le_bytes());
    bytes
}

/// A transaction holding one FS tree of the even keys below `2 * items`,
/// with 20-byte values.
fn tree(items: u64) -> (Transaction<'static, Store>, BlockPtr, BTreeMap<u64, Vec<u8>>) {
    let mut txn = Transaction::format(Store(BTreeMap::new()), UUID, 1 << 22).unwrap();
    let mut root = txn.create_tree(UUID).unwrap();
    let mut model = BTreeMap::new();
    for object in (0..items).map(|n| 2 * n) {
        txn.insert(&mut root, key(object), &value(object, 0, 20)).unwrap();
        model.insert(object, value(object, 0, 20));
    }
    (txn, root, model)
}

/// A batch of changes in ascending key order.
struct Changes(Vec<(Key, Option<Vec<u8>>)>);
impl btree::Batch for Changes {
    fn len(&self) -> usize { self.0.len() }
    fn key(&self, i: usize) -> Key { self.0[i].0 }
    fn value(&self, i: usize) -> Option<&[u8]> { self.0[i].1.as_deref() }
}

/// Every item of the tree, in key order.
fn items(txn: &Transaction<'static, Store>, root: BlockPtr) -> Vec<(u64, Vec<u8>)> {
    let mut seen = Vec::new();
    btree::visit_range::<_, btree::Error>(&txn.view(), root, key(0), key(u64::MAX), &mut |k, bytes| {
        seen.push((k.object, bytes.to_vec()));
        Ok(true)
    })
    .unwrap();
    seen
}

#[test]
fn a_leaf_group_moves_each_item_at_most_once() {
    let (mut txn, mut root, mut model) = tree(3_000);
    // A middle leaf under a two-level tree's root, and its items.
    let top = txn.view().read_node(root).unwrap();
    assert_eq!(top.header.level, 1, "two levels");
    let middle = top.children.len() / 2;
    let leaf = txn.view().read_node(top.child(middle)).unwrap();
    let held: Vec<u64> = leaf.items.iter().map(|(k, _)| k.object).collect();
    assert!(held.len() > 40, "a leaf of {} items", held.len());
    // Delete every other item of the leaf, replace one and insert one, as
    // one group: the leaf neither splits nor empties.
    let mut changes = Vec::new();
    for (n, &object) in held.iter().enumerate() {
        match n % 4 {
            0 | 2 => changes.push((key(object), None)),
            1 if n == 1 => {
                changes.push((key(object), Some(value(object, 1, 20))));
                changes.push((key(object + 1), Some(value(object + 1, 1, 20))));
            }
            _ => {}
        }
    }
    for (k, change) in &changes {
        match change {
            Some(bytes) => model.insert(k.object, bytes.clone()),
            None => model.remove(&k.object),
        };
    }
    measurement::start_edit_cost();
    txn.change_batch(&mut root, &Changes(changes)).unwrap();
    let cost = measurement::take_edit_cost();
    // Each surviving item moves once at most, as does the tail an insert
    // opens: twice the leaf's items bounds it. Shifting the rest of the leaf
    // per change moves about a quarter of the leaf per delete.
    assert!(cost.shifted <= 2 * held.len() as u64, "{} moves in a leaf of {}", cost.shifted, held.len());
    assert_eq!(items(&txn, root), model.into_iter().collect::<Vec<_>>());
}

#[test]
fn a_batch_leaves_the_tree_its_changes_one_at_a_time_leave() {
    let (mut batched, mut batched_root, _) = tree(3_000);
    let (mut single, mut single_root, _) = tree(3_000);
    // A deterministic mix of inserts (odd keys), replaces that grow and
    // shrink, deletes and deletes of absent keys over the whole key range.
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    for round in 1..=6u8 {
        let mut changes = Vec::new();
        for object in 0..6_000u64 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let change = match seed % 8 {
                0 | 1 => Some(None),
                2 => Some(Some(value(object, round, 8 + (seed >> 8) as usize % 40))),
                _ => None,
            };
            if let Some(change) = change {
                changes.push((key(object), change));
            }
        }
        for (k, change) in &changes {
            match change {
                Some(bytes) => single.insert(&mut single_root, *k, bytes).unwrap(),
                None => single.delete(&mut single_root, *k).unwrap(),
            };
        }
        batched.change_batch(&mut batched_root, &Changes(changes)).unwrap();
        assert_eq!(items(&batched, batched_root), items(&single, single_root), "round {round}");
    }
}
