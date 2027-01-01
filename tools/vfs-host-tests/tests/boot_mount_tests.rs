use crate::fs::attrs::Kuid;
use crate::{errno::Errno, syscall_errno::*};

/// The flags of the mount that holds `path`.
fn flags(path: &str) -> crate::attrs::MountFlags {
    use crate::statfs_support::mount;
    mount::flags_on(mount::find_mount(path).unwrap()).unwrap()
}

#[test]
fn probe_mounts_ext2_and_refuses_zeroed_disk() {
    use crate::format::{probe_mount, BootMount};
    let disk = crate::host_mounts::Fixture::new();
    let device = disk.device_image();
    let fs = probe_mount(&[crate::ext2_format::FORMAT], device, BootMount::Root).unwrap();
    assert_eq!(fs.kind().unwrap(), "ext2");
    let root = fs.root().unwrap();
    assert_eq!(
        fs.getattr(root).unwrap().kind,
        crate::vfs::NodeKind::Directory
    );
    let ino = fs
        .create(
            root,
            b"probed",
            crate::vfs::NewNode::Regular {
                attrs: crate::attrs::InodeAttrs::new(0o640, 0, 0),
            },
        )
        .unwrap();
    let node = fs.open(ino).unwrap();
    fs.write(
        &node,
        crate::vfs::WriteReq {
            at: crate::vfs::WriteAt::Offset(0),
            limit: u64::MAX,
            clear_setid: false,
        },
        b"magic selected mount",
    )
    .unwrap();
    let mut bytes = [0; 20];
    assert_eq!(fs.read(&node, 0, &mut bytes).unwrap(), 20);
    assert_eq!(&bytes, b"magic selected mount");
    let zero = crate::host_mounts::zeroed_device();
    assert!(matches!(
        probe_mount(&[crate::ext2_format::FORMAT], zero, BootMount::Home),
        Err(Errno(ENODEV))
    ));
}

// Exercise the boot planner on real superblocks and a GPT-backed disk. The
// host publishes the selected filesystems to the same registry as /proc/mounts.
#[path = "../../../kernel/src/fs/vfs/boot.rs"]
pub(crate) mod boot;
#[path = "../../../kernel/src/block/boot_mount.rs"]
mod selection;

use crate::{
    block::{cache::BufferCache, write_policy::Fence, BlockDevice, BlockError, HardwareDisk},
    breenfs::{
        commit::{Committer, DeviceStore},
        format::Superblock,
        ops::Files,
        probe as breenfs_probe,
        vfs::BreenFs,
    },
    format::{BootMount, Format},
    gpt, intent, partition,
    statfs_support::mount,
    vfs::NewNode,
};
use std::sync::Arc;

const TEST: &str = "01234567-89ab-cdef-1020-304050607080";
const SYSTEM: &str = "11234567-89ab-cdef-1020-304050607080";
const HOME: &str = "21234567-89ab-cdef-1020-304050607080";
const NEW_SYSTEM: &str = "31234567-89ab-cdef-1020-304050607080";
const NEW_HOME: &str = "41234567-89ab-cdef-1020-304050607080";
const ABSENT: &str = "51234567-89ab-cdef-1020-304050607080";

const MIGRATION: &[(&str, &str, bool)] = &[
    (SYSTEM, "/migrate/ext2-system", false),
    (HOME, "/migrate/ext2-home", false),
    (TEST, "/", false),
    (NEW_SYSTEM, "/migrate/system", true),
    (NEW_HOME, "/migrate/home", true),
];
const CUTOVER: &[(&str, &str, bool)] = &[(NEW_SYSTEM, "/", true), (NEW_HOME, "/home", true)];
const RESCUE: &[(&str, &str, bool)] = &[(SYSTEM, "/", false), (HOME, "/home", false)];

fn captured(lines: &[(&str, &str, bool)]) -> intent::Captured {
    let mut payload = String::from(if lines == CUTOVER || lines == RESCUE {
        "BREENIX-BOOT 3\ntarget persistent\n"
    } else if lines == MIGRATION {
        "BREENIX-BOOT 3\ntarget persistent-migrate\n"
    } else {
        "BREENIX-BOOT 3\ntarget default\n"
    });
    for (guid, path, rw) in lines {
        payload.push_str(&format!(
            "mount {guid} {path} {}\n",
            if *rw { "rw" } else { "ro" }
        ));
    }
    if lines == CUTOVER {
        payload.push_str("userland install-42\n");
    }
    intent::parse(payload.as_bytes()).unwrap()
}

fn uuid(guid: &str) -> [u8; 16] {
    let bytes: String = guid.chars().filter(|&ch| ch != '-').collect();
    core::array::from_fn(|i| u8::from_str_radix(&bytes[i * 2..i * 2 + 2], 16).unwrap())
}

fn ext2(guid: &str) -> Box<dyn BlockDevice> {
    let fixture = crate::host_mounts::Fixture::new();
    let device = fixture.device_image();
    let mut sector = [0; 512];
    device.read_block(2, &mut sector).unwrap();
    sector[104..120].copy_from_slice(&uuid(guid));
    device.write_block(2, &sector).unwrap();
    device
}

/// The same bytes in blocks of 4096.
struct Large(Box<dyn BlockDevice>);

impl BlockDevice for Large {
    fn block_size(&self) -> usize { 4096 }
    fn num_blocks(&self) -> u64 { self.0.num_blocks() / 8 }
    fn flush(&self) -> Result<(), BlockError> { self.0.flush() }
    fn read_block(&self, block: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        assert_eq!(buf.len(), 4096);
        self.0.read_blocks(block * 8, 8, buf)
    }
    fn write_block(&self, block: u64, buf: &[u8]) -> Result<(), BlockError> {
        assert_eq!(buf.len(), 4096);
        self.0.write_blocks(block * 8, 8, buf)
    }
}

#[test]
fn ext2_is_known_on_a_disk_with_blocks_of_4096_bytes() {
    let disk = Large(ext2(HOME));
    assert_eq!((crate::ext2_format::FORMAT.probe)(&disk), Ok(true));
    assert_eq!((crate::ext2_format::FORMAT.uuid)(&disk), Ok(uuid(HOME)));
}

