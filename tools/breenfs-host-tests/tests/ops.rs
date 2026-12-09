#![feature(allocator_api)]

extern crate alloc;

#[path = "../../../kernel/src/fs/breenfs/preempt.rs"]
pub mod preempt;

#[path = "../../../kernel/src/fs/errno.rs"]
pub mod errno;
pub mod fs {
    pub use crate::errno;
}
#[path = "../../../kernel/src/syscall/errno.rs"]
pub mod syscall_errno;
pub mod syscall {
    pub use crate::syscall_errno as errno;
}
#[path = "../../../kernel/src/fs/breenfs/dirty.rs"]
pub mod dirty;
#[path = "support/gen_frame.rs"]
pub mod memory;

use breenfs_host_tests::{format as disk, recording::RecordingDevice, *};
use std::{collections::BTreeMap, sync::Arc};
#[path = "../src/test_image.rs"]
mod test_image;

fn call(fs: &mut impl Fs, action: Action, tick: i64) -> Result<Reply> {
    fs.execute(&Operation {
        at: Time {
            seconds: tick,
            nanos: 23,
        },
        action,
    })
}
fn pair(writer: &mut impl Fs, model: &mut impl Fs, action: Action, tick: i64) -> Reply {
    let expected = call(model, action.clone(), tick);
    assert_eq!(call(writer, action, tick), expected);
    assert!(compare(model, writer).unwrap().is_empty());
    expected.unwrap()
}
fn setup() -> (WriterAdapter, model::Model, Arc<RecordingDevice>) {
    let device = Arc::new(RecordingDevice::new(test_image::image()).unwrap());
    (
        WriterAdapter::new(device.clone()).unwrap(),
        model::Model::new(),
        device,
    )
}
fn create(w: &mut impl Fs, m: &mut impl Fs, name: &[u8], tick: i64) -> Ino {
    match pair(
        w,
        m,
        Action::Create {
            dir: ROOT,
            name: name.to_vec(),
            mode: 0o640,
        },
        tick,
    ) {
        Reply::Inode(ino) => ino,
        other => panic!("{other:?}"),
    }
}
fn checked_commit(w: &mut impl Fs, m: &mut impl Fs, d: &RecordingDevice, ino: Ino, tick: i64) {
    pair(w, m, Action::Fsync { ino }, tick);
    test_image::check(&d.durable_image(), &format!("{ino}-{tick}"));
}
fn tree(d: &dyn block::BlockDevice) -> (disk::Superblock, Vec<(disk::Key, Vec<u8>)>) {
    use breenfs_host_tests::btree::NodeStore;
    fn items(store: &impl NodeStore, ptr: disk::BlockPtr) -> Vec<(disk::Key, Vec<u8>)> {
        let bytes = store.get(ptr.addr).unwrap();
        let h = disk::NodeHeader::decode(&bytes).unwrap();
        let mut out = Vec::new();
        for n in 0..h.nitems as usize {
            if h.level == 0 {
                let i = disk::LeafItemHeader::decode(&bytes[48 + n * 21..69 + n * 21]).unwrap();
                out.push((
                    i.key,
                    bytes[i.data_off as usize..i.data_off as usize + i.data_len as usize].to_vec(),
                ));
            } else {
                let e = disk::InternalEntry::decode(&bytes[48 + n * 37..85 + n * 37]).unwrap();
                out.extend(items(
                    store,
                    disk::BlockPtr {
                        addr: e.child_addr,
                        generation: e.child_generation,
                        csum: e.child_csum,
                        level: h.level - 1,
                    },
                ));
            }
        }
        out
    }
    let sb = recover::recover(d, false).unwrap();
    let entries = items(&commit::DeviceStore(d), sb.space_root);
    (sb, entries)
}

