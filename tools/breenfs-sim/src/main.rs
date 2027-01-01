//! breenfs-sim: the kernel's BreenFS, VFS adapter, path cache and buffer
//! cache, compiled from the kernel's own source files, run over a simulated
//! FLUSH-only virtio-blk device and a virtual clock. See README.md.
//!
//! The crate root below wires the kernel source exactly as
//! tools/vfs-host-tests/src/lib.rs does (the same `#[path]` files and host
//! stand-ins), without that crate's test modules. The simulator itself is
//! in `sim/`.
#![feature(allocator_api)]
// Kernel source compiled outside its test harness: the `#[test]` functions
// of its `cfg(test)` modules are not compiled, so their helpers and imports
// read as unused here. The allowance covers the kernel-wiring modules only;
// the simulator's own modules (`sim`) are checked normally.
extern crate alloc;
// Count the spin mutexes taken by the included kernel code, as the host
// crates do: `spin::Mutex` is `counted_mutex::Mutex`.
extern crate self as spin;
#[allow(dead_code)]
#[path = "../../breenfs-host-tests/src/counted_mutex.rs"]
mod counted_mutex;
pub use counted_mutex::Mutex;
pub use spin_raw::{
    MutexGuard, Once, RwLock, RwLockReadGuard, RwLockUpgradableGuard, RwLockWriteGuard,
};
#[allow(dead_code, unused_imports)]
#[path = "../../ext2-host-tests/src/block.rs"]
pub mod block;
#[allow(unused_imports)]
use block::{BlockDevice, BlockError, HardwareDisk};
#[allow(unused_imports)]
pub use block::{gpt, partition};
#[allow(dead_code, unused_imports)]
#[path = "../../../kernel/src/boot/intent.rs"]
pub mod intent;
#[allow(dead_code, unused_imports)]
#[path = "../../ext2-host-tests/src/ext2.rs"]
pub mod storage;
pub mod boot {
    pub use crate::intent;
}
#[allow(dead_code, unused_imports)]
#[path = "../../../kernel/src/fs/attrs.rs"]
pub mod attrs;
#[allow(dead_code, unused_imports)]
#[path = "../../../kernel/src/fs/errno.rs"]
pub mod errno;
#[allow(dead_code, unused_imports)]
#[path = "../../../kernel/src/syscall/errno.rs"]
pub mod syscall_errno;
#[allow(dead_code, unused_imports)]
#[path = "../../vfs-host-tests/src/userptr.rs"]
pub mod host_userptr;
#[path = "../../../kernel/src/syscall/plain_data.rs"]
pub mod plain_data;
pub mod syscall {
    pub use crate::host_userptr as userptr;
    pub use crate::plain_data;
    pub use crate::syscall_errno as errno;
    // The kernel's pathname copy-in, which the simulator's syscalls run.
    pub use crate::user_path_impl as user_path;
}
#[allow(dead_code, unused_imports)]
#[path = "../../../kernel/src/fs/ext2/adapter.rs"]
pub mod adapter;
#[allow(dead_code, unused_imports)]
#[path = "../../vfs-host-tests/src/host_mounts.rs"]
pub mod host_mounts;
#[allow(dead_code, unused_imports)]
#[path = "../../../kernel/src/fs/vfs/mod.rs"]
pub mod vfs;
pub mod ext2 {
    pub use crate::host_mounts::{mount_home_device, mount_root_device};
    pub use crate::host_mounts::{read_mount, read_mount as sync_mount_guard, write_mount};
    pub use crate::storage::rename::RenameError;
    pub use crate::storage::*;
    pub mod live_inode {
        pub use crate::host_mounts::MountPin;
        pub use crate::storage::live_inode::*;
    }
}
#[path = "../../test-support/notify.rs"]
pub mod notify;

pub mod fs {
    pub use crate::notify;
    pub use crate::namei_support::{devfs, devptsfs, procfs, ufs};
    pub use crate::statfs_support::namei;
    pub use crate::{attrs, breenfs, errno, ext2, permissions};

    pub mod vfs {
        pub use crate::statfs_support::mount;
        pub use crate::vfs::*;
    }

    pub use crate::native_namei_wrapper::native_namei;
}
pub fn arch_without_interrupts<R>(f: impl FnOnce() -> R) -> R {
    f()
}
#[allow(dead_code, unused_imports)]
#[path = "../../breenfs-host-tests/src/test_clock.rs"]
pub mod time;

