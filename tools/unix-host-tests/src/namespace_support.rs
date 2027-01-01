//! Filesystem boundary shims for the production namespace table. The host
//! exercises socket binding/lookup policy; guest tests validate ext2/namei.
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

pub mod irq_safe_mutex {
    pub use crate::masked::IrqSpinLock as IrqSafeMutex;
}
#[path = "../../../kernel/src/fs/attrs.rs"]
pub mod attrs;
#[path = "../../../kernel/src/fs/errno.rs"]
pub mod errno;
pub mod fs {
    pub use super::{attrs, errno};

    pub mod permissions {
        use super::attrs::InodeAttrs;
        pub struct Credentials {
            pub umask: u32,
            pub euid: super::attrs::Kuid,
        }
        impl Credentials {
            pub fn current(_real: bool) -> Result<Self, u64> {
                Ok(Self {
                    umask: 0o022,
                    euid: super::attrs::Kuid::ROOT,
                })
            }
            pub fn may(&self, attrs: InodeAttrs, wanted: u32) -> bool {
                (attrs.mode >> 6) & wanted == wanted
            }
        }
    }
    pub mod namei {
        #[derive(Clone, Copy)]
        pub struct Mount(pub usize);
        pub enum Target {
            Inode { mount: Mount, ino: u64 },
            Absent { mount: Mount },
        }
        #[derive(PartialEq)]
        pub enum FinalPart {
            Name,
        }
        pub struct Resolved {
            pub name: Vec<u8>,
            pub final_part: FinalPart,
            pub trailing_slash: bool,
            pub target: Target,
            pub virtual_absent: bool,
        }
        impl Resolved {
            pub fn final_name(&self) -> &[u8] {
                &self.name
            }
        }
        pub fn resolve_socket_path(
            path: &[u8],
            _create: bool,
            _cred: &super::permissions::Credentials,
        ) -> Result<Resolved, u64> {
            super::super::metadata::resolve_bytes(path)
        }
    }
    pub mod vfs {
        use super::super::{HostFs, FS, MOUNT};
        use super::attrs::InodeAttrs;
        use super::errno::Errno;
        use std::sync::Arc;

        pub fn device_number(mount: usize, _ino: u64) -> u64 {
            mount as u64 + 0x800
        }
        pub struct VNode {
            pub mount: usize,
            pub ino: u64,
            pub incarnation: u64,
        }
        #[derive(Clone, Copy, PartialEq, Eq)]
        pub enum NodeKind {
            Socket,
            Regular,
        }
        pub struct Attrs {
            pub kind: NodeKind,
            pub attrs: InodeAttrs,
            pub nlink: u64,
        }
        /// The stand-in directory carries no ACL, so checks take the mode.
        pub mod acl {
            use super::super::attrs::{posix_acl::Acl, InodeAttrs};
            use super::super::permissions::Credentials;
            use super::{Attrs, Errno, HostFs};
            pub struct Acls;
            impl Acls {
                pub fn of(&self, _: &Attrs) -> Result<Option<&Acl>, Errno> {
                    Ok(None)
                }
            }
            pub fn with_acls<T>(
                _: &HostFs,
                _: &Credentials,
                mut op: impl FnMut(&Acls) -> Result<T, Errno>,
            ) -> Result<T, Errno> {
                op(&Acls)
            }
            pub fn may(cred: &Credentials, _: &HostFs, _: u64, attrs: InodeAttrs, wanted: u32) -> bool {
                cred.may(attrs, wanted)
            }
            pub enum Created {
                Node,
            }
            pub fn inherit(
                fs: &HostFs,
                dir: u64,
                _: &[u8],
                ino: u64,
                _: super::super::attrs::Kuid,
                _: Created,
                bits: u32,
            ) -> Result<(), Errno> {
                fs.inherit_acls(dir, ino, bits)
            }
        }
        pub mod mount {
            pub fn filesystem(id: usize) -> Result<&'static super::HostFs, super::Errno> {
                assert_eq!(id, super::MOUNT);
                Ok(&super::FS)
            }
            /// The one mount here is writable.
            pub fn may_write(id: usize) -> Result<(), super::Errno> {
                filesystem(id).map(|_| ())
            }
        }
        pub mod names {
            use super::{Arc, Errno, HostFs, VNode, FS, MOUNT};
            pub fn entry_dir(
                resolved: &crate::fs::namei::Resolved,
            ) -> Result<(&'static HostFs, Arc<VNode>, usize), Errno> {
                assert!(matches!(resolved.target, crate::fs::namei::Target::Absent { .. }));
                Ok((
                    &FS,
                    Arc::new(VNode {
                        mount: MOUNT,
                        ino: 0,
                        incarnation: 0,
                    }),
                    MOUNT,
                ))
            }
        }
    }
}

use fs::vfs::{Attrs, NodeKind, VNode};
use fs::{attrs::InodeAttrs, errno::Errno};

const MOUNT: usize = 1;

