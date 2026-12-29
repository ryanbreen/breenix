//! DEV-275(2)(c): a memory refusal in an edit leaves the mount writable.
//! Each test drives one edit a bbench sample or an SSH session makes, on a
//! fresh mount, and refuses each heap or frame allocation the edit reaches
//! in turn (`sweep_allocation`), including those after the edit's first
//! change. Each refusal must leave the mount writable and its transaction healthy;
//! the edit either completes or fails with ENOMEM and its effect is absent;
//! and the mount then takes another edit and publishes.
use super::*;
use super::dirty_heap_bound::sweep_allocation;
use super::fill_interface::YieldWait;
use super::super::commit::DeviceStore;
use alloc::vec;
use std::sync::Mutex as HostMutex;

const ROOT_DIR: u64 = 2;
const SECTOR: usize = 512;
/// An access time in seconds, and its stamp, as `TouchedTimes::record` takes it.
const ATIME: i64 = 90_000;
const STAMP: u64 = ATIME as u64 * 1_000_000_000 + 1;

struct Disk(HostMutex<Vec<u8>>);
impl BlockDevice for Disk {
    fn block_size(&self) -> usize { SECTOR }
    fn num_blocks(&self) -> u64 { self.0.lock().unwrap().len() as u64 / SECTOR as u64 }
    fn read_block(&self, n: u64, bytes: &mut [u8]) -> Result<(), BlockError> {
        let at = n as usize * SECTOR;
        bytes.copy_from_slice(&self.0.lock().unwrap()[at..at + bytes.len()]);
        Ok(())
    }
    fn write_block(&self, n: u64, bytes: &[u8]) -> Result<(), BlockError> {
        let at = n as usize * SECTOR;
        self.0.lock().unwrap()[at..at + bytes.len()].copy_from_slice(bytes);
        Ok(())
    }
    fn flush(&self) -> Result<(), BlockError> { Ok(()) }
}
type Fs = BreenFs<YieldWait>;

/// A formatted image: `data` holds `old` (two pages), the empty directory
/// `empty` and 64 more files, so the edits copy interior nodes as well.
fn image() -> Vec<u8> {
    formatted().0
}
/// `image` and the superblock its publication wrote.
fn formatted() -> (Vec<u8>, Superblock) {
    const TOTAL: u64 = 16384;
    let disk = Disk(HostMutex::new(vec![0; TOTAL as usize * BLOCK_SIZE]));
    let sb = Superblock { fs_uuid: [0x75; 16], generation: 1, slot: 1, total_blocks: TOTAL, global_reserve: 64,
        next_root_id: 2, dirhash_key: [0x27; 16], ..Superblock::default() };
    let at = Time { seconds: 0, nanos: 0 };
    let published = {
        let mut view = Files::format(DeviceStore(&disk), &sb).unwrap();
        let data = view.mkdir(ROOT_DIR, b"data", 0o755, at).unwrap();
        let old = view.create(data, b"old", 0o644, at).unwrap();
        view.write(&disk, old, 0, &vec![b'o'; 2 * BLOCK_SIZE], at).unwrap();
        view.mkdir(data, b"empty", 0o755, at).unwrap();
        for i in 0..64 {
            view.create(data, alloc::format!("file-{i:03}").as_bytes(), 0o644, at).unwrap();
        }
        view.fsync(&disk, &mut Committer::format(sb)).unwrap()
    };
    (disk.0.into_inner().unwrap(), published)
}

fn regular() -> NewNode<'static> {
    NewNode::Regular { attrs: InodeAttrs::new(0o644, 0, 0) }
}

fn write_at(fs: &Fs, node: &VNode, offset: u64, bytes: &[u8]) -> Result<usize, WriteError> {
    fs.write(node, WriteReq { at: WriteAt::Offset(offset), limit: u64::MAX, clear_setid: false }, bytes)
        .map(|written| written.bytes)
}

