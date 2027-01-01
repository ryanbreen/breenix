//! Minimal virtual namespaces for the native pathname fixture.
#[allow(dead_code)]
#[path = "../../../kernel/src/ipc/fd_flags.rs"]
pub mod fd_flags;
#[allow(dead_code)]
#[path = "../../../kernel/src/fs/devfs/entries.rs"]
pub mod devfs_entries;
pub mod ipc {
    pub use super::fd_flags;
    pub mod fd {
        pub mod status_flags {
            pub const O_DIRECT: u32 = 0x1_0000;
        }
    }
    pub mod object {
        pub trait IpcFile: std::fmt::Debug + Send + Sync {}
    }

    pub mod mqueue {
        pub mod dev {
            pub fn virtual_entry(_: &str) -> Option<Option<bool>> {
                None
            }
        }
    }

    pub mod shmem {
        pub fn virtual_entry(_: &str) -> Option<Option<bool>> {
            None
        }
    }
}

#[path = "../../../kernel/src/fs/devfs/links.rs"]
pub mod links;
pub mod devfs {
    pub use super::links;
    pub use super::devfs_entries as entries;
    pub fn lookup(_: &str) -> Option<()> {
        None
    }
}

pub mod devptsfs {
    pub fn lookup(_: &str) -> Option<()> {
        None
    }
}

pub mod procfs {
    use crate::fs::attrs::{Kgid, Kuid};
    pub mod sysfs {
        pub const DEVICE: u64 = 0xffff_0008;
    }
    // This fixture registers no bus nodes or tunable sysctls.
    pub mod bus {
        pub struct Node;
        impl Node { pub fn directory(self) -> bool { true } }
        pub fn lookup(_: &str) -> Option<Node> { None }
    }
    pub fn sysctl_attrs(_: &str) -> Option<crate::attrs::InodeAttrs> { None }
    pub fn pid_setting_attrs(_: &str) -> Option<crate::attrs::InodeAttrs> { None }
    include!(concat!(env!("OUT_DIR"), "/file_entry.rs"));
    pub struct ProcEntry {
        pub entry_type: Node,
    }
    pub struct Node(u64);
    impl Node {
        pub fn inode(&self) -> u64 { self.0 }
        pub fn is_directory(&self) -> bool { matches!(self.0, 1 | 6 | 7) }
        pub fn size(&self) -> Option<u64> { None }
    }
    pub fn lookup_by_path(path: &str) -> Option<ProcEntry> {
        let ino = match path {
            "/proc/1" | "/proc/self" | "/proc/1/task" | "/proc/1/task/1" => 1,
            "/proc/trace/teardown" | "/proc/sys" | "/proc/sys/kernel" => 6,
            "/proc/1/status" | "/proc/sys/kernel/shmmax" => 5,
            "/proc/1/fd" | "/proc/self/fd" => 7,
            "/proc/1/fd/3" => 8,
            "/proc/kmsg" => 2,
            "/proc/breenix/boot-serial" => 3,
            "/proc/breenix/display-crc" => 4,
            _ => return None,
        };
        Some(ProcEntry { entry_type: Node(ino) })
    }
    #[derive(Debug)]
    pub struct HeldFd(pub u64);
    impl HeldFd {
        pub fn mount_flags(&self) -> crate::attrs::MountFlags { Default::default() }
        pub fn may_change(&self) -> Result<(), u64> { Ok(()) }
        pub fn mount(&self) -> Option<&crate::mount_table::MountHold> { None }
    }
    pub static HELD_NODE: std::sync::Mutex<Option<std::sync::Arc<crate::vfs::VNode>>> =
        std::sync::Mutex::new(None);
    pub fn held_node(fd: &HeldFd) -> Option<(usize, std::sync::Arc<crate::vfs::VNode>)> {
        if fd.0 != 5 { return None; }
        HELD_NODE.lock().unwrap().clone().map(|node| (node.mount, node))
    }
    pub fn follow_fd(path: &str) -> Option<Result<HeldFd, u64>> {
        match path {
            "/proc/1/fd/3" => Some(Ok(HeldFd(73))),
            "/proc/1/fd/5" => Some(Ok(HeldFd(5))),
            "/proc/1/fd/4" => Some(Err(13)),
            _ => None,
        }
    }
    /// Where `/proc/1/cwd` leads: a mount's root directory, and its namespace.
    pub static HELD_DIR: std::sync::Mutex<Option<(usize, usize)>> = std::sync::Mutex::new(None);
    pub fn follow_dir(
        path: &str,
    ) -> Option<Result<(crate::fs::native_namei::WorkingDir, usize), u64>> {
        use crate::fs::native_namei::{Mount, WorkingDir};
        let held = *HELD_DIR.lock().unwrap();
        let (mount, space) = held.filter(|_| path == "/proc/1/cwd")?;
        let fs = crate::statfs_support::mount::filesystem(mount).unwrap();
        let node = fs.open(fs.root().unwrap()).unwrap();
        Some(Ok((WorkingDir::Fs { mount: Mount(mount), dir: node }, space)))
    }
    pub fn mounted_object(object: &dyn crate::statfs_support::mount::Pinned) -> Result<HeldFd, u64> {
        Ok(HeldFd(*object.as_any().downcast_ref::<u64>().unwrap()))
    }
    pub fn link_target(_: &str, _: Option<usize>) -> Option<Result<Vec<u8>, u64>> { None }
    /// The mount of a `/proc` that is another PID namespace's than the first's.
    pub static NUMBERED: std::sync::Mutex<Option<(usize, crate::process::pid_ns::PidNs)>> = std::sync::Mutex::new(None);
    pub fn pids_of(mount: Option<usize>) -> Result<crate::process::pid_ns::PidNs, u64> {
        let numbered = NUMBERED.lock().unwrap();
        let of = numbered.as_ref().filter(|(at, _)| Some(*at) == mount);
        Ok(of.map_or(crate::process::pid_ns::PidNs::FIRST, |(_, pids)| pids.clone()))
    }
    pub fn number(name: &str) -> Option<u64> { name.parse().ok() }
    pub fn digits(process: crate::process::ProcessId) -> Result<Vec<u8>, u64> {
        Ok(process.as_u64().to_string().into_bytes())
    }
    fn lookup(name: &str) -> Option<ProcEntry> {
        if name == "teardown" { return lookup_by_path("/proc/trace/teardown"); }
        lookup_by_path(&format!("/proc/breenix/{name}"))
    }
    pub fn owner(_: &str) -> (Kuid, Kgid) { (Kuid::stored(42), Kgid::stored(7)) }
    pub fn link_owner(path: &str) -> Option<(u64, Kuid, Kgid, Option<(bool, bool)>)> {
        Some((8, Kuid::stored(42), Kgid::stored(7), Some(fd_access(path)?)))
    }
    pub fn fd_access(path: &str) -> Option<(bool, bool)> {
        match path {
            "/proc/1/fd/0" => Some((true, false)),
            "/proc/1/fd/1" => Some((false, true)),
            "/proc/1/fd/2" => Some((true, true)),
            _ => None,
        }
    }
    pub fn receive_counters_attrs(_: &str) -> Option<crate::attrs::InodeAttrs> { None }
}

