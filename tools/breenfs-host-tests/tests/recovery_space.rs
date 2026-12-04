use breenfs_host_tests::{
    btree,
    commit::DeviceStore,
    format::{self, Inode, Root, Superblock, BLOCK_SIZE},
    ops::{self, Files},
    recording::RecordingDevice,
    recover,
};
use std::{fs, process::Command};

#[path = "../src/test_image.rs"]
mod test_image;

fn fixture(kind: &str) -> RecordingDevice {
    let path = std::env::temp_dir().join(format!(
        "breenfs-recovery-space-{}-{kind}.img", std::process::id(),
    ));
    let generator = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/recovery_space.py");
    let generated = Command::new("python3").arg(generator).arg(&path).arg(kind).output().unwrap();
    assert!(generated.status.success(), "{generated:?}");
    let image = fs::read(&path).unwrap();
    fs::remove_file(path).unwrap();
    RecordingDevice::new(image).unwrap()
}

fn finish(device: &RecordingDevice) -> Superblock {
    // Check-first seam: use the unchanged writable recovery entry on main.
    recover::recover(device, true).expect("the funded recovery must complete")
}

fn file<'a>(device: &'a RecordingDevice, sb: &Superblock, id: u64) -> Files<'a, DeviceStore<'a>> {
    Files::new(DeviceStore(device), sb, id, false).unwrap()
}

fn root(device: &RecordingDevice, sb: &Superblock, id: u64) -> Root {
    let bytes = btree::search(&DeviceStore(device), sb.space_root,
        ops::key(0xffff_ffff_ffff_ff10, format::ROOT, id)).unwrap().unwrap();
    Root::decode(&bytes).unwrap()
}

fn extent_count(device: &RecordingDevice, sb: &Superblock, root_id: u64, ino: u64) -> usize {
    let store = DeviceStore(device);
    let root = root(device, sb, root_id);
    btree::range(&store, root.root, ops::key(ino, format::EXTENT, 0),
        ops::key(ino, format::EXTENT, u64::MAX)).unwrap().len()
}

fn check_contents(device: &RecordingDevice, files: &Files<'_, DeviceStore<'_>>, ino: u64) {
    let mut read = [0; BLOCK_SIZE];
    assert_eq!(files.read(device, ino, 0, &mut read).unwrap(), BLOCK_SIZE);
    assert_eq!(read, [b'A'; BLOCK_SIZE]);
}

#[test]
fn large_orphan_completes_from_1024_units() {
    let disk = fixture("orphan");
    let before = recover::recover(&disk, false).unwrap();
    let original = file(&disk, &before, 1);
    assert_eq!(original.free_capacity(), (4096, 1024));
    assert!(original.has_orphans());
    let victim = btree::search(&DeviceStore(&disk), root(&disk, &before, 1).root,
        ops::key(16, format::INODE, 0)).unwrap().unwrap();
    assert_eq!(Inode::decode(&victim).unwrap().nblocks, 1800);
    assert_eq!(extent_count(&disk, &before, 1, 16), 1800);

    let after = finish(&disk);
    let completed = file(&disk, &after, 1);
    assert!(!completed.has_orphans());
    assert!(completed.inode(16).is_err());
    assert_eq!(extent_count(&disk, &after, 1, 16), 0);
    assert_eq!(completed.inode(18).unwrap(), original.inode(18).unwrap());
    check_contents(&disk, &completed, 18);
    assert_eq!(recover::recover(&disk, false).unwrap(), after);
    test_image::check(&disk.durable_image(), "orphan");
}

#[test]
fn linked_trim_completes_on_detached_writable_root() {
    let disk = fixture("trim");
    let before = recover::recover(&disk, false).unwrap();
    let original = file(&disk, &before, 2);
    assert_eq!(original.pending_trim(16), Some(BLOCK_SIZE as u64));
    assert_eq!(original.inode(16).unwrap().nblocks, 40);
    assert_eq!(extent_count(&disk, &before, 2, 16), 40);

    let after = finish(&disk);
    let completed = file(&disk, &after, 2);
    assert_eq!(completed.pending_trim(16), None);
    assert_eq!(completed.inode(16).unwrap().size, BLOCK_SIZE as u64);
    assert_eq!(completed.inode(16).unwrap().nblocks, 1);
    assert_eq!(extent_count(&disk, &after, 2, 16), 1);
    assert_eq!(after.ro_compat & format::RO_COMPAT_TRIM, 0);
    check_contents(&disk, &completed, 16);
    assert_eq!(recover::recover(&disk, false).unwrap(), after);
    test_image::check(&disk.durable_image(), "trim");
}
