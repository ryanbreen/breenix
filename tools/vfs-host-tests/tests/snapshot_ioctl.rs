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
fn write(fs: &dyn FileSystem, node: &VNode, bytes: &[u8]) {
    fs.write(node, WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: false }, bytes).unwrap();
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
        assert_eq!(stats.available_blocks, stats.free_blocks - 4096);
        // With a second ROOT installed, foreground writes retain the same
        // exact block admission after a cold writable mount too.
        let writable = mount(cold(&recorder));
        write(writable.as_ref(), &writable.open(file).unwrap(), b"later");
        writable.sync().unwrap();
        let stats = writable.statfs().unwrap();
        assert_eq!(stats.available_blocks, stats.free_blocks - 4096);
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

fn recovery_fixture(kind: &str) -> Arc<RecordingDevice> {
    let path = std::env::temp_dir().join(format!("breenfs-{kind}-{}.img", std::process::id()));
    let fixture = concat!(env!("CARGO_MANIFEST_DIR"),
        "/../breenfs-host-tests/tests/fixtures/recovery_space.py");
    let output = std::process::Command::new("python3")
        .arg(fixture).arg(&path).arg(kind).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let image = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    Arc::new(RecordingDevice::new(image).unwrap())
}

fn installed_stock(recorder: &Arc<RecordingDevice>) -> (u64, u64) {
    let device = Device(recorder.clone());
    let sb = recover::recover(&device, false).unwrap();
    let files = Files::new(DeviceStore(&device), &sb, 1, false).unwrap();
    (files.free_capacity().1, files.single_root_floor().unwrap().units)
}

#[test]
fn single_root_worker_cannot_reap_away_last_units() {
    let recorder = recovery_fixture("dead-edge");
    let fs = mount(Arc::new(Device(recorder.clone())));
    let dir = fs.open(2).unwrap();
    let (initial, _) = installed_stock(&recorder);
    assert_eq!(initial, 3);
    assert_eq!(status(fs.as_ref(), &dir).dead_remaining, 1);
    measurement::service_at(&fs, COMMIT_INTERVAL_NS).unwrap();
    assert_eq!(status(fs.as_ref(), &dir).dead_remaining, 1);
    assert!(installed_stock(&recorder).0 >= initial);
}

#[test]
fn single_root_low_stock_allows_productive_release_only() {
    let recorder = recovery_fixture("unlink-edge");
    let fs = mount(Arc::new(Device(recorder.clone())));
    assert_eq!(installed_stock(&recorder), (14, 23));
    let stats = fs.statfs().unwrap();
    assert_eq!(stats.available_blocks, 0);
    let ino = fs.lookup(2, b"next").unwrap();
    let pin = fs.open(ino).unwrap();
    assert_eq!(fs.unlink_file(2, b"next", &|_, _| Ok(())), Some(Err(Errno(ENOSPC))));
    assert_eq!(fs.lookup(2, b"next").unwrap(), pin.ino);
    assert_eq!(fs.getattr(pin.ino).unwrap().nlink, 1);
    let mut content = [0; 32];
    assert_eq!(fs.read(&pin, 0, &mut content).unwrap(), content.len());
    assert_eq!(content, [b'A'; 32]);
    assert_eq!(fs.create(2, b"no-space", NewNode::Regular {
        attrs: InodeAttrs::new(0o644, 0, 0),
    }), Err(Errno(ENOSPC)));
    assert_eq!(fs.unlink_file(2, b"fill", &|_, _| Ok(())), Some(Ok(())));
    assert_eq!(fs.lookup(2, b"fill"), Err(Errno(ENOENT)));
    fs.sync().unwrap();
    let (units, floor) = installed_stock(&recorder);
    assert!(units >= floor && units > 14, "only {units} units against floor {floor}");
    assert_eq!(fs.unlink_file(2, b"next", &|_, _| Ok(())), Some(Ok(())));
    drop(pin);
    fs.shutdown("unlink-edge", u64::MAX).unwrap();
}

// DEV-241(3), ledger line 835: deleting the last additional ROOT is a
// transition into the single-root contract. With four COW units, main's
// exact delete installs (4,080 blocks, 0 units), a cut that writable
// recovery under the contract rejects. With enough units it stays exact.
#[test]
fn last_snapshot_delete_keeps_the_single_root_floor() {
    for (units, expected) in [(4, Err(Errno(ENOSPC))), (70, Ok(0)), (512, Ok(0))] {
        let path = std::env::temp_dir()
            .join(format!("breenfs-snapshot-exit-{}-{units}.img", std::process::id()));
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
            let (units, floor) = installed_stock(&recorder);
            assert!(units >= floor, "installed {units} units against floor {floor}");
            // The single-root successor opens writable under the contract.
            mount(cold(&recorder)).shutdown("snapshot-exit", u64::MAX).unwrap();
        }
        fs.shutdown("snapshot-exit", u64::MAX).unwrap();
    }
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
fn snapshot_mutation_gate_requires_root_but_status_does_not() {
    let source = include_str!("../../../kernel/src/syscall/ioctl.rs");
    let gate = source.split("if let Some(node) = node {").nth(1).unwrap()
        .split("return match node.filesystem.ioctl").next().unwrap();
    assert!(gate.contains("SCRUB_START | SCRUB_CANCEL | SNAPSHOT_CREATE | SNAPSHOT_DELETE"));
    assert!(gate.contains("sys_geteuid(), SyscallResult::Ok(0)"));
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
