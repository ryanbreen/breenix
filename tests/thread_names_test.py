"""Names of threads at their edges: a null pointer, an empty name, and one too long, through the C
library's own source and through the kernel's answer to a write of no bytes."""
from pathlib import Path
import re
import unittest
from suite_collection_test import run_rust
ROOT = Path(__file__).resolve().parents[1]


class ThreadNames(unittest.TestCase):
    def test_pthread_setname_np(self):
        # name.rs over a kernel that records each call: descriptor 5 is the other thread's comm file.
        name = (ROOT / 'libs/libbreenix-libc/src/pthread/name.rs').read_text()
        run_rust(self, r'''
#![allow(dead_code)] // Reads of a name are not called here.
extern crate self as libbreenix;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::SeqCst};
use std::sync::Mutex;
const EINTR: i32 = 4;
const EINVAL: i32 = 22;
const ESRCH: i32 = 3;
struct Thread { id: AtomicU32 }
static OWN: Thread = Thread { id: AtomicU32::new(7) };
static OTHER: Thread = Thread { id: AtomicU32::new(80) };
struct Registry;
impl Registry { fn lock(&self) {} fn unlock(&self) {} }
static REGISTRY: Registry = Registry;
fn current() -> *mut Thread { &raw const OWN as *mut Thread }
unsafe fn find(handle: usize) -> *mut Thread {
    [&OWN, &OTHER].iter().map(|thread| &raw const **thread as *mut Thread).find(|thread| *thread as usize == handle)
        .unwrap_or(std::ptr::null_mut())
}
pub mod process {
    pub const PR_SET_NAME: i32 = 15;
    pub const PR_GET_NAME: i32 = 16;
}
static WRITTEN: Mutex<Option<Vec<u8>>> = Mutex::new(None);
static CALLS: AtomicUsize = AtomicUsize::new(0);
pub mod syscall {
    pub mod nr {
        pub const OPENAT: u64 = 1;
        pub const CLOSE: u64 = 2;
        pub const READ: u64 = 3;
        pub const WRITE: u64 = 4;
        pub const PRCTL: u64 = 5;
    }
    pub mod raw {
        use super::nr;
        use crate::{CALLS, SeqCst, WRITTEN};
        use std::ffi::CStr;
        pub unsafe fn syscall1(number: u64, file: u64) -> u64 {
            assert_eq!((number, file), (nr::CLOSE, 5));
            CALLS.fetch_add(1, SeqCst);
            0
        }
        pub unsafe fn syscall3(number: u64, file: u64, at: u64, len: u64) -> u64 {
            assert_eq!((number, file), (nr::WRITE, 5));
            CALLS.fetch_add(1, SeqCst);
            *WRITTEN.lock().unwrap() = Some(std::slice::from_raw_parts(at as *const u8, len as usize).to_vec());
            len
        }
        pub unsafe fn syscall4(number: u64, _: u64, path: u64, _: u64, _: u64) -> u64 {
            assert_eq!((number, CStr::from_ptr(path as *const _)), (nr::OPENAT, c"/proc/self/task/80/comm"));
            CALLS.fetch_add(1, SeqCst);
            5
        }
        pub unsafe fn syscall5(number: u64, request: u64, name: u64, _: u64, _: u64, _: u64) -> u64 {
            assert_eq!((number, request), (nr::PRCTL, crate::process::PR_SET_NAME as u64));
            CALLS.fetch_add(1, SeqCst);
            *WRITTEN.lock().unwrap() = Some(CStr::from_ptr(name as *const _).to_bytes().to_vec());
            0
        }
    }
}
mod name {
@NAME@}
/// What a call answers, and the name that reached the kernel.
fn set(thread: &'static Thread, name: *const u8) -> (i32, Option<Vec<u8>>) {
    *WRITTEN.lock().unwrap() = None;
    let answer = unsafe { name::pthread_setname_np(&raw const *thread as usize, name) };
    (answer, WRITTEN.lock().unwrap().take())
}
#[test]
fn names_at_their_edges() {
    for thread in [&OWN, &OTHER] {
        assert_eq!(set(thread, std::ptr::null()), (EINVAL, None));
        assert_eq!(set(thread, c"0123456789abcdef".as_ptr().cast()), (34, None));
        assert_eq!(CALLS.swap(0, SeqCst), 0, "a refused name reached the kernel");
        assert_eq!(set(thread, c"".as_ptr().cast()), (0, Some(Vec::new())));
        assert_eq!(set(thread, c"0123456789abcde".as_ptr().cast()), (0, Some(b"0123456789abcde".to_vec())));
        CALLS.store(0, SeqCst);
    }
}
'''.replace('@NAME@', re.sub(r'(?m)^//!.*\n', '', name).replace('#[no_mangle]\n', '')))

    def test_a_write_of_no_bytes(self):
        # write(2)'s answer to an empty write, from the kernel's source: the name of a comm file's
        # task becomes empty, and a map of IDs refuses it, as in Linux 7.0. No other file sees anything.
        source = (ROOT / 'kernel/src/syscall/handlers.rs').read_text()
        start = source.index('    if buf_ptr == 0 || count == 0 {', source.index('fn write_with_limit('))
        guard = source[start:source.index('\n    }\n', start) + 7]
        functions = ''
        for name in ('comm_task', 'write_empty_text'):
            found = source.find(f'\nfn {name}(')
            if found >= 0:
                functions += source[found:source.index('\n}\n', found) + 3]
        run_rust(self, r'''
#![allow(dead_code)]
use std::cell::RefCell;
mod errno { pub const EINVAL: i32 = 22; }
#[derive(Debug, PartialEq)]
enum SyscallResult { Ok(u64), Err(u64) }
thread_local!(static NAMED: RefCell<Vec<(u64, Option<u64>, Vec<u8>)>> = const { RefCell::new(Vec::new()) });
mod fs {
    pub mod procfs {
        #[derive(Clone, Copy)] pub enum Hold { Comm, Limits, UidMap }
        impl Hold { pub fn of_user_ns(self) -> bool { matches!(self, Hold::UidMap) } }
        #[derive(Clone, Copy)] pub enum TaskFile { Comm, Stat }
        #[derive(Clone, Copy)] pub enum ProcEntryType { Holds(u64, Hold), TaskFile(u64, u64, TaskFile) }
        pub fn write_comm(pid: u64, tid: Option<u64>, name: &[u8]) -> Result<(), u64> {
            if pid != 40 { return Err(22); }
            crate::NAMED.with(|named| named.borrow_mut().push((pid, tid, name.to_vec())));
            Ok(())
        }
    }
}
mod ipc {
    pub struct ProcfsFile { pub source: crate::fs::procfs::ProcEntryType }
    pub enum FdKind { ProcfsFile(ProcfsFile), Epoll }
    pub mod fd {
        pub struct FileDescriptor { pub kind: super::FdKind, pub writable: bool }
        impl FileDescriptor { pub fn writable(&self) -> bool { self.writable } }
    }
}
mod process {
    use crate::fs::procfs::{Hold, ProcEntryType::{self, Holds, TaskFile as OfTask}, TaskFile};
    use crate::ipc::{fd::FileDescriptor, FdKind, ProcfsFile};
    pub struct Table(pub Vec<FileDescriptor>);
    pub struct Process { pub fd_table: Table }
    pub struct Manager(pub Process);
    pub fn manager() -> Option<Manager> {
        let open = |source: ProcEntryType, writable| FileDescriptor { kind: FdKind::ProcfsFile(ProcfsFile { source }), writable };
        Some(Manager(Process { fd_table: Table(vec![
            open(Holds(40, Hold::Comm), true), open(OfTask(40, 41, TaskFile::Comm), true), open(Holds(50, Hold::Comm), true),
            open(Holds(40, Hold::Comm), false), open(Holds(40, Hold::Limits), true), open(OfTask(40, 41, TaskFile::Stat), true),
            FileDescriptor { kind: FdKind::Epoll, writable: true }, open(Holds(40, Hold::UidMap), true),
        ]) }))
    }
}
enum Target { Number(u64), Vector { first: bool } }
fn empty_transfer(fd: i32, _: bool) -> Result<Option<ipc::fd::FileDescriptor>, u64> {
    process::manager().unwrap().0.fd_table.0.into_iter().nth(fd as usize).map(Some).ok_or(9)
}
@FUNCTIONS@
fn write(fd: u64, buf_ptr: u64, count: u64) -> SyscallResult {
    let target = Target::Number(fd);
@GUARD@
    panic!("not an empty write")
}
fn named() -> Vec<(u64, Option<u64>, Vec<u8>)> { NAMED.with(|named| named.take()) }
#[test]
fn an_empty_write_empties_a_name() {
    assert_eq!((write(0, 64, 0), named()), (SyscallResult::Ok(0), vec![(40, None, vec![])]));
    assert_eq!((write(1, 0, 0), named()), (SyscallResult::Ok(0), vec![(40, Some(41), vec![])]));
    assert_eq!((write(2, 64, 0), named()), (SyscallResult::Err(22), vec![]), "another process's task");
    assert_eq!((write(7, 64, 0), named()), (SyscallResult::Err(22), vec![]), "a map");
    assert_eq!((write(8, 64, 0), named()), (SyscallResult::Err(9), vec![]));
    for fd in 3..7 {
        assert_eq!((write(fd, 64, 0), named()), (SyscallResult::Ok(0), vec![]));
    }
    // A null buffer with a length is no empty name.
    write(0, 0, 5);
    assert_eq!(named(), vec![]);
}
'''.replace('@FUNCTIONS@', functions.replace('super::errno', 'errno')).replace('@GUARD@', guard))


if __name__ == '__main__':
    unittest.main()