const BREENFS_BLOCKS: u64 = 16_384;
const BREENFS_SECTORS: u64 =
    BREENFS_BLOCKS * (crate::breenfs::format::BLOCK_SIZE / gpt::SECTOR) as u64;

#[derive(Clone, Default)]
struct SparseBreenFsDisk(Arc<std::sync::Mutex<std::collections::BTreeMap<u64, [u8; gpt::SECTOR]>>>);

impl BlockDevice for SparseBreenFsDisk {
    fn identity(&self) -> usize { Arc::as_ptr(&self.0) as usize }

    fn block_size(&self) -> usize {
        gpt::SECTOR
    }

    fn num_blocks(&self) -> u64 {
        BREENFS_SECTORS
    }

    fn read_block(&self, sector: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        if sector >= self.num_blocks() {
            return Err(BlockError::OutOfBounds);
        }
        if let Some(data) = self.0.lock().unwrap().get(&sector) {
            buf.copy_from_slice(data);
        } else {
            buf.fill(0);
        }
        Ok(())
    }

    fn write_block(&self, sector: u64, buf: &[u8]) -> Result<(), BlockError> {
        if sector >= self.num_blocks() {
            return Err(BlockError::OutOfBounds);
        }
        self.0.lock().unwrap().insert(sector, buf.try_into().unwrap());
        Ok(())
    }

    fn flush(&self) -> Result<(), BlockError> {
        Ok(())
    }
}

fn breenfs(guid: &str) -> Box<dyn BlockDevice> {
    let disk = Box::new(SparseBreenFsDisk::default());
    let sb = Superblock {
        fs_uuid: uuid(guid),
        generation: 1,
        slot: 1,
        total_blocks: BREENFS_BLOCKS,
        global_reserve: 32,
        next_root_id: 2,
        ..Superblock::default()
    };
    let mut files = Files::format(DeviceStore(disk.as_ref()), &sb).unwrap();
    files
        .fsync(disk.as_ref(), &mut Committer::format(sb))
        .unwrap();
    disk
}

fn formats() -> [Format; 2] {
    [
        crate::ext2_format::FORMAT,
        Format {
            kind: "breenfs",
            probe: breenfs_probe::probe,
            uuid: breenfs_probe::uuid,
            mount: |device, target| {
                let BootMount::Explicit(point) = target else {
                    unreachable!()
                };
                let cache = Arc::new(BufferCache::new(crate::read_conformance::NoWait));
                let fs = if point.flags.read_only {
                    BreenFs::mount(device.into(), cache, point.id, 1)?
                } else {
                    BreenFs::mount_writable(device.into(), cache, point.id, 1)?
                };
                Ok(fs)
            },
        },
    ]
}

/// Field 3 of the mountinfo line for the mount at `path`.
fn mountinfo_device(path: &str) -> String {
    let text = String::from_utf8(crate::mount_ops::info(0, b"/").unwrap()).unwrap();
    let rows: Vec<Vec<_>> = text.lines().map(|line| line.split(' ').collect()).collect();
    rows.iter().find(|row| row[4] == path).unwrap()[2].to_owned()
}

/// What stat(2) shows for `node`, printed as mountinfo prints it.
fn stat_device(node: &crate::vfs::VNode) -> String {
    let (major, minor) = crate::vfs::mountinfo::device_numbers(crate::vfs::device_number(node.mount, node.ino));
    format!("{major}:{minor}")
}

#[test]
fn persistent_root_is_writable_with_existing_data_binds() {
    let _registry = crate::statfs_support::TEST_MOUNTS.lock();
    let payload = format!("BREENIX-BOOT 3\ntarget persistent\ncmdline persistent_root=rw\nmount {NEW_SYSTEM} / rw\nuserland install-42\n");
    let intent = intent::parse(payload.as_bytes()).unwrap();
    let disk = cutover_system();
    let line = boot::prepare_mounts(Some(&intent), &formats(), |_, _, _| Ok(Box::new((*disk).clone())))
        .unwrap().unwrap().pop().unwrap();
    let id = mount::allocate_id().unwrap();
    let point = line.point(id, None, None);
    let root = line.mount(&formats(), &point).unwrap();
    assert_eq!(root.read_only(), Ok(false));
    assert!(!flags("/generation").read_only);
    assert!(std::str::from_utf8(&mount::mounts_text(0, b"/").unwrap()).unwrap().lines()
        .any(|line| line == "gen-install-42 / breenfs rw 0 0"));
    // The generation stands for the disk there alone.
    assert!(std::str::from_utf8(&crate::mount_ops::info(0, b"/").unwrap()).unwrap().lines()
        .all(|line| line.contains(" - breenfs /dev/test rw")));
    let base = root.root().unwrap();
    let etc = root.lookup(base, b"etc").unwrap();
    let Some(mount::Entered::Fs(etc_id, source)) = mount::enter((id, etc)) else {
        panic!("the original /etc must keep its bind");
    };
    let shared = mount::filesystem(etc_id).unwrap();
    let file = || NewNode::Regular { attrs: crate::attrs::InodeAttrs::new(0o644, 0, 0) };
    let root_file = root.create(base, b"root-write", file()).unwrap();
    let etc_file = shared.create(source, b"etc-write", file()).unwrap();
    let marker = root.open(root.lookup(base, b"generation").unwrap()).unwrap();
    let root_node = root.open(root_file).unwrap();
    let etc_node = shared.open(etc_file).unwrap();
    // One writer serves both trees, and link(2) does not cross between them.
    assert_eq!(root_node.mount, etc_node.mount);
    assert_eq!(mountinfo_device("/"), stat_device(&root_node));
    assert_ne!(stat_device(&root_node), stat_device(&etc_node));
    for path in ["/root", "/etc", "/var", "/opt", "/srv", "/tmp", "/run"] {
        assert_eq!(mountinfo_device(path), stat_device(&etc_node), "{path}");
    }
    let mut bytes = [0; 2];
    assert_eq!(root.read(&marker, 0, &mut bytes), Ok(2));
    assert_eq!(&bytes, b"os");
    let write = || crate::vfs::WriteReq {
        at: crate::vfs::WriteAt::Offset(0), limit: u64::MAX, clear_setid: false
    };
    root.write(&root_node, write(), b"os").unwrap();
    shared.write(&etc_node, write(), b"ok").unwrap();
    root.sync().unwrap();
    root.check_live().unwrap();
    let sb = crate::breenfs::recover::recover(disk.as_ref(), false).unwrap();
    let os = Files::new(DeviceStore(disk.as_ref()), &sb, 2, false).unwrap();
    let default = Files::new(DeviceStore(disk.as_ref()), &sb, 1, false).unwrap();
    let mut check = |files: &Files<'_, _>, dir, name: &[u8], expected: &[u8]| {
        let ino = files.lookup(dir, name).unwrap();
        assert_eq!(files.read(disk.as_ref(), ino, 0, &mut bytes).unwrap(), 2);
        assert_eq!(&bytes, expected);
    };
    check(&os, 2, b"root-write", b"os");
    let etc = default.lookup(default.lookup(2, b".breenix-shared").unwrap(), b"etc").unwrap();
    check(&default, etc, b"etc-write", b"ok");
    for name in ["run", "tmp", "srv", "opt", "var", "etc", "root", "/"] {
        let path = if name == "/" { name.to_owned() } else { format!("/{name}") };
        mount::unmount(mount::find_mount(&path).unwrap(), true).unwrap();
    }
}