fn remove(fs: &Fs, dir: u64, name: &[u8], directory: bool) -> Result<(), Errno> {
    let expected = fs.lookup(dir, name)?;
    fs.remove(dir, name, Remove { directory, expected, owner: Kuid::ROOT, parent: fs.getattr(dir)?.attrs })
}

fn stored(fs: &Fs, ino: u64) -> Inode {
    fs.inner.state.lock().files.stored_inode(ino).unwrap()
}

#[derive(Clone, Copy, Debug)]
enum Edit {
    Mkdir,
    Create,
    Write,
    Fsync,
    Unlink,
    Rmdir,
    Rename,
    Link,
    Chmod,
    Truncate,
    Utimes,
    /// The deferred atime a read leaves, applied by the next lookup.
    Touch,
    SetXattr,
    RemoveXattr,
    Publish,
}

/// Run `edit` once with the `ordinal`th allocation refused (0 counts without refusing)
/// on a fresh mount. Returns the allocations the edit reached.
fn case(edit: Edit, ordinal: usize) -> usize {
    let disk = Arc::new(Disk(HostMutex::new(image())));
    let fs = BreenFs::mount_writable(disk.clone(), Arc::new(BufferCache::new(YieldWait)), 0x2752, 1).unwrap();
    let data = fs.lookup(ROOT_DIR, b"data").unwrap();
    let old = fs.open(fs.lookup(data, b"old").unwrap()).unwrap();
    // The edit's own setup, which is not swept.
    match edit {
        Edit::Fsync | Edit::Publish => assert_eq!(write_at(&fs, &old, 0, &[b'n'; BLOCK_SIZE]), Ok(BLOCK_SIZE)),
        Edit::Rename => drop(fs.create(data, b"r.partial", regular()).unwrap()),
        Edit::RemoveXattr => {
            fs.xattr(old.ino, Xattr::Set { name: b"user.k", value: b"v", mode: XattrSet::Upsert }).unwrap();
        }
        Edit::Touch => old.pin::<NodePin<YieldWait>>().unwrap().touched
            .record(fs.inner.generation.load(Ordering::Acquire), true, STAMP),
        _ => {}
    }
    let (result, points) = sweep_allocation(ordinal, || -> Result<(), Errno> {
        match edit {
            Edit::Mkdir => fs.create(data, b"run", NewNode::Directory { attrs: InodeAttrs::new(0o755, 0, 0) }).map(drop),
            Edit::Create => fs.create(data, b"new", regular()).map(drop),
            Edit::Write => write_at(&fs, &old, 2 * BLOCK_SIZE as u64, &[b'w'; BLOCK_SIZE])
                .map(drop).map_err(|error| error.errno()),
            Edit::Fsync => fs.fsync(&old, false),
            Edit::Unlink => remove(&fs, data, b"old", false),
            Edit::Rmdir => remove(&fs, data, b"empty", true),
            Edit::Rename => fs.rename(data, b"r.partial", data, b"r.json", RenameMode::Replace, &|_, _, _, _| Ok(())),
            Edit::Link => fs.link(old.ino, data, b"linked", &|_, _| Ok(())),
            Edit::Chmod => fs.setattr(old.ino, SetAttr { mode: Some(0o600), ..SetAttr::default() }),
            Edit::Truncate => fs.resize(&old, BLOCK_SIZE as u64, false, &|_| Ok(())),
            Edit::Utimes => fs.setattr(old.ino, SetAttr {
                mtime: Some(Timestamp { sec: 1_000, nsec: 0 }), ..SetAttr::default()
            }),
            Edit::Touch => fs.getattr(old.ino).map(drop),
            Edit::SetXattr => fs.xattr(old.ino, Xattr::Set { name: b"user.k", value: b"v", mode: XattrSet::Upsert })
                .map(drop),
            Edit::RemoveXattr => fs.xattr(old.ino, Xattr::Remove { name: b"user.k" }).map(drop),
            Edit::Publish => {
                let generation = fs.inner.state.lock().durable.generation + 1;
                fs.commit_generation_up_to(0, generation, true).map(drop)
            }
        }
    });
    let context = (edit, ordinal, points, result);
    assert!(matches!(result, Ok(()) | Err(Errno(ENOMEM))), "{context:?}");
    assert_eq!(fs.failure(), None, "a memory refusal latched the mount: {context:?}");
    assert_eq!(fs.read_only(), Ok(false), "{context:?}");
    assert!(!fs.inner.state.lock().files.poisoned(), "a refused edit left part of itself: {context:?}");
    // The effect is present exactly when the edit reported success.
    let applied = match edit {
        Edit::Mkdir => Some(fs.lookup(data, b"run").is_ok()),
        Edit::Create => Some(fs.lookup(data, b"new").is_ok()),
        Edit::Unlink => Some(fs.lookup(data, b"old").is_err()),
        Edit::Rmdir => Some(fs.lookup(data, b"empty").is_err()),
        Edit::Rename => Some(fs.lookup(data, b"r.json").is_ok() && fs.lookup(data, b"r.partial").is_err()),
        Edit::Link => Some(fs.lookup(data, b"linked").is_ok() && stored(&fs, old.ino).nlink == 2),
        Edit::Chmod => Some(stored(&fs, old.ino).mode & 0o7777 == 0o600),
        Edit::Truncate => Some(stored(&fs, old.ino).size == BLOCK_SIZE as u64),
        Edit::Utimes => Some(stored(&fs, old.ino).mtime.seconds == 1_000),
        // The touch is the lookup's side effect: a lookup that succeeds has
        // applied it, and one refused after applying it still reports ENOMEM.
        Edit::Touch if result.is_ok() => Some(stored(&fs, old.ino).atime.seconds == ATIME),
        Edit::Touch => None,
        Edit::SetXattr | Edit::RemoveXattr => {
            let set = fs.inner.state.lock().files.list_xattrs(old.ino).unwrap().iter().any(|x| x.name == b"user.k");
            Some(set == matches!(edit, Edit::SetXattr))
        }
        Edit::Write | Edit::Fsync | Edit::Publish => None,
    };
    if let Some(applied) = applied {
        assert_eq!(applied, result.is_ok(), "the effect and the result disagree: {context:?}");
    }
    // Review M2: a refused touch keeps its stamp pending, so the next lookup,
    // unrefused, applies it.
    if matches!(edit, Edit::Touch) && result.is_err() {
        assert_eq!(fs.getattr(old.ino).map(drop), Ok(()), "{context:?}");
        assert_eq!({ stored(&fs, old.ino).atime.seconds }, ATIME,
            "a refused touch lost its stamp: {context:?}");
    }
    // The mount stays usable: a later edit and a publication succeed.
    fs.create(data, b"after", regular()).unwrap();
    let generation = fs.inner.state.lock().durable.generation + 1;
    assert_eq!(fs.commit_generation_up_to(0, generation, true), Ok(true), "{context:?}");
    points
}