#[test]
fn sparse_write_reads_holes_as_zero() {
    let (mut w, mut m, d) = setup();
    let ino = create(&mut w, &mut m, b"sparse", 1);
    assert_eq!(ino, 16);
    pair(
        &mut w,
        &mut m,
        Action::Write {
            ino,
            offset: 8191,
            bytes: b"ab\0cd".to_vec(),
        },
        2,
    );
    pair(
        &mut w,
        &mut m,
        Action::Write {
            ino,
            offset: 8192,
            bytes: b"Q".to_vec(),
        },
        2,
    );
    let mut read = vec![99; 8196];
    assert_eq!(w.read(ino, 0, &mut read).unwrap(), 8196);
    assert!(read[..8191].iter().all(|b| *b == 0));
    assert_eq!(&read[8191..], b"aQ\0cd");
    checked_commit(&mut w, &mut m, &d, ino, 3);
    pair(&mut w, &mut m, Action::Remount, 4);
    pair(
        &mut w,
        &mut m,
        Action::Write {
            ino,
            offset: 8192,
            bytes: b"Z".to_vec(),
        },
        5,
    );
    let attrs = SetAttr {
        mode: Some(0o6750),
        uid: Some(7),
        gid: Some(8),
        atime: Some(Time {
            seconds: -2,
            nanos: 4,
        }),
        mtime: None,
    };
    pair(&mut w, &mut m, Action::Setattr { ino, attrs }, 6);
    checked_commit(&mut w, &mut m, &d, ino, 7);
    pair(&mut w, &mut m, Action::Remount, 8);
    assert_eq!(create(&mut w, &mut m, b"next", 9), 17);
    checked_commit(&mut w, &mut m, &d, ino, 10);
}
#[test]
fn truncate_releases_extents_to_pending() {
    let (mut w, mut m, d) = setup();
    let ino = create(&mut w, &mut m, b"shorten", 1);
    pair(
        &mut w,
        &mut m,
        Action::Write {
            ino,
            offset: 0,
            bytes: vec![0x5a; 12288],
        },
        2,
    );
    checked_commit(&mut w, &mut m, &d, ino, 3);
    let (_, old_space) = tree(d.as_ref());
    let old: Vec<_> = old_space
        .iter()
        .filter(|(k, v)| k.item_type == disk::REF && disk::Ref::decode(v).unwrap().kind == 3)
        .map(|(k, _)| (k.object, k.offset))
        .collect();
    assert!(!old.is_empty());
    pair(&mut w, &mut m, Action::Truncate { ino, size: 1 }, 4);
    checked_commit(&mut w, &mut m, &d, ino, 5);
    let (sb, space) = tree(d.as_ref());
    // Shrinking to one byte releases the old data REFs, including the replaced tail.
    for (start, length) in old {
        for block in start..start + length {
            assert!(space.iter().any(|(k, v)| k.item_type == disk::PENDING && {
                let p = disk::Pending::decode(v).unwrap();
                k.offset <= block
                    && block < k.offset + p.length
                    && p.released_generation == sb.generation
            }));
        }
    }
    pair(&mut w, &mut m, Action::Truncate { ino, size: 12288 }, 6);
    checked_commit(&mut w, &mut m, &d, ino, 7);
    pair(&mut w, &mut m, Action::Remount, 8);
    pair(&mut w, &mut m, Action::Truncate { ino, size: 0 }, 9);
    checked_commit(&mut w, &mut m, &d, ino, 10);
}
#[test]
fn xattr_limits() {
    let (mut w, mut m, d) = setup();
    let ino = create(&mut w, &mut m, b"attrs", 1);
    let name = vec![b'x'; 255];
    pair(
        &mut w,
        &mut m,
        Action::Setxattr {
            ino,
            name: name.clone(),
            value: vec![42; 4096],
        },
        2,
    );
    checked_commit(&mut w, &mut m, &d, ino, 3);
    pair(&mut w, &mut m, Action::Remount, 4);
    for (name, value) in [
        (vec![], vec![]),
        (vec![b'x'; 256], vec![]),
        (b"bad\0".to_vec(), vec![]),
        (b"user.large".to_vec(), vec![0; 4097]),
    ] {
        let before = w.state().unwrap();
        let action = Action::Setxattr { ino, name, value };
        assert_eq!(call(&mut m, action.clone(), 5), Err(Errno::EINVAL.into()));
        assert_eq!(call(&mut w, action, 5), Err(Errno::EINVAL.into()));
        assert_eq!(w.state().unwrap(), before);
    }
    pair(
        &mut w,
        &mut m,
        Action::Setxattr {
            ino,
            name: name.clone(),
            value: b"replacement".to_vec(),
        },
        6,
    );
    pair(&mut w, &mut m, Action::Removexattr { ino, name }, 7);
    checked_commit(&mut w, &mut m, &d, ino, 8);
    pair(&mut w, &mut m, Action::Remount, 9);
}