#[test]
fn persistent_root_with_rejected_journal_slot_mounts_read_only_with_data_binds() {
    use crate::breenfs::{commit, journal_apply, recover};

    let _registry = crate::statfs_support::TEST_MOUNTS.lock();
    let payload = format!("BREENIX-BOOT 3\ntarget persistent\ncmdline persistent_root=rw\nmount {NEW_SYSTEM} / rw\nuserland install-42\n");
    let intent = intent::parse(payload.as_bytes()).unwrap();
    let disk = cutover_system();
    let v1 = recover::recover(disk.as_ref(), false).unwrap();
    let mut v2 = journal_apply::add_region(disk.as_ref(), v1, 2048).unwrap().unwrap();
    v2.journal_start = v2.total_blocks - 1;
    for ring in 0..2 {
        v2.ring = ring;
        let block = commit::slot_block(v2.total_blocks, ring, v2.slot);
        commit::write_run(disk.as_ref(), block, &v2.encode()).unwrap();
    }
    let before = disk.0.lock().unwrap().clone();

    let line = boot::prepare_mounts(Some(&intent), &formats(), |_, _, _| Ok(Box::new((*disk).clone())))
        .unwrap().unwrap().pop().unwrap();
    let id = mount::allocate_id().unwrap();
    let point = line.point(id, None, None);
    let root = line.mount(&formats(), &point).expect("persistent root must mount read-only");
    assert_eq!(root.read_only(), Ok(true));
    assert!(flags("/generation").read_only);
    let base = root.root().unwrap();
    let marker = root.open(root.lookup(base, b"generation").unwrap()).unwrap();
    let mut bytes = [0; 2];
    assert_eq!(root.read(&marker, 0, &mut bytes), Ok(2));
    assert_eq!(&bytes, b"os");
    drop(marker);

    let file = NewNode::Regular { attrs: crate::attrs::InodeAttrs::new(0o644, 0, 0) };
    assert_eq!(root.create(base, b"root-write", file), Err(Errno(EROFS)));
    for name in ["run", "tmp", "srv", "opt", "var", "etc", "root"] {
        let cover = root.lookup(base, name.as_bytes()).unwrap();
        let Some(mount::Entered::Fs(bind_id, source)) = mount::enter((id, cover)) else {
            panic!("missing /{name} bind");
        };
        assert!(flags(&format!("/{name}")).read_only);
        let fs = mount::filesystem(bind_id).unwrap();
        assert_eq!(fs.create(source, b"bind-write", file), Err(Errno(EROFS)));
        mount::unmount(bind_id, true).unwrap();
    }
    mount::unmount(id, true).unwrap();
    assert!(*disk.0.lock().unwrap() == before, "read-only recovery changed the disk");
}