fn sweep(edit: Edit) {
    let total = case(edit, 0);
    assert!(total > 0, "{edit:?} reached no allocation");
    for ordinal in 1..=total {
        case(edit, ordinal);
    }
}

#[test]
fn a_refused_mkdir_never_latches() { sweep(Edit::Mkdir); }
#[test]
fn a_refused_create_never_latches() { sweep(Edit::Create); }
#[test]
fn a_refused_write_never_latches() { sweep(Edit::Write); }
#[test]
fn a_refused_fsync_never_latches() { sweep(Edit::Fsync); }
#[test]
fn a_refused_unlink_never_latches() { sweep(Edit::Unlink); }
#[test]
fn a_refused_rmdir_never_latches() { sweep(Edit::Rmdir); }
#[test]
fn a_refused_rename_never_latches() { sweep(Edit::Rename); }
#[test]
fn a_refused_link_never_latches() { sweep(Edit::Link); }
#[test]
fn a_refused_chmod_never_latches() { sweep(Edit::Chmod); }
#[test]
fn a_refused_truncate_never_latches() { sweep(Edit::Truncate); }
#[test]
fn a_refused_utimes_never_latches() { sweep(Edit::Utimes); }
#[test]
fn a_refused_atime_touch_never_latches() { sweep(Edit::Touch); }
#[test]
fn a_refused_xattr_set_never_latches() { sweep(Edit::SetXattr); }
#[test]
fn a_refused_xattr_remove_never_latches() { sweep(Edit::RemoveXattr); }
#[test]
fn a_refused_publication_never_latches() { sweep(Edit::Publish); }