#[test]
fn namespace_replacement_and_orphan_recovery() {
    use breenfs_host_tests::{
        btree::{self, NodeStore},
        commit::Committer,
        ops,
        txn::Transaction,
    };
    let (mut w, mut m, d) = setup();
    fn made(reply: Reply) -> Ino {
        let Reply::Inode(ino) = reply else {
            panic!("{reply:?}")
        };
        ino
    }
    let left = made(pair(
        &mut w,
        &mut m,
        Action::Mkdir {
            dir: ROOT,
            name: b"left".to_vec(),
            mode: 0o755,
        },
        1,
    ));
    let right = made(pair(
        &mut w,
        &mut m,
        Action::Mkdir {
            dir: ROOT,
            name: b"right".to_vec(),
            mode: 0o700,
        },
        2,
    ));
    let child = made(pair(
        &mut w,
        &mut m,
        Action::Mkdir {
            dir: left,
            name: b"child".to_vec(),
            mode: 0o755,
        },
        3,
    ));
    pair(
        &mut w,
        &mut m,
        Action::Mkdir {
            dir: right,
            name: b"empty".to_vec(),
            mode: 0o755,
        },
        4,
    );
    for action in [
        Action::Rmdir {
            dir: ROOT,
            name: b"left".to_vec(),
        },
        Action::Rename {
            from_dir: ROOT,
            from: b"right".to_vec(),
            to_dir: ROOT,
            to: b"left".to_vec(),
        },
        Action::Rename {
            from_dir: ROOT,
            from: b"left".to_vec(),
            to_dir: child,
            to: b"cycle".to_vec(),
        },
    ] {
        let expected = call(&mut m, action.clone(), 5);
        assert!(expected.is_err());
        let before = w.state().unwrap();
        assert_eq!(call(&mut w, action, 5), expected);
        assert_eq!(w.state().unwrap(), before);
    }
    pair(
        &mut w,
        &mut m,
        Action::Rename {
            from_dir: left,
            from: b"child".to_vec(),
            to_dir: right,
            to: b"empty".to_vec(),
        },
        6,
    );
    pair(
        &mut w,
        &mut m,
        Action::Rmdir {
            dir: right,
            name: b"empty".to_vec(),
        },
        7,
    );
    for (n, len) in [(b"short".as_slice(), 1), (b"long".as_slice(), 4095)] {
        pair(
            &mut w,
            &mut m,
            Action::Symlink {
                dir: ROOT,
                name: n.to_vec(),
                target: vec![b'x'; len],
            },
            8,
        );
    }
    for target in [vec![], vec![b'x'; 4096], b"bad\0target".to_vec()] {
        let a = Action::Symlink {
            dir: ROOT,
            name: b"invalid".to_vec(),
            target,
        };
        let before = w.state().unwrap();
        let expected = call(&mut m, a.clone(), 9);
        assert!(expected.is_err());
        assert_eq!(call(&mut w, a, 9), expected);
        assert_eq!(w.state().unwrap(), before);
    }
    let ino = create(&mut w, &mut m, b"file", 10);
    let replaced = create(&mut w, &mut m, b"replaced", 11);
    for file in [ino, replaced] {
        pair(
            &mut w,
            &mut m,
            Action::Write {
                ino: file,
                offset: 4095,
                bytes: b"payload".to_vec(),
            },
            12,
        );
    }
    checked_commit(&mut w, &mut m, &d, ROOT, 13);
    pair(
        &mut w,
        &mut m,
        Action::Link {
            ino,
            dir: ROOT,
            name: b"alias".to_vec(),
        },
        14,
    );
    pair(
        &mut w,
        &mut m,
        Action::Rename {
            from_dir: ROOT,
            from: b"file".to_vec(),
            to_dir: ROOT,
            to: b"alias".to_vec(),
        },
        15,
    );
    pair(
        &mut w,
        &mut m,
        Action::Rename {
            from_dir: ROOT,
            from: b"file".to_vec(),
            to_dir: ROOT,
            to: b"replaced".to_vec(),
        },
        16,
    );
    pair(
        &mut w,
        &mut m,
        Action::Unlink {
            dir: ROOT,
            name: b"alias".to_vec(),
        },
        17,
    );
    checked_commit(&mut w, &mut m, &d, ROOT, 18);
    pair(&mut w, &mut m, Action::Remount, 19);

    // Construct a valid committed orphan as left by an open unlinked file.
    // Recovery must finish it even when no namespace operation follows mount.
    let sb = recover::recover(d.as_ref(), false).unwrap();
    struct Image(Vec<u8>);
    impl NodeStore for Image {
        fn get(&self, addr: u64) -> std::result::Result<Vec<u8>, btree::Error> {
            let lo = addr as usize * disk::BLOCK_SIZE;
            self.0
                .get(lo..lo + disk::NODE_SIZE)
                .map(|b| b.to_vec())
                .ok_or(btree::Error::Store)
        }
        fn put(&mut self, _: u64, _: Vec<u8>) -> std::result::Result<(), btree::Error> {
            unreachable!()
        }
        fn alloc(&mut self) -> std::result::Result<u64, btree::Error> {
            unreachable!()
        }
    }
    let mut tx =
        Transaction::new_owned(Image(d.durable_image()), sb.space_root, sb.generation + 1).unwrap();
    let root_key = ops::key(0xffff_ffff_ffff_ff10, disk::ROOT, 1);
    let mut root = disk::Root::decode(
        &btree::search(&tx.view(), sb.space_root, root_key)
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    let entries = ops::items(&tx.view(), root.root).unwrap();
    let data_refs: Vec<_> = entries
        .iter()
        .filter(|(k, _)| k.object == ino && k.item_type == disk::EXTENT)
        .map(|(_, v)| disk::Extent::decode(v).unwrap().phys_start)
        .collect();
    assert!(!data_refs.is_empty());
    let mut parent = disk::Inode::decode(
        &btree::search(&tx.view(), root.root, ops::key(ROOT, disk::INODE, 0))
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    for (k, v) in &entries {
        if k.object == ROOT
            && (k.item_type == disk::DIR_ENTRY || k.item_type == disk::DIR_INDEX)
            && ops::dir_records(v)
                .unwrap()
                .iter()
                .any(|r| r.name == b"replaced")
        {
            assert_eq!(ops::dir_records(v).unwrap().len(), 1);
            tx.delete(&mut root.root, *k).unwrap();
        }
    }
    parent.size -= 1;
    tx.insert(
        &mut root.root,
        ops::key(ROOT, disk::INODE, 0),
        &parent.encode(),
    )
    .unwrap();
    let ik = ops::key(ino, disk::INODE, 0);
    let mut inode =
        disk::Inode::decode(&btree::search(&tx.view(), root.root, ik).unwrap().unwrap()).unwrap();
    inode.nlink = 0;
    tx.insert(&mut root.root, ik, &inode.encode()).unwrap();
    tx.insert(
        &mut root.root,
        ops::key(0xffff_ffff_ffff_ff00, disk::ORPHAN, ino),
        &[],
    )
    .unwrap();
    tx.update_root(1, root).unwrap();
    let orphan_sb = Committer::new(sb)
        .commit(d.as_ref(), &mut tx, &BTreeMap::new())
        .unwrap();
    test_image::check(&d.durable_image(), "orphan-before-recovery");
    assert_eq!(
        recover::recover(d.as_ref(), false).unwrap().generation,
        orphan_sb.generation
    );
    // One ROOT holding R: writable recovery checks stock only and leaves
    // the orphan to the writer (DEV-251(1)), whose first service step
    // releases its extents and removes the inode.
    let certificate = recovery_service::evaluate(d.as_ref(), &orphan_sb, &recovery_service::single_root_price).unwrap();
    assert!(certificate.receipts().is_empty());
    let recovered = recover::recover(d.as_ref(), true).unwrap();
    assert_eq!(recovered.generation, orphan_sb.generation);
    let mut files = ops::Files::new(commit::DeviceStore(d.as_ref()), &recovered, 1, true).unwrap();
    assert!(files.has_orphans());
    let mut committer = Committer::new(recovered);
    let released = files.fsync(d.as_ref(), &mut committer).unwrap().generation;
    assert!(!files.has_orphans());
    drop(files);
    let (_, space) = tree(d.as_ref());
    let root = disk::Root::decode(&space.iter().find(|(k, _)| *k == root_key).unwrap().1).unwrap();
    let fs = ops::items(&commit::DeviceStore(d.as_ref()), root.root).unwrap();
    assert!(!fs
        .iter()
        .any(|(k, _)| k.object == ino || k.item_type == disk::ORPHAN));
    for addr in data_refs {
        assert!(space.iter().any(|(k, v)| k.item_type == disk::PENDING && {
            let p = disk::Pending::decode(v).unwrap();
            k.offset <= addr
                && addr < k.offset + p.length
                && p.released_generation == released
        }));
    }
    test_image::check(&d.durable_image(), "orphan-after-recovery");
}

#[test]
fn siphash_collision_keeps_both_records() {
    use breenfs_host_tests::{btree, ops, siphash};
    // Generated by birthday search over hexadecimal names with SipHash-2-4,
    // key 00000000000000000000000000000000. No truncated hash or test hook.
    let a = b"cdfc07073c9936f4";
    let b = b"bdad17bd9f771c95";
    let hash = siphash::hash(&[0; 16], a);
    assert_ne!(a, b);
    assert_eq!(hash, 0xf4fe9e6f48ac9e1d);
    assert_eq!(hash, siphash::hash(&[0; 16], b));
    let mut image = test_image::image();
    let total = image.len() / disk::BLOCK_SIZE;
    for block in (16..20).chain(total - 4..total) {
        let bytes = &mut image[block * disk::BLOCK_SIZE..(block + 1) * disk::BLOCK_SIZE];
        if let Ok(mut sb) = disk::Superblock::decode(bytes) {
            sb.dirhash_key = [0; 16];
            bytes.copy_from_slice(&sb.encode());
        }
    }
    let d = Arc::new(RecordingDevice::new(image).unwrap());
    let mut w = WriterAdapter::new(d.clone()).unwrap();
    let mut m = model::Model::new();
    let first = create(&mut w, &mut m, a, 1);
    let second = create(&mut w, &mut m, b, 2);
    checked_commit(&mut w, &mut m, &d, ROOT, 3);
    let (_, space) = tree(d.as_ref());
    let root = disk::Root::decode(
        &space
            .iter()
            .find(|(k, _)| k.item_type == disk::ROOT)
            .unwrap()
            .1,
    )
    .unwrap();
    let store = commit::DeviceStore(d.as_ref());
    let bucket = btree::search(&store, root.root, ops::key(ROOT, disk::DIR_ENTRY, hash))
        .unwrap()
        .unwrap();
    let records = ops::dir_records(&bucket).unwrap();
    assert_eq!(
        records
            .iter()
            .map(|r| (r.name.as_slice(), r.ino))
            .collect::<Vec<_>>(),
        [(a.as_slice(), first), (b.as_slice(), second)]
    );
    let inode = disk::Inode::decode(
        &btree::search(&store, root.root, ops::key(ROOT, disk::INODE, 0))
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert_eq!((inode.size, inode.next_index), (2, 4));
    for (index, name) in [(2, a), (3, b)] {
        let v = btree::search(&store, root.root, ops::key(ROOT, disk::DIR_INDEX, index))
            .unwrap()
            .unwrap();
        assert_eq!(ops::dir_records(&v).unwrap()[0].name, name);
    }
    pair(&mut w, &mut m, Action::Remount, 4);
    pair(
        &mut w,
        &mut m,
        Action::Rename {
            from_dir: ROOT,
            from: a.to_vec(),
            to_dir: ROOT,
            to: b.to_vec(),
        },
        5,
    );
    checked_commit(&mut w, &mut m, &d, ROOT, 6);
    pair(
        &mut w,
        &mut m,
        Action::Link {
            ino: first,
            dir: ROOT,
            name: a.to_vec(),
        },
        7,
    );
    pair(
        &mut w,
        &mut m,
        Action::Unlink {
            dir: ROOT,
            name: b.to_vec(),
        },
        8,
    );
    checked_commit(&mut w, &mut m, &d, ROOT, 9);
    pair(&mut w, &mut m, Action::Remount, 10);
    pair(
        &mut w,
        &mut m,
        Action::Unlink {
            dir: ROOT,
            name: a.to_vec(),
        },
        11,
    );
    checked_commit(&mut w, &mut m, &d, ROOT, 12);
    pair(&mut w, &mut m, Action::Remount, 13);
    assert_eq!(w.state().unwrap().inodes.len(), 1);
}

#[test]
fn fsync_preparation_error_completes_waiters_and_latches() {
    use std::sync::atomic::{AtomicBool, Ordering};
    struct Store<'a> {
        device: &'a RecordingDevice,
        fail: &'a AtomicBool,
    }
    impl btree::NodeStore for Store<'_> {
        fn get(&self, addr: u64) -> std::result::Result<Vec<u8>, btree::Error> {
            if self.fail.load(Ordering::Relaxed) {
                Err(btree::Error::Store)
            } else {
                btree::NodeStore::get(&commit::DeviceStore(self.device), addr)
            }
        }
        fn put(&mut self, _: u64, _: Vec<u8>) -> std::result::Result<(), btree::Error> {
            unreachable!()
        }
        fn alloc(&mut self) -> std::result::Result<u64, btree::Error> {
            unreachable!()
        }
    }
    let device = RecordingDevice::new(test_image::image()).unwrap();
    let sb = recover::recover(&device, false).unwrap();
    let fail = AtomicBool::new(false);
    let mut files = ops::Files::new(
        Store {
            device: &device,
            fail: &fail,
        },
        &sb,
        1,
        true,
    )
    .unwrap();
    let mut mount = commit::Committer::new(sb);
    let waiters = [mount.waiter().unwrap(), mount.waiter().unwrap()];
    fail.store(true, Ordering::Relaxed);
    assert_eq!(files.fsync(&device, &mut mount), Err(ops::Error::EIO));
    assert!(mount.read_only());
    for w in waiters {
        assert_eq!(w.result(), Some(Err(commit::Error::EIO)));
    }
    assert_eq!(mount.waiter().unwrap().result(), Some(Err(commit::Error::EIO)));
    assert!(device.events().is_empty());
    fail.store(false, Ordering::Relaxed);
    assert_eq!(files.fsync(&device, &mut mount), Err(ops::Error::EIO));
    assert!(device.events().is_empty());
}

#[test]
fn write_does_not_scan_unrelated_inodes() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Counted<'a> {
        device: &'a RecordingDevice,
        reads: &'a AtomicUsize,
    }
    impl btree::NodeStore for Counted<'_> {
        fn get(&self, addr: u64) -> std::result::Result<Vec<u8>, btree::Error> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            btree::NodeStore::get(&commit::DeviceStore(self.device), addr)
        }
        fn put(&mut self, _: u64, _: Vec<u8>) -> std::result::Result<(), btree::Error> {
            unreachable!()
        }
        fn alloc(&mut self) -> std::result::Result<u64, btree::Error> {
            unreachable!()
        }
    }
    let device = RecordingDevice::new(test_image::image()).unwrap();
    let sb = recover::recover(&device, false).unwrap();
    let mut files = ops::Files::new(commit::DeviceStore(&device), &sb, 1, true).unwrap();
    for n in 0..256 {
        files
            .create(
                2,
                format!("file{n:03}").as_bytes(),
                0o644,
                Default::default(),
            )
            .unwrap();
    }
    let sb = files
        .fsync(&device, &mut commit::Committer::new(sb))
        .unwrap();
    let reads = AtomicUsize::new(0);
    let mut files = ops::Files::new(
        Counted {
            device: &device,
            reads: &reads,
        },
        &sb,
        1,
        true,
    )
    .unwrap();
    reads.store(0, Ordering::Relaxed);
    assert_eq!(
        files
            .write(&device, 16, 0, &vec![9; 32768], Default::default())
            .unwrap(),
        32768
    );
    // Eight data blocks in one inode need only its search paths, not 256 files.
    assert!(
        reads.load(Ordering::Relaxed) < 128,
        "{} node reads",
        reads.load(Ordering::Relaxed)
    );
    let mut bytes = vec![0; 32768];
    assert_eq!(files.read(&device, 16, 0, &mut bytes).unwrap(), bytes.len());
    assert_eq!(bytes, vec![9; 32768]);
}

