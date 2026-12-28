//! Production fsync and syncfs over a descriptor table that another thread changes.
use crate::syscall_errno as errno;
use std::{any::Any, cell::RefCell, sync::Arc};

#[derive(Debug, PartialEq)]
pub enum SyscallResult {
    Ok(u64),
    Err(u64),
}

pub trait IpcFile {
    fn as_any(&self) -> &dyn Any;
    fn sync(&self) -> Result<(), u64> {
        Err(errno::EINVAL as u64)
    }
}

mod ufs {
    pub mod file {
        /// A file of a filesystem that a process serves, by its number.
        pub struct UfsFile(pub u64);

        impl UfsFile {
            pub fn sync(&self) -> Result<(), u64> {
                super::super::SYNCED.with_borrow_mut(|synced| synced.push(self.0));
                if self.0 == super::super::FAILING { Err(super::super::errno::EIO as u64) } else { Ok(()) }
            }
        }
    }
}

impl IpcFile for ufs::file::UfsFile {
    fn as_any(&self) -> &dyn Any {
        self
    }
}

pub struct RegularFile {
    open: crate::vfs::file::OpenFile,
}

pub struct Fifo {
    handle: Option<Arc<crate::vfs::VNode>>,
}

/// The descriptors that the two calls tell apart. Only `Ipc` is made here.
#[allow(dead_code)]
#[derive(Clone)]
enum FdKind {
    RegularFile(Arc<RegularFile>),
    Directory(Arc<crate::Mutex<crate::DirectoryFile>>),
    Ipc(Arc<dyn IpcFile>),
    FifoRead((), (), Arc<crate::Mutex<Fifo>>),
    FifoWrite((), (), Arc<crate::Mutex<Fifo>>),
    FifoReadWrite((), (), Arc<crate::Mutex<Fifo>>),
}

#[derive(Clone)]
struct FileDescriptor {
    kind: FdKind,
    namespace_node: Option<Arc<crate::vfs::VNode>>,
}

const FAILING: u64 = 1;
const OTHER: u64 = 2;

thread_local! {
    /// The files that descriptor 3 leads to, one for each lookup of it.
    static TABLE: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
    static SYNCED: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
}

mod metadata {
    use super::*;

    /// The file at `fd`. Another thread closes it right after the lookup, and
    /// its next open gets the same number.
    pub fn io_entry(fd: i32) -> Result<FileDescriptor, u64> {
        assert_eq!(fd, 3);
        let file = TABLE.with_borrow_mut(|table| table.remove(0));
        Ok(FileDescriptor { kind: FdKind::Ipc(Arc::new(ufs::file::UfsFile(file))), namespace_node: None })
    }
}

mod production {
    use super::{FdKind, SyscallResult};
    include!(concat!(env!("OUT_DIR"), "/syncfs.rs"));
}

#[test]
fn a_reused_descriptor_number_does_not_change_the_file_that_is_written() {
    for call in [production::sys_fsync, production::sys_syncfs] {
        TABLE.set(vec![FAILING, OTHER]);
        let result = call(3);
        assert_eq!(SYNCED.take(), [FAILING]);
        assert_eq!(result, SyscallResult::Err(errno::EIO as u64));
    }
}