/// Review M3: mount recovery's SPACE scan (`recover.rs` `scan_space`, which
/// `space_items` runs) answers each refused allocation with a memory error,
/// the policy its E1-15 inventory row states, rather than aborting. A refusal inside an infallible container aborts the
/// process, so the sweep runs in a child.
#[test]
fn a_refused_space_scan_reports_out_of_memory() {
    const CHILD: &str = "BREENFS_NOMEM_SPACE_SCAN";
    const DONE: &str = "space scan sweep allocations=";
    if std::env::var_os(CHILD).is_some() {
        let (bytes, sb) = formatted();
        let disk = Disk(HostMutex::new(bytes));
        let scan = |ordinal| sweep_allocation(ordinal, || {
            super::super::recover::space_items(&DeviceStore(&disk), &sb).map(|items| items.len())
        });
        let (items, total) = scan(0);
        let items = items.ok().expect("the unrefused scan");
        assert!(items > 0 && total > 0, "the scan read {items} items with {total} allocations");
        use super::super::{btree::{ReadCause, ReadFailure}, commit::Error as ScanError};
        for ordinal in 1..=total {
            let (result, _) = scan(ordinal);
            // A node read reports its refusal as a read failure caused by
            // allocation. Neither form rejects the slot, as InvalidGeneration
            // would.
            assert!(
                matches!(result, Ok(n) if n == items)
                    || matches!(result, Err(ScanError::BlockRead(BlockError::OutOfMemory)))
                    || matches!(result, Err(ScanError::NodeRead(ReadFailure { cause: ReadCause::Allocation, .. }))),
                "allocation {ordinal} of {total}: the scan returned {result:?}",
            );
        }
        println!("{DONE}{total}");
        return;
    }
    let module = module_path!().split_once("::").unwrap().1;
    let test = alloc::format!("{module}::a_refused_space_scan_reports_out_of_memory");
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &test, "--nocapture"])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains(DONE),
        "the refused SPACE scan did not finish: {}\n{stdout}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr),
    );
}

/// Review M1: removexattr plans its bucket delete and its inode store
/// against the tree as it stands before the operation (`Files::prepare`).
/// The bucket delete can empty and remove the bucket's leaf, so the inode
/// store's leaf, under a quarter full, then merges with the leaf beyond it,
/// whose entries no plan sized. The merge must not take a heap request: a
/// refusal there, after the first change, poisons the transaction.
///
/// The tree is driven directly on a decoded store that treats nodes of an
/// older generation as shared and moves them on change, as a transaction
/// does. Leaf 0 holds only the inode item and is under a quarter full, as
/// recovery's shrinking deletes leave a leaf; leaf 1 holds only the xattr
/// bucket; leaf 2 holds many small items.
mod planned_merge {
    use super::sweep_allocation;
    use super::super::super::btree::{self, EditPool, Node, NodeStore, Planned};
    use super::super::super::format::{BlockPtr, Key, NodeHeader, INODE, NODE_SIZE, XATTR};
    use alloc::{sync::Arc, vec, vec::Vec};