#[test]
fn drain_splits_a_run_across_fragmented_free_space() {
    drain_fragmented(false);
}

// A checkpoint's drain stages each run once and places it from that copy
// (rig check 8); fragmented free space splits the staged run into pieces.
#[test]
fn a_staged_checkpoint_run_splits_across_fragmented_free_space() {
    drain_fragmented(true);
}

// A frozen generation drains a small file's last, partial block without
// reading the block it replaces, keeps the inode's size and stamps, and
// writes the block's bytes past EOF as 0 (DEV-318(2)).
#[test]
fn a_drain_of_a_partial_block_keeps_size_and_stamps_and_zeroes_the_tail() {
    use disk::BLOCK_SIZE;
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Counted<'a> {
        device: &'a RecordingDevice,
        reads: AtomicUsize,
    }
    impl block::BlockDevice for Counted<'_> {
        fn read_block(
            &self,
            block: u64,
            bytes: &mut [u8],
        ) -> std::result::Result<(), block::BlockError> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            self.device.read_block(block, bytes)
        }
        fn write_block(
            &self,
            block: u64,
            bytes: &[u8],
        ) -> std::result::Result<(), block::BlockError> {
            self.device.write_block(block, bytes)
        }
        fn block_size(&self) -> usize {
            self.device.block_size()
        }
        fn num_blocks(&self) -> u64 {
            self.device.num_blocks()
        }
        fn flush(&self) -> std::result::Result<(), block::BlockError> {
            self.device.flush()
        }
    }
    let device = RecordingDevice::new(test_image::image()).unwrap();
    let sb = recover::recover(&device, false).unwrap();
    let mut committer = commit::Committer::new(sb.clone());
    let mut files = ops::Files::new(commit::DeviceStore(&device), &sb, 1, true).unwrap();
    let written = disk::Time {
        seconds: 100,
        nanos: 5,
    };
    let ino = files.create(2, b"small", 0o644, written).unwrap();
    files.write(&device, ino, 0, &[7; 128], written).unwrap();
    let sb = files.fsync(&device, &mut committer).unwrap();
    let mut files = ops::Files::new(commit::DeviceStore(&device), &sb, 1, true).unwrap();
    let stored = files.inode(ino).unwrap();
    assert_eq!((stored.size, stored.nblocks), (128, 1));

    // The page holds new bytes below EOF and stale ones past it.
    let mut page = vec![0xee; BLOCK_SIZE];
    page[..128].fill(9);
    let mut pages = dirty::DirtyPages::default();
    pages.write(0, &page, |_, _| unreachable!("whole-page write")).unwrap();
    let counted = Counted {
        device: &device,
        reads: AtomicUsize::new(0),
    };
    pages
        .stage_runs_shared(stored.size, |offset, length, fill| {
            assert_eq!((offset, length), (0, 128));
            files
                .drain_filled(&counted, ino, offset, length, fill, true)
                .map_err(|_| errno::Errno(syscall_errno::EIO))
        })
        .unwrap();
    assert_eq!(counted.reads.load(Ordering::Relaxed), 0);
    let drained = files.inode(ino).unwrap();
    assert_eq!(
        (drained.size, drained.nblocks, drained.mtime, drained.ctime),
        (128, 1, stored.mtime, stored.ctime)
    );
    files.fsync(&device, &mut committer).unwrap();
    drop(files);
    let remounted = recover::recover(&device, false).unwrap();
    let files = ops::Files::new(commit::DeviceStore(&device), &remounted, 1, true).unwrap();
    let mut read = vec![0; 256];
    assert_eq!(files.read(&device, ino, 0, &mut read).unwrap(), 128);
    assert_eq!(read[..128], [9; 128]);
    let extent = files
        .items()
        .unwrap()
        .into_iter()
        .find(|(k, _)| k.object == ino && k.item_type == disk::EXTENT)
        .map(|(_, v)| disk::Extent::decode(&v).unwrap())
        .unwrap();
    let image = device.durable_image();
    let start = extent.phys_start as usize * BLOCK_SIZE;
    assert_eq!(image[start..start + 128], [9; 128]);
    assert!(image[start + 128..start + BLOCK_SIZE].iter().all(|&b| b == 0));
}

