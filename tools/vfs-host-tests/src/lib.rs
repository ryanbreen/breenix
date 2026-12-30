//! Run `cargo test --manifest-path tools/vfs-host-tests/Cargo.toml vfs_host_tests::`.
//! VFS conformance runner over the production ext2 namespace modules.
//! The shared ext2 shim supplies a disk-only mount, with no page mappings or
//! asynchronous finalizer. Kernel lifetime and transfer waits need guest coverage.
//!
//! Test tiers (ruling DEV-300(2)). `cargo test` is the default run: run it per
//! iteration; it is sized to finish within 60 s at 8 test threads.
//! `BREENIX_PREMERGE=1 cargo test` adds the pre-merge tier, run once per PR
//! head (`scripts/host-checks.py` sets it): the dense-orphan crash-cut walk
//! in `tests/snapshot_ioctl.rs` and the full allocation-point sweep. Time either
//! one with `python3 scripts/host-test-times.py tools/vfs-host-tests`.
#![cfg(test)]
#![feature(allocator_api)]
extern crate alloc;
use alloc::sync::Arc;
// Count the spin mutexes taken by the included kernel code, as
// breenfs-host-tests does: `spin::Mutex` is `counted_mutex::Mutex`.
extern crate self as spin;
#[path = "../../breenfs-host-tests/src/counted_mutex.rs"]
mod counted_mutex;
pub use counted_mutex::Mutex;
pub use spin_raw::{
    MutexGuard, Once, RwLock, RwLockReadGuard, RwLockUpgradableGuard, RwLockWriteGuard,
};
#[path = "../../ext2-host-tests/src/block.rs"]
pub mod block;
use block::{BlockDevice, BlockError, HardwareDisk};
pub use block::{gpt, partition};
#[path = "../../../kernel/src/boot/intent.rs"]
pub mod intent;
#[path = "../../ext2-host-tests/src/ext2.rs"]
pub mod storage;
pub mod boot {
    pub use crate::intent;
}
#[path = "../../../kernel/src/fs/attrs.rs"]
pub mod attrs;
#[path = "../../../kernel/src/fs/errno.rs"]
pub mod errno;
#[path = "../../../kernel/src/syscall/errno.rs"]
pub mod syscall_errno;
#[path = "userptr.rs"]
pub mod host_userptr;
include!(concat!(env!("OUT_DIR"), "/directory_file.rs"));
#[path = "../../../kernel/src/syscall/open_directory.rs"]
mod open_directory;
#[path = "../../../kernel/src/syscall/plain_data.rs"]
pub mod plain_data;
pub mod syscall {
    pub use crate::host_userptr as userptr;
    pub use crate::plain_data;
    pub use crate::syscall_errno as errno;
}
#[path = "../../../kernel/src/fs/ext2/adapter.rs"]
pub mod adapter;
pub mod host_mounts;
#[path = "../../../kernel/src/fs/vfs/mod.rs"]
pub mod vfs;
pub mod ext2 {
    pub use crate::host_mounts::{mount_root_device, mount_home_device};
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
    pub use crate::{attrs, breenfs, errno, ext2, fat, permissions, tmpfs};
    pub use crate::namei_support::{devfs, devptsfs, procfs, ufs};
    pub use crate::statfs_support::namei;

    pub mod vfs {
        pub use crate::statfs_support::mount;
        pub use crate::vfs::*;
    }

    pub use crate::native_namei_wrapper::native_namei;
}
pub fn arch_without_interrupts<R>(f: impl FnOnce() -> R) -> R {
    f()
}
#[path = "../../breenfs-host-tests/src/test_clock.rs"]
pub mod time;

// Scope execution to the conformance module: storage modules also carry their
// own unit tests, which are run separately by ext2-host-tests.
#[path = "../tests/vfs_host_tests.rs"]
mod vfs_host_tests;

