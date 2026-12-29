//! Read subset shared by any read-only FileSystem implementation.
use crate::fs::attrs::Kuid;
use crate::{
    attrs::InodeAttrs,
    block::{
        cache::{BufferCache, Wait},
        BlockDevice, BlockError,
    },
    breenfs::{
        commit::{Committer, DeviceStore},
        format::{self, Inode, Superblock, Time, BLOCK_SIZE, NODE_SIZE},
        ops::Files,
        vfs::BreenFs,
    },
    errno::Errno,
    syscall_errno::*,
    vfs::*,
};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, OnceLock},
};

pub(crate) struct NoWait;
impl Wait for NoWait {
    fn generation(&self) -> u64 {
        0
    }
    fn wait(&self, _: u64) {
        panic!("sequential conformance reads must not wait")
    }
    fn wake_all(&self) {}
}
pub(crate) struct Disk {
    pub(crate) bytes: Mutex<Vec<u8>>,
    pub(crate) writable: bool,
}
impl BlockDevice for Disk {
    fn read_block(&self, block: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        assert_eq!(buf.len(), BLOCK_SIZE);
        let bytes = self.bytes.lock().unwrap();
        let start = usize::try_from(block)
            .ok()
            .and_then(|b| b.checked_mul(BLOCK_SIZE))
            .ok_or(BlockError::OutOfBounds)?;
        buf.copy_from_slice(
            bytes
                .get(start..start + BLOCK_SIZE)
                .ok_or(BlockError::OutOfBounds)?,
        );
        Ok(())
    }
    fn write_block(&self, block: u64, buf: &[u8]) -> Result<(), BlockError> {
        assert!(self.writable, "read-only mount wrote to disk");
        assert_eq!(buf.len(), BLOCK_SIZE);
        let mut bytes = self.bytes.lock().unwrap();
        let start = block as usize * BLOCK_SIZE;
        bytes
            .get_mut(start..start + BLOCK_SIZE)
            .ok_or(BlockError::OutOfBounds)?
            .copy_from_slice(buf);
        Ok(())
    }
    fn block_size(&self) -> usize {
        BLOCK_SIZE
    }
    fn num_blocks(&self) -> u64 {
        (self.bytes.lock().unwrap().len() / BLOCK_SIZE) as u64
    }
    fn flush(&self) -> Result<(), BlockError> {
        assert!(self.writable, "read-only mount flushed disk");
        Ok(())
    }
}
struct Tree {
    image: Vec<u8>,
    attrs: BTreeMap<u64, Inode>,
    dirs: BTreeMap<u64, BTreeMap<Vec<u8>, u64>>,
    sparse: u64,
    symlink: u64,
    big: u64,
    nested: u64,
    deep: u64,
    leaf: u64,
    sb: Superblock,
}
// The full-size fixture's 5000-entry directory takes minutes to build and walk,
// so the default run uses SAMPLE_NAMES entries, enough that the directory's
// entries span several leaves; the opt-in breenfs battery runs the full form.
const FULL_NAMES: usize = 5000;
const SAMPLE_NAMES: usize = 600;
fn tree(entries: usize) -> &'static Tree {
    static FULL_TREE: OnceLock<Tree> = OnceLock::new();
    static SAMPLE_TREE: OnceLock<Tree> = OnceLock::new();
    let cell = if entries == FULL_NAMES {
        &FULL_TREE
    } else {
        assert_eq!(entries, SAMPLE_NAMES);
        &SAMPLE_TREE
    };
    cell.get_or_init(|| {
        let disk = Disk {
            bytes: Mutex::new(vec![0; 64 * 1024 * 1024]),
            writable: true,
        };
        let at = Time {
            seconds: 1_700_000_000,
            nanos: 123_456_789,
        };
        let sb = Superblock {
            fs_uuid: [0x42; 16],
            generation: 1,
            slot: 1,
            total_blocks: 16384,
            global_reserve: 4096,
            next_root_id: 2,
            dirhash_key: [0x19; 16],
            mkfs_time: at,
            commit_time: at,
            ..Superblock::default()
        };
        let mut files = Files::format(DeviceStore(&disk), &sb).unwrap();
        let sparse = files.create(2, b"sparse", 0o6751, at).unwrap();
        files.write(&disk, sparse, 0, b"head", at).unwrap();
        files.write(&disk, sparse, 8195, b"tail", at).unwrap();
        files.link(sparse, 2, b"alias", at).unwrap();
        files
            .setattr(
                sparse,
                &crate::breenfs::ops::SetAttr {
                    uid: Some(70000),
                    gid: Some(80000),
                    atime: Some(Time {
                        seconds: -7,
                        nanos: 999_999_999,
                    }),
                    mtime: Some(Time {
                        seconds: 42,
                        nanos: 987_654_321,
                    }),
                    ..Default::default()
                },
                at,
            )
            .unwrap();
        let symlink = files
            .symlink(2, b"symlink", b"nested/deep/leaf", at)
            .unwrap();
        let nested = files.mkdir(2, b"nested", 0o2750, at).unwrap();
        let deep = files.mkdir(nested, b"deep", 0o711, at).unwrap();
        let leaf = files.create(deep, b"leaf", 0o640, at).unwrap();
        files.write(&disk, leaf, 0, b"nested data", at).unwrap();
        let big = files.mkdir(2, b"big", 0o755, at).unwrap();
        let mut names = BTreeMap::new();
        let mut ids = vec![2, sparse, symlink, nested, deep, leaf, big];
        for n in 0..entries {
            let name = format!("name-{n:04}").into_bytes();
            let ino = files.create(big, &name, 0o600, at).unwrap();
            ids.push(ino);
            names.insert(name, ino);
        }
        let attrs = ids
            .into_iter()
            .map(|ino| (ino, files.inode(ino).unwrap()))
            .collect();
        let dirs = BTreeMap::from([
            (
                2,
                BTreeMap::from([
                    (b"sparse".to_vec(), sparse),
                    (b"alias".to_vec(), sparse),
                    (b"symlink".to_vec(), symlink),
                    (b"nested".to_vec(), nested),
                    (b"big".to_vec(), big),
                ]),
            ),
            (nested, BTreeMap::from([(b"deep".to_vec(), deep)])),
            (deep, BTreeMap::from([(b"leaf".to_vec(), leaf)])),
            (big, names),
        ]);
        let sb = files.fsync(&disk, &mut Committer::format(sb)).unwrap();
        drop(files);
        Tree {
            image: disk.bytes.into_inner().unwrap(),
            attrs,
            dirs,
            sparse,
            symlink,
            big,
            nested,
            deep,
            leaf,
            sb,
        }
    })
}
fn stamp(t: Time) -> Timestamp {
    Timestamp {
        sec: t.seconds,
        nsec: t.nanos,
    }
}
fn kind(mode: u32) -> NodeKind {
    match mode & 0o170000 {
        0o100000 => NodeKind::Regular,
        0o040000 => NodeKind::Directory,
        0o120000 => NodeKind::Symlink,
        _ => panic!("unexpected fixture type"),
    }
}
fn attributes_equal(fs: &dyn FileSystem, tree: &Tree) {
    for (&ino, i) in &tree.attrs {
        assert_eq!(
            fs.getattr(ino).unwrap(),
            NodeAttrs {
                ino,
                kind: kind(i.mode),
                attrs: InodeAttrs::new(i.mode, i.uid, i.gid),
                nlink: u64::from(i.nlink),
                size: i.size,
                blocks: i.nblocks * 8,
                rdev: i.rdev,
                times: NodeTimes {
                    atime: stamp(i.atime),
                    mtime: stamp(i.mtime),
                    ctime: stamp(i.ctime),
                    btime: Some(stamp(i.btime))
                },
                flags: i.flags,
            }
        );
    }
    let sparse = fs.getattr(tree.sparse).unwrap();
    assert_eq!((sparse.nlink, sparse.size, sparse.blocks), (2, 8199, 16));
    assert_eq!(fs.parent(2), Ok(2));
    assert_eq!(fs.parent(tree.nested), Ok(2));
    assert_eq!(fs.parent(tree.deep), Ok(tree.nested));
    assert_eq!(fs.parent(tree.sparse), Err(Errno(ENOTDIR)));
    assert_eq!(fs.lookup(2, b"missing"), Err(Errno(ENOENT)));
    assert_eq!(fs.lookup(tree.sparse, b"child"), Err(Errno(ENOTDIR)));
    let root = fs.open(2).unwrap();
    for (name, ino) in &tree.dirs[&2] {
        assert_eq!(fs.lookup(2, name), Ok(*ino));
        let node = fs.lookup_open(&root, name).unwrap();
        assert_eq!(
            (
                node.ino,
                node.mount,
                node.size.load(std::sync::atomic::Ordering::Acquire)
            ),
            (*ino, root.mount, tree.attrs[ino].size)
        );
    }
    assert_eq!(fs.readlink(tree.symlink).unwrap(), b"nested/deep/leaf");
    assert_eq!(fs.readlink(tree.sparse), Err(Errno(EINVAL)));
}
fn reads_equal(fs: &dyn FileSystem, tree: &Tree) {
    let file = fs.open(tree.sparse).unwrap();
    let mut expected = vec![0; 3 * BLOCK_SIZE];
    expected[..4].copy_from_slice(b"head");
    expected[8195..8199].copy_from_slice(b"tail");
    let mut bytes = vec![0xa5; expected.len()];
    assert_eq!(fs.read(&file, 0, &mut bytes), Ok(8199));
    assert_eq!(bytes[..8199], expected[..8199], "the holes must read as zero");
    // Past the count the buffer is the caller's (E3-7 removed the read's prefill).
    assert!(bytes[8199..].iter().all(|&b| b == 0xa5), "the read wrote past its count");
    for off in [4096, 8192, 8198, 8199, 12288, u64::MAX] {
        bytes.fill(0xa5);
        let n = fs.read(&file, off, &mut bytes).unwrap();
        assert_eq!(
            n,
            8199u64.saturating_sub(off).min(bytes.len() as u64) as usize
        );
        // Past the count the buffer keeps the caller's bytes.
        let mut want = vec![0xa5; bytes.len()];
        if off < 8199 {
            want[..n].copy_from_slice(&expected[off as usize..off as usize + n]);
        }
        assert_eq!(bytes, want, "offset {off}");
    }
    let leaf = fs.open(tree.leaf).unwrap();
    let mut data = [0xa5; 11];
    assert_eq!(fs.read(&leaf, 0, &mut data), Ok(11));
    assert_eq!(&data, b"nested data");
}
fn directory_equal(
    fs: &dyn FileSystem,
    dir: u64,
    expected: &BTreeMap<Vec<u8>, u64>,
    attrs: &BTreeMap<u64, Inode>,
    batch: usize,
) {
    let mut cookie = 0;
    let mut seen = BTreeMap::new();
    let mut saved = Vec::new();
    for _ in 0..=expected.len() {
        let before = cookie;
        let mut accepted = Vec::new();
        cookie = fs
            .readdir(dir, cookie, &mut |ent, next| {
                if accepted.len() == batch {
                    return Ok(false);
                }
                assert!(next > before);
                assert_eq!(ent.kind, kind(attrs[&ent.ino].mode));
                accepted.push((ent, next));
                Ok(true)
            })
            .unwrap();
        if accepted.is_empty() {
            assert_eq!(cookie, before);
            break;
        }
        assert_eq!(cookie, accepted.last().unwrap().1);
        for (ent, next) in accepted {
            assert_eq!(expected.get(&ent.name), Some(&ent.ino));
            assert!(
                seen.insert(ent.name.clone(), ent.ino).is_none(),
                "duplicate entry"
            );
            saved.push((ent, next));
        }
    }
    assert_eq!(&seen, expected);
    assert_eq!(
        fs.readdir(dir, cookie, &mut |_, _| panic!("entry after EOF")),
        Ok(cookie)
    );
    // Seek to earlier returned cookies and replay the following entry.
    for index in [0, saved.len() / 2, saved.len().saturating_sub(2)] {
        if index + 1 >= saved.len() {
            continue;
        }
        let mut replay = None;
        let end = fs
            .readdir(dir, saved[index].1, &mut |ent, next| {
                if replay.is_some() {
                    return Ok(false);
                }
                replay = Some((ent, next));
                Ok(true)
            })
            .unwrap();
        assert_eq!(replay.as_ref(), Some(&saved[index + 1]));
        assert_eq!(end, saved[index + 1].1);
    }
}
fn refusals(fs: &dyn FileSystem, tree: &Tree) {
    let node = fs.open(tree.sparse).unwrap();
    let ro = Errno(EROFS);
    assert_eq!(
        fs.write(
            &node,
            WriteReq {
                at: WriteAt::Offset(0),
                limit: u64::MAX,
                clear_setid: true
            },
            b"changed"
        ),
        Err(WriteError::Filesystem(ro))
    );
    assert_eq!(
        fs.create(
            2,
            b"new",
            NewNode::Regular {
                attrs: InodeAttrs::new(0o600, 0, 0)
            }
        ),
        Err(ro)
    );
    assert_eq!(
        fs.remove(
            2,
            b"alias",
            Remove {
                directory: false,
                expected: tree.sparse,
                owner: Kuid::stored(70000),
                parent: fs.getattr(2).unwrap().attrs
            }
        ),
        Err(ro)
    );
    assert_eq!(
        fs.rename(
            2,
            b"alias",
            2,
            b"renamed",
            RenameMode::Replace,
            &|_, _, _, _| panic!("mutation policy called")
        ),
        Err(ro)
    );
    assert_eq!(
        fs.setattr(
            tree.sparse,
            SetAttr {
                mode: Some(0o777),
                ..Default::default()
            }
        ),
        Err(ro)
    );
    assert_eq!(
        fs.resize(&node, 0, false, &|_| panic!("resize policy called")),
        Err(ro)
    );
    assert_eq!(
        fs.link(tree.sparse, 2, b"link", &|_, _| panic!(
            "link policy called"
        )),
        Err(ro)
    );
    assert_eq!(
        fs.create_open(
            2,
            b"new",
            NodeKind::Regular,
            &|_| panic!("create policy called"),
            &mut |_| panic!("prepare called")
        ),
        Err(ro)
    );
    assert_eq!(
        fs.xattr(
            tree.sparse,
            Xattr::Set {
                name: b"user.test",
                value: b"x",
                mode: XattrSet::Upsert
            }
        ),
        Err(ro)
    );
    assert_eq!(
        fs.xattr(tree.sparse, Xattr::Remove { name: b"user.test" }),
        Err(ro)
    );
    assert_eq!(fs.clear_mapping_privilege(&node), Err(ro));
    assert_eq!(fs.sync(), Ok(()));
    assert_eq!(fs.fsync(&node, false), Ok(()));
}
/// Leaves of the file system tree holding an item of `object` and `item_type`.
fn leaves_holding(tree: &Tree, object: u64, item_type: u8) -> usize {
    let bytes = &tree.image;
    (20..tree.sb.total_blocks as usize - 7)
        .filter(|&block| {
            let node = &bytes[block * BLOCK_SIZE..block * BLOCK_SIZE + NODE_SIZE];
            let Ok(h) = format::NodeHeader::decode(node) else {
                return false;
            };
            h.tree == 1
                && h.level == 0
                && (0..h.nitems as usize).any(|i| {
                    let at = 48 + i * 21;
                    let key = format::LeafItemHeader::decode(&node[at..at + 21])
                        .unwrap()
                        .key;
                    key.object == object && key.item_type == item_type
                })
        })
        .count()
}
#[test]
fn breenfs_read_subset_sample_conformance() {
    let tree = tree(SAMPLE_NAMES);
    // Batched readdir and cookie seeks still cross leaves of the big directory.
    let leaves = leaves_holding(tree, tree.big, format::DIR_ENTRY);
    assert!(leaves >= 2, "{SAMPLE_NAMES} entries fit in {leaves} leaf");
    read_subset(SAMPLE_NAMES);
}
#[test]
#[ignore = "5000-entry directory (minutes): run by the breenfs battery, or with --ignored when fs/breenfs readdir, lookup or node reads change"]
fn breenfs_read_subset_conformance() {
    read_subset(FULL_NAMES);
}
fn read_subset(names: usize) {
    let tree = tree(names);
    assert_eq!(tree.dirs[&tree.big].len(), names);
    let disk = Arc::new(Disk {
        bytes: Mutex::new(tree.image.clone()),
        writable: false,
    });
    let adapter = BreenFs::mount(disk, Arc::new(BufferCache::new(NoWait)), 17, 1).unwrap();
    let fs: &dyn FileSystem = adapter.as_ref();
    assert_eq!(fs.kind(), Ok("breenfs"));
    assert_eq!(fs.root(), Ok(2));
    assert_eq!(fs.read_only(), Ok(true));
    assert_eq!(fs.max_file_size(), Ok((1 << 63) - 4096));
    let stat = fs.statfs().unwrap();
    assert_ne!(stat.magic, 0);
    assert_eq!(
        (
            stat.block_size,
            stat.blocks,
            stat.free_blocks,
            stat.available_blocks,
            stat.max_name_len
        ),
        (
            4096,
            tree.sb.total_blocks,
            tree.sb.free_blocks,
            // One ROOT: D10-1R's allowance, at most main's b - G (DEV-225(4e)).
            crate::single_root_bavail::single_root_available(tree.image.clone(), 0),
            255
        )
    );
    assert!(stat.flags.read_only);
    attributes_equal(fs, tree);
    reads_equal(fs, tree);
    for (&dir, names) in &tree.dirs {
        for batch in [1, 7] {
            directory_equal(fs, dir, names, &tree.attrs, batch);
        }
    }
    assert_eq!(fs.readdir(tree.big, 0, &mut |_, _| Ok(false)), Ok(0));
    assert_eq!(
        fs.readdir(tree.big, 0, &mut |_, _| Err(Errno(ENOMEM))),
        Err(Errno(ENOMEM))
    );
    refusals(fs, tree);
    attributes_equal(fs, tree);
    reads_equal(fs, tree);
}
#[test]
fn corrupt_descendant_sample_returns_eio() {
    corrupt_descendant(SAMPLE_NAMES);
}
#[test]
#[ignore = "5000-entry directory (minutes): run by the breenfs battery, or with --ignored when fs/breenfs node reads or checksums change"]
fn corrupt_descendant_returns_eio() {
    corrupt_descendant(FULL_NAMES);
}
fn corrupt_descendant(names: usize) {
    let tree = tree(names);
    let mut bytes = tree.image.clone();
    let leaf = (20..tree.sb.total_blocks as usize - 7)
        .find(|&block| {
            let node = &bytes[block * BLOCK_SIZE..block * BLOCK_SIZE + NODE_SIZE];
            let Ok(h) = format::NodeHeader::decode(node) else {
                return false;
            };
            h.tree == 1
                && h.level == 0
                && (0..h.nitems as usize).any(|i| {
                    let at = 48 + i * 21;
                    let item = format::LeafItemHeader::decode(&node[at..at + 21]).unwrap();
                    item.key == crate::breenfs::ops::key(tree.sparse, format::INODE, 0)
                })
        })
        .expect("fixture must have a descendant leaf containing the sparse inode");
    bytes[leaf * BLOCK_SIZE + NODE_SIZE - 1] ^= 1;
    let disk = Arc::new(Disk {
        bytes: Mutex::new(bytes),
        writable: false,
    });
    let adapter = BreenFs::mount(disk, Arc::new(BufferCache::new(NoWait)), 18, 1).unwrap();
    let fs: &dyn FileSystem = adapter.as_ref();
    assert_eq!(fs.getattr(tree.sparse), Err(Errno(EIO)));
    assert_eq!(fs.open(tree.sparse).unwrap_err(), Errno(EIO));
}