struct Node {
    handle: Arc<VNode>,
    mode: u32,
    kind: NodeKind,
}
struct State {
    paths: BTreeMap<Vec<u8>, Node>,
    next: u64,
}
pub struct HostFs(Mutex<State>);
impl HostFs {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }
    pub fn open(&self, ino: u64) -> Result<Arc<VNode>, Errno> {
        self.lock()
            .paths
            .values()
            .find(|node| node.handle.ino == ino)
            .map(|node| node.handle.clone())
            .ok_or(Errno(2))
    }
    pub fn getattr(&self, ino: u64) -> Result<Attrs, Errno> {
        let state = self.lock();
        let node = state
            .paths
            .values()
            .find(|node| node.handle.ino == ino)
            .ok_or(Errno(2))?;
        Ok(Attrs {
            kind: node.kind,
            attrs: InodeAttrs::new(node.mode, 0, 0),
            nlink: 1,
        })
    }
    pub fn create_open(
        &self,
        parent: u64,
        name: &[u8],
        kind: NodeKind,
        authorize: &dyn Fn(Attrs) -> Result<InodeAttrs, Errno>,
        prepare: &mut dyn FnMut(Arc<VNode>) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        assert_eq!(parent, 0);
        let mut state = self.lock();
        if state.paths.contains_key(name) {
            return Err(Errno(17));
        }
        let attrs = authorize(Attrs {
            kind: NodeKind::Regular,
            attrs: InodeAttrs::new(0o40777, 0, 0),
            nlink: 2,
        })?;
        let ino = state.next;
        state.next += 1;
        let handle = Arc::new(VNode {
            mount: MOUNT,
            ino,
            incarnation: 1,
        });
        prepare(handle.clone())?;
        state.paths.insert(
            name.to_vec(),
            Node {
                handle,
                mode: attrs.mode,
                kind,
            },
        );
        Ok(())
    }
}
impl AsRef<HostFs> for HostFs {
    fn as_ref(&self) -> &HostFs {
        self
    }
}

impl HostFs {
    /// The stand-in directory has no default ACL: inheritance is a no-op.
    pub fn inherit_acls(&self, _dir: u64, _ino: u64, _bits: u32) -> Result<(), Errno> {
        Ok(())
    }
}
static FS: HostFs = HostFs(Mutex::new(State {
    paths: BTreeMap::new(),
    next: 1,
}));

pub mod metadata {
    use super::*;
    pub fn resolve_bytes(path: &[u8]) -> Result<fs::namei::Resolved, u64> {
        use fs::namei::{FinalPart, Mount, Resolved, Target};
        let state = FS.lock();
        let name = path.rsplit(|byte| *byte == b'/').next().unwrap();
        Ok(Resolved {
            name: name.to_vec(),
            final_part: FinalPart::Name,
            trailing_slash: path.ends_with(b"/"),
            target: match state.paths.get(name) {
                Some(node) => Target::Inode {
                    mount: Mount(MOUNT),
                    ino: node.handle.ino,
                },
                None => Target::Absent { mount: Mount(MOUNT) },
            },
            virtual_absent: false,
        })
    }
}
pub mod fifo_policy {
    pub fn check_parent_access(
        attrs: super::InodeAttrs,
        nlink: u64,
        _cred: &super::fs::permissions::Credentials,
        _extra: Option<()>,
    ) -> Result<super::attrs::Kgid, u64> {
        assert!(attrs.is_dir());
        assert_eq!(nlink, 2);
        Ok(attrs.gid)
    }
    /// The stand-in directory keeps no inode flags, so only the access check applies.
    pub fn check_parent_edit(
        parent: &super::fs::vfs::Attrs,
        cred: &super::fs::permissions::Credentials,
        owner: Option<()>,
        _acl: Option<&super::fs::attrs::posix_acl::Acl>,
    ) -> Result<super::attrs::Kgid, u64> {
        check_parent_access(parent.attrs, parent.nlink, cred, owner)
    }
    pub fn creation_mode(
        mode: u32,
        cred: &super::fs::permissions::Credentials,
        _gid: super::attrs::Kgid,
        _dir: bool,
    ) -> u16 {
        (mode & !cred.umask) as u16
    }
    /// The stand-in directory has no default ACL: `creation_mode`, with no bits to inherit.
    pub fn creation_mode_in(
        _parent: super::InodeAttrs,
        mode: u32,
        cred: &super::fs::permissions::Credentials,
        gid: super::attrs::Kgid,
        dir: bool,
    ) -> (u16, Option<u32>) {
        (creation_mode(mode, cred, gid, dir), None)
    }
}