fn drain_fragmented(staged: bool) {
    use disk::{Free, Pending, Ref, BLOCK_SIZE};
    use ops::Files;

    struct Image(std::sync::Mutex<Vec<u8>>);
    impl block::BlockDevice for Image {
        fn read_block(
            &self,
            block: u64,
            bytes: &mut [u8],
        ) -> std::result::Result<(), block::BlockError> {
            let start = block as usize * disk::BLOCK_SIZE;
            bytes.copy_from_slice(&self.0.lock().unwrap()[start..start + bytes.len()]);
            Ok(())
        }
        fn write_block(
            &self,
            block: u64,
            bytes: &[u8],
        ) -> std::result::Result<(), block::BlockError> {
            let start = block as usize * disk::BLOCK_SIZE;
            self.0.lock().unwrap()[start..start + bytes.len()].copy_from_slice(bytes);
            Ok(())
        }
        fn block_size(&self) -> usize {
            disk::BLOCK_SIZE
        }
        fn num_blocks(&self) -> u64 {
            16384
        }
        fn flush(&self) -> std::result::Result<(), block::BlockError> {
            Ok(())
        }
    }
    let device = Image(std::sync::Mutex::new(test_image::image()));
    let mut sb = recover::recover(&device, false).unwrap();
    let mut committer = commit::Committer::new(sb.clone());
    let mut files = Files::new(commit::DeviceStore(&device), &sb, 1, true).unwrap();
    let at = disk::Time::default();
    let ballast = files.create(2, b"ballast", 0o600, at).unwrap();
    let ino = files.create(2, b"fragmented", 0o600, at).unwrap();
    let chunk = vec![0x39; 256 * BLOCK_SIZE];
    let mut ballast_end = 0;
    // File allocations use multiples of four blocks, leaving room for
    // four-block metadata nodes even after alternate files are removed. The
    // alternate holes keep the cut above the recovery floor R at this
    // geometry (DEV-251(2)), so the full check's writable-recovery verdict
    // holds.
    for _ in 0..30 {
        files
            .write(&device, ballast, ballast_end, &chunk, at)
            .unwrap();
        ballast_end += chunk.len() as u64;
    }
    for n in 0..900 {
        let name = format!("fill{n:04}");
        let file = files.create(2, name.as_bytes(), 0o600, at).unwrap();
        files
            .write(&device, file, 0, &chunk[..8 * BLOCK_SIZE], at)
            .unwrap();
    }
    sb = files.fsync(&device, &mut committer).unwrap();
    files = Files::new(commit::DeviceStore(&device), &sb, 1, true).unwrap();
    for n in (0..900).step_by(2) {
        files
            .unlink(2, format!("fill{n:04}").as_bytes(), at)
            .unwrap();
    }
    // The deletion commit quarantines its blocks; two further fsyncs promote
    // them under the T-2 reuse rule, without touching the image by hand.
    for _ in 0..3 {
        sb = files.fsync(&device, &mut committer).unwrap();
        files = Files::new(commit::DeviceStore(&device), &sb, 1, true).unwrap();
    }
    // Consume the remaining tail and any coalesced metadata holes with
    // aligned ballast writes, until the fixture has only 4-8-block FREE runs.
    for _ in 0..64 {
        let (_, space) = tree(&device);
        let largest = space
            .iter()
            .filter(|(k, _)| k.item_type == disk::FREE)
            .map(|(_, v)| Free::decode(v).unwrap().length)
            .max()
            .unwrap();
        if largest <= 8 {
            break;
        }
        let blocks = largest.min(256);
        files
            .write(
                &device,
                ballast,
                ballast_end,
                &chunk[..blocks as usize * BLOCK_SIZE],
                at,
            )
            .unwrap();
        ballast_end += blocks * BLOCK_SIZE as u64;
        sb = files.fsync(&device, &mut committer).unwrap();
        files = Files::new(commit::DeviceStore(&device), &sb, 1, true).unwrap();
    }
    drop(files);
    let device = RecordingDevice::new(device.0.into_inner().unwrap()).unwrap();
    let (before, space) = tree(&device);
    let mut files = Files::new(commit::DeviceStore(&device), &before, 1, true).unwrap();
    let free: Vec<_> = space
        .iter()
        .filter(|(k, _)| k.item_type == disk::FREE)
        .map(|(_, v)| Free::decode(v).unwrap().length)
        .collect();
    assert!(
        free.iter().all(|n| (4..=8).contains(n)),
        "FREE runs: {free:?}"
    );
    assert!(free.iter().sum::<u64>() >= 300, "FREE runs: {free:?}");
    let promoted: u64 = space
        .iter()
        .filter(|(k, _)| k.item_type == disk::PENDING)
        .map(|(_, v)| Pending::decode(v).unwrap())
        .filter(|p| p.released_generation <= before.generation - 1)
        .map(|p| p.length)
        .sum();

    let bytes: Vec<_> = (0..256 * BLOCK_SIZE)
        .map(|n| (n ^ (n >> 12)) as u8)
        .collect();
    let mut pages = dirty::DirtyPages::default();
    pages
        .write(0, &bytes, |_, _| unreachable!("whole-page write"))
        .unwrap();
    let refused = |e: ops::Error| {
        assert_eq!(e, ops::Error::ENOSPC);
        errno::Errno(syscall_errno::ENOSPC)
    };
    let synced = if staged {
        // A frozen generation's drain stages each run in place.
        pages.stage_runs_shared(bytes.len() as u64, |off, length, fill| {
            files
                .write_checkpoint_filled(&device, ino, off, length, fill, at, true)
                .map(|_| ())
                .map_err(refused)
        })
    } else {
        // The mount's fsync drains DirtyPages through Files::write before commit.
        pages.write_runs(bytes.len() as u64, |off, run| {
            files.write(&device, ino, off, run, at).map(|_| ()).map_err(refused)
        })
    };
    assert_eq!(synced, Ok(()), "fsync drain must fit fragmented FREE space");
    let after = files.fsync(&device, &mut committer).unwrap();
    let extents: Vec<_> = files
        .items()
        .unwrap()
        .into_iter()
        .filter(|(k, _)| k.object == ino && k.item_type == disk::EXTENT)
        .collect();
    assert!(extents.len() >= 2);
    assert_eq!(files.inode(ino).unwrap().nblocks, 256);
    let mut read = vec![0; bytes.len()];
    assert_eq!(files.read(&device, ino, 0, &mut read).unwrap(), bytes.len());
    assert_eq!(read, bytes);
    let (_, space) = tree(&device);
    let nodes: u64 = space
        .iter()
        .filter(|(k, _)| k.item_type == disk::REF)
        .filter(|(_, v)| {
            let r = Ref::decode(v).unwrap();
            r.kind != 3 && r.alloc_generation == after.generation
        })
        .map(|(k, _)| k.offset)
        .sum();
    assert!(nodes >= 8);
    assert_eq!(
        before.free_blocks + promoted - after.free_blocks,
        256 + nodes
    );
    drop(files);
    let remounted = recover::recover(&device, false).unwrap();
    let files = Files::new(commit::DeviceStore(&device), &remounted, 1, true).unwrap();
    read.fill(0);
    assert_eq!(files.read(&device, ino, 0, &mut read).unwrap(), bytes.len());
    assert_eq!(read, bytes);
    test_image::check(
        &device.durable_image(),
        if staged { "fragmented-staged-runs" } else { "fragmented-data-runs" },
    );
}