/// T-A4 (docs/metal/paired-generations.md 9): a draft mounted with the
/// `root-volume` source on the persistent writer, then unmounted through the
/// entry the umount syscall calls (`vfs::unmount`). A user of the mount refuses
/// the unmount before any change. With a bind of it, the first mount goes, and
/// the staging tree stays until the bind goes too. Then its custodies are
/// released: the draft can be deleted, another root attached, its inodes are gone
/// and the covered directory can be removed. `/` stays writable and committing.
#[test]
fn root_volume_unmount_releases_staging_custody() {
    use crate::{
        breenfs::{abi::*, mount::mount_root_volume, ops::STAGING_TREE},
        statfs_support::unmount::unmount,
        vfs::{NodeKind, Remove, WriteAt, WriteReq},
    };
    let _registry = crate::statfs_support::TEST_MOUNTS.lock();
    let payload = format!("BREENIX-BOOT 3\ntarget persistent\ncmdline persistent_root=rw\nmount {NEW_SYSTEM} / rw\nuserland install-42\n");
    let intent = intent::parse(payload.as_bytes()).unwrap();
    let disk = cutover_system();
    let line = boot::prepare_mounts(Some(&intent), &formats(), |_, _, _| Ok(Box::new((*disk).clone())))
        .unwrap().unwrap().pop().unwrap();
    let root_id = mount::allocate_id().unwrap();
    let point = line.point(root_id, None, None);
    let root = line.mount(&formats(), &point).unwrap();
    let base = root.root().unwrap();
    let request = |name: &[u8]| {
        let mut request = SnapshotRequest { flags: 0, name_len: name.len() as u32, name: [0; 256] };
        request.name[..name.len()].copy_from_slice(name);
        request
    };
    let ioctl = |code, request: &SnapshotRequest| {
        root.ioctl(&root.open(base).unwrap(), code, request as *const _ as u64)
    };
    ioctl(SNAPSHOT_CREATE, &request(b"draft.new")).unwrap();
    ioctl(SNAPSHOT_CREATE, &request(b"other.new")).unwrap();

    let run_id = mount::find_mount("/run").unwrap();
    let run = mount::filesystem(run_id).unwrap();
    let dir = |parent, name: &[u8], mode| {
        run.create(parent, name, NewNode::Directory { attrs: crate::attrs::InodeAttrs::new(mode, 0, 0) }).unwrap()
    };
    let breenix = dir(mount::root_inode(run_id).unwrap(), b"breenix", 0o040755);
    let paired = dir(breenix, b"paired", 0o040700);
    let stage = dir(paired, b"stage", 0o040755);
    let path = b"/run/breenix/paired/stage".to_vec();
    // The cache of names may keep the directory itself, so the mount gets a hold of its own.
    let custody = Arc::new(run.open(stage).unwrap());
    let held = Arc::downgrade(&custody);
    assert_eq!(
        mount_root_volume(b"draft.new", 1, path.clone(), (run_id, stage), (run_id, paired), custody.clone()),
        Err(EINVAL as u64),
        "a read-only root-volume mount"
    );
    mount_root_volume(b"draft.new", 0, path, (run_id, stage), (run_id, paired), custody).unwrap();
    let id = mount::find_mount("/run/breenix/paired/stage").unwrap();
    assert_ne!(id, run_id);
    assert!(std::str::from_utf8(&mount::mounts_text(0, b"/").unwrap()).unwrap().lines()
        .any(|line| line == "draft.new /run/breenix/paired/stage breenfs rw 0 0"));
    let Some(mount::Entered::Fs(entered, staged_root)) = mount::enter((run_id, stage)) else {
        panic!("the covered directory must enter the draft");
    };
    assert_eq!((entered, staged_root), (id, STAGING_TREE | 2));
    let draft = mount::filesystem(id).unwrap();
    let devices = ["/", "/run", "/run/breenix/paired/stage"].map(mountinfo_device);
    assert_eq!(devices.iter().collect::<std::collections::BTreeSet<_>>().len(), 3, "{devices:?}");
    assert_eq!(draft.getattr(draft.lookup(staged_root, b"generation").unwrap()).unwrap().kind, NodeKind::Regular);
    let staged_write = || {
        let ino = match draft.lookup(staged_root, b"staged") {
            Ok(ino) => ino,
            Err(_) => draft.create(staged_root, b"staged", NewNode::Regular {
                attrs: crate::attrs::InodeAttrs::new(0o100644, 0, 0),
            }).unwrap(),
        };
        let node = draft.open(ino).unwrap();
        draft.write(&node, WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: false }, b"staged")
            .map(|_| ())
    };
    staged_write().unwrap();
    // Only root may search the 0700 parent, so a non-root walk to the draft stops there.
    let user = crate::permissions::Credentials::user(1000, 1000);
    assert!(!user.may(run.getattr(paired).unwrap().attrs, 1));

    let pinned = mount::pin(id).unwrap();
    for flags in [0, 1] {
        assert_eq!(unmount(id, flags), Err(Errno(EBUSY)), "flags {flags}");
        assert_eq!(mount::find_mount("/run/breenix/paired/stage"), Some(id), "a busy unmount changes nothing");
    }
    staged_write().expect("still attached after a busy unmount");
    drop(pinned);
    // Defect: with the first mount gone the bind ended nothing, and the slot was never free.
    let beside = dir(paired, b"beside", 0o040755);
    let place = crate::mount_ops::Place {
        path: b"/run/breenix/paired/beside".to_vec(), cover: Some((run_id, beside)), parent: Some((run_id, paired)),
        custody: Some(run.open(beside).unwrap()), claim: None, on: None,
    };
    crate::mount_ops::bind(id, draft.open(staged_root).unwrap(), place, false).unwrap();
    let bound = mount::find_mount("/run/breenix/paired/beside").unwrap();
    assert_eq!(unmount(id, 0), Ok(()));
    assert_ne!(mount::find_mount("/run/breenix/paired/stage"), Some(id));
    staged_write().expect("still attached for the bind");
    // Who has a node of the tree without its mount refuses the end, and the bind is back.
    let node = draft.open(staged_root).unwrap();
    assert_eq!(unmount(bound, 0), Err(Errno(EBUSY)));
    assert_eq!(mount::find_mount("/run/breenix/paired/beside"), Some(bound));
    drop(node);
    assert_eq!(unmount(bound, 0), Ok(()));
    drop(draft);

    assert!(held.upgrade().is_none(), "the covered directory's custody pin is released");
    let parent = run.getattr(paired).unwrap().attrs;
    run.remove(paired, b"stage", Remove { directory: true, expected: stage, owner: Kuid::ROOT, parent }).unwrap();
    assert_eq!(root.getattr(staged_root).map(|attrs| attrs.ino), Err(Errno(ENOENT)));
    ioctl(SNAPSHOT_DELETE, &request(b"draft.new")).unwrap();
    let writer: Arc<dyn std::any::Any + Send + Sync> = root.clone();
    let writer = writer.downcast::<BreenFs<crate::block::cache_kernel::HostWait>>().unwrap();
    assert_eq!(writer.attach_staging(b"other.new"), Ok(STAGING_TREE | 2), "the staging slot is free");
    writer.detach_staging().unwrap();
    let after = root.create(base, b"after", NewNode::Regular {
        attrs: crate::attrs::InodeAttrs::new(0o100644, 0, 0),
    }).unwrap();
    root.sync().unwrap();
    assert_eq!(root.lookup(base, b"after"), Ok(after));
    assert!(!flags("/").read_only);
    drop((root, writer, run));
    for name in ["run", "tmp", "srv", "opt", "var", "etc", "root", "/"] {
        let path = if name == "/" { name.to_owned() } else { format!("/{name}") };
        mount::unmount(mount::find_mount(&path).unwrap(), true).unwrap();
    }
}

#[test]
fn automated_test_mount_plan_refuses_persistent_partitions_before_probe() {
    let payload = format!("BREENIX-BOOT 3\ntarget tests\nmount {TEST} / ro\nmount {NEW_SYSTEM} /migrate/system rw\n");
    let intent = intent::parse(payload.as_bytes()).unwrap();
    assert!(boot::prepare_mounts(Some(&intent), &formats(), |guid, _, _| {
        assert_eq!(guid, TEST, "the test boot must never open a persistent partition");
        Ok(crate::host_mounts::Fixture::new().device_image())
    }).is_err());
}