#[test]
fn abstract_bind_uses_every_byte_and_releases_by_socket_identity() {
    use crate::{addr::UnixName, unix_ns::*};
    let a = crate::protocol_support::make_socket(1);
    let b = crate::protocol_support::make_socket(1);
    let short = UnixName::Abstract(b"ns-test-a".to_vec());
    let long = UnixName::Abstract(b"ns-test-a\0".to_vec());
    bind_name(&short, Arc::downgrade(&a)).unwrap();
    assert_eq!(bind_name(&short, Arc::downgrade(&b)), Err(98));
    bind_name(&long, Arc::downgrade(&b)).unwrap();
    assert!(Arc::ptr_eq(&lookup(&short).unwrap(), &a));
    assert!(Arc::ptr_eq(&lookup(&long).unwrap(), &b));
    unbind(&a);
    unbind(&b);
    assert!(matches!(lookup(&short), Err(111)));
    bind_name(&short, Arc::downgrade(&b)).unwrap();
    unbind(&b);
}

#[test]
fn pathname_nodes_are_exclusive_persist_on_close_and_unlink_hides_binding() {
    use crate::{addr::UnixName, unix_ns::*};
    let a = crate::protocol_support::make_socket(1);
    let b = crate::protocol_support::make_socket(1);
    let path = UnixName::Path(b"/tmp/ns-test-path".to_vec());
    bind_name(&path, Arc::downgrade(&a)).unwrap();
    assert_eq!(bind_name(&path, Arc::downgrade(&b)), Err(98));
    assert!(Arc::ptr_eq(&lookup(&path).unwrap(), &a));
    let old = FS.lock().paths.remove(b"ns-test-path".as_slice()).unwrap();
    assert!(matches!(lookup(&path), Err(2)));
    bind_name(&path, Arc::downgrade(&b)).unwrap();
    assert!(Arc::ptr_eq(&lookup(&path).unwrap(), &b));
    unbind(&a);
    assert!(Arc::ptr_eq(&lookup(&path).unwrap(), &b));
    unbind(&b);
    assert!(matches!(lookup(&path), Err(111)));
    assert_eq!(bind_name(&path, Arc::downgrade(&a)), Err(98));
    drop(old);
}

#[test]
fn ordinary_files_are_refused_and_socket_write_permission_is_checked() {
    use crate::{addr::UnixName, unix_ns::*};
    let path = UnixName::Path(b"/tmp/ns-test-regular".to_vec());
    FS.create_open(
        0,
        b"ns-test-regular",
        NodeKind::Regular,
        &|_| Ok(InodeAttrs::new(0o100666, 0, 0)),
        &mut |_| Ok(()),
    )
    .unwrap();
    assert!(matches!(lookup(&path), Err(111)));
    let a = crate::protocol_support::make_socket(1);
    let path = UnixName::Path(b"/tmp/ns-test-readonly".to_vec());
    bind_name(&path, Arc::downgrade(&a)).unwrap();
    FS.lock()
        .paths
        .get_mut(b"ns-test-readonly".as_slice())
        .unwrap()
        .mode = 0o140444;
    assert!(matches!(lookup(&path), Err(13)));
    unbind(&a);
}

#[test]
fn relocated_release_removes_the_original_inode_pin() {
    use crate::{
        addr::{SockAddr, UnixName},
        object::{Socket, SocketProto},
    };
    let socket = crate::protocol_support::make_socket(1);
    let name = SockAddr::Unix(UnixName::Path(b"/tmp/ns-relocated".to_vec()));
    socket.ops().bind(&socket, &name).unwrap();
    let inode = FS
        .lock()
        .paths
        .get(b"ns-relocated".as_slice())
        .unwrap()
        .handle
        .clone();
    assert_eq!(Arc::strong_count(&inode), 3); // filesystem, binding, observer
    let mut moved = Arc::try_unwrap(socket).ok().unwrap();
    let protocol = moved.proto.detach();
    drop(moved);
    assert_eq!(Arc::strong_count(&inode), 3);
    let carcass = Socket::new(1, 1, 0, protocol).unwrap();
    assert!(matches!(carcass.proto, SocketProto::Unix(_)));
    drop(carcass);
    assert_eq!(Arc::strong_count(&inode), 2); // binding released by original identity
}

#[test]
fn an_absent_final_component_is_enoent() {
    use crate::{addr::UnixName, unix_ns::lookup};
    assert!(matches!(
        lookup(&UnixName::Path(b"/tmp/ns-missing-final".to_vec())),
        Err(2)
    ));
}

#[test]
fn socket_paths_preserve_non_utf8_bytes() {
    use crate::{
        addr::{SockAddr, UnixName},
        unix_ns::lookup,
    };
    let a = crate::protocol_support::make_socket(1);
    let b = crate::protocol_support::make_socket(1);
    let aname = UnixName::Path(b"/tmp/byte-\xff".to_vec());
    let bname = UnixName::Path(b"/tmp/byte-\xfe".to_vec());
    a.ops().bind(&a, &SockAddr::Unix(aname.clone())).unwrap();
    b.ops().bind(&b, &SockAddr::Unix(bname.clone())).unwrap();
    assert!(Arc::ptr_eq(&lookup(&aname).unwrap(), &a));
    assert!(Arc::ptr_eq(&lookup(&bname).unwrap(), &b));
}
