//! Production statfs dispatch with a local namespace and UFS transport fixture.
pub use crate::{mount_table, syscall_errno as errno, vfs::{mountinfo, FileSystem}};
#[path = "../../../kernel/src/fs/vfs/mount.rs"]
pub mod mount;
#[path = "../../../kernel/src/fs/vfs/unmount.rs"]
pub mod unmount;
#[path = "../../../kernel/src/fs/vfs/places.rs"]
pub mod places;

/// The maker of a filesystem that a test makes.
pub const BY_ROOT: (crate::fs::attrs::Kuid, crate::fs::attrs::Kgid) =
    (crate::fs::attrs::Kuid::ROOT, crate::fs::attrs::Kgid::ROOT);

/// The mount that each filesystem was made as.
pub fn storages() -> Vec<usize> {
    let mut all = Vec::new();
    mount::each_filesystem(|one| Ok::<(), ()>(all.push(one.number))).unwrap();
    all
}

/// The one mount table that the tests of this process share.
pub static TEST_MOUNTS: TestMounts = TestMounts(std::sync::Mutex::new(()));

pub struct TestMounts(std::sync::Mutex<()>);

/// One test's use of the mount table. It leaves the table empty, also when the
/// test fails, so that the tests after it start as they would alone. Taken
/// first, it goes last, after the nodes that the test holds.
pub struct HeldMounts(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

impl TestMounts {
    pub fn lock(&'static self) -> HeldMounts {
        HeldMounts(self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner()))
    }
}

impl Drop for HeldMounts {
    fn drop(&mut self) {
        // After a test of a shutdown.
        mount::go_on();
        let mut ids: Vec<_> = mount::list_mounts().into_iter().map(|(id, ..)| id).collect();
        // Children first.
        while !ids.is_empty() {
            let before = ids.len();
            ids.retain(|id| mount::unmount(*id, true).is_err());
            if ids.len() == before {
                assert!(std::thread::panicking(), "mounts left over");
                return;
            }
        }
    }
}

pub mod namei {
    #[derive(Clone, Copy)]
    pub struct Mount(pub usize);
    #[derive(Clone, Copy)]
    pub enum Target {
        Inode { mount: Mount, ino: u64 },
        User { mount: u64, node: u64 },
        Virtual,
        Absent { mount: Mount },
    }
    pub struct Resolved<P> {
        pub name: P,
        pub target: Target,
        pub virtual_absent: bool,
        pub virtual_mount: Option<usize>,
    }
}
pub mod ufs {
    pub mod path {
        pub fn request(
            _mount: u64,
            _op: ufs_abi::Op,
            _node: u64,
            _input: &[u8],
        ) -> Result<Vec<u8>, u64> {
            Ok([4096u64, 100, 80, 70, 50, 40, 255]
                .into_iter()
                .flat_map(u64::to_le_bytes)
                .collect())
        }
    }
    pub mod mounts_line {
        pub fn push_mount_line(_: &mut Vec<u8>, _: &[u8], _: &[u8], _: &str) -> Result<(), std::collections::TryReserveError> {
            Ok(())
        }
    }
}

mod dispatch {
    use super::{mount, namei};
    include!(concat!(env!("OUT_DIR"), "/statfs_dispatch.rs"));

    #[test]
    fn statfs_reports_distinct_nonzero_mount_ids() {
        let _registry = super::TEST_MOUNTS.lock();
        use crate::{
            adapter::Ext2Adapter, attrs::MountFlags, host_mounts::Fixture, mount_table::Entry,
        };
        use namei::{Mount, Resolved, Target};
        use std::sync::Arc;

        let disks = [Fixture::new(), Fixture::new()];
        let mut mounts = Vec::new();
        for (path, disk) in [("/", &disks[0]), ("/second", &disks[1])] {
            let id = mount::allocate_id().unwrap();
            let fs = Arc::new(Ext2Adapter::new(disk.pin()));
            mount::register(Entry::new(
                id,
                path.as_bytes().to_vec(),
                "ext2",
                MountFlags::default(),
                mount::Backend::Fs(fs),
                2,
                None,
                None,
            ).unwrap())
            .unwrap();
            mounts.push((
                path,
                id,
                Target::Inode {
                    mount: Mount(id),
                    ino: 2,
                },
                0xef53,
            ));
        }
        let user = mount::allocate_id().unwrap();
        mount::register_user(Entry::new(
            user,
            b"/ufs".to_vec(),
            "ufs",
            MountFlags::default(),
            mount::Backend::User(user as u64),
            1,
            None,
            None,
        ).unwrap())
        .unwrap();
        mounts.push((
            "/ufs",
            user,
            Target::User {
                mount: user as u64,
                node: 1,
            },
            ufs_abi::payload::MAGIC as u64,
        ));
        // statfs(2): devfs, PROC_SUPER_MAGIC, and SYSFS_MAGIC (K69).
        for (path, kind, magic) in [("/dev", "devfs", 0x1373), ("/proc", "proc", 0x9fa0), ("/sys", "sysfs", 0x6265_6572)] {
            let id = mount::mount(path, kind);
            mounts.push((path, id, Target::Virtual, magic));
        }

        const EINVAL: u64 = crate::syscall_errno::EINVAL as u64;
        assert_eq!(free_on_device(mount::INITIAL, 0xfff_ffff).err(), Some(EINVAL));
        let mut fsids = Vec::new();
        for (path, id, target, magic) in &mounts {
            let resolved = Resolved {
                name: path.as_bytes().to_vec(),
                target: *target,
                virtual_absent: false,
                virtual_mount: matches!(target, Target::Virtual).then_some(*id),
            };
            let stat = resolved_statfs(&resolved).unwrap();
            eprintln!(
                "{path}: mount={id} type={:#x} fsid={:?}",
                stat.kind, stat.fsid
            );
            assert_eq!(stat.kind, *magic, "backend type for {path}");
            // ustat(2) finds each of them by the st_dev of its files.
            let device = match *target {
                Target::User { mount, .. } => mount::user_device(mount),
                Target::Inode { mount, ino } => crate::vfs::device_number(mount.0, ino),
                _ if *path == "/dev" => mount::DEVFS_DEVICE,
                _ if *path == "/proc" => mount::PROCFS_DEVICE,
                _ => crate::fs::procfs::sysfs::DEVICE,
            };
            assert_eq!(free_on_device(mount::INITIAL, device), Ok((stat.bfree, stat.ffree)), "ustat of {path}");
            assert_eq!(free_on_device(mount::INITIAL + 1, device).err(), Some(EINVAL), "{path} in another namespace");
            fsids.push(stat.fsid);
        }
        assert!(
            fsids.iter().all(|id| *id != [0, 0]),
            "mounted filesystem returned zero: {fsids:?}"
        );
        assert!(
            mounts.iter().all(|(_, id, _, _)| *id != 0),
            "mount ids must start above zero"
        );
        for ((path, id, _, _), fsid) in mounts.iter().zip(&fsids) {
            assert_eq!(
                *fsid,
                [*id as i32, ((*id as u64) >> 32) as i32],
                "table identity for {path}"
            );
        }
        for (index, fsid) in fsids.iter().enumerate() {
            assert!(
                !fsids[..index].contains(fsid),
                "mounts share an fsid: {fsids:?}"
            );
        }
        for (path, id, _, _) in mounts.into_iter().rev() {
            mount::unmount(id, true).unwrap_or_else(|e| panic!("unmount {path}: {e:?}"));
        }
    }
}