// Small fixture for the production omissions found by the first read boot.
fn small_read_mount() -> (Arc<BreenFs<NoWait>>, Arc<BufferCache<NoWait>>, u64, u64) {
    let disk = Arc::new(Disk {
        bytes: Mutex::new(vec![0; 64 * 1024 * 1024]),
        writable: true,
    });
    let sb = Superblock {
        fs_uuid: [0x51; 16],
        generation: 1,
        slot: 1,
        total_blocks: 16384,
        global_reserve: 4096,
        next_root_id: 2,
        ..Superblock::default()
    };
    let at = Time {
        seconds: 1,
        nanos: 0,
    };
    let mut files = Files::format(DeviceStore(disk.as_ref()), &sb).unwrap();
    let tail = files.create(2, b"tail", 0o644, at).unwrap();
    files.write(disk.as_ref(), tail, 8192, b"tail", at).unwrap();
    let empty = files.create(2, b"empty", 0o644, at).unwrap();
    files
        .fsync(disk.as_ref(), &mut Committer::format(sb))
        .unwrap();
    drop(files);
    let cache = Arc::new(BufferCache::new(NoWait));
    let fs = BreenFs::mount(disk, cache.clone(), 91, 1).unwrap();
    (fs, cache, tail, empty)
}

#[test]
fn readonly_mapping_reads_holes_and_zero_fills_the_partial_tail() {
    let (fs, _, ino, _) = small_read_mount();
    let node = fs.open(ino).unwrap();
    use crate::memory::file_map::{bind_populated, populate};

    let Ok(transfer) = populate(&node, 0, 3) else {
        panic!("read-only mmap population failed");
    };
    let binding = bind_populated(node.clone(), &*transfer, 3 * 4096);
    assert!((4096..8192).all(|i| binding.load(i) == Ok(0)));
    let tail: Vec<_> = (8192..8196).map(|i| binding.load(i).unwrap()).collect();
    assert_eq!(tail, b"tail");
    assert!((8196..3 * 4096).all(|i| binding.load(i) == Ok(0)));
    drop(binding);
    drop(node);
    drop(fs);
    assert_eq!(transfer.size(), 8196);
    assert_eq!(transfer.read(4096, 4096).unwrap(), vec![0; 4096]);
    assert_eq!(transfer.read(8192, 4096).unwrap(), b"tail");
    assert!(!transfer.needs_flush());
    assert_eq!(transfer.sync(0, u64::MAX), Ok(()));
    let mut published = 0;
    transfer
        .publish(&mut |append_only| {
            assert!(!append_only);
            published += 1;
            Ok(())
        })
        .unwrap();
    assert_eq!(published, 1);
}