    struct Tree {
        nodes: Vec<Arc<Node>>,
        next: u64,
        generation: u64,
        pool: Option<EditPool>,
    }
    impl Tree {
        fn find(&self, addr: u64) -> Option<usize> {
            self.nodes.iter().position(|node| node.header.addr == addr)
        }
    }
    impl NodeStore for Tree {
        fn get(&self, _: u64) -> Result<Vec<u8>, btree::Error> { Err(btree::Error::Store) }
        fn read_node(&self, ptr: BlockPtr) -> Result<Arc<Node>, btree::Error> {
            self.find(ptr.addr).map(|i| self.nodes[i].clone()).ok_or(btree::Error::Store)
        }
        fn put(&mut self, _: u64, _: Vec<u8>) -> Result<(), btree::Error> { Err(btree::Error::Store) }
        fn alloc(&mut self) -> Result<u64, btree::Error> {
            self.next += 4;
            Ok(self.next)
        }
        fn stages_decoded(&self) -> bool { true }
        // The open generation's nodes are the edit's own; older ones are shared.
        fn take_decoded(&mut self, ptr: BlockPtr) -> Result<Arc<Node>, btree::Error> {
            let i = self.find(ptr.addr).ok_or(btree::Error::Store)?;
            if self.nodes[i].header.generation == self.generation {
                Ok(self.nodes.swap_remove(i))
            } else {
                Ok(self.nodes[i].clone())
            }
        }
        fn put_decoded(&mut self, node: Node) -> Result<(), btree::Error> {
            self.put_decoded_arc(Arc::new(node))
        }
        // `remove_bucket` reserves room for the staged nodes before the edits run.
        fn put_decoded_arc(&mut self, node: Arc<Node>) -> Result<(), btree::Error> {
            match self.find(node.header.addr) {
                Some(i) => self.nodes[i] = node,
                None => self.nodes.push(node),
            }
            Ok(())
        }
        fn prepare_node(&mut self, node: &mut Node) -> Result<(), btree::Error> {
            if node.header.generation != self.generation {
                node.header.addr = self.alloc()?;
                node.header.generation = self.generation;
            }
            Ok(())
        }
        fn retire(&mut self, header: NodeHeader) -> Result<(), btree::Error> {
            if header.generation == self.generation {
                if let Some(i) = self.find(header.addr) { self.nodes.swap_remove(i); }
            }
            Ok(())
        }
        fn take_pool(&mut self) -> Option<EditPool> { self.pool.take() }
        fn return_pool(&mut self, pool: EditPool) { self.pool = Some(pool); }
        fn plan_node(&mut self, node: &Node, _: bool) -> Result<Planned, btree::Error> {
            let private = node.header.generation == self.generation;
            Ok(Planned { owned: private, increments: false, moves: !private })
        }
        // An owned node's planned room is reserved in place, as a transaction does.
        fn reserve_owned(&mut self, ptr: BlockPtr, room: usize) -> Result<bool, btree::Error> {
            let Some(i) = self.find(ptr.addr).filter(|&i| self.nodes[i].header.generation == self.generation)
            else { return Ok(false) };
            let Some(node) = Arc::get_mut(&mut self.nodes[i]) else { return Ok(false) };
            let reserved = if ptr.level == 0 { node.items.try_reserve(room) } else { node.children.try_reserve(room) };
            reserved.map_err(|_| btree::Error::allocation(ptr.addr))?;
            Ok(true)
        }
    }

    const INODE_KEY: Key = Key { object: 10, item_type: INODE, offset: 0 };
    const BUCKET: Key = Key { object: 10, item_type: XATTR, offset: 7 };

    /// The tree described above, published at generation 1, and its root.
    fn tree() -> (Tree, BlockPtr) {
        let mut tree = Tree { nodes: Vec::new(), next: 0, generation: 1, pool: None };
        let mut root = btree::create(&mut tree, 1, [0x4d; 16], 1).unwrap();
        let fillers = [(Key { object: 9, item_type: XATTR, offset: 1 }, 5000),
            (Key { object: 9, item_type: XATTR, offset: 2 }, 3000)];
        let small = |j| Key { object: 11, item_type: INODE, offset: j };
        let mut items: Vec<(Key, usize)> = fillers.to_vec();
        items.extend([(INODE_KEY, 160), (BUCKET, 6000)]);
        items.extend((1..=86).map(|j| (small(j), 100)));
        for (key, len) in &items {
            btree::insert(&mut tree, &mut root, *key, &vec![0x5a; *len]).unwrap();
        }
        // Recovery's deletes do not rebalance (btree::shrink): leaf 0 keeps
        // only the inode item and leaf 1 only the bucket.
        for (key, _) in fillers {
            btree::shrink(&mut tree, &mut root, key, None).unwrap();
        }
        let top = tree.read_node(root).unwrap();
        let bucket_leaf = tree.read_node(top.child(1)).unwrap();
        for key in bucket_leaf.items.iter().map(|(key, _)| *key).filter(|key| *key != BUCKET).collect::<Vec<_>>() {
            btree::shrink(&mut tree, &mut root, key, None).unwrap();
        }
        (tree, root)
    }