#[test]
fn cutover_serves_the_generation_with_writable_system_binds_and_home() {
    use crate::vfs::{NodeKind, WriteAt, WriteReq};

    let _registry = crate::statfs_support::TEST_MOUNTS.lock();
    let intent = captured(CUTOVER);
    let mut plan = boot::prepare_mounts(Some(&intent), &formats(), |guid, _, _| {
        Ok(if guid == NEW_SYSTEM { cutover_system() } else { breenfs(NEW_HOME) })
    })
    .unwrap()
    .unwrap()
    .into_iter();

    let line = plan.next().unwrap();
    let root_id = mount::allocate_id().unwrap();
    let point = line.point(root_id, None, None);
    let root = line.mount(&formats(), &point).unwrap();
    assert_eq!(root.read_only(), Ok(true), "the OS generation at / must be read-only");
    let root_ino = root.root().unwrap();
    let marker = root.open(root.lookup(root_ino, b"generation").unwrap()).unwrap();
    let mut bytes = [0; 2];
    assert_eq!(root.read(&marker, 0, &mut bytes), Ok(2));
    assert_eq!(&bytes, b"os");
    let write = WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: false };
    assert_eq!(root.write(&marker, write, b"no").unwrap_err().errno(), Errno(EROFS));
    let file = NewNode::Regular { attrs: crate::attrs::InodeAttrs::new(0o644, 0, 0) };
    assert_eq!(root.create(root_ino, b"outside", file), Err(Errno(EROFS)));

    let dir = root.lookup(root_ino, b"home").unwrap();
    let line = plan.next().unwrap();
    let home_id = mount::allocate_id().unwrap();
    let point = line.point(home_id, Some((root_id, dir)), Some((root_id, root_ino)));
    let home = line.mount(&formats(), &point).unwrap();
    mount::register(point.entry(home.clone()).unwrap()).unwrap();
    home.create(home.root().unwrap(), b"home-write", file).unwrap();
    assert!(plan.next().is_none());

    boot::mount_volatile_if_needed(&intent, || panic!("cutover allocated a memory volume")).unwrap();
    assert_eq!(mount::list_mounts().len(), 9);
    assert!(flags("/generation").read_only);
    assert!(!flags("/home").read_only);
    assert!(flags("/home").nosuid);
    assert!(flags("/home").nodev);
    assert_eq!(crate::statfs_support::storages(), [root_id, home_id]);
    let mut ids = Vec::new();
    let mut writer = None;
    for name in ["root", "etc", "var", "opt", "srv", "tmp", "run"] {
        let cover = root.lookup(root_ino, name.as_bytes()).unwrap();
        let Some(mount::Entered::Fs(id, source)) = mount::enter((root_id, cover)) else {
            panic!("missing /{name} cover");
        };
        assert_eq!(mount::get_mount_info(id), Some((format!("/{name}"), "breenfs")));
        assert_eq!(mount::covered_parent(id), Some((root_id, root_ino)));
        assert!(!flags(&format!("/{name}")).read_only);
        let fs = mount::filesystem(id).unwrap();
        let default = writer.get_or_insert_with(|| fs.clone());
        assert!(Arc::ptr_eq(&fs, default));
        assert!(!Arc::ptr_eq(&fs, &home));
        let base = fs.root().unwrap();
        let parent = if name == "root" { base } else { fs.lookup(base, b".breenix-shared").unwrap() };
        assert_eq!(fs.lookup(parent, name.as_bytes()), Ok(source));
        assert_eq!(fs.getattr(source).unwrap().kind, NodeKind::Directory);
        let ino = fs.create(source, b"bind-write", file).unwrap();
        assert_eq!(fs.lookup(source, b"bind-write"), Ok(ino));
        ids.push(id);
    }

    root.sync().unwrap();
    assert_eq!(root.read(&marker, 0, &mut bytes), Ok(2));
    assert_eq!(&bytes, b"os");
    for id in [home_id].into_iter().chain(ids.into_iter().rev()).chain([root_id]) {
        mount::unmount(id, true).unwrap();
    }
}

/// A machine as it boots: a read-only generation at `/`, and binds of its writer on `/root` and
/// six more. The mounts that the generation and the writer have as their `storage`.
pub(crate) fn cut_over() -> (usize, usize) {
    let intent = captured(CUTOVER);
    let mut plan = boot::prepare_mounts(Some(&intent), &formats(), |guid, _, _| {
        Ok(if guid == NEW_SYSTEM { cutover_system() } else { breenfs(NEW_HOME) })
    }).unwrap().unwrap().into_iter();
    let line = plan.next().unwrap();
    let id = mount::allocate_id().unwrap();
    let point = line.point(id, None, None);
    line.mount(&formats(), &point).unwrap();
    (id, mount::find_mount("/root").unwrap())
}

fn cutover_system() -> Box<SparseBreenFsDisk> {
    let disk = Box::new(SparseBreenFsDisk::default());
    let sb = Superblock {
        fs_uuid: uuid(NEW_SYSTEM),
        generation: 1,
        slot: 1,
        total_blocks: BREENFS_BLOCKS,
        global_reserve: 32,
        next_root_id: 2,
        ..Superblock::default()
    };
    let mut files = Files::format(DeviceStore(disk.as_ref()), &sb).unwrap();
    let at = Default::default();
    files.mkdir(2, b"home", 0o755, at).unwrap();
    for name in [b"etc", b"var", b"opt", b"srv", b"tmp", b"run"] {
        files.mkdir(2, name, 0o755, at).unwrap();
    }
    files.mkdir(2, b"root", 0o700, at).unwrap();
    let marker = files.create(2, b"generation", 0o644, at).unwrap();
    files.write(disk.as_ref(), marker, 0, b"os", at).unwrap();
    let mut commit = Committer::format(sb);
    let sb = files.fsync(disk.as_ref(), &mut commit).unwrap();
    let mut files = Files::new(DeviceStore(disk.as_ref()), &sb, 1, true).unwrap();
    files.snapshot(b"gen-install-42", false).unwrap();
    let sb = files.fsync(disk.as_ref(), &mut commit).unwrap();
    let mut files = Files::new(DeviceStore(disk.as_ref()), &sb, 1, true).unwrap();
    files.unlink(2, b"generation", at).unwrap();
    let shared = files.mkdir(2, b".breenix-shared", 0o755, at).unwrap();
    for name in [b"etc", b"var", b"opt", b"srv", b"tmp", b"run"] {
        files.mkdir(shared, name, 0o755, at).unwrap();
    }
    files.fsync(disk.as_ref(), &mut commit).unwrap();
    disk
}