#[allow(dead_code, unused_imports)]
#[path = "../../../kernel/src/memory/readahead.rs"]
pub mod page_readahead;
#[allow(dead_code, unused_imports)]
#[path = "../../../kernel/src/memory/page_tree.rs"]
pub mod cache_tree;
#[allow(dead_code, unused_imports)]
#[path = "../../../kernel/src/memory/lru.rs"]
pub mod cache_lru;
#[allow(dead_code, unused_imports)]
#[path = "../../../kernel/src/memory/dirty_limit.rs"]
pub mod page_dirty_limit;
#[allow(dead_code)]
#[path = "../../../kernel/src/memory/oom_score.rs"]
pub mod page_oom_score;
#[allow(dead_code, unused_imports)]
pub mod memory {
    pub fn physical_memory_offset() -> HostOffset {
        HostOffset
    }
    pub struct HostOffset;
    impl HostOffset {
        pub fn as_u64(&self) -> u64 {
            0
        }
    }
    pub use super::cache_lru as lru;
    pub use super::cache_tree as page_tree;
    pub use super::page_dirty_limit as dirty_limit;
    pub use super::page_oom_score as oom_score;
    pub use super::page_readahead as readahead;
    pub mod file_map {
        include!("../../breenfs-host-tests/src/mapping_support.rs");
    }
}

pub use vfs::mount_table;

#[allow(dead_code, unused_imports)]
#[path = "../../../kernel/src/fs/permissions.rs"]
pub mod permissions;
#[allow(dead_code)]
#[path = "../../../kernel/src/process/capability.rs"]
pub mod capability;
#[allow(dead_code, unused_imports)]
#[path = "../../../kernel/src/process/credentials.rs"]
pub mod credentials;
#[allow(dead_code, unused_imports)]
#[path = "../../test-support/namespaces.rs"]
pub mod namespaces;
#[allow(dead_code, unused_imports)]
#[path = "../../vfs-host-tests/src/attribute_support.rs"]
mod attribute_support;
pub use attribute_support::{process, task, test_control};
pub use fs::native_namei::SharedWorkingDir as HostCwd;

#[allow(dead_code, unused_imports)]
#[path = "../../../kernel/src/fs/vfs/exec.rs"]
pub mod exec;
#[allow(dead_code, unused_imports)]
#[path = "../../../kernel/src/exec_elf.rs"]
pub mod exec_elf;

pub use vfs::format;
#[allow(dead_code, unused_imports)]
#[path = "../../../kernel/src/fs/ext2/format.rs"]
pub mod ext2_format;
#[allow(dead_code, unused_imports)]
#[path = "../../../kernel/src/block/memory_device.rs"]
mod memory_device;

#[allow(dead_code, unused_imports)]
#[path = "../../vfs-host-tests/src/statfs_support.rs"]
pub mod statfs_support;
#[allow(dead_code, unused_imports)]
#[path = "../../vfs-host-tests/src/namei_support.rs"]
mod namei_support;
pub use namei_support::ipc;
#[allow(dead_code, unused_imports)]
#[path = "../../vfs-host-tests/src/native_namei.rs"]
mod native_namei_wrapper;

#[allow(dead_code, unused_imports)]
#[path = "../../../kernel/src/memory/checkpoint.rs"]
mod checkpoint;
#[allow(dead_code, unused_imports)]
#[path = "../../../kernel/src/memory/heap_index.rs"]
mod heap_index;
use breenfs::node_cache;
#[allow(dead_code, unused_imports)]
#[path = "breenfs_wiring.rs"]
pub mod breenfs;
pub use breenfs::{btree, commit_policy, preempt, recording};
#[allow(dead_code, unused_imports)]
#[path = "../../breenfs-host-tests/src/test_image.rs"]
pub mod test_image;
#[allow(dead_code, unused_imports)]
#[path = "../../../kernel/src/sync/line.rs"]
pub mod line;
#[path = "../../../kernel/src/sync/tally.rs"]
pub mod tally;
#[path = "../../../kernel/src/sync/lock_core.rs"]
pub mod lock_core;
#[allow(dead_code, unused_imports)]
#[path = "../../../kernel/src/sync/validator.rs"]
pub mod validator;
#[allow(dead_code, unused_imports)]
#[path = "../../../kernel/src/sync/sleep_lock.rs"]
pub mod sleep_lock;
pub mod sync {
    pub use crate::line;
    pub use crate::tally;
    pub use crate::sleep_lock::{Progress, SleepGuard, SleepLock, SleepReadGuard, SleepRwLock, SleepWriteGuard};
    pub type SpinLock<T> = spin::Mutex<T>;
    pub type SpinLockGuard<'a, T> = spin::MutexGuard<'a, T>;
}
pub mod irq_safe_mutex {
    pub type IrqSafeMutex<T> = spin::Mutex<T>;
}

#[allow(dead_code)]
#[path = "../../../kernel/src/syscall/regular_read.rs"]
pub mod regular_read;
#[path = "../../../kernel/src/syscall/user_path.rs"]
pub mod user_path_impl;

mod sim;

fn main() {
    // The native timings stand for a guest vCPU on a performance core. On a
    // loaded Apple host a default-QoS thread can run on an efficiency core,
    // about twice as slow, so ask for the performance cores.
    #[cfg(target_os = "macos")]
    // SAFETY: sets this thread's own QoS class; no pointers are passed.
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE, 0);
    }
    std::process::exit(sim::cli::main());
}
