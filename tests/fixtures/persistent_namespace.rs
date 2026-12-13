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
    pub mod names {
        use crate::{VNode, PARENTS};
        use std::sync::Arc;

        pub(crate) fn parent_name(node: &VNode) -> Result<(Arc<VNode>, Vec<u8>), u64> {
            let (parent, name) = PARENTS
                .iter()
                .find_map(|&(ino, parent, name)| (ino == node.ino).then_some((parent, name)))
                .ok_or(2u64)?;
            Ok((Arc::new(VNode { ino: parent }), name.to_vec()))
        }
    }
}

mod fs {
    pub use crate::{attrs, errno, vfs};
}

use syscall_errno::{ENAMETOOLONG, ENOENT};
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
struct VNode {
    ino: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Mount(usize);
impl Mount {
    fn root() -> Self {
        Self(ROOT)
    }
    fn root_inode(self) -> u64 {
        mounts::table().get(self.0).unwrap().root
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Node {
    Virtual,
    Fs(Mount, u64),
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
type Frame<'a> = path_bytes::Frame<'a, Node, Option<Arc<VNode>>>;

mod mounts {
    use super::*;
    use mount_table::{Entry, MountTable};

    pub struct NamespaceView;
    impl NamespaceView {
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
                ))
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
                ))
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
                    ))
                    .unwrap();
                table.set_bind(id, (ROOT, root)).unwrap();
            }
            table
        })
    }
    pub fn attachment(id: usize) -> Option<((usize, u64), Vec<u8>)> {
        let entry = table().get(id)?;
        Some((entry.parent?, entry.path.strip_prefix(b"/")?.to_vec()))
    }
    pub fn is_mount_root(id: usize, ino: u64) -> bool {
        table().get(id).is_some_and(|entry| entry.root == ino) || table().enter((id, ino)).is_some()
    }
    pub fn path_is_mount(path: &[u8]) -> bool {
        path == b"/proc" || path == b"/dev"
    }
    pub fn filesystem(id: usize) -> Result<Fs, u64> {
        table().get(id).map(|_| Fs).ok_or(2)
    }
    pub struct Fs;
    impl Fs {
        pub fn open(&self, ino: u64) -> Result<Arc<VNode>, u64> {
            Ok(Arc::new(VNode { ino }))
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
use namespace_walk::{ancestry, is_mount_point, top};

fn assert_path(mount: usize, ino: u64, path: &[u8]) {
    let frames = ancestry(Mount(mount), Arc::new(VNode { ino })).unwrap();
    assert_eq!(path_bytes::join(&frames).unwrap(), path);
    assert!(frames.iter().all(|frame| frame.pin.is_some()));
}

#[test]
fn generation_and_shared_directory_ancestry_stay_in_the_selected_namespace() {
    assert_eq!(top(&[], &mounts::NamespaceView), Node::Fs(Mount(ROOT), GENERATION));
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

#[test]
fn directory_storage_identity_recovers_bind_ancestry() {
    // An open descriptor can start from the native mount rather than its bind.
    assert_path(ROOT, 12, b"/etc/config");
    assert_path(ROOT, 13, b"/root/data");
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