#[test]
fn watchdog_reads_persisted_generation_root_past_the_cache() {
    use crate::{
        breenfs::{btree, format, ops, recover},
        vfs::FileSystem,
    };

    let disk = Arc::from(cutover_system());
    let fs = BreenFs::mount_writable_cached(
        Arc::<SparseBreenFsDisk>::clone(&disk),
        crate::block::cache_kernel::system_cache(),
        1000,
        1,
    ).unwrap();
    let view = fs.generation_view(1001, b"gen-install-42").unwrap();
    let root = view.root().unwrap();
    view.getattr(root).unwrap();

    let sb = recover::recover(disk.as_ref(), false).unwrap();
    let sectors_per_block = (format::BLOCK_SIZE / gpt::SECTOR) as u64;
    let ring_a = (16 + u64::from(sb.slot)) * sectors_per_block;
    let ring_b = (sb.total_blocks - 4 + u64::from(sb.slot)) * sectors_per_block;
    assert_eq!(view.check_live(), Ok(()));

    disk.write_block(ring_a, &[0; gpt::SECTOR]).unwrap();
    assert_eq!(view.check_live(), Ok(()), "one durable ring is sufficient");
    disk.write_block(ring_b, &[0; gpt::SECTOR]).unwrap();
    assert_eq!(view.check_live(), Err(Errno(EIO)), "both durable copies are gone");
    let mut ring_b_copy = sb.clone();
    ring_b_copy.ring = 1;
    disk.write_block(ring_b, &ring_b_copy.encode()[..gpt::SECTOR]).unwrap();

    let record = btree::search(
        &DeviceStore(disk.as_ref()), sb.space_root, ops::key(0xffff_ffff_ffff_ff10, format::ROOT, 2),
    ).unwrap().unwrap();
    let pointer = format::Root::decode(&record).unwrap().root;
    disk.write_block(pointer.addr * sectors_per_block, &[0; gpt::SECTOR]).unwrap();
    assert_eq!(view.check_live(), Err(Errno(EIO)), "the cached OS root hides a failed disk read");
    assert_eq!(fs.check_live(), Ok(()), "the default root is still intact");
}

#[test]
fn frozen_ext2_stat_preserves_pre_epoch_and_extended_times() {
    use crate::vfs::Timestamp;

    let _registry = crate::statfs_support::TEST_MOUNTS.lock();
    for inode_size in [128usize, 256] {
        let disk = ext2(SYSTEM);
        let mut sector = [0; gpt::SECTOR];
        disk.read_block(2, &mut sector).unwrap();
        sector[76..80].copy_from_slice(&1u32.to_le_bytes());
        sector[88..90].copy_from_slice(&(inode_size as u16).to_le_bytes());
        disk.write_block(2, &sector).unwrap();
        let inode_table = 8 * (4096 / gpt::SECTOR as u64);
        disk.read_block(inode_table, &mut sector).unwrap();
        sector.copy_within(128..256, inode_size);
        let inode = &mut sector[inode_size..2 * inode_size];
        inode[8..12].copy_from_slice(&(-11i32).to_le_bytes());
        inode[16..20].copy_from_slice(&(-9i32).to_le_bytes());
        let (atime, mtime) = if inode_size == 256 {
            inode[128..130].copy_from_slice(&16u16.to_le_bytes());
            inode[136..140].copy_from_slice(&(123_456_789u32 << 2).to_le_bytes());
            inode[140..144].copy_from_slice(&((987_654_321u32 << 2) | 1).to_le_bytes());
            (Timestamp { sec: (1i64 << 32) - 11, nsec: 987_654_321 },
             Timestamp { sec: -9, nsec: 123_456_789 })
        } else {
            (Timestamp { sec: -11, nsec: 0 }, Timestamp { sec: -9, nsec: 0 })
        };
        disk.write_block(inode_table, &sector).unwrap();

        let fs = crate::format::probe_mount(
            &formats(), crate::block::read_only::device(disk), BootMount::Root,
        ).unwrap();
        let root = fs.root().unwrap();
        let times = fs.getattr(root).unwrap().times;
        assert_eq!((times.atime, times.mtime), (atime, mtime), "{inode_size}-byte inode");
        assert_eq!(*fs.open(root).unwrap().times.lock(), times);
    }
}

fn arm_disks(cutover: bool) -> Vec<Box<dyn BlockDevice>> {
    vec![
        breenfs(NEW_HOME),
        ext2(HOME),
        ext2(TEST),
        if cutover { cutover_system() } else { breenfs(NEW_SYSTEM) },
        ext2(SYSTEM),
    ]
}

fn arm_plan(
    intent: &intent::Captured,
    cutover: bool,
) -> Result<Option<Vec<boot::MountLine<'_>>>, boot::MountFailure<'_>> {
    boot::prepare_mounts(Some(intent), &formats(), |guid, _, _| {
        selection::find_filesystem(arm_disks(cutover), &formats(), guid)
    })
}

#[test]
fn format_three_mounts_migration_cutover_and_rescue_by_uuid() {
    let _registry = crate::statfs_support::TEST_MOUNTS.lock();
    for (lines, expected) in [
        (
            MIGRATION,
            concat!(
                "ext2 / ext2 ro 0 0\n",
                "ext2 /migrate/ext2-system ext2 ro 0 0\n",
                "ext2 /migrate/ext2-home ext2 ro 0 0\n",
                "breenfs /migrate/system breenfs rw 0 0\n",
                "breenfs /migrate/home breenfs rw 0 0\n",
            ),
        ),
        (
            CUTOVER,
            concat!(
                "/dev/test / breenfs ro 0 0\n",
                "/dev/test /root breenfs rw 0 0\n",
                "/dev/test /etc breenfs rw 0 0\n",
                "/dev/test /var breenfs rw 0 0\n",
                "/dev/test /opt breenfs rw 0 0\n",
                "/dev/test /srv breenfs rw 0 0\n",
                "/dev/test /tmp breenfs rw 0 0\n",
                "/dev/test /run breenfs rw 0 0\n",
                "breenfs /home breenfs rw,nosuid,nodev 0 0\n",
            ),
        ),
        (
            RESCUE,
            "ext2 / ext2 ro 0 0\next2 /home ext2 ro,nosuid,nodev 0 0\n",
        ),
    ] {
        let intent = captured(lines);
        let plan = arm_plan(&intent, lines == CUTOVER).unwrap().unwrap();
        for line in plan {
            let point = line.point(mount::allocate_id().unwrap(), None, None);
            let fs = line.mount(&formats(), &point).unwrap();
            assert_eq!(fs.read_only().unwrap(), point.flags.read_only);
            let result = fs.create(
                fs.root().unwrap(),
                b"boot-check",
                NewNode::Directory {
                    attrs: crate::attrs::InodeAttrs::new(0o755, 0, 0),
                },
            );
            if point.flags.read_only {
                assert_eq!(result, Err(Errno(EROFS)));
            } else {
                result.unwrap();
            }
            if !mount::path_is_mount(point.path.as_bytes()) {
                mount::register(point.entry(fs).unwrap()).unwrap();
            }
        }
        assert_eq!(mount::mounts_text(0, b"/").unwrap(), expected.as_bytes());
        for (id, ..) in mount::list_mounts().into_iter().rev() {
            mount::unmount(id, true).unwrap();
        }
    }
}