    fn leaves(tree: &Tree, root: BlockPtr) -> Vec<Arc<Node>> {
        let top = tree.read_node(root).unwrap();
        assert_eq!(top.header.level, 1, "the fixture is a two-level tree");
        (0..top.children.len()).map(|i| tree.read_node(top.child(i)).unwrap()).collect()
    }

    /// Run removexattr's two changes, planned first, with the `ordinal`th
    /// heap request of the changes refused (0 counts without refusing).
    fn remove_bucket(ordinal: usize) -> (Result<(), btree::Error>, usize, Tree, BlockPtr) {
        let (mut tree, mut root) = tree();
        tree.generation = 2;
        tree.nodes.reserve(64);
        let inode = [0x1d; 160];
        let mut pool = EditPool::default();
        btree::plan(&mut tree, &mut pool, root, BUCKET, None).unwrap();
        btree::plan(&mut tree, &mut pool, root, INODE_KEY, Some(&inode)).unwrap();
        tree.pool = Some(pool);
        let (result, points) = sweep_allocation(ordinal, || -> Result<(), btree::Error> {
            btree::delete(&mut tree, &mut root, BUCKET)?;
            btree::insert(&mut tree, &mut root, INODE_KEY, &inode)?;
            Ok(())
        });
        (result, points, tree, root)
    }

    #[test]
    fn a_merge_no_plan_sized_takes_no_heap_request() {
        let (tree, root) = tree();
        let shape = leaves(&tree, root);
        let used = |leaf: &Node| leaf.items.iter().map(|(_, value)| 21 + value.len()).sum::<usize>();
        // btree.rs merges a leaf under a quarter of its capacity (HEADER is 48).
        assert_eq!(shape.len(), 3, "three leaves");
        assert!(shape[0].items.len() == 1 && shape[0].items[0].0 == INODE_KEY && used(&shape[0]) < (NODE_SIZE - 48) / 4,
            "leaf 0 holds only the inode item, under a quarter full");
        assert!(shape[1].items.len() == 1 && shape[1].items[0].0 == BUCKET, "leaf 1 holds only the bucket");
        assert!(shape[2].items.len() > 8, "leaf 2 has more entries than leaf 0's plan made room for");

        let (result, points, tree, root) = remove_bucket(0);
        assert!(result.is_ok(), "the unrefused operation: {result:?}");
        assert_eq!(btree::search(&tree, root, BUCKET).unwrap(), None);
        assert_eq!(btree::search(&tree, root, INODE_KEY).unwrap(), Some(vec![0x1d; 160]));
        for ordinal in 1..=points {
            let (result, ..) = remove_bucket(ordinal);
            assert!(result.is_ok(), "heap request {ordinal} of {points} after the plan was refused: {result:?}");
        }
    }

