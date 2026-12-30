#![feature(allocator_api)]
#![allow(dead_code)] // The bindings supply only the VFS surface the walk can reach.
extern crate alloc;

use std::sync::{Arc, OnceLock};
use std::borrow::Cow;
#[path = "../../kernel/src/fs/attrs.rs"]
pub mod attrs;
#[path = "../../kernel/src/fs/errno.rs"]
pub mod errno;
#[path = "../../kernel/src/fs/vfs/mount_table.rs"]
mod mount_table;
#[path = "../../kernel/src/syscall/errno.rs"]
pub mod syscall_errno;
mod syscall {
    pub use crate::syscall_errno as errno;
}

pub mod vfs {
    pub mod mount {
        pub(crate) use crate::mounts::filesystem;
    }
    pub mod names {
        use crate::{errno::Errno, VNode, GONE_WITH_PARENT, PARENTS, REMOVED};
        use std::sync::Arc;

        pub(crate) fn removed_from(node: &VNode) -> Result<Option<(Arc<VNode>, Vec<u8>)>, Errno> {
            if node.ino == GONE_WITH_PARENT {
                return Err(Errno(2));
            }
            let (ino, parent, name) = REMOVED;
            Ok((node.ino == ino).then(|| (crate::node(parent), name.to_vec())))
        }

        pub(crate) fn parent_name(node: &VNode) -> Result<(Arc<VNode>, Vec<u8>), u64> {
            let (parent, name) = PARENTS
                .iter()
                .find_map(|&(ino, parent, name)| (ino == node.ino).then_some((parent, name)))
                .ok_or(2u64)?;
            Ok((crate::node(parent), name.to_vec()))
        }
    }
}

mod sync {
    /// The lock of the renames, which no test holds twice.
    pub struct SleepRwLock<T>(std::sync::RwLock<T>);
    impl<T> SleepRwLock<T> {
        pub fn new(value: T) -> Self {
            Self(std::sync::RwLock::new(value))
        }
        pub fn read(&self) -> std::sync::RwLockReadGuard<'_, T> {
            self.0.read().unwrap()
        }
        pub fn write(&self) -> std::sync::RwLockWriteGuard<'_, T> {
            self.0.write().unwrap()
        }
    }
}
mod spin {
    pub struct Once<T>(std::sync::OnceLock<T>);
    impl<T> Once<T> {
        pub const fn new() -> Self {
            Self(std::sync::OnceLock::new())
        }
        pub fn call_once(&self, make: impl FnOnce() -> T) -> &T {
            self.0.get_or_init(make)
        }
    }
}
/// No mount changes here.
mod path_cache {
    pub fn topology() -> u64 {
        0
    }
}

mod fs {
    pub use crate::{attrs, errno, vfs};
    /// No user-mode filesystem is mounted here.
    pub mod ufs {
        pub mod path {
            pub fn parent(_: u32, _: u64) -> Result<(u64, ()), u64> {
                Err(2)
            }
        }
    }
    pub mod procfs {
        use crate::process::ProcessId;

        /// The PID namespace of a `/proc`: the first, or, on mount 9, one whose processes
        /// have numbers 100 less than the kernel's.
        pub struct Pids(u64);
        impl Pids {
            pub fn is_first(&self) -> bool {
                self.0 == 0
            }
            pub fn process(&self, number: u64) -> ProcessId {
                ProcessId::new(number + self.0)
            }
            pub fn number(&self, process: ProcessId) -> u64 {
                process.0.saturating_sub(self.0)
            }
        }
        pub fn pids_of(mount: Option<usize>) -> Result<Pids, u64> {
            Ok(Pids(if mount == Some(9) { 100 } else { 0 }))
        }
        pub fn number(text: &str) -> Option<u64> {
            text.parse().ok()
        }
        pub fn digits(process: ProcessId) -> Result<Vec<u8>, u64> {
            Ok(process.0.to_string().into_bytes())
        }
    }
}

mod process {
    pub struct ProcessId(pub u64);
    impl ProcessId {
        pub fn new(id: u64) -> Self {
            Self(id)
        }
    }
}