/// An ARM64 install's volumes have no partition table to mark them.
#[test]
fn a_persistent_volume_refuses_writers_after_it_is_unmounted() {
    use crate::block::claims::{Claim, Refused};

    let _registry = crate::statfs_support::TEST_MOUNTS.lock();
    let intent = captured(RESCUE);
    let plan = boot::prepare_mounts(Some(&intent), &formats(), |guid, _, _| Ok(breenfs(guid))).unwrap().unwrap();
    boot::keep_from_writers(plan.iter().map(boot::MountLine::device)).unwrap();
    let extents: Vec<_> = plan.iter().map(|line| line.device().extent()).collect();
    assert_eq!(extents.len(), 2);
    for line in plan {
        let point = line.point(mount::allocate_id().unwrap(), None, None);
        drop(line.mount(&formats(), &point).unwrap());
    }
    for extent in extents {
        assert_eq!(Claim::writer(extent).unwrap_err(), Refused::Busy);
        drop(Claim::mount(extent).unwrap());
    }
}

struct GptDisk {
    header: [u8; 512],
    entries: [u8; 1024],
    images: Vec<(u64, Box<dyn BlockDevice>)>,
    hardware: HardwareDisk,
}

const PARTITION_SECTORS: u64 = 4096;
const EXT2_HOME_START: u64 = 3 * PARTITION_SECTORS;
const BREENFS_SYSTEM_START: u64 = EXT2_HOME_START + PARTITION_SECTORS;
const BREENFS_HOME_START: u64 = BREENFS_SYSTEM_START + BREENFS_SECTORS;
const PARTITIONS_END: u64 = BREENFS_HOME_START + BREENFS_SECTORS;