// The readahead window and budget (E3-5), which the mapping entry points use.
#[path = "../../../kernel/src/memory/readahead.rs"]
pub mod page_readahead;
// The FileCache's radix tree and LRU lists (E3-6), which the cache uses.
#[path = "../../../kernel/src/memory/page_tree.rs"]
pub mod cache_tree;
#[path = "../../../kernel/src/memory/lru.rs"]
pub mod cache_lru;
// The dirty limit and its charge (E3-9), which BreenFS admission uses.
#[path = "../../../kernel/src/memory/dirty_limit.rs"]
pub mod page_dirty_limit;
#[allow(dead_code)]
#[path = "../../../kernel/src/memory/oom_score.rs"]
pub mod page_oom_score;
#[path = "../../test-support/oom_once.rs"]
pub mod page_oom;
// Share the pinned-frame fixture and production mapping entry points.
pub mod memory {
    pub fn physical_memory_offset() -> HostOffset { HostOffset }
    pub struct HostOffset;
    impl HostOffset { pub fn as_u64(&self) -> u64 { 0 } }
    pub use super::page_readahead as readahead;
    pub use super::cache_lru as lru;
    pub use super::cache_tree as page_tree;
    pub use super::page_dirty_limit as dirty_limit;
    pub use super::page_oom_score as oom_score;
    pub use super::page_oom as oom;
    pub mod file_map { include!("../../breenfs-host-tests/src/mapping_support.rs"); }
}

pub use vfs::mount_table;
#[path = "../tests/ext2_flags.rs"]
mod ext2_flags;
#[path = "../tests/ext2_live_inodes.rs"]
mod ext2_live_inodes;
#[path = "../tests/mount_table_tests.rs"]
mod mount_table_tests;
#[path = "../tests/mount_request.rs"]
mod mount_request;
#[path = "../../../kernel/src/fs/tmpfs/mod.rs"]
pub mod tmpfs;
#[path = "../tests/tmpfs_tests.rs"]
mod tmpfs_tests;
#[path = "../../../kernel/src/fs/fat/mod.rs"]
pub mod fat;
#[path = "../../test-support/damage.rs"]
mod damage;
#[path = "../tests/fat_tests.rs"]
mod fat_tests;
#[path = "../../../kernel/src/fs/vfs/mount_ops.rs"]
pub mod mount_ops;
#[path = "../tests/mount_ops_tests.rs"]
mod mount_ops_tests;

#[path = "../../../kernel/src/fs/permissions.rs"]
pub mod permissions;
#[allow(dead_code)]
#[path = "../../../kernel/src/process/capability.rs"]
pub mod capability;
#[path = "../../../kernel/src/process/credentials.rs"]
pub mod credentials;
#[path = "../../test-support/namespaces.rs"]
pub mod namespaces;
mod attribute_support;
pub use fs::native_namei::SharedWorkingDir as HostCwd;
pub use attribute_support::{process, task, test_control};

#[path = "../../../kernel/src/fs/vfs/exec.rs"]
pub mod exec;
#[path = "../../../kernel/src/exec_elf.rs"]
pub mod exec_elf;
#[path = "../tests/exec_cache.rs"]
mod exec_cache;
#[path = "../tests/exec_stall.rs"]
mod exec_stall;

pub use vfs::format;
#[path = "../../../kernel/src/fs/ext2/format.rs"]
pub mod ext2_format;
#[path = "../tests/boot_mount_tests.rs"]
mod boot_mount_tests;
#[path = "../../../kernel/src/block/memory_device.rs"]
mod memory_device;
#[path = "../tests/boot_namespace_tests.rs"]
mod boot_namespace_tests;

pub mod statfs_support;
mod namei_support;
mod virtual_stat;
mod syncfs;
pub use namei_support::ipc;
#[path = "native_namei.rs"]
mod native_namei_wrapper;
#[path = "../tests/name_cache.rs"]
mod name_cache;

#[path = "../../../kernel/src/memory/checkpoint.rs"]
mod checkpoint;
#[path = "../../../kernel/src/memory/heap_index.rs"]
#[allow(dead_code)]
mod heap_index;
use breenfs::node_cache;
#[path = "breenfs.rs"]
pub mod breenfs;
// BreenFS's own checks compiled with vfs.rs (d2_edit_cost, d2_publication, and
// small_files_stat under worker_wakes) name these from the crate root, where
// breenfs-host-tests declares them.
pub use breenfs::{btree, commit_policy, preempt, recording};
// BreenFS's recovery_step check, compiled with vfs.rs, formats its image
// with breenfs-mkfs through this module, as in breenfs-host-tests.
#[cfg(test)]
#[path = "../../breenfs-host-tests/src/test_image.rs"]
pub mod test_image;
/// The kernel's lock types (E2.6a), compiled unchanged: BreenFS's
/// `MountLock` is a `sync::SleepLock`.
#[path = "../../../kernel/src/sync/line.rs"]
pub mod line;
#[path = "../../../kernel/src/sync/lock_core.rs"]
pub mod lock_core;
#[path = "../../../kernel/src/sync/validator.rs"]
pub mod validator;
#[path = "../../../kernel/src/sync/sleep_lock.rs"]
pub mod sleep_lock;
pub mod sync {
    pub use crate::line;
    pub use crate::sleep_lock::{Progress, SleepGuard, SleepLock, SleepReadGuard, SleepRwLock, SleepWriteGuard};
    pub type SpinLock<T> = spin::Mutex<T>;
    pub type SpinLockGuard<'a, T> = spin::MutexGuard<'a, T>;
}
pub mod irq_safe_mutex {
    // Host tests run on OS threads and have no guest interrupts to mask.
    pub type IrqSafeMutex<T> = spin::Mutex<T>;
}
#[cfg(test)]
mod single_root_bavail;
#[path = "../tests/read_conformance.rs"]
mod read_conformance;
#[path = "../tests/manifest_walk.rs"]
mod manifest_walk;
#[path = "../tests/write_conformance.rs"]
mod write_conformance;

