//! Snapshot durability and bounded worker reclamation through the kernel adapter.
use crate::{
    attrs::InodeAttrs, block::cache::BufferCache,
    breenfs::{abi::*, commit::{Committer, DeviceStore}, commit_policy::COMMIT_INTERVAL_NS,
        format::{self, Superblock, Time}, ops::Files, recover, vfs::{BreenFs, measurement}},
    errno::Errno, read_conformance::{Disk, NoWait}, syscall_errno::*,
    trait_adapter::{Device, TraitAdapter}, vfs::*,
};
use breenfs_host_tests::recording::RecordingDevice;
use std::sync::{Arc, Mutex};

fn mount(device: Arc<Device>) -> Arc<BreenFs<NoWait>> {
    BreenFs::mount_writable(device, Arc::new(BufferCache::new(NoWait)), 149, 1).unwrap()
}
fn named(device: Arc<Device>, name: &[u8], writable: bool) -> Result<Arc<BreenFs<NoWait>>, Errno> {
    let data = [b"root=".as_slice(), name].concat();
    BreenFs::mount_named(device, Arc::new(BufferCache::new(NoWait)), 150, Some(&data), writable)
}
fn request(name: &[u8], flags: u32) -> SnapshotRequest {
    let mut req = SnapshotRequest { flags, name_len: name.len() as u32, name: [0; 256] };
    req.name[..name.len()].copy_from_slice(name);
    req
}
fn control(fs: &dyn FileSystem, node: &VNode, op: u64, name: &[u8], flags: u32) -> Result<u64, Errno> {
    fs.ioctl(node, op, &request(name, flags) as *const _ as u64)
}
fn status(fs: &dyn FileSystem, node: &VNode) -> SnapshotStatus {
    let mut status = SnapshotStatus::default();
    assert_eq!(fs.ioctl(node, SNAPSHOT_STATUS, &mut status as *mut _ as u64), Ok(0));
    status
}
fn cold(recorder: &RecordingDevice) -> Arc<Device> {
    Arc::new(Device(Arc::new(RecordingDevice::new(recorder.durable_image()).unwrap())))
}

/// A crash cut: what a crash leaves of a durable image. Reads see the image,
/// which is shared, not copied; a remount's writes stay in this device. The
/// orphan checks read and remount a cut after each worker pass, and a copy
/// per pass of the 8 GiB fixture cost minutes.
struct CrashCut {
    image: Arc<Vec<u8>>,
    written: Mutex<std::collections::BTreeMap<u64, Vec<u8>>>,
}
impl CrashCut {
    fn new(image: impl Into<Arc<Vec<u8>>>) -> Arc<Self> {
        Arc::new(Self { image: image.into(), written: Mutex::new(Default::default()) })
    }
}
/// The cut a crash now leaves of `recorder`. Drop it before the next pass:
/// a flush copies a durable image that a cut still holds.
fn crash_cut(recorder: &RecordingDevice) -> Arc<CrashCut> {
    CrashCut::new(recorder.durable_shared())
}
impl crate::block::BlockDevice for CrashCut {
    fn read_block(&self, block: u64, buf: &mut [u8]) -> Result<(), crate::block::BlockError> {
        assert_eq!(buf.len(), format::BLOCK_SIZE);
        if let Some(bytes) = self.written.lock().unwrap().get(&block) {
            buf.copy_from_slice(bytes);
            return Ok(());
        }
        let start = usize::try_from(block).ok().and_then(|b| b.checked_mul(format::BLOCK_SIZE))
            .ok_or(crate::block::BlockError::OutOfBounds)?;
        buf.copy_from_slice(self.image.get(start..start + format::BLOCK_SIZE)
            .ok_or(crate::block::BlockError::OutOfBounds)?);
        Ok(())
    }
    fn write_block(&self, block: u64, buf: &[u8]) -> Result<(), crate::block::BlockError> {
        assert_eq!(buf.len(), format::BLOCK_SIZE);
        if block >= self.num_blocks() {
            return Err(crate::block::BlockError::OutOfBounds);
        }
        self.written.lock().unwrap().insert(block, buf.to_vec());
        Ok(())
    }
    fn block_size(&self) -> usize {
        format::BLOCK_SIZE
    }
    fn num_blocks(&self) -> u64 {
        (self.image.len() / format::BLOCK_SIZE) as u64
    }
    fn flush(&self) -> Result<(), crate::block::BlockError> {
        Ok(())
    }
}
fn write(fs: &dyn FileSystem, node: &VNode, bytes: &[u8]) {
    fs.write(node, WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: false }, bytes).unwrap();
}

/// What statfs does not offer of the room on `image` for data (design 2.8).
fn beside(image: Vec<u8>) -> u64 {
    crate::single_root_bavail::small_change(image.clone()) + crate::single_root_bavail::pending(image).1
}

#[test]
fn suite_geometry_keeps_main_exact_admission_for_snapshot_and_clone() {
    for (name, flags, contents) in [
        (b"frozen".as_slice(), SNAPSHOT_READ_ONLY, b"original snapshot bytes\n".as_slice()),
        (b"clone".as_slice(), 0, b"live bytes before clone\n".as_slice()),
    ] {
        let recorder = Arc::new(RecordingDevice::new(crate::model::image()).unwrap());
        let fs = mount(Arc::new(Device(recorder.clone())));
        let dir = fs.open(2).unwrap();
        let file = fs.create(2, b"data", NewNode::Regular {
            attrs: InodeAttrs::new(0o644, 0, 0),
        }).unwrap();
        write(fs.as_ref(), &fs.open(file).unwrap(), contents);
        control(fs.as_ref(), &dir, SNAPSHOT_CREATE, name, flags).unwrap();

        let stats = fs.statfs().unwrap();
        assert_eq!((stats.blocks, stats.block_size), (16_384, 4_096));
        assert_eq!(stats.available_blocks, stats.free_blocks - 4096 - beside(recorder.durable_image()));
        // With a second ROOT installed, foreground writes retain the same
        // exact block admission after a cold writable mount too.
        let written = Arc::new(RecordingDevice::new(recorder.durable_image()).unwrap());
        let writable = mount(Arc::new(Device(written.clone())));
        write(writable.as_ref(), &writable.open(file).unwrap(), b"later");
        writable.sync().unwrap();
        let stats = writable.statfs().unwrap();
        assert_eq!(stats.available_blocks, stats.free_blocks - 4096 - beside(written.durable_image()));
        writable.shutdown("suite-geometry", u64::MAX).unwrap();
        let selected = named(cold(&recorder), name, flags == 0).unwrap();
        let mut bytes = vec![0; contents.len()];
        let file = selected.open(file).unwrap();
        assert_eq!(selected.read(&file, 0, &mut bytes).unwrap(), contents.len());
        assert_eq!(&bytes, contents);
        assert_eq!(status(selected.as_ref(), &selected.open(2).unwrap()).flags, flags);
        selected.shutdown("suite-geometry", u64::MAX).unwrap();
        fs.shutdown("suite-geometry", u64::MAX).unwrap();
    }
}

// A pinned last-link unlink at U = R (7 units at one-leaf geometry,
// DEV-251(2)) would leave less than R and returns ENOSPC intact.
#[test]
fn single_root_unlink_cannot_spend_the_recovery_runway() {
    let path = std::env::temp_dir().join(format!("breenfs-unlink-edge-{}.img", std::process::id()));
    let fixture = concat!(env!("CARGO_MANIFEST_DIR"),
        "/../breenfs-host-tests/tests/fixtures/recovery_space.py");
    let output = std::process::Command::new("python3")
        .arg(fixture).arg(&path).arg("unlink-edge-7").output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let image = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    let recorder = Arc::new(RecordingDevice::new(image).unwrap());
    let fs = mount(Arc::new(Device(recorder.clone())));
    let stats = fs.statfs().unwrap();
    assert_eq!(stats.available_blocks, 0);
    let ino = fs.lookup(2, b"next").unwrap();
    let pin = fs.open(ino).unwrap();
    assert_eq!(fs.unlink_file(2, b"next", &|_, _| Ok(())), Some(Err(Errno(ENOSPC))));
    assert_eq!(fs.lookup(2, b"next").unwrap(), pin.ino);
    assert_eq!(fs.getattr(pin.ino).unwrap().nlink, 1);
    fs.shutdown("unlink-edge", u64::MAX).unwrap();
}

fn recovery_space_image(kind: &str) -> Vec<u8> {
    // Checks running at once may build the same kind: each build has its own file.
    static BUILT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let nth = BUILT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("breenfs-{kind}-{}-{nth}.img", std::process::id()));
    let fixture = concat!(env!("CARGO_MANIFEST_DIR"),
        "/../breenfs-host-tests/tests/fixtures/recovery_space.py");
    let output = std::process::Command::new("python3")
        .arg(fixture).arg(&path).arg(kind).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let image = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    image
}