pub mod ufs {
    pub use crate::statfs_support::ufs::mounts_line;

    pub mod path {
        pub use crate::statfs_support::ufs::path::request;
        use crate::{attrs::InodeAttrs, syscall_errno::ENOENT};

        #[derive(Clone, Copy)]
        pub struct Attr {
            pub node: u64,
        }

        std::thread_local! {
            /// What happens while the daemon has a question of this thread, before it answers.
            pub static ASKED: std::cell::RefCell<Option<Box<dyn Fn(&str)>>> = const { std::cell::RefCell::new(None) };
        }

        fn asked(question: &str) {
            ASKED.with_borrow(|asked| if let Some(asked) = asked { asked(question) });
        }

        /// The daemon's root, a directory with the directory `child`, which is node 2.
        pub fn getattr(_: u64, node: u64) -> Result<Attr, u64> {
            asked("getattr");
            Ok(Attr { node })
        }

        pub fn lookup(_: u64, directory: u64, name: &[u8]) -> Result<Attr, u64> {
            asked("lookup");
            if (directory, name) == (1, b"child") { Ok(Attr { node: 2 }) } else { Err(ENOENT as u64) }
        }

        pub fn parent(_: u64, node: u64) -> Result<(u64, Vec<u8>), u64> {
            if node == 2 { Ok((1, b"child".to_vec())) } else { Err(ENOENT as u64) }
        }

        pub fn attrs(_: Attr) -> InodeAttrs {
            InodeAttrs::new(0o040755, 0, 0)
        }
    }

    pub mod file {
        use crate::{ipc::object::IpcFile, permissions::Credentials, syscall_errno::ENOENT};
        use std::sync::Arc;

        pub struct UfsFile;

        impl UfsFile {
            pub fn working_directory(
                _: u64,
                _: u64,
                _: Option<u64>,
                _: &Credentials,
            ) -> Result<Arc<dyn IpcFile>, u64> {
                Err(ENOENT as u64)
            }
        }
    }
}
