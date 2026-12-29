#!/usr/bin/env python3
"""Exercise the production detach block with a live open-file lease."""
from pathlib import Path
import os
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
harness = r'''
#![feature(allocator_api)]
extern crate alloc;
#[path = "@ROOT@/kernel/src/fs/attrs.rs"]
pub mod attrs;
#[path = "@ROOT@/kernel/src/fs/errno.rs"]
pub mod errno;
#[path = "@ROOT@/kernel/src/syscall/errno.rs"]
pub mod syscall_errno;
pub mod syscall { pub use crate::syscall_errno as errno; }
#[path = "@ROOT@/kernel/src/fs/vfs/mount_table.rs"]
pub mod mount_table;
use std::io::{self, Read, Write};
use ufs_abi::{Op, Request, Reply};
#[path = "@ROOT@/userspace/programs/src/smbfsd/request_loop.rs"]
mod request_loop;
use std::sync::{Arc, Mutex as StdMutex, MutexGuard};
use std::sync::atomic::{AtomicBool, Ordering};
struct Mutex<T>(StdMutex<T>);
impl<T> Mutex<T> {
    fn lock(&self) -> MutexGuard<'_, T> { self.0.lock().unwrap() }
}
mod crate_fs {
    pub use crate::{attrs, errno};
    pub mod vfs { pub mod mount {
        use crate::{mount_table::MountTable, errno::Errno, Mutex, StdMutex};
        pub static TABLE: Mutex<MountTable<()>> = Mutex(StdMutex::new(MountTable::new()));
        pub fn bridge(id: u64) -> Option<u64> {
            let storage = TABLE.lock().get(id as usize)?.storage();
            Some(storage as u64)
        }
        pub fn unmount_shared(id: usize, tree: bool, force: bool) -> Option<Result<(), Errno>> {
            let shared = TABLE.lock().shared(id, tree);
            shared.then(|| unmount_last(id, force))
        }
        pub fn unmount_last(id: usize, force: bool) -> Result<(), Errno> {
            let removed = TABLE.lock().remove(id, force)?;
            drop(removed);
            Ok(())
        }
    } }
    pub mod namei {
        pub enum Target { User { mount: u64, node: u64 } }
    }
}
use crate_fs as fs;
const EINVAL: i32 = 22;
pub const EBUSY: i32 = 16;
struct State { dead: bool, detached: bool, open_files: usize }
impl State { fn disconnect(&mut self) { self.dead = true; } }
struct Pin(Arc<AtomicBool>);
impl Drop for Pin { fn drop(&mut self) { self.0.store(true, Ordering::SeqCst); } }
struct Mount { id: u64, state: Mutex<State>, woken: AtomicBool }
impl Mount { fn finish_ended(&self) { self.woken.store(true, Ordering::SeqCst); } }
#[path = "@ROOT@/kernel/src/fs/ufs/detach.rs"]
mod detach;
static MOUNTS: Mutex<Vec<Arc<Mount>>> = Mutex(StdMutex::new(Vec::new()));
fn unmount(target: fs::namei::Target, flags: u64) -> Result<(), u64> {
    detach::validate_flags(flags)?;
    detach::mounted(target, flags)
}
struct Dev { errno: i32, read: bool, wrote: bool }
impl Read for Dev {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        assert!(!self.read, "daemon must stop after the reply error");
        self.read = true;
        Ok(Request { id: 9, op: Op::Read, node: 2, payload: b"" }.encode(bytes).unwrap())
    }
}
impl Write for Dev {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let reply = Reply::decode(bytes).unwrap();
        assert!(!self.wrote);
        self.wrote = true;
        assert_eq!((reply.id, reply.errno, reply.payload), (9, 0, b"data".as_slice()));
        Err(io::Error::from_raw_os_error(self.errno))
    }
    fn flush(&mut self) -> io::Result<()> { unreachable!() }
}
#[test]
fn daemon_exits_cleanly_if_detach_races_a_reply() {
    for (errno, clean) in [(107, true), (5, false)] {
        let mut dev = Dev { errno, read: false, wrote: false };
        let result = request_loop::serve_requests(
            &mut dev,
            |request, _| {
                assert_eq!(request.id, 9);
                (Ok(b"data".to_vec()), 0)
            },
            || {},
        );
        assert_eq!(result.is_ok(), clean, "{result:?}");
        assert!(dev.read && dev.wrote);
        if !clean {
            assert!(result.unwrap_err().starts_with("write /dev/ufs:"));
        }
    }
}
/// A copy of the mount in another namespace leaves alone: the daemon goes on
/// for the first one.
#[test]
fn a_copy_in_another_namespace_leaves_the_daemon_running() {
    let mount = Arc::new(Mount {
        id: 30, state: Mutex(StdMutex::new(State {
            dead: false, detached: false, open_files: 0,
        })), woken: AtomicBool::new(false),
    });
    MOUNTS.lock().push(mount.clone());
    let copy = {
        let mut table = fs::vfs::mount::TABLE.lock();
        let entry = |id, path: &[u8], root, cover| mount_table::Entry::new(id, path.to_vec(), "ufs",
            attrs::MountFlags::default(), (), root, cover, cover);
        table.insert(entry(29, b"/", 2, None)).unwrap();
        table.insert(entry(30, b"/u", 1, Some((29, 42)))).unwrap();
        let (_, copies) = table.copy_space(mount_table::INITIAL, false, |_| Some(())).unwrap();
        copies.into_iter().find(|(from, _)| *from == 30).unwrap().1
    };
    let point = |id| fs::namei::Target::User { mount: id, node: 1 };
    assert_eq!(unmount(point(copy as u64), 0), Ok(()));
    assert!(!mount.state.lock().detached);
    assert_eq!(unmount(point(30), 0), Ok(()));
    assert!(mount.state.lock().detached);
}
#[test]
fn detach_succeeds_with_a_live_open_file_and_wakes_the_daemon() {
    for flags in [1, 2] {
    let unpinned = Arc::new(AtomicBool::new(false));
    let mount = Arc::new(Mount {
        id: 9, state: Mutex(StdMutex::new(State {
            dead: false, detached: false, open_files: 1,
        })), woken: AtomicBool::new(false),
    });
    MOUNTS.lock().push(mount.clone());
    let mut entry = mount_table::Entry::new(9, b"/mnt".to_vec(), "ufs", attrs::MountFlags::default(),
        (), 1, Some((0, 42)), Some((0, 2)));
    entry.custody = Some(Arc::new(Pin(unpinned.clone())));
    fs::vfs::mount::TABLE.lock().insert(entry).unwrap();
    let held = fs::vfs::mount::TABLE.lock().pin(9).unwrap();
    let point = || fs::namei::Target::User { mount: 9, node: 1 };
    assert_eq!(unmount(point(), 0), Err(EBUSY as u64));
    assert_eq!(unmount(point(), 4), Err(EINVAL as u64));
    assert_eq!(MOUNTS.lock().len(), 1);
    {
        let state = mount.state.lock();
        assert!(!state.dead && !state.detached);
        assert_eq!(state.open_files, 1);
    }
    assert!(!mount.woken.load(Ordering::SeqCst));
    assert!(fs::vfs::mount::TABLE.lock().get(9).unwrap().custody.is_some());
    assert!(!unpinned.load(Ordering::SeqCst));
    assert_eq!(unmount(point(), flags), Ok(()));
    assert!(unpinned.load(Ordering::SeqCst), "detach must release the covered directory even while the daemon or an open file retains the mount");
    assert!(fs::vfs::mount::TABLE.lock().get(9).is_none());
    drop(held);
    assert!(MOUNTS.lock().is_empty(), "later fd calls cannot find the detached mount");
    let state = mount.state.lock();
    assert!(state.dead && state.detached, "endpoint must observe detached EOF");
    assert_eq!(state.open_files, 1, "detach must not consume the open lease");
    assert!(mount.woken.load(Ordering::SeqCst));
    }
}
'''.replace("@ROOT@", str(ROOT))
with tempfile.TemporaryDirectory(prefix="breenix-ufs-unmount-") as temporary:
    path = Path(temporary)
    test = path / "check.rs"
    test.write_text(harness)
    rustc = [os.environ.get("RUSTC", "rustc"), "--edition=2021", "-Dwarnings"]
    library = path / "libufs_abi.rlib"
    subprocess.run(rustc + ["--crate-type", "rlib", "--crate-name", "ufs_abi",
                    str(ROOT / "libs/ufs-abi/src/lib.rs"), "-o", str(library)], check=True)
    subprocess.run(rustc + ["--test", str(test), "--extern", f"ufs_abi={library}",
                    "-o", str(path / "check")], check=True)
    # The tests share the tables of daemons and mounts.
    subprocess.run([str(path / "check"), "--test-threads=1"], check=True)