#[path = "../tests/model.rs"]
mod model;
#[path = "../tests/metal_flash_journal.rs"]
mod metal_flash_journal;
#[path = "../tests/journal_space.rs"]
mod journal_space;
#[path = "../tests/volatile_cache.rs"]
mod volatile_cache;
#[path = "../tests/idle_commits.rs"]
mod idle_commits;
#[path = "../tests/power_cut_readback.rs"]
mod power_cut_readback;

mod trait_adapter;

#[path = "../tests/breenfs_boot_probe.rs"]
mod breenfs_boot_probe;

#[path = "../tests/writable_owner.rs"]
mod writable_owner;
#[path = "../tests/disk_claims.rs"]
mod disk_claims;

#[path = "../tests/superblock_slots.rs"]
mod superblock_slots;

#[path = "../tests/enospc.rs"]
mod enospc;

#[path = "../tests/enospc_profile.rs"]
mod enospc_profile;

#[path = "../tests/checksum.rs"]
mod checksum;

#[path = "../tests/scrub_ioctl.rs"]
mod scrub_ioctl;

#[path = "../tests/snapshot_mount_args.rs"]
mod snapshot_mount_args;

#[path = "../tests/snapshot_mount.rs"]
mod snapshot_mount;

#[path = "../tests/unmount_users.rs"]
mod unmount_users;

#[path = "../tests/imported_ext2.rs"]
mod imported_ext2;

#[path = "../tests/swap_files.rs"]
mod swap_files;

#[path = "../tests/snapshot_ioctl.rs"]
mod snapshot_ioctl;

#[path = "../tests/snapshot_case_setup.rs"]
mod snapshot_case_setup;

#[cfg(test)]
#[path = "../tests/root_case_setup.rs"]
mod root_case_setup;

#[path = "../tests/root_cost.rs"]
mod root_cost;

#[path = "../tests/large_directory_cost.rs"]
mod large_directory_cost;

#[path = "../tests/mapped_coherence.rs"]
mod mapped_coherence;

#[path = "../tests/unlink_reclaim.rs"]
mod unlink_reclaim;

#[path = "../tests/held_rmdir.rs"]
mod held_rmdir;

#[path = "../tests/mutation_cost.rs"]
mod mutation_cost;

#[path = "../tests/mutation_subcost.rs"]
mod mutation_subcost;

#[path = "../tests/attach_geometry.rs"]
mod attach_geometry;

/// Run test `name` of module `module` (its `module_path!()`) as `body`, in a
/// child process of this test binary. The checks that count decoded nodes
/// (manifest_walk, root_cost) need the host's process-wide decoded-node budget
/// (node_cache.rs) to themselves; run beside the rest of this crate, other
/// checks' mounts held it (4,188,672 bytes, charged by 30 checks and 4 worker
/// threads, when root_cost started at 30b75064 under a probe)
/// and those checks decoded each node twice.
#[cfg(test)]
pub(crate) fn in_own_process(module: &str, name: &str, body: impl FnOnce()) {
    const CHILD: &str = "VFS_HOST_TESTS_OWN_PROCESS";
    if std::env::var(CHILD).is_ok_and(|child| child == name) {
        return body();
    }
    let path = format!("{}::{name}", module.split_once("::").map_or(module, |(_, rest)| rest));
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &path, "--nocapture", "--test-threads=1"])
        .env(CHILD, name)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    print!("{stdout}");
    assert!(
        output.status.success() && stdout.contains("test result: ok. 1 passed"),
        "{path} in its own process: {}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
}