#[test]
fn repeated_inode_reads_reuse_immutable_metadata_and_empty_reads_stop_at_eof() {
    let (fs, cache, _, empty) = small_read_mount();
    let expected = fs.getattr(empty).unwrap();
    let node = fs.open(empty).unwrap();
    let before = cache.counters();
    for _ in 0..16 {
        assert_eq!(fs.getattr(empty), Ok(expected));
        let mut byte = [0xa5];
        assert_eq!(fs.read(&node, 0, &mut byte), Ok(0));
        assert_eq!(byte, [0xa5], "an empty read wrote the buffer");
    }
    assert_eq!(
        cache.counters().hits,
        before.hits,
        "repeated stat/empty reads must not decode the B-tree again"
    );
    assert_eq!(cache.counters().misses, before.misses);
}

// 512-byte sectors over a Disk image; counts device calls, not sectors.
struct SectorDisk {
    bytes: Vec<u8>,
    requests: std::sync::atomic::AtomicU64,
}
impl SectorDisk {
    fn copy(&self, sector: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        let start = usize::try_from(sector)
            .ok()
            .and_then(|s| s.checked_mul(512))
            .ok_or(BlockError::OutOfBounds)?;
        let end = start.checked_add(buf.len()).ok_or(BlockError::OutOfBounds)?;
        buf.copy_from_slice(self.bytes.get(start..end).ok_or(BlockError::OutOfBounds)?);
        Ok(())
    }
    fn requests(&self) -> u64 {
        self.requests.load(std::sync::atomic::Ordering::Relaxed)
    }
}
impl BlockDevice for SectorDisk {
    fn read_block(&self, sector: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        assert_eq!(buf.len(), 512);
        self.requests
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.copy(sector, buf)
    }
    fn read_blocks(&self, start: u64, count: usize, buf: &mut [u8]) -> Result<(), BlockError> {
        self.requests
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let len = count.checked_mul(512).ok_or(BlockError::IoError)?;
        self.copy(start, buf.get_mut(..len).ok_or(BlockError::IoError)?)
    }
    fn write_block(&self, _: u64, _: &[u8]) -> Result<(), BlockError> {
        panic!("read-only mount wrote to disk")
    }
    fn block_size(&self) -> usize {
        512
    }
    fn num_blocks(&self) -> u64 {
        (self.bytes.len() / 512) as u64
    }
    fn flush(&self) -> Result<(), BlockError> {
        panic!("read-only mount flushed disk")
    }
}