/// `image` after one commit of the offline writer, which knows no room kept
/// back, for files on a volume that has no room for new data.
fn offline<const N: usize>(image: Vec<u8>, edit: impl FnOnce(&mut Files<DeviceStore<'_>>, &Device) -> [u64; N])
    -> (Vec<u8>, [u64; N]) {
    let recorder = Arc::new(RecordingDevice::new(image).unwrap());
    let device = Device(recorder.clone());
    let sb = recover::recover(&device, false).unwrap();
    let mut files = Files::new(DeviceStore(&device), &sb, 1, true).unwrap();
    let made = edit(&mut files, &device);
    files.fsync(&device, &mut Committer::new(sb)).unwrap();
    drop(files);
    (recorder.durable_shared().to_vec(), made)
}

/// Four files of three one-page extents.
fn small_files(files: &mut Files<DeviceStore<'_>>, device: &Device) -> [u64; 4] {
    let at = Time { seconds: 1, nanos: 0 };
    core::array::from_fn(|n| {
        let ino = files.create(2, format!("temp{n}").as_bytes(), 0o600, at).unwrap();
        for page in 0..3 {
            files.write(device, ino, page * 8192, &[n as u8 + 1; 4096], at).unwrap();
        }
        ino
    })
}

// DEV-250(2b), #3542 review: an overwrite rename is a release. Its block
// check stays main's, and on one ROOT it may draw below H, as an unlink does,
// and down to R0 when the replaced file goes with it (#3576). The fixture's
// FREE blocks lie mostly in three-block runs, so main's block allowance is
// large while U sits below H = 1,024.
#[test]
fn single_root_overwrite_rename_draws_below_the_hold() {
    let floor = |image: &[u8]| {
        let device = Device(Arc::new(RecordingDevice::new(image.to_vec()).unwrap()));
        let sb = recover::recover(&device, false).unwrap();
        let files = Files::new(DeviceStore(&device), &sb, 1, false).unwrap();
        (files.free_capacity().1, files.single_root_floor().unwrap().units,
            files.single_root_service_floor().unwrap().units, sb.free_blocks - sb.global_reserve)
    };
    let funded = recovery_space_image("rename-edge-800");
    let (units, r, r0, main_blocks) = floor(&funded);
    assert!(r < units && units <= 4096 / 4 && main_blocks > 4096, "{units} units, R {r}, {main_blocks} blocks");
    let at_r = recovery_space_image(&format!("rename-edge-{}", r + 1));
    let at_r0 = recovery_space_image(&format!("rename-edge-{}", r0 + 1));
    assert_eq!((floor(&at_r).1, floor(&at_r0).2), (r, r0));
    for (image, expected) in [(funded, Ok(())), (at_r, Ok(())), (at_r0, Err(Errno(ENOSPC)))] {
        let fs = mount(Arc::new(Device(Arc::new(RecordingDevice::new(image).unwrap()))));
        let (next, fill) = (fs.lookup(2, b"next").unwrap(), fs.lookup(2, b"fill").unwrap());
        let result = fs.rename(2, b"fill", 2, b"next", RenameMode::Replace, &|_, _, _, _| Ok(()));
        assert_eq!(result, expected, "R {r}, R0 {r0}");
        if expected.is_ok() {
            assert_eq!(fs.lookup(2, b"next").unwrap(), fill);
            assert_eq!(fs.lookup(2, b"fill").err(), Some(Errno(ENOENT)));
        } else {
            assert_eq!((fs.lookup(2, b"next").unwrap(), fs.lookup(2, b"fill").unwrap()), (next, fill));
            assert_eq!(fs.getattr(next).unwrap().nlink, 1);
        }
        fs.shutdown("rename-edge", u64::MAX).unwrap();
    }
}

/// The orphan fixture's installed stock, its floors at the cut's own tree
/// heights, and what is left of inode 16.
#[derive(Debug, PartialEq)]
struct OrphanCut {
    units: u64,
    r: u64,
    r0: u64,
    extents: usize,
    inode: bool,
}

fn orphan_cut(image: impl Into<Arc<Vec<u8>>>) -> OrphanCut {
    cut_on(CrashCut::new(image).as_ref())
}

fn cut_on(device: &dyn crate::block::BlockDevice) -> OrphanCut {
    use crate::breenfs::{btree, ops::key, reserve};
    let sb = recover::recover(device, false).unwrap();
    let files = Files::new(DeviceStore(device), &sb, 1, false).unwrap();
    let store = DeviceStore(device);
    let extents = btree::range(&store, files.root_pointer(),
        key(16, format::EXTENT, 0), key(16, format::EXTENT, u64::MAX)).unwrap().len();
    let inode = btree::search(&store, files.root_pointer(), key(16, format::INODE, 0)).unwrap().is_some();
    let heights = (u64::from(files.root_pointer().level), u64::from(sb.space_root.level));
    OrphanCut {
        units: files.free_capacity().1,
        r: files.single_root_floor().unwrap().units,
        r0: reserve::single_root_service_floor(heights.0, heights.1).unwrap().units,
        extents,
        inode,
    }
}

// DEV-257, ledger line 889: the crash-left 1,800-extent orphan at exactly
// U = R (971 units here). R funds recovery's first COW edit plus one
// cleanup step, so the cleanup service may spend below R down to R0,
// recovery's first COW edit, never lower. The mounted worker reclaims the
// whole orphan from U = R, no cut it installs holds fewer than R0 units,
// and every cut a crash between steps can leave mounts writable.
#[test]
fn mounted_worker_reclaims_the_orphan_at_r_without_crossing_r0() {
    let r = orphan_cut(recovery_space_image("orphan-2048")).r;
    let recorder = Arc::new(RecordingDevice::new(recovery_space_image(&format!("orphan-{r}"))).unwrap());
    let start = orphan_cut(recorder.durable_shared());
    assert_eq!((start.units, start.r, start.extents, start.inode), (r, r, 1800, true));
    assert!(start.r0 < r, "R0 = {} is not below R = {r}", start.r0);
    let fs = mount(Arc::new(Device(recorder.clone())));
    let (mut pass, mut last, mut same) = (0, start, 0);
    loop {
        pass += 1;
        assert!(pass <= 300, "the orphan is not reclaimed after 300 worker passes: {last:?}");
        measurement::service_at(&fs, pass * COMMIT_INTERVAL_NS).unwrap();
        let crashed = crash_cut(&recorder);
        let cut = cut_on(crashed.as_ref());
        assert!(cut.units >= cut.r0, "pass {pass} installed {cut:?}, below R0");
        // Every pass takes a step or promotes stock; eight identical cuts
        // in a row are a stalled service.
        same = if cut == last { same + 1 } else { 0 };
        assert!(same < 8, "the worker made no progress for 8 passes at pass {pass}: {cut:?}");
        // A crash after this step leaves exactly this cut.
        match BreenFs::mount_writable(crashed, Arc::new(BufferCache::new(NoWait)), 149, 1) {
            Ok(remounted) => remounted.shutdown("orphan-floor", u64::MAX).unwrap(),
            Err(error) => panic!("pass {pass}: {cut:?} does not mount writable: {error:?}"),
        }
        if !cut.inode {
            assert_eq!(cut.extents, 0);
            break;
        }
        last = cut;
    }
    fs.shutdown("orphan-floor", u64::MAX).unwrap();
    mount(cold(&recorder)).shutdown("orphan-floor", u64::MAX).unwrap();
}

/// The installed generation of a durable image.
fn generation_on(device: &dyn crate::block::BlockDevice) -> u64 {
    recover::recover(device, false).unwrap().generation
}

// DEV-259, #3542 review Critical: a dense crash-left orphan at U = R. On the
// fragmented 8 GiB fixture (FS and SPACE at level 2, R = 2,105) the orphan's
// 726 one-block extents fill two FS leaves, and each of its data blocks sits
// between two one-block FREE runs, so a cleanup step copies about as many
// nodes as it frees. The mounted worker reclaims it from U = R, each cut it
// installs holds R0, and each durable cut, which is what a crash between
// steps leaves, mounts writable. The test reads each generation the worker
// installs: a pass that installed two would leave one unchecked. Each of its
// 46 passes mounts the 8 GiB fixture twice, so it runs in the pre-merge tier.
#[test]
#[cfg_attr(not(premerge), ignore = "pre-merge tier (DEV-300): BREENIX_PREMERGE=1 cargo test")]
fn each_cut_of_a_dense_orphan_at_r_mounts_writable() {
    use crate::breenfs::reserve;
    let r = reserve::single_root_floor(2, 2).unwrap().units;
    let recorder = Arc::new(RecordingDevice::new(recovery_space_image(&format!("fragmented-8g-726-u{r}"))).unwrap());
    let start = cut_on(&Device(recorder.clone()));
    assert_eq!((start.units, start.r, start.extents, start.inode), (r, r, 726, true));
    let fs = mount(Arc::new(Device(recorder.clone())));
    let (mut pass, mut last, mut same) = (0, start, 0);
    let mut generation = generation_on(&Device(recorder.clone()));
    let (mut below_r, mut lowest) = (0, u64::MAX);
    loop {
        pass += 1;
        assert!(pass <= 300, "the dense orphan is not reclaimed after 300 worker passes: {last:?}");
        measurement::service_at(&fs, pass * COMMIT_INTERVAL_NS).unwrap();
        // A crash after this pass leaves exactly its durable image.
        let crashed = crash_cut(&recorder);
        let installed = generation_on(crashed.as_ref());
        assert!(installed <= generation + 1, "pass {pass} installed generations {}..={installed}", generation + 1);
        generation = installed;
        let cut = cut_on(crashed.as_ref());
        assert!(cut.units >= cut.r0, "pass {pass} installed {cut:?}, below R0");
        same = if cut == last { same + 1 } else { 0 };
        assert!(same < 8, "the worker made no progress for 8 passes at pass {pass}: {cut:?}");
        match BreenFs::mount_writable(crashed, Arc::new(BufferCache::new(NoWait)), 149, 1) {
            Ok(remounted) => remounted.shutdown("dense-orphan", u64::MAX).unwrap(),
            Err(error) => panic!("pass {pass}: {cut:?} does not mount writable: {error:?}"),
        }
        if cut.units < r {
            below_r += 1;
        }
        lowest = lowest.min(cut.units);
        if !cut.inode {
            assert_eq!(cut.extents, 0);
            println!("dense orphan: {pass} passes, {below_r} cuts below R = {r}, lowest {lowest} units \
                against R0 = {}, last {} units", cut.r0, cut.units);
            break;
        }
        last = cut;
    }
    fs.shutdown("dense-orphan", u64::MAX).unwrap();
}

// #3571 review Critical: a file unlinked at U = R + 30 while it is open. Its
// release prices only the unlink, since an open file's deletion waits for
// its last close, and the close takes no grant (`set_inode_open`). On a volume
// holding one ROOT its 1,800 one-block extents are cleanup work: the commit
// after the close and each later worker pass install a cut that holds R0
// and mounts writable, and the file goes in the end.
#[test]
fn file_unlinked_while_open_near_r_is_reclaimed_above_r0() {
    let r = orphan_cut(recovery_space_image("linked-2048")).r;
    let recorder = Arc::new(RecordingDevice::new(recovery_space_image(&format!("linked-{}", r + 30))).unwrap());
    let start = orphan_cut(recorder.durable_shared());
    assert_eq!((start.units, start.r, start.extents, start.inode), (r + 30, r, 1800, true));
    let fs = mount(Arc::new(Device(recorder.clone())));
    let open = fs.open(16).unwrap();
    assert_eq!(fs.unlink_file(2, b"next", &|_, _| Ok(())), Some(Ok(())));
    drop(open);
    // The sync applies the close and publishes; the worker does the rest.
    let synced = fs.sync();
    let (mut pass, mut last, mut same, mut lowest) = (0, start, 0, u64::MAX);
    loop {
        let crashed = crash_cut(&recorder);
        let cut = cut_on(crashed.as_ref());
        assert_eq!(synced, Ok(()), "the sync after the close failed at {cut:?}");
        assert!(cut.units >= cut.r0, "pass {pass} installed {cut:?}, below R0");
        lowest = lowest.min(cut.units);
        same = if cut == last { same + 1 } else { 0 };
        assert!(same < 8, "the worker made no progress for 8 passes at pass {pass}: {cut:?}");
        match BreenFs::mount_writable(crashed, Arc::new(BufferCache::new(NoWait)), 149, 1) {
            Ok(remounted) => remounted.shutdown("unlinked-open", u64::MAX).unwrap(),
            Err(error) => panic!("pass {pass}: {cut:?} does not mount writable: {error:?}"),
        }
        if !cut.inode {
            assert_eq!(cut.extents, 0);
            println!("unlinked while open: {pass} worker passes after the sync, lowest {lowest} units \
                against R0 = {}, last {} units", cut.r0, cut.units);
            break;
        }
        last = cut;
        pass += 1;
        assert!(pass <= 300, "the file is not reclaimed after 300 worker passes: {last:?}");
        measurement::service_at(&fs, pass * COMMIT_INTERVAL_NS)
            .unwrap_or_else(|error| panic!("pass {pass}: the worker failed with {error:?} after {last:?}"));
    }
    fs.shutdown("unlinked-open", u64::MAX).unwrap();
}

// DEV-261(3): routing an orphan unlinked while open through the bounded
// service is for a volume near its floor. On a one-ROOT volume with room,
// 8 temp files unlinked while open and then closed are reclaimed, 8 of 8, in
// the next commit and land at the same U as the same files unlinked closed, the
// one-commit reclaim main had before #3571. Each file has 20 one-page
// extents, more than one service batch (TRIM_BATCH = 16).
#[test]
fn files_unlinked_while_open_on_a_volume_with_room_go_in_one_commit() {
    use crate::breenfs::{btree, ops::key};
    // ops::ORPHAN_OBJECT, the object that holds the ORPHAN items.
    const ORPHAN_OBJECT: u64 = 0xffff_ffff_ffff_ff00;
    const FILES: usize = 8;
    const EXTENTS: u64 = 20;
    let base = {
        let recorder = Arc::new(RecordingDevice::new(crate::model::image()).unwrap());
        let fs = mount(Arc::new(Device(recorder.clone())));
        for n in 0..FILES {
            let ino = fs.create(2, format!("temp{n}").as_bytes(), NewNode::Regular {
                attrs: InodeAttrs::new(0o600, 0, 0),
            }).unwrap();
            let node = fs.open(ino).unwrap();
            // Pages 0, 2, 4, ...: each written page is its own EXTENT item.
            for page in 0..EXTENTS {
                fs.write(&node, WriteReq { at: WriteAt::Offset(page * 8192), limit: u64::MAX,
                    clear_setid: false }, &[n as u8 + 1; 4096]).unwrap();
            }
        }
        fs.sync().unwrap();
        fs.shutdown("temp-files", u64::MAX).unwrap();
        recorder.durable_image()
    };
    // (generations the sync installed, U, files whose INODE or EXTENT items
    // remain, ORPHAN items left).
    let unlink_all = |open: bool| {
        let recorder = Arc::new(RecordingDevice::new(base.clone()).unwrap());
        let device = Device(recorder.clone());
        let before = generation_on(&device);
        let fs = mount(Arc::new(Device(recorder.clone())));
        let mut inos = Vec::new();
        let mut held = Vec::new();
        for n in 0..FILES {
            let name = format!("temp{n}");
            let ino = fs.lookup(2, name.as_bytes()).unwrap();
            inos.push(ino);
            if open { held.push(fs.open(ino).unwrap()); }
            assert_eq!(fs.unlink_file(2, name.as_bytes(), &|_, _| Ok(())), Some(Ok(())));
        }
        drop(held);
        fs.sync().unwrap();
        let sb = recover::recover(&device, false).unwrap();
        let files = Files::new(DeviceStore(&device), &sb, 1, false).unwrap();
        let store = DeviceStore(&device);
        let root = files.root_pointer();
        let left = inos.iter().filter(|&&ino| !btree::range(&store, root,
            key(ino, format::INODE, 0), key(ino, u8::MAX, u64::MAX)).unwrap().is_empty()).count();
        let orphans = btree::range(&store, root, key(ORPHAN_OBJECT, format::ORPHAN, 0),
            key(ORPHAN_OBJECT, format::ORPHAN, u64::MAX)).unwrap().len();
        let result = (sb.generation - before, files.free_capacity().1, left, orphans);
        fs.shutdown("temp-files", u64::MAX).unwrap();
        result
    };
    let closed = unlink_all(false);
    let open = unlink_all(true);
    println!("TEMP_FILES files={FILES} extents={EXTENTS} closed={closed:?} open={open:?}");
    assert_eq!((closed.0, closed.2, closed.3), (1, 0, 0), "unlinked closed: {closed:?}");
    assert_eq!(open, closed, "unlinked while open (generations, U, files left, orphans) against closed");
}

/// The items `ino` holds in each ROOT of a durable image, by ROOT id (the
/// live ROOT is 1), with the ORPHAN items in the live ROOT.
fn items_by_root(image: impl Into<Arc<Vec<u8>>>, ino: u64) -> (Vec<(u64, usize)>, usize) {
    use crate::breenfs::{btree, ops::key};
    // ops::ORPHAN_OBJECT, the object that holds the ORPHAN items.
    const ORPHAN_OBJECT: u64 = 0xffff_ffff_ffff_ff00;
    let device = CrashCut::new(image);
    let device = device.as_ref();
    let sb = recover::recover(device, false).unwrap();
    let store = DeviceStore(device);
    let mut held = Vec::new();
    let mut orphans = 0;
    for id in 1..16 {
        let Ok(files) = Files::new(DeviceStore(device), &sb, id, false) else { continue };
        let root = files.root_pointer();
        held.push((id, btree::range(&store, root, key(ino, format::INODE, 0), key(ino, u8::MAX, u64::MAX))
            .unwrap().len()));
        if id == 1 {
            orphans = btree::range(&store, root, key(ORPHAN_OBJECT, format::ORPHAN, 0),
                key(ORPHAN_OBJECT, format::ORPHAN, u64::MAX)).unwrap().len();
        }
    }
    (held, orphans)
}

// #3572 review Major: a second ROOT waits for the orphan cleanup the bounded
// service owes. At U = R + 600 the one-commit deletion of the 1,800-extent
// file unlinked while open does not fit above R, so it goes to the service,
// which takes one step per publication, while a snapshot has room. A
// read-only snapshot requested after the first step must not
// keep the closed file until the snapshot is deleted, and must not leave the
// file's deletion to a whole-file reclaim no grant priced, which a volume
// holding two ROOTs ran. The request succeeds with the file gone from both
// ROOTs, and the durable image mounts writable.
#[test]
fn snapshot_waits_for_the_cleanup_of_a_file_unlinked_while_open() {
    let r = orphan_cut(recovery_space_image("linked-2048")).r;
    let recorder = Arc::new(RecordingDevice::new(recovery_space_image(&format!("linked-{}", r + 600))).unwrap());
    let fs = mount(Arc::new(Device(recorder.clone())));
    let open = fs.open(16).unwrap();
    assert_eq!(fs.unlink_file(2, b"next", &|_, _| Ok(())), Some(Ok(())));
    drop(open);
    fs.sync().unwrap();
    let first = orphan_cut(recorder.durable_shared());
    assert!(first.inode && first.extents > 0, "the service had nothing left after one publication: {first:?}");
    let dir = fs.open(2).unwrap();
    let created = control(fs.as_ref(), &dir, SNAPSHOT_CREATE, b"frozen", SNAPSHOT_READ_ONLY);
    let (held, orphans) = items_by_root(recorder.durable_shared(), 16);
    println!("SNAPSHOT_AFTER_ORPHAN created={created:?} held={held:?} orphans={orphans}");
    assert_eq!(created, Ok(0), "the snapshot request: held {held:?}");
    assert_eq!((held.len(), held.iter().map(|&(_, n)| n).sum::<usize>(), orphans), (2, 0, 0),
        "file 16's items by ROOT {held:?}, ORPHAN items {orphans}");
    let crashed = crash_cut(&recorder);
    BreenFs::mount_writable(crashed, Arc::new(BufferCache::new(NoWait)), 149, 1).unwrap()
        .shutdown("snapshot-orphan", u64::MAX).unwrap();
    fs.shutdown("snapshot-orphan", u64::MAX).unwrap();
}

// #3572 review Major, DEV-265(2b): a snapshot waits only for the orphans owed
// when it was requested, so orphans closed later cannot extend its wait.
// Pricing trials fail with ENOMEM, so each orphan unlinked while open goes to
// the bounded service, one step of at most TRIM_BATCH = 16 items per
// publication, lowest inode first. A writer keeps a published temp file of
// 200 one-page extents open; before each of the request's syncs, up to 64
// times, it unlinks that file and closes it, then creates and opens the next.
// Each sync publishes 200 more items of cleanup than the service clears. The
// request waits for temp0, the one orphan its first sync published, about 13
// steps, and creates the snapshot with temp0 gone from both ROOTs while the
// writer still runs. Before the fix it returned EAGAIN after its second sync,
// with no snapshot made; waiting for the queue to empty would run as long as
// the writer did.
#[test]
fn snapshot_waits_only_for_the_orphans_owed_at_its_request() {
    const WRITER_LIMIT: usize = 64;
    std::thread::spawn(|| {
        measurement::refuse_pricing(Some(crate::breenfs::ops::Error::ENOMEM));
        let recorder = Arc::new(RecordingDevice::new(crate::model::image()).unwrap());
        let fs = mount(Arc::new(Device(recorder.clone())));
        let temp = |fs: &BreenFs<NoWait>, n: usize| {
            let ino = fs.create(2, format!("temp{n}").as_bytes(), NewNode::Regular {
                attrs: InodeAttrs::new(0o600, 0, 0),
            }).unwrap();
            let node = fs.open(ino).unwrap();
            for page in 0..200 {
                fs.write(&node, WriteReq { at: WriteAt::Offset(page * 8192), limit: u64::MAX, clear_setid: false },
                    &[5; 4096]).unwrap();
            }
            node
        };
        let mut held = Some(temp(&fs, 0));
        let first_ino = fs.lookup(2, b"temp0").unwrap();
        fs.sync().unwrap();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (writer, count) = (fs.clone(), calls.clone());
        measurement::on_snapshot_sync(Some(Box::new(move || {
            let n = count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let Some(node) = held.take() else { return };
            assert_eq!(writer.unlink_file(2, format!("temp{n}").as_bytes(), &|_, _| Ok(())), Some(Ok(())));
            drop(node);
            if n + 1 < WRITER_LIMIT { held = Some(temp(&writer, n + 1)); }
        })));
        let dir = fs.open(2).unwrap();
        let created = control(fs.as_ref(), &dir, SNAPSHOT_CREATE, b"frozen", SNAPSHOT_READ_ONLY);
        measurement::on_snapshot_sync(None);
        let syncs = calls.load(std::sync::atomic::Ordering::Relaxed);
        let (held, _) = items_by_root(recorder.durable_shared(), first_ino);
        println!("SNAPSHOT_WRITER created={created:?} request_syncs={syncs} temp0_items_by_root={held:?}");
        assert_eq!(created, Ok(0), "the request while the writer runs, after {syncs} syncs");
        assert!(syncs < WRITER_LIMIT, "the request waited {syncs} syncs, as long as the writer ran");
        assert_eq!((held.len(), held.iter().map(|&(_, n)| n).sum::<usize>()), (2, 0), "temp0's items by ROOT {held:?}");
        fs.sync().unwrap();
        fs.shutdown("snapshot-writer", u64::MAX).unwrap();
    }).join().unwrap();
}

// #3572 review Major, DEV-265(2b): a quiet mount gets its snapshot. A
// 100-extent file truncated to 0 bytes leaves a pending trim, which the service
// takes before any orphan, and a 20-extent temp file is unlinked while open
// and closed, with pricing trials failing with ENOMEM so that its deletion
// goes to the service. No other work runs. The snapshot request waits through
// the trim batches and the temp file's steps and creates the snapshot with
// the temp file gone from both ROOTs. Before the fix a trim batch left the
// orphan cleanup flat and the request returned EAGAIN with no snapshot made.
#[test]
fn snapshot_on_a_quiet_mount_waits_through_trims() {
    std::thread::spawn(|| {
        measurement::refuse_pricing(Some(crate::breenfs::ops::Error::ENOMEM));
        let recorder = Arc::new(RecordingDevice::new(crate::model::image()).unwrap());
        let fs = mount(Arc::new(Device(recorder.clone())));
        let mut nodes = Vec::new();
        for (name, extents) in [(b"big".as_slice(), 100), (b"temp".as_slice(), 20)] {
            let ino = fs.create(2, name, NewNode::Regular { attrs: InodeAttrs::new(0o600, 0, 0) }).unwrap();
            let node = fs.open(ino).unwrap();
            for page in 0..extents {
                fs.write(&node, WriteReq { at: WriteAt::Offset(page * 8192), limit: u64::MAX, clear_setid: false },
                    &[6; 4096]).unwrap();
            }
            nodes.push((ino, node));
        }
        fs.sync().unwrap();
        let (_, big) = nodes.remove(0);
        let (temp, node) = nodes.remove(0);
        fs.resize(&big, 0, false, &|_| Ok(())).unwrap();
        assert_eq!(fs.unlink_file(2, b"temp", &|_, _| Ok(())), Some(Ok(())));
        drop(node);
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = calls.clone();
        measurement::on_snapshot_sync(Some(Box::new(move || {
            count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        })));
        let dir = fs.open(2).unwrap();
        let created = control(fs.as_ref(), &dir, SNAPSHOT_CREATE, b"frozen", SNAPSHOT_READ_ONLY);
        measurement::on_snapshot_sync(None);
        let syncs = calls.load(std::sync::atomic::Ordering::Relaxed);
        let (held, orphans) = items_by_root(recorder.durable_shared(), temp);
        println!("SNAPSHOT_QUIET created={created:?} request_syncs={syncs} temp_items_by_root={held:?} orphans={orphans}");
        assert_eq!(created, Ok(0), "the request on a quiet mount, after {syncs} syncs");
        assert_eq!((held.len(), held.iter().map(|&(_, n)| n).sum::<usize>(), orphans), (2, 0, 0),
            "the temp file's items by ROOT {held:?}, ORPHAN items {orphans}");
        drop(big);
        fs.sync().unwrap();
        fs.shutdown("snapshot-quiet", u64::MAX).unwrap();
    }).join().unwrap();
}

// DEV-357(3e): a cleanup step's releases reach FREE through the reuse
// quarantine, two checkpoints after the one that released them, so the
// service can find a step unfunded at one publication and funded at the
// next. A 48-extent file unlinked while open goes to the service (pricing
// fails with ENOMEM). Its steps are refused for four publications, which
// install as fences. The snapshot request's first sync
// takes a step; its second finds the next step unfunded, as a FREE the
// quarantine has not refilled yet does, and leaves the volume as it was. The request
// waits, since that step's releases are PENDING and due, and creates the
// snapshot with the file gone. Before the fix it returned ENOSPC there.
#[test]
fn snapshot_waits_while_the_quarantine_funds_the_next_cleanup_step() {
    std::thread::spawn(|| {
        measurement::refuse_pricing(Some(crate::breenfs::ops::Error::ENOMEM));
        let recorder = Arc::new(RecordingDevice::new(crate::model::image()).unwrap());
        let fs = mount(Arc::new(Device(recorder.clone())));
        let ino = fs.create(2, b"temp", NewNode::Regular { attrs: InodeAttrs::new(0o600, 0, 0) }).unwrap();
        let node = fs.open(ino).unwrap();
        for page in 0..48 {
            fs.write(&node, WriteReq { at: WriteAt::Offset(page * 8192), limit: u64::MAX, clear_setid: false },
                &[7; 4096]).unwrap();
        }
        fs.sync().unwrap();
        assert_eq!(fs.unlink_file(2, b"temp", &|_, _| Ok(())), Some(Ok(())));
        drop(node);
        measurement::refuse_service_steps(0, 4);
        for _ in 0..4 { fs.sync().unwrap(); }
        measurement::refuse_service_steps(1, 1);
        let dir = fs.open(2).unwrap();
        let created = control(fs.as_ref(), &dir, SNAPSHOT_CREATE, b"frozen", SNAPSHOT_READ_ONLY);
        measurement::refuse_service_steps(0, 0);
        let (held, orphans) = items_by_root(recorder.durable_shared(), ino);
        assert_eq!(created, Ok(0), "the request after an unfunded step");
        assert_eq!((held.len(), held.iter().map(|&(_, n)| n).sum::<usize>(), orphans), (2, 0, 0),
            "the file's items by ROOT {held:?}, ORPHAN items {orphans}");
        fs.shutdown("snapshot-quarantine", u64::MAX).unwrap();
    }).join().unwrap();
}

// #3572 review Major: one expensive orphan does not send the rest of its
// batch to the bounded service. At U = R + 600 the 1,800-extent file's
// one-commit deletion does not fit above R (the PR's probe refused its closed
// unlink up to R + 1,400), while 4 small temp files of 3 one-page extents do.
// The 5 are unlinked while open and closed together: the sync's commit
// reclaims the 4 small files, and only the large one is left to the service.
#[test]
fn one_expensive_orphan_leaves_the_small_ones_to_one_commit() {
    let r = orphan_cut(recovery_space_image("linked-2048")).r;
    let (image, small) = offline(recovery_space_image(&format!("linked-{}", r + 600)), small_files);
    let recorder = Arc::new(RecordingDevice::new(image).unwrap());
    let fs = mount(Arc::new(Device(recorder.clone())));
    let held: Vec<_> = [16].iter().chain(&small).map(|&ino| fs.open(ino).unwrap()).collect();
    assert_eq!(fs.unlink_file(2, b"next", &|_, _| Ok(())), Some(Ok(())));
    for n in 0..4 {
        assert_eq!(fs.unlink_file(2, format!("temp{n}").as_bytes(), &|_, _| Ok(())), Some(Ok(())));
    }
    drop(held);
    fs.sync().unwrap();
    let image = recorder.durable_shared();
    let cut = orphan_cut(image.clone());
    let left: Vec<_> = small.iter().map(|&ino| items_by_root(image.clone(), ino).0[0].1).collect();
    let (_, orphans) = items_by_root(image, 16);
    println!("EXPENSIVE_ORPHAN large={cut:?} small_items_left={left:?} orphans={orphans}");
    assert!(cut.inode && cut.units >= cut.r, "the large file's state after the sync: {cut:?}");
    assert_eq!((left, orphans), (vec![0; 4], 1), "small files' items left and ORPHAN items after the sync");
    fs.shutdown("expensive-orphan", u64::MAX).unwrap();
}

// #3572 review Major: candidates are ordered by the items their deletion
// removes, not by data blocks. At U = R + 600 on the linked fixture, a file
// with 600 one-bucket XATTR items (4,000-byte values) and no data block, and a
// 400-page filler that brings U to about R + 267, leave a volume where that
// file's one-commit deletion does not fit above R while 4 small temp files of
// 3 one-page extents do. The 5 are unlinked while open and closed together:
// the sync's commit reclaims the 4 small files, and only the xattr-heavy one
// is left to the service. Ordered by data blocks, it sorted first, the
// search's prefixes (3 of 3 tried) held it, and all 5 went to the service.
#[test]
fn an_xattr_heavy_orphan_leaves_the_small_ones_to_one_commit() {
    let r = orphan_cut(recovery_space_image("linked-2048")).r;
    let (image, [heavy]) = offline(recovery_space_image(&format!("linked-{}", r + 600)), |files, device| {
        let at = Time { seconds: 1, nanos: 0 };
        let heavy = files.create(2, b"heavy", 0o600, at).unwrap();
        for n in 0..600 {
            files.xattr(heavy, format!("user.k{n}").as_bytes(), Some(&[9; 4000]), at).unwrap();
        }
        let filler = files.create(2, b"filler", 0o600, at).unwrap();
        for page in 0..400 {
            files.write(device, filler, page * 4096, &[3; 4096], at).unwrap();
        }
        [heavy]
    });
    let (image, small) = offline(image, small_files);
    let recorder = Arc::new(RecordingDevice::new(image).unwrap());
    let fs = mount(Arc::new(Device(recorder.clone())));
    let before = orphan_cut(recorder.durable_shared());
    let held: Vec<_> = [heavy].iter().chain(&small).map(|&ino| fs.open(ino).unwrap()).collect();
    assert_eq!(fs.unlink_file(2, b"heavy", &|_, _| Ok(())), Some(Ok(())));
    for n in 0..4 {
        assert_eq!(fs.unlink_file(2, format!("temp{n}").as_bytes(), &|_, _| Ok(())), Some(Ok(())));
    }
    drop(held);
    fs.sync().unwrap();
    let image = recorder.durable_shared();
    let after = orphan_cut(image.clone());
    let left: Vec<_> = small.iter().map(|&ino| items_by_root(image.clone(), ino).0[0].1).collect();
    let heavy_left = items_by_root(image, heavy).0[0].1;
    println!("XATTR_ORPHAN before={before:?} after={after:?} heavy_items_left={heavy_left} small_items_left={left:?}");
    assert!(heavy_left > 0 && after.units >= after.r, "the xattr-heavy file's state after the sync: {after:?}");
    assert_eq!(left, vec![0; 4], "small files' items left after the sync");
    fs.shutdown("xattr-orphan", u64::MAX).unwrap();
}

// #3572 review Major: a pricing trial the heap cannot hold does not stall
// publication. While each trial that prices the deletion of files unlinked
// while open fails as its private copy does when the heap is short, a
// 20-extent temp file is unlinked while open and closed. The sync returns,
// and the bounded service, whose steps take no trial, reclaims the file.
// The heap's refusal comes in two forms: plain ENOMEM, and a transaction
// map's refused node, a metadata allocation failure that the VFS turns into
// ENOMEM only after the trial. Before each form's fix the worker parked the
// generation and retried the same trial, so the sync did not return within
// the check's 120 s.
#[test]
fn a_pricing_trial_the_heap_cannot_hold_does_not_stall_the_sync() {
    use crate::breenfs::{btree::{ReadCause, ReadFailure}, ops};
    for refusal in [ops::Error::ENOMEM, ops::Error::Metadata(ReadFailure { cause: ReadCause::Allocation, addr: 0 })] {
        let (sent, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            measurement::refuse_pricing(Some(refusal));
            let recorder = Arc::new(RecordingDevice::new(crate::model::image()).unwrap());
            let fs = mount(Arc::new(Device(recorder.clone())));
            let ino = fs.create(2, b"temp", NewNode::Regular { attrs: InodeAttrs::new(0o600, 0, 0) }).unwrap();
            let node = fs.open(ino).unwrap();
            for page in 0..20 {
                fs.write(&node, WriteReq { at: WriteAt::Offset(page * 8192), limit: u64::MAX, clear_setid: false },
                    &[7; 4096]).unwrap();
            }
            fs.sync().unwrap();
            assert_eq!(fs.unlink_file(2, b"temp", &|_, _| Ok(())), Some(Ok(())));
            drop(node);
            let synced = fs.sync();
            let mut passes = 0;
            while items_by_root(recorder.durable_shared(), ino).0[0].1 != 0 && passes < 16 {
                passes += 1;
                measurement::service_at(&fs, passes * COMMIT_INTERVAL_NS).unwrap();
            }
            let (held, orphans) = items_by_root(recorder.durable_shared(), ino);
            fs.shutdown("pricing-enomem", u64::MAX).unwrap();
            sent.send((synced, passes, held[0].1, orphans)).unwrap();
        });
        let result = received.recv_timeout(std::time::Duration::from_secs(120)).unwrap_or_else(|_| {
            panic!("the sync after the close did not return within 120 s while pricing trials failed with {refusal:?}")
        });
        println!("PRICING_REFUSED {refusal:?} (sync, service passes, file items left, ORPHAN items) = {result:?}");
        assert_eq!((result.0, result.2, result.3), (Ok(()), 0, 0), "{refusal:?}: {result:?}");
    }
}

// DEV-265(2a), #3572 review Major: pricing cannot fail a sync. A read that
// fails while pricing the deletion of a file unlinked while open, a device
// error (EIO) or an AHCI admission timeout on a cold leaf, at the listing
// of the orphans' items or in a trial, means the set does not fit: the sync
// returns Ok, the mount stays writable, and the bounded service reclaims the
// 20-extent temp file. Before the fix the error abandoned the frozen
// generation, so the sync failed and the mount latched read-only.
// At U = R (the linked fixture at R + 16, where the open file's unlink is the
// first admitted) no deletion can keep R, so pricing reads no item: no
// listing starts, the sync returns Ok with the listing set to fail, and the
// service takes its first step on the 1,800-extent file in that publication.
// Before the fix the listing read the orphans' items first.
#[test]
fn a_pricing_failure_never_fails_the_sync() {
    use crate::{block::read_failure::AhciReadError, breenfs::{btree::{ReadCause, ReadFailure}, ops}};
    let timeout = ops::Error::Metadata(ReadFailure { cause: ReadCause::Ahci(AhciReadError::AdmissionTimeout), addr: 0 });
    for (site, failure) in [("listing", ops::Error::EIO), ("listing", timeout), ("trial", ops::Error::EIO),
        ("trial", timeout)]
    {
        let recorder = Arc::new(RecordingDevice::new(crate::model::image()).unwrap());
        let fs = mount(Arc::new(Device(recorder.clone())));
        let ino = fs.create(2, b"temp", NewNode::Regular { attrs: InodeAttrs::new(0o600, 0, 0) }).unwrap();
        let node = fs.open(ino).unwrap();
        for page in 0..20 {
            fs.write(&node, WriteReq { at: WriteAt::Offset(page * 8192), limit: u64::MAX, clear_setid: false },
                &[7; 4096]).unwrap();
        }
        fs.sync().unwrap();
        assert_eq!(fs.unlink_file(2, b"temp", &|_, _| Ok(())), Some(Ok(())));
        drop(node);
        if site == "listing" { measurement::fail_pricing_reads(Some(failure)); }
        else { measurement::refuse_pricing(Some(failure)); }
        let synced = fs.sync();
        measurement::fail_pricing_reads(None);
        measurement::refuse_pricing(None);
        let mut passes = 0;
        while synced.is_ok() && items_by_root(recorder.durable_shared(), ino).0[0].1 != 0 && passes < 16 {
            passes += 1;
            if measurement::service_at(&fs, passes * COMMIT_INTERVAL_NS).is_err() { break; }
        }
        let (held, orphans) = items_by_root(recorder.durable_shared(), ino);
        let later = fs.create(2, b"later", NewNode::Regular { attrs: InodeAttrs::new(0o600, 0, 0) }).map(|_| ());
        let _ = fs.shutdown("pricing-read", u64::MAX);
        println!("PRICING_READ {site} {failure:?}: sync={synced:?} passes={passes} items_left={} orphans={orphans} \
            later_create={later:?}", held[0].1);
        assert_eq!((synced, held[0].1, orphans, later), (Ok(()), 0, 0, Ok(())), "{site} {failure:?}");
    }
    let r = orphan_cut(recovery_space_image("linked-2048")).r;
    let recorder = Arc::new(RecordingDevice::new(recovery_space_image(&format!("linked-{}", r + 16))).unwrap());
    let fs = mount(Arc::new(Device(recorder.clone())));
    let open = fs.open(16).unwrap();
    assert_eq!(fs.unlink_file(2, b"next", &|_, _| Ok(())), Some(Ok(())));
    drop(open);
    measurement::fail_pricing_reads(Some(ops::Error::EIO));
    let before = measurement::pricing_listings();
    let synced = fs.sync();
    let listed = measurement::pricing_listings() - before;
    measurement::fail_pricing_reads(None);
    let cut = orphan_cut(recorder.durable_shared());
    let _ = fs.shutdown("pricing-at-r", u64::MAX);
    println!("PRICING_AT_R sync={synced:?} listings={listed} cut={cut:?}");
    assert_eq!((synced, listed), (Ok(()), 0), "the sync and the listings started at U = R");
    assert!(cut.inode && cut.extents < 1800 && cut.units >= cut.r0, "the service's first step: {cut:?}");
}

// #3572 review Major, DEV-266(2): whatever the number of ROOTs, orphan
// cleanup may not fail a commit. A volume holding two ROOTs has no bounded
// service, and before the fix its publication deleted a closed orphan whole,
// with no grant, whether or not the deletion fit. A 2,000-extent temp file is
// unlinked while open, and a read-only snapshot is made while it is open, so
// the request's owed list cannot hold it. A fill file then takes the volume
// to where writes are refused, and the temp file is closed. Its deletion is
// made not to fit by failing its pricing trial with ENOSPC, which DEV-265(2a)
// makes "does not fit": on this host volume a release may spend the global
// reserve, which is more than the deletion costs (DEV-39(2), recorded in the
// plan). The fsync returns Ok, the mount stays writable, and the temp file's
// items and ORPHAN item are still in the live ROOT. With the trial no longer
// failing, the next fsync deletes the temp file: it is cleaned once it fits.
#[test]
fn an_orphan_that_does_not_fit_a_low_space_two_root_volume_stays_recorded() {
    use crate::breenfs::ops;
    const EXTENTS: u64 = 2000;
    let recorder = Arc::new(RecordingDevice::new(crate::model::image()).unwrap());
    let fs = mount(Arc::new(Device(recorder.clone())));
    let temp = fs.create(2, b"temp", NewNode::Regular { attrs: InodeAttrs::new(0o600, 0, 0) }).unwrap();
    let node = fs.open(temp).unwrap();
    for page in 0..EXTENTS {
        fs.write(&node, WriteReq { at: WriteAt::Offset(page * 8192), limit: u64::MAX, clear_setid: false },
            &[8; 4096]).unwrap();
    }
    fs.sync().unwrap();
    assert_eq!(fs.unlink_file(2, b"temp", &|_, _| Ok(())), Some(Ok(())));
    let dir = fs.open(2).unwrap();
    assert_eq!(control(fs.as_ref(), &dir, SNAPSHOT_CREATE, b"frozen", SNAPSHOT_READ_ONLY), Ok(0));
    // Fill until a write right after a sync is refused.
    let fill = fs.create(2, b"fill", NewNode::Regular { attrs: InodeAttrs::new(0o600, 0, 0) }).unwrap();
    let filling = fs.open(fill).unwrap();
    let chunk = vec![9u8; 256 * 1024];
    let mut offset = 0;
    for size in [chunk.len(), 4096] {
        loop {
            let mut wrote = false;
            while let Ok(result) = fs.write(&filling, WriteReq { at: WriteAt::Offset(offset), limit: u64::MAX,
                clear_setid: false }, &chunk[..size]) {
                offset += result.bytes as u64;
                wrote = true;
            }
            fs.sync().unwrap();
            if !wrote { break; }
        }
    }
    drop(filling);
    let free = {
        let device = Device(Arc::new(RecordingDevice::new(recorder.durable_image()).unwrap()));
        recover::recover(&device, false).unwrap().free_blocks
    };
    drop(node);
    measurement::refuse_pricing(Some(ops::Error::ENOSPC));
    let synced = fs.sync();
    measurement::refuse_pricing(None);
    let (held, orphans) = items_by_root(recorder.durable_shared(), temp);
    let later = fs.create(2, b"later", NewNode::Regular { attrs: InodeAttrs::new(0o600, 0, 0) }).map(|_| ());
    println!("TWO_ROOT_ORPHAN fill_bytes={offset} free_blocks={free} sync={synced:?} items_by_root={held:?} \
        orphans={orphans} later_create={later:?}");
    assert_eq!(synced, Ok(()), "the fsync after the close");
    assert_ne!(later, Err(Errno(EROFS)), "the mount latched read-only");
    assert!(held.len() == 2 && held[0].1 > 0 && orphans > 0,
        "the temp file is no longer recorded: items by ROOT {held:?}, ORPHAN items {orphans}");
    let synced = fs.sync();
    let (held, orphans) = items_by_root(recorder.durable_shared(), temp);
    println!("TWO_ROOT_ORPHAN_FITS sync={synced:?} items_by_root={held:?} orphans={orphans}");
    assert_eq!((synced, held[0].1, orphans), (Ok(()), 0, 0), "the temp file once it fits: items by ROOT {held:?}");
    fs.shutdown("two-root-orphan", u64::MAX).unwrap();
}

// DEV-268(1): orphan cleanup may not fail a mount either. Before the fix,
// writable mount recovery on a volume holding more than one ROOT deleted
// each recorded orphan whole before exposing the volume, and a deletion that
// did not fit failed the mount with EIO, now reachable after a clean
// shutdown. The setup is the one above: a 2,000-extent temp file unlinked
// while open, a read-only snapshot, a fill to where writes are refused, and
// the close, with the publication's pricing failing so the orphan stays
// recorded through a clean shutdown. The remount then finds no room in FREE
// for the deletion (DEV-268(2): on this host volume a release may spend the
// global reserve, so no fill reaches that point, as recorded in the plan).
// The remount succeeds and is writable, and the orphan is still recorded.
// With the pricing still failing, so no two-ROOT publication can take it, the
// fill is unlinked and the snapshot deleted: back on one ROOT, the bounded
// service reclaims the orphan.
#[test]
fn a_two_root_remount_leaves_an_orphan_that_does_not_fit_recorded() {
    use crate::breenfs::{btree, ops};
    const EXTENTS: u64 = 2000;
    let recorder = Arc::new(RecordingDevice::new(crate::model::image()).unwrap());
    let fs = mount(Arc::new(Device(recorder.clone())));
    let temp = fs.create(2, b"temp", NewNode::Regular { attrs: InodeAttrs::new(0o600, 0, 0) }).unwrap();
    let node = fs.open(temp).unwrap();
    for page in 0..EXTENTS {
        fs.write(&node, WriteReq { at: WriteAt::Offset(page * 8192), limit: u64::MAX, clear_setid: false },
            &[8; 4096]).unwrap();
    }
    fs.sync().unwrap();
    assert_eq!(fs.unlink_file(2, b"temp", &|_, _| Ok(())), Some(Ok(())));
    let dir = fs.open(2).unwrap();
    assert_eq!(control(fs.as_ref(), &dir, SNAPSHOT_CREATE, b"frozen", SNAPSHOT_READ_ONLY), Ok(0));
    let fill = fs.create(2, b"fill", NewNode::Regular { attrs: InodeAttrs::new(0o600, 0, 0) }).unwrap();
    let filling = fs.open(fill).unwrap();
    let chunk = vec![9u8; 256 * 1024];
    let mut offset = 0;
    for size in [chunk.len(), 4096] {
        loop {
            let mut wrote = false;
            while let Ok(result) = fs.write(&filling, WriteReq { at: WriteAt::Offset(offset), limit: u64::MAX,
                clear_setid: false }, &chunk[..size]) {
                offset += result.bytes as u64;
                wrote = true;
            }
            fs.sync().unwrap();
            if !wrote { break; }
        }
    }
    drop(filling);
    drop(node);
    measurement::refuse_pricing(Some(ops::Error::ENOSPC));
    let synced = fs.sync();
    let shutdown = fs.shutdown("two-root-remount", u64::MAX);
    drop((dir, fs));
    let (held, orphans) = items_by_root(recorder.durable_shared(), temp);
    println!("TWO_ROOT_REMOUNT_SHUTDOWN fill_bytes={offset} sync={synced:?} shutdown={shutdown:?} \
        items_by_root={held:?} orphans={orphans}");
    assert_eq!((synced, shutdown.is_ok()), (Ok(()), true), "the sync and clean shutdown");
    assert!(held.len() == 2 && held[0].1 > 0 && orphans > 0, "no orphan left recorded at shutdown: {held:?}");

    let recorder = Arc::new(RecordingDevice::new(recorder.durable_image()).unwrap());
    btree::measurement::refuse_allocations(true);
    let remounted = BreenFs::mount_writable(Arc::new(Device(recorder.clone())),
        Arc::new(BufferCache::new(NoWait)), 149, 1);
    btree::measurement::refuse_allocations(false);
    let (held, orphans) = items_by_root(recorder.durable_shared(), temp);
    println!("TWO_ROOT_REMOUNT mount={:?} items_by_root={held:?} orphans={orphans}", remounted.as_ref().err());
    let fs = remounted.expect("the writable remount");
    assert!(held.len() == 2 && held[0].1 > 0 && orphans > 0, "the remount dropped the orphan: {held:?}");
    let later = fs.create(2, b"later", NewNode::Regular { attrs: InodeAttrs::new(0o600, 0, 0) }).map(|_| ());
    assert_ne!(later, Err(Errno(EROFS)), "the remount is not writable");

    let dir = fs.open(2).unwrap();
    assert_eq!(fs.unlink_file(2, b"fill", &|_, _| Ok(())), Some(Ok(())));
    fs.sync().unwrap();
    let (held, orphans) = items_by_root(recorder.durable_shared(), temp);
    assert!(held[0].1 > 0 && orphans > 0, "a two-ROOT publication took the orphan: {held:?}");
    assert_eq!(control(fs.as_ref(), &dir, SNAPSHOT_DELETE, b"frozen", 0), Ok(0));
    assert_eq!(status(fs.as_ref(), &dir).roots, 1);
    let mut publications = 0;
    let (mut held, mut orphans) = items_by_root(recorder.durable_shared(), temp);
    while (held[0].1, orphans) != (0, 0) && publications < 256 {
        fs.sync().unwrap();
        publications += 1;
        (held, orphans) = items_by_root(recorder.durable_shared(), temp);
    }
    measurement::refuse_pricing(None);
    println!("TWO_ROOT_REMOUNT_SERVICE publications={publications} items_by_root={held:?} orphans={orphans}");
    assert_eq!((held[0].1, orphans), (0, 0), "the service did not reclaim the orphan: {held:?}");
    fs.shutdown("two-root-remount", u64::MAX).unwrap();
}

// DEV-259(4), #3542 review Minor: R0 is pinned, in value and in effect. Its
// units at heights (0, 0), (1, 1), (2, 1) and (2, 2) are 7, 100, 139 and
// 265. One unit above R0 on the 1,800-extent orphan (heights (2, 1)), the
// volume mounts writable, and no cleanup step fits above R0: each cut the
// worker installs keeps R0 and mounts writable. A service that ignored R0
// would take a step there and install a cut below it.
#[test]
fn cleanup_service_keeps_r0_one_unit_above_it() {
    use crate::breenfs::reserve::{single_root_service_floor, Stock};
    let pinned = [(0, 0, 7), (1, 1, 100), (2, 1, 139), (2, 2, 265)];
    for (fs_height, space_height, units) in pinned {
        assert_eq!(single_root_service_floor(fs_height, space_height).unwrap(), Stock { blocks: 4 * units, units },
            "R0 at heights ({fs_height}, {space_height})");
    }
    let recorder = Arc::new(RecordingDevice::new(recovery_space_image("orphan-140")).unwrap());
    let start = orphan_cut(recorder.durable_shared());
    assert_eq!((start.units, start.r0, start.extents), (140, 139, 1800));
    let fs = BreenFs::mount_writable(Arc::new(Device(recorder.clone())), Arc::new(BufferCache::new(NoWait)), 149, 1)
        .unwrap_or_else(|error| panic!("{start:?} does not mount writable: {error:?}"));
    for pass in 1..=4 {
        measurement::service_at(&fs, pass * COMMIT_INTERVAL_NS).unwrap();
        let crashed = crash_cut(&recorder);
        let cut = cut_on(crashed.as_ref());
        assert!(cut.units >= cut.r0, "pass {pass} installed {cut:?}, below R0");
        match BreenFs::mount_writable(crashed, Arc::new(BufferCache::new(NoWait)), 149, 1) {
            Ok(remounted) => remounted.shutdown("r0-edge", u64::MAX).unwrap(),
            Err(error) => panic!("pass {pass}: {cut:?} does not mount writable: {error:?}"),
        }
    }
    fs.shutdown("r0-edge", u64::MAX).unwrap();
}

// DEV-241(3), ledger line 835: deleting the last additional ROOT is a
// transition into the single-root contract. With four COW units, main's
// exact delete installs (4,080 blocks, 0 units), a cut that writable
// recovery under the contract rejects. The successor's R0 is 100 units
// (FS and SPACE at level 1), which a release that leaves no DEAD node keeps
// (#3576): refused at 100, exact at 110.
#[test]
fn last_snapshot_delete_keeps_the_single_root_floor() {
    for (units, expected) in [(4, Err(Errno(ENOSPC))), (100, Err(Errno(ENOSPC))), (110, Ok(0))] {
        let path = std::env::temp_dir()
            .join(format!("breenfs-snapshot-ioctl-exit-{}-{units}.img", std::process::id()));
        let fixture = concat!(env!("CARGO_MANIFEST_DIR"),
            "/../breenfs-host-tests/tests/fixtures/snapshot_exit.py");
        let output = std::process::Command::new("python3")
            .arg(fixture).arg(&path).arg(units.to_string()).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let image = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        let recorder = Arc::new(RecordingDevice::new(image).unwrap());
        let before = recover::recover(&Device(recorder.clone()), false).unwrap();
        let fs = mount(Arc::new(Device(recorder.clone())));
        let dir = fs.open(2).unwrap();
        assert_eq!(status(fs.as_ref(), &dir).roots, 2);
        assert_eq!(control(fs.as_ref(), &dir, SNAPSHOT_DELETE, b"kept", 0), expected, "{units} units");
        let after = recover::recover(&Device(recorder.clone()), false).unwrap();
        if expected.is_err() {
            assert_eq!(status(fs.as_ref(), &dir).roots, 2);
            assert_eq!((after.generation, after.space_root), (before.generation, before.space_root));
            let kept = named(cold(&recorder), b"kept", false).unwrap();
            assert_eq!(status(kept.as_ref(), &kept.open(2).unwrap()).roots, 2);
            kept.shutdown("snapshot-exit", u64::MAX).unwrap();
        } else {
            assert_eq!(status(fs.as_ref(), &dir).roots, 1);
            assert!(after.generation > before.generation);
            // The single-root successor opens writable under the contract.
            mount(cold(&recorder)).shutdown("snapshot-exit", u64::MAX).unwrap();
        }
        fs.shutdown("snapshot-exit", u64::MAX).unwrap();
    }
}

// #3542 review: with edits in the open generation, the last-snapshot delete
// publishes that generation before its settled trial. It must not first
// write back unrelated dirty mappings, whose ordinary grants the two-ROOT
// exact gate refuses here (FREE equals the global reserve), when the
// deletion's own single-root successor is funded.
#[test]
fn last_snapshot_delete_does_not_write_back_unrelated_mappings() {
    let path = std::env::temp_dir()
        .join(format!("breenfs-snapshot-exit-mapped-{}.img", std::process::id()));
    let fixture = concat!(env!("CARGO_MANIFEST_DIR"),
        "/../breenfs-host-tests/tests/fixtures/snapshot_exit.py");
    let output = std::process::Command::new("python3")
        .arg(fixture).arg(&path).arg("1000").output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let image = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    let recorder = Arc::new(RecordingDevice::new(image).unwrap());
    let fs = mount(Arc::new(Device(recorder.clone())));
    let dir = fs.open(2).unwrap();
    assert_eq!(fs.statfs().unwrap().available_blocks, 0);
    let fill = fs.open(fs.lookup(2, b"fill").unwrap()).unwrap();
    fs.mapping_io(&fill).unwrap().publish(&mut |_| Ok(())).unwrap();
    fill.map.shared_stores(&[0x72; 4096], false);
    assert!(fill.map.has_dirty());
    // A release, admitted at no ordinary headroom, leaves the open
    // generation with an edit.
    assert_eq!(fs.unlink_file(2, b"next", &|_, _| Ok(())), Some(Ok(())));
    assert_eq!(control(fs.as_ref(), &dir, SNAPSHOT_DELETE, b"kept", 0), Ok(0));
    assert_eq!(status(fs.as_ref(), &dir).roots, 1);
    assert!(fill.map.has_dirty(), "the delete wrote back an unrelated mapping");
    fill.map.shared_stores(&[], false);
    drop(fill);
    let _ = fs.shutdown("snapshot-exit-mapped", u64::MAX);
}

#[test]
fn create_and_clone_are_fsync_class_and_delete_refuses_live_roots() {
    let recorder = Arc::new(RecordingDevice::new(crate::model::image()).unwrap());
    let device = Arc::new(Device(recorder.clone()));
    let fs = mount(device.clone());
    let dir = fs.open(2).unwrap();
    let ino = fs.create(2, b"file", NewNode::Regular { attrs: InodeAttrs::new(0o644, 0, 0) }).unwrap();
    let file = fs.open(ino).unwrap();
    write(fs.as_ref(), &file, b"before");
    assert!(fs.dirty_bytes() > 0);
    control(fs.as_ref(), &dir, SNAPSHOT_CREATE, b"frozen", SNAPSHOT_READ_ONLY).unwrap();
    assert_eq!(fs.dirty_bytes(), 0);
    // A separate stopped image must contain both the data and the new ROOT.
    let frozen = named(cold(&recorder), b"frozen", false).unwrap();
    let mut bytes = [0; 6];
    frozen.read(&frozen.open(ino).unwrap(), 0, &mut bytes).unwrap();
    assert_eq!(&bytes, b"before");
    assert_eq!(status(frozen.as_ref(), &frozen.open(2).unwrap()).flags, SNAPSHOT_READ_ONLY);
    control(fs.as_ref(), &dir, SNAPSHOT_CREATE, b"clone", 0).unwrap();
    write(fs.as_ref(), &file, b"after!");
    fs.sync().unwrap();
    assert_eq!(control(fs.as_ref(), &dir, SNAPSHOT_DELETE, b"default", 0), Err(Errno(EBUSY)));
    let reader = named(device.clone(), b"frozen", false).unwrap();
    let held = reader.open(ino).unwrap();
    assert_eq!(control(fs.as_ref(), &dir, SNAPSHOT_DELETE, b"frozen", 0), Err(Errno(EBUSY)));
    reader.shutdown("snapshot-reader", u64::MAX).unwrap();
    drop(reader);
    assert_eq!(control(fs.as_ref(), &dir, SNAPSHOT_DELETE, b"frozen", 0), Err(Errno(EBUSY)));
    drop(held);
    control(fs.as_ref(), &dir, SNAPSHOT_DELETE, b"frozen", 0).unwrap();
    assert_eq!(named(cold(&recorder), b"frozen", false).err(), Some(Errno(ENOENT)));
    assert_eq!(status(fs.as_ref(), &dir).roots, 2);
    drop((dir, file, fs));
    let clone = named(device.clone(), b"clone", true).unwrap();
    let file = clone.open(ino).unwrap();
    clone.read(&file, 0, &mut bytes).unwrap();
    assert_eq!(&bytes, b"before");
    write(clone.as_ref(), &file, b"clone!");
    clone.sync().unwrap();
    let original = named(cold(&recorder), b"default", false).unwrap();
    original.read(&original.open(ino).unwrap(), 0, &mut bytes).unwrap();
    assert_eq!(&bytes, b"after!");
}

#[test]
fn reaper_waits_for_policy_then_drains_across_commits_and_never_reaps_at_shutdown() {
    let disk = Disk { bytes: Mutex::new(vec![0; 64 * 1024 * 1024]), writable: true };
    let sb = Superblock { fs_uuid: [0xf4; 16], generation: 1, slot: 1, total_blocks: 16384,
        global_reserve: 4096, next_root_id: 2, ..Superblock::default() };
    let mut committer = Committer::format(sb.clone());
    let mut files = Files::format(DeviceStore(&disk), &sb).unwrap();
    let sb = files.fsync(&disk, &mut committer).unwrap();
    let mut files = Files::new(DeviceStore(&disk), &sb, 1, true).unwrap();
    let trash = files.snapshot(b"trash", false).unwrap();
    let sb = files.fsync(&disk, &mut committer).unwrap();
    let mut files = Files::new(DeviceStore(&disk), &sb, trash, true).unwrap();
    for n in 0..1200 {
        files.create(2, format!("file-{n:04}").as_bytes(), 0o644, Time::default()).unwrap();
    }
    files.fsync(&disk, &mut committer).unwrap();
    drop(files);
    let recorder = Arc::new(RecordingDevice::new(disk.bytes.into_inner().unwrap()).unwrap());
    let device = Arc::new(Device(recorder.clone()));
    let fs = mount(device.clone());
    fs.init_service().unwrap();
    let dir = fs.open(2).unwrap();
    control(fs.as_ref(), &dir, SNAPSHOT_DELETE, b"trash", 0).unwrap();
    let deleted = status(fs.as_ref(), &dir);
    assert!(deleted.dead_remaining > 0, "delete must retain the DEAD frontier");
    assert_eq!(named(cold(&recorder), b"trash", false).err(), Some(Errno(ENOENT)));
    assert!(!measurement::service_at(&fs, 0).unwrap().0, "delete must wait for policy");
    // Even a due final shutdown commit must leave the frontier intact.
    fs.shutdown("snapshot-reaper", u64::MAX).unwrap();
    assert_eq!(status(fs.as_ref(), &dir).dead_remaining, deleted.dead_remaining);
    drop((dir, fs));
    let fs = mount(device);
    let dir = fs.open(2).unwrap();
    assert_eq!(status(fs.as_ref(), &dir).dead_remaining, deleted.dead_remaining);
    assert!(!measurement::service_at(&fs, 0).unwrap().0);
    let mut generations = 0;
    for _ in 0..128 {
        if status(fs.as_ref(), &dir).dead_remaining == 0 { break; }
        assert!(measurement::service_at(&fs, COMMIT_INTERVAL_NS).unwrap().0);
        generations += 1;
    }
    assert!(generations > 1, "fixture must span the per-commit reaper budget");
    assert_eq!(status(fs.as_ref(), &dir).dead_remaining, 0);
    let sb = recover::recover(cold(&recorder).as_ref(), false).unwrap();
    assert!(!recover::space_items(&DeviceStore(cold(&recorder).as_ref()), &sb).unwrap()
        .iter().any(|(k, _)| k.item_type == format::DEAD));
}

#[test]
fn snapshot_mutation_gate_requires_sys_admin_but_status_does_not() {
    let source = include_str!("../../../kernel/src/syscall/ioctl.rs");
    let gate = source.split("if let Some(node) = node {").nth(1).unwrap()
        .split("return match node.filesystem.ioctl").next().unwrap();
    assert!(gate.contains("SCRUB_START | SCRUB_CANCEL | SNAPSHOT_CREATE | SNAPSHOT_DELETE"));
    assert!(gate.contains("&& require(Operation::Administer).is_err()"));
    assert!(gate.contains("return SyscallResult::Err(EPERM)"));
    assert!(!gate.contains("SNAPSHOT_STATUS"));
}

#[test]
fn snapshot_stream_compares_named_roots_through_the_vfs_adapter() {
    use breenfs_host_tests::{compare, model::Model, stream::{snapshot_seed, Stream}, *};
    let device = Arc::new(RecordingDevice::new(crate::model::image()).unwrap());
    let mut fs = TraitAdapter::new(device);
    let mut model = Model::new();
    for (index, op) in Stream::new(snapshot_seed(0x2414)).take(32).enumerate() {
        assert_eq!(fs.execute(&op), model.execute(&op), "op={index}: {op:?}");
        if op.action == Action::Remount || index == 17 {
            assert!(compare(&model, &fs).unwrap().is_empty(), "op={index}: {op:?}");
        }
        if index == 17 {
            assert!(fs.roots().unwrap().len() >= 4);
            for driver in [&mut fs as &mut dyn Fs, &mut model as &mut dyn Fs] {
                driver.select_root(b"clone").unwrap();
                driver.execute(&Operation { at: op.at, action: Action::Write {
                    ino: 16, offset: 0, bytes: b"clone diverges".to_vec(),
                }}).unwrap();
                driver.select_root(b"default").unwrap();
            }
            assert!(compare(&model, &fs).unwrap().is_empty());
        }
    }
}