impl GptDisk {
    fn new(hardware: HardwareDisk) -> Self {
        let roles = [
            (gpt::TEST_ROOT_TYPE, TEST, ext2(TEST)),
            (gpt::SYSTEM_TYPE, SYSTEM, ext2(SYSTEM)),
            (gpt::HOME_TYPE, HOME, ext2(HOME)),
            (
                gpt::BREENFS_SYSTEM_TYPE,
                NEW_SYSTEM,
                breenfs(NEW_SYSTEM),
            ),
            (gpt::BREENFS_HOME_TYPE, NEW_HOME, breenfs(NEW_HOME)),
        ];
        let mut entries = [0; 1024];
        let mut images = Vec::new();
        let mut first = PARTITION_SECTORS;
        for (i, (role, guid, image)) in roles.into_iter().enumerate() {
            let entry = &mut entries[i * 128..(i + 1) * 128];
            entry[..16].copy_from_slice(&role);
            entry[16..32].copy_from_slice(&gpt::parse_guid(guid).unwrap());
            let end = first + image.num_blocks();
            entry[32..40].copy_from_slice(&first.to_le_bytes());
            entry[40..48].copy_from_slice(&(end - 1).to_le_bytes());
            images.push((first, image));
            first = end;
        }
        let mut header = [0; 512];
        header[..8].copy_from_slice(b"EFI PART");
        header[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
        header[12..16].copy_from_slice(&92u32.to_le_bytes());
        header[24..32].copy_from_slice(&1u64.to_le_bytes());
        header[40..48].copy_from_slice(&PARTITION_SECTORS.to_le_bytes());
        header[48..56].copy_from_slice(&(PARTITIONS_END - 1).to_le_bytes());
        header[72..80].copy_from_slice(&2u64.to_le_bytes());
        header[80..84].copy_from_slice(&8u32.to_le_bytes());
        header[84..88].copy_from_slice(&128u32.to_le_bytes());
        header[88..92].copy_from_slice(&gpt::crc32(&entries).to_le_bytes());
        let crc = gpt::crc32(&header[..92]);
        header[16..20].copy_from_slice(&crc.to_le_bytes());
        Self {
            header,
            entries,
            images,
            hardware,
        }
    }
}

impl BlockDevice for GptDisk {
    fn hardware_disk(&self) -> Option<HardwareDisk> {
        Some(self.hardware)
    }
    fn block_size(&self) -> usize {
        512
    }
    fn num_blocks(&self) -> u64 {
        PARTITIONS_END + PARTITION_SECTORS
    }
    fn flush(&self) -> Result<(), BlockError> {
        Ok(())
    }
    fn read_block(&self, block: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        match block {
            1 => buf.copy_from_slice(&self.header),
            2 => buf.copy_from_slice(&self.entries[..512]),
            3 => buf.copy_from_slice(&self.entries[512..]),
            n => {
                for (first, image) in &self.images {
                    if (*first..*first + image.num_blocks()).contains(&n) {
                        return image.read_block(n - first, buf);
                    }
                }
                buf.fill(0);
            }
        }
        Ok(())
    }
    fn write_block(&self, _: u64, _: &[u8]) -> Result<(), BlockError> {
        panic!("boot planning must not write to the disk")
    }
}

#[test]
fn format_three_x86_fences_only_the_writable_partitions() {
    let hardware = HardwareDisk::Ahci(0);
    for (lines, expected) in [
        (
            MIGRATION,
            &[
                (BREENFS_SYSTEM_START, BREENFS_HOME_START - 1),
                (BREENFS_HOME_START, PARTITIONS_END - 1),
            ][..],
        ),
        (
            CUTOVER,
            &[
                (BREENFS_SYSTEM_START, BREENFS_HOME_START - 1),
                (BREENFS_HOME_START, PARTITIONS_END - 1),
            ][..],
        ),
        (RESCUE, &[][..]),
    ] {
        let intent = captured(lines);
        let mut fence = Fence::CLOSED;
        let plan = boot::prepare_mounts(Some(&intent), &formats(), |guid, path, rw| {
            let (disk, entry, hardware) = selection::find_partition(
                vec![Box::new(GptDisk::new(hardware)) as Box<dyn BlockDevice>],
                guid,
                selection::partition_types(path),
            )?;
            selection::grant_write(&mut fence, hardware, &entry, rw)?;
            Ok(Box::new(disk))
        })
        .unwrap()
        .unwrap();
        assert_eq!(plan.len(), lines.len());
        assert_eq!(fence.ranges(), expected);
        assert!(!fence.allows(hardware, EXT2_HOME_START, 1));
        assert_eq!(
            fence.allows(hardware, BREENFS_SYSTEM_START, 1),
            !expected.is_empty()
        );
        assert!(!fence.allows(HardwareDisk::Ahci(1), BREENFS_SYSTEM_START, 1));
    }
}

#[test]
fn format_three_refuses_writable_frozen_volumes() {
    let hardware = HardwareDisk::Ahci(0);
    let mut fence = Fence::CLOSED;
    for (guid, path) in [(TEST, "/"), (SYSTEM, "/"), (HOME, "/home")] {
        let (_, entry, disk) = selection::find_partition(
            vec![Box::new(GptDisk::new(hardware)) as Box<dyn BlockDevice>],
            guid,
            selection::partition_types(path),
        ).unwrap();
        assert!(selection::grant_write(&mut fence, disk, &entry, true).is_err(), "{path}");
        assert!(fence.ranges().is_empty());
    }
}

#[test]
fn format_three_uuid_resolution_refuses_writable_ext2() {
    for lines in [
        &[(SYSTEM, "/", true)][..],
        &[(NEW_SYSTEM, "/", true), (HOME, "/home", true)][..],
    ] {
        let intent = captured(lines);
        let error = arm_plan(&intent, false).err().expect("a writable ext2 volume was admitted");
        assert!(error.to_string().contains("read-only"), "{error}");
    }
}

#[test]
fn format_three_refuses_absent_ambiguous_wrong_role_and_third_write() {
    for (guid, duplicate, reason) in [
        (ABSENT, false, "no attached"),
        (TEST, true, "more than one"),
    ] {
        let intent = captured(&[(guid, "/", false)]);
        let error = boot::prepare_mounts(Some(&intent), &formats(), |guid, _, _| {
            let mut disks = arm_disks(false);
            if duplicate {
                disks.push(ext2(TEST));
            }
            selection::find_filesystem(disks, &formats(), guid)
        })
        .err()
        .expect("UUID refused");
        assert!(error.to_string().contains(reason));
        assert!(error.to_string().contains(guid));
    }

    let hardware = HardwareDisk::Ahci(0);
    let find = |guid, path, duplicate| {
        let mut disks: Vec<Box<dyn BlockDevice>> = vec![Box::new(GptDisk::new(hardware))];
        if duplicate {
            disks.push(Box::new(GptDisk::new(HardwareDisk::Ahci(1))));
        }
        selection::find_partition(disks, guid, selection::partition_types(path))
            .err()
            .unwrap()
    };
    assert!(find(ABSENT, "/", false).contains("no attached"));
    assert!(find(TEST, "/", true).contains("more than one"));
    assert!(find(NEW_HOME, "/", false).contains("type"));

    let intent = captured(&[
        (NEW_SYSTEM, "/", true),
        (NEW_HOME, "/home", true),
        (TEST, "/tmp", true),
    ]);
    let failure = boot::prepare_mounts(Some(&intent), &formats(), |_, _, _| {
        panic!("invalid intent reached discovery")
    })
    .err()
    .expect("third writable line refused");
    assert!(failure.to_string().contains("too many writable mounts"));
}

#[test]
fn format_one_and_two_keep_legacy_mount_dispatch() {
    for payload in [
        "BREENIX-BOOT 1\ndefault\n".to_string(),
        format!("BREENIX-BOOT 2\ntarget default\nroot {TEST}\nhome {SYSTEM}\n"),
    ] {
        let intent = intent::parse(payload.as_bytes()).unwrap();
        assert!(
            boot::prepare_mounts(Some(&intent), &formats(), |_, _, _| panic!(
                "legacy intent used explicit discovery"
            ))
            .unwrap()
            .is_none()
        );
        for target in [BootMount::Root, BootMount::Home] {
            let fs = crate::format::probe_mount(&formats(), ext2(TEST), target).unwrap();
            assert_eq!(fs.kind(), Ok("ext2"));
            assert_eq!(fs.read_only(), Ok(false));
        }
    }
}

/// A disk that cannot be read does not hide the root on another one. It is the
/// answer only when no disk has the filesystem.
#[test]
fn an_unreadable_disk_does_not_end_the_search_by_uuid() {
    struct Unreadable;
    impl BlockDevice for Unreadable {
        fn block_size(&self) -> usize { gpt::SECTOR }
        fn num_blocks(&self) -> u64 { BREENFS_SECTORS }
        fn read_block(&self, _: u64, _: &mut [u8]) -> Result<(), BlockError> { Err(BlockError::IoError) }
        fn write_block(&self, _: u64, _: &[u8]) -> Result<(), BlockError> { Err(BlockError::IoError) }
        fn flush(&self) -> Result<(), BlockError> { Err(BlockError::IoError) }
    }
    let find = |guid| {
        let disks: Vec<Box<dyn BlockDevice>> = vec![Box::new(Unreadable), ext2(TEST), Box::new(Unreadable)];
        selection::find_filesystem(disks, &formats(), guid)
    };
    let root = find(TEST).unwrap();
    assert_eq!((crate::ext2_format::FORMAT.uuid)(root.as_ref()), Ok(uuid(TEST)));
    assert_eq!(find(ABSENT).err(), Some("a disk's format probe failed"));
}