// E24 ledger 372, #3040: on a 512-byte device a file-data block miss through
// the mount is one 4 KiB device request, not one per sector. Node misses are
// counted in breenfs-host-tests/tests/node_cache.rs.
#[test]
fn data_block_miss_on_sector_device_is_one_request() {
    let image = Disk {
        bytes: Mutex::new(vec![0; 64 * 1024 * 1024]),
        writable: true,
    };
    let sb = Superblock {
        fs_uuid: [0x52; 16],
        generation: 1,
        slot: 1,
        total_blocks: 16384,
        global_reserve: 4096,
        next_root_id: 2,
        ..Superblock::default()
    };
    let at = Time {
        seconds: 1,
        nanos: 0,
    };
    let mut files = Files::format(DeviceStore(&image), &sb).unwrap();
    let ino = files.create(2, b"two", 0o644, at).unwrap();
    let mut data = vec![0x11; BLOCK_SIZE];
    data.extend(vec![0x22; BLOCK_SIZE]);
    files.write(&image, ino, 0, &data, at).unwrap();
    files.fsync(&image, &mut Committer::format(sb)).unwrap();
    drop(files);
    let disk = Arc::new(SectorDisk {
        bytes: image.bytes.into_inner().unwrap(),
        requests: Default::default(),
    });
    let cache = Arc::new(BufferCache::new(NoWait));
    let fs = BreenFs::mount(disk.clone(), cache.clone(), 92, 1).unwrap();
    let node = fs.open(ino).unwrap();
    let mut block = vec![0; BLOCK_SIZE];
    assert_eq!(fs.read(&node, 0, &mut block), Ok(BLOCK_SIZE));
    assert!(block.iter().all(|&b| b == 0x11));

    // The second block's extent and inode are decoded already: only its data
    // misses, as one 4 KiB request.
    let (requests, misses) = (disk.requests(), cache.counters().misses.count);
    assert_eq!(fs.read(&node, BLOCK_SIZE as u64, &mut block), Ok(BLOCK_SIZE));
    assert!(block.iter().all(|&b| b == 0x22));
    // File data bypasses the block cache (docs/plans/e3-page-cache.md 14).
    assert_eq!(cache.counters().misses.count - misses, 0, "file data went through the block cache");
    assert_eq!(disk.requests() - requests, 1, "data block miss");
}