use syscall_errno::{ENAMETOOLONG, ENOENT, EXDEV};
const PATH_MAX: usize = 4096;
const ROOT: usize = 0;
const GENERATION: u64 = 100;
const PARENTS: &[(u64, u64, &[u8])] = &[
    (200, GENERATION, b"bin"),
    (201, 200, b"deep"),
    (10, GENERATION, b"etc"),
    (12, 10, b"config"),
    (11, GENERATION, b"root"),
    (13, 11, b"data"),
];
/// A directory that was removed from `/bin`, and one whose parent went as well.
const REMOVED: (u64, u64, &[u8]) = (202, 200, b"old");
const GONE_WITH_PARENT: u64 = 203;
pub struct VNode {
    ino: u64,
    filesystem: mounts::Fs,
}
fn node(ino: u64) -> Arc<VNode> {
    Arc::new(VNode { ino, filesystem: mounts::Fs })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Mount(usize);
impl Mount {
    fn root_inode(self) -> u64 {
        mounts::table().get(self.0).unwrap().root
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Node {
    Virtual(Option<(usize, &'static str)>),
    Fs(Mount, u64),
    User(u32, u64),
    Object(()),
}
/// What a walk found, and its use of the mount.
struct Resolved<T> {
    on: Option<MountPin>,
    _place: T,
}
use mounts::MountPin;
fn entered_node((mount, ino): (usize, u64)) -> Node {
    Node::Fs(Mount(mount), ino)
}
#[derive(Clone, Copy)]
enum Target {
    Virtual,
    Inode { mount: Mount, ino: u64 },
    Absent {},
    User { node: u64 },
}

#[path = "../../kernel/src/fs/path_bytes.rs"]
mod path_bytes;
use path_bytes::join;
type Frame<'a> = path_bytes::Frame<'a, Node, Option<Arc<VNode>>>;

mod mounts {
    use super::*;
    use errno::Errno;
    use mount_table::{Entry, MountTable};

    /// No unmount comes by here.
    pub struct MountPin(usize);
    impl MountPin {
        pub fn id(&self) -> usize {
            self.0
        }
    }
    pub struct NamespaceView;
    impl NamespaceView {
        pub fn pin(&self, id: usize) -> Result<MountPin, Errno> {
            pin(id)
        }
        pub fn stale(&self) -> bool {
            false
        }
    }
    pub enum Entered {
        Ending(usize),
    }
    pub fn wait_ended(_: usize) -> Result<(), Errno> {
        Ok(())
    }
    pub fn pin(id: usize) -> Result<MountPin, Errno> {
        table().get(id).map(|_| MountPin(id)).ok_or(Errno(ENOENT))
    }
    pub fn pin_root(id: usize) -> Result<(MountPin, u64), Errno> {
        Ok((pin(id)?, table().get(id).ok_or(Errno(ENOENT))?.root))
    }
    pub fn covered_parent(id: usize) -> Option<(usize, u64)> {
        table().get(id)?.parent
    }

    /// The initial namespace.
    pub struct Here<'v>(pub &'v ());
    impl Here<'_> {
        pub fn root(&self) -> (usize, u64) {
            (ROOT, table().get(ROOT).unwrap().root)
        }
    }

    pub fn table() -> &'static MountTable<()> {
        static TABLE: OnceLock<MountTable<()>> = OnceLock::new();
        TABLE.get_or_init(|| {
            let mut table = MountTable::new();
            let flags = attrs::MountFlags::default();
            table
                .insert(Entry::new(
                    ROOT,
                    b"/".to_vec(),
                    "ext2",
                    flags,
                    (),
                    GENERATION,
                    None,
                    None,
                ).unwrap())
                .unwrap();
            table
                .insert(Entry::new(
                    1,
                    b"/home".to_vec(),
                    "ext2",
                    flags,
                    (),
                    2,
                    Some((ROOT, 22)),
                    Some((ROOT, GENERATION)),
                ).unwrap())
                .unwrap();
            for (id, path, root) in [
                (2, "/etc", 10),
                (3, "/root", 11),
                (4, "/var", 20),
                (5, "/run", 21),
                (6, "/.breenix-shared", 90),
            ] {
                table
                    .insert(Entry::new(
                        id,
                        path.as_bytes().to_vec(),
                        "ext2",
                        flags,
                        (),
                        root,
                        Some((ROOT, root)),
                        Some((ROOT, GENERATION)),
                    ).unwrap())
                    .unwrap();
                table.set_bind(id, (ROOT, root)).unwrap();
            }
            table
        })
    }
    pub enum Attachment {
        Root(usize),
        On((usize, u64), Vec<u8>),
    }
    pub fn attachment(id: usize) -> Option<Attachment> {
        let entry = table().get(id)?;
        if entry.is_space_root() {
            return Some(Attachment::Root(entry.space));
        }
        Some(Attachment::On(entry.parent?, entry.name().to_vec()))
    }
    pub fn is_mount_root(id: usize, ino: u64) -> bool {
        table().get(id).is_some_and(|entry| entry.root == ino) || table().enter((id, ino)).is_some()
    }
    pub fn path_is_mount(path: &[u8]) -> bool {
        path == b"/proc" || path == b"/dev"
    }
    pub fn filesystem(id: usize) -> Result<Fs, Errno> {
        table().get(id).map(|_| Fs).ok_or(Errno(ENOENT))
    }
    pub struct Fs;
    impl Fs {
        pub fn open(&self, ino: u64) -> Result<Arc<VNode>, Errno> {
            Ok(node(ino))
        }
        pub fn parent(&self, ino: u64) -> Result<u64, Errno> {
            Ok(PARENTS.iter().find(|entry| entry.0 == ino).map_or(ino, |entry| entry.1))
        }
    }
}
mod ufs_abi {
    pub mod payload {
        pub const ROOT: u64 = 1;
    }
}

#[path = "../../kernel/src/fs/namespace_walk.rs"]
mod namespace_walk;
use namespace_walk::{ancestry, is_mount_point, own_name, show_names, top, virtual_mount, virtual_text, GONE};

fn assert_path(mount: usize, ino: u64, path: &[u8]) {
    let (frames, space) = ancestry(Mount(mount), node(ino)).unwrap();
    assert_eq!(space, mount_table::INITIAL);
    assert_eq!(join(&frames).unwrap(), path);
    assert!(frames.iter().all(|frame| frame.pin.is_some()));
}

#[test]
fn generation_and_shared_directory_ancestry_stay_in_the_selected_namespace() {
    assert_eq!(top(&[], &mounts::Here(&())), Node::Fs(Mount(ROOT), GENERATION));
    for (mount, ino, path) in [
        (ROOT, GENERATION, b"/".as_slice()),
        (ROOT, 201, b"/bin/deep"),
        (2, 12, b"/etc/config"),
        (3, 13, b"/root/data"),
        (4, 20, b"/var"),
        (5, 21, b"/run"),
        (1, 2, b"/home"),
    ] {
        assert_path(mount, ino, path);
    }
}

/// procfs mounted on /tmp/p looks its entries up as /proc's, and a walk below
/// it keeps the mount it went through.
#[test]
fn a_virtual_filesystem_names_its_entries_wherever_it_is_mounted() {
    let frame = |name: &'static [u8], node| Frame { name: Cow::Borrowed(name), node, pin: None };
    let stack = [
        frame(b"tmp", Node::Fs(Mount(ROOT), 7)),
        frame(b"p", Node::Virtual(Some((9, "/proc")))),
        frame(b"1", Node::Virtual(None)),
        frame(b"ns", Node::Virtual(None)),
    ];
    assert_eq!(virtual_text(&stack).unwrap(), b"/proc/1/ns");
    assert_eq!(virtual_text(&stack[..2]).unwrap(), b"/proc");
    assert_eq!(join(&stack).unwrap(), b"/tmp/p/1/ns");
    assert_eq!(virtual_mount(&stack), Some(9));
    assert_eq!(virtual_mount(&stack[..1]), None);
}

/// Below a `/proc` of a PID namespace, processes and threads go by their numbers there,
/// and nothing else that is a number does. procfs itself gets the kernel's.
#[test]
fn a_proc_of_a_pid_namespace_names_processes_by_their_numbers_there() {
    let frame = |name: &'static [u8], node| Frame { name: Cow::Borrowed(name), node, pin: None };
    for (mount, process, thread) in [(9, "101", "102"), (8, "1", "2")] {
        let proc = || frame(b"proc", Node::Virtual(Some((mount, "/proc"))));
        let mut stack = vec![proc()];
        for (name, own) in [("1", process), ("task", "task"), ("2", thread), ("fd", "fd"), ("5", "5")] {
            let own_name = own_name(&stack, Cow::Borrowed(name.as_bytes())).unwrap();
            assert_eq!(own_name, own.as_bytes(), "{name} on mount {mount}");
            stack.push(Frame { name: own_name, node: Node::Virtual(None), pin: None });
        }
        show_names(&mut stack).unwrap();
        assert_eq!(join(&stack).unwrap(), b"/proc/1/task/2/fd/5");
        let stack = [proc(), frame(b"sys", Node::Virtual(None))];
        assert_eq!(own_name(&stack, Cow::Borrowed(b"1")).unwrap(), b"1".as_slice());
    }
}

#[test]
fn directory_storage_identity_recovers_bind_ancestry() {
    // An open descriptor can start from the native mount rather than its bind.
    assert_path(ROOT, 12, b"/etc/config");
    assert_path(ROOT, 13, b"/root/data");
}

/// `..` of a removed directory leads to where it was, or to a directory that is no more.
#[test]
fn a_removed_directory_is_still_below_the_one_it_was_in() {
    assert_path(ROOT, REMOVED.0, b"/bin/old");
    let (frames, _) = ancestry(Mount(ROOT), node(GONE_WITH_PARENT)).unwrap();
    let nodes: Vec<_> = frames.iter().map(|frame| frame.node).collect();
    assert_eq!(nodes, [Node::Fs(Mount(ROOT), GONE), Node::Fs(Mount(ROOT), GONE_WITH_PARENT)]);
}

#[test]
fn shared_roots_are_mount_points() {
    for (mount, ino, expected) in [
        (ROOT, GENERATION, true),
        (ROOT, 10, true),
        (ROOT, 11, true),
        (ROOT, 20, true),
        (ROOT, 21, true),
        (ROOT, 90, true),
        (ROOT, 200, false),
        (1, 2, true),
        (1, 10, false),
    ] {
        assert_eq!(
            is_mount_point(
                Target::Inode {
                    mount: Mount(mount),
                    ino
                },
                b""
            ),
            expected
        );
    }
    assert!(is_mount_point(Target::Virtual, b"/proc"));
    assert!(!is_mount_point(Target::Absent {}, b"/missing"));
}