    /// One tree's sorted changes, as `Files::batch` hands them to the tree.
    struct Run<'a>(&'a [(Key, Vec<u8>)]);
    impl btree::Batch for Run<'_> {
        fn len(&self) -> usize { self.0.len() }
        fn key(&self, i: usize) -> Key { self.0[i].0 }
        fn value(&self, i: usize) -> Option<&[u8]> { Some(&self.0[i].1) }
    }

    /// The edits of `creates` deferred creates in directory 256 with distinct
    /// 255-byte names: a name entry and an index entry each, and an inode.
    fn create_edits(creates: core::ops::Range<u64>) -> Vec<(Key, Vec<u8>)> {
        use super::super::super::format::{DIR_ENTRY, DIR_INDEX};
        let mut edits = Vec::new();
        for i in creates {
            edits.push((Key { object: 256, item_type: DIR_ENTRY, offset: i.wrapping_mul(0x9e37_79b9_7f4a_7c15) }, vec![i as u8; 264]));
            edits.push((Key { object: 256, item_type: DIR_INDEX, offset: 2 + i }, vec![i as u8; 264]));
            edits.push((Key { object: 1000 + i, item_type: INODE, offset: 0 }, vec![i as u8; 160]));
        }
        edits.sort_by_key(|edit| edit.0);
        edits
    }

    /// Plan `edits` against `root`, then make them with the `ordinal`th heap
    /// request of the change refused (0 counts without refusing); no result when
    /// the plan finds a full leaf group.
    fn planned_batch(tree: &mut Tree, root: &mut BlockPtr, edits: &[(Key, Vec<u8>)], ordinal: usize)
        -> Option<(Result<(), btree::Error>, usize)>
    {
        let mut pool = EditPool::default();
        if !btree::plan_batch(tree, &mut pool, *root, &Run(edits)).unwrap() {
            return None;
        }
        tree.pool = Some(pool);
        let made = sweep_allocation(ordinal, || btree::change_batch(tree, root, &Run(edits)));
        tree.pool = None;
        Some(made)
    }

    /// #3660 review Minor: 64 deferred creates with 255-byte names in a
    /// fresh directory, made as one batch on a single-leaf root. The plan's
    /// groups are cut against the leaf before the batch; the first fills the
    /// leaf and splits it, and the rest then lands in two leaves, which no
    /// plan sized. A change that needs a node shell the plan did not hold
    /// takes a heap request after the batch's first edits, and a refusal
    /// there latches the mount. A plan that would leave a full group refuses
    /// instead, and the creates are made as smaller batches
    /// (`Files::batches`), each taking no heap request its plan did not hold.
    #[test]
    fn a_planned_batch_of_long_names_takes_no_heap_request() {
        const CREATES: u64 = 64;
        let fresh = || {
            let mut tree = Tree { nodes: Vec::new(), next: 0, generation: 1, pool: None };
            let root = btree::create(&mut tree, 1, [0x4d; 16], 1).unwrap();
            tree.generation = 2;
            tree.nodes.reserve(64);
            (tree, root)
        };
        // Halve as `Files::batches` does until each part's plan holds.
        let mut parts = Vec::new();
        let (mut tree, mut root) = fresh();
        let (mut done, mut size) = (0, CREATES);
        while done < CREATES {
            let part = done..CREATES.min(done + size);
            match planned_batch(&mut tree, &mut root, &create_edits(part.clone()), 0) {
                Some((made, points)) => {
                    made.unwrap();
                    parts.push((part.clone(), points));
                    done = part.end;
                }
                None => {
                    assert!(part.end - part.start > 1, "one create's plan found a full group");
                    size = (part.end - part.start).div_ceil(2);
                }
            }
        }
        assert!(parts.len() > 1, "64 long-name creates were planned as one batch");
        for edit in create_edits(0..CREATES) {
            assert_eq!(btree::search(&tree, root, edit.0).unwrap(), Some(edit.1));
        }
        // Each part again after the parts before it, with each of its heap requests refused.
        for (n, (part, points)) in parts.iter().enumerate() {
            for ordinal in 1..=*points {
                let (mut tree, mut root) = fresh();
                for (before, _) in &parts[..n] {
                    planned_batch(&mut tree, &mut root, &create_edits(before.clone()), 0).unwrap().0.unwrap();
                }
                let (made, _) = planned_batch(&mut tree, &mut root, &create_edits(part.clone()), ordinal).unwrap();
                assert!(made.is_ok(), "creates {part:?}: heap request {ordinal} of {points} refused: {made:?}");
            }
        }
    }
}
