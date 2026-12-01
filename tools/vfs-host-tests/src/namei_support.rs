//! Virtual namespaces are empty in the native pathname fixture.
pub mod ipc {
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

pub mod devfs {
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
    pub struct Entry {
        pub entry_type: EntryType,
    }
    pub struct EntryType;

    impl EntryType {
        pub fn is_directory(&self) -> bool {
            false
        }
    }

    pub fn lookup_by_path(_: &str) -> Option<Entry> {
        None
    }

    pub fn link_target(_: &str) -> Option<Result<Vec<u8>, u64>> {
        None
    }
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

        pub fn getattr(_: u64, _: u64) -> Result<Attr, u64> {
            Err(ENOENT as u64)
        }

        pub fn lookup(_: u64, _: u64, _: &[u8]) -> Result<Attr, u64> {
            Err(ENOENT as u64)
        }

        pub fn parent(_: u64, _: u64) -> Result<(u64, Vec<u8>), u64> {
            Err(ENOENT as u64)
        }

        pub fn attrs(_: Attr) -> InodeAttrs {
            unreachable!("no daemon mounted")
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
