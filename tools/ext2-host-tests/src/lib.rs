//! Host runner for the production ext2 storage modules and their unit tests.
//! Run with `cargo test --manifest-path tools/ext2-host-tests/Cargo.toml`.
#![cfg(test)]
#![feature(allocator_api)]
extern crate alloc;
#[path = "../../../kernel/src/boot/intent.rs"]
pub mod intent;
pub mod boot {
    pub use crate::intent;
}
pub mod block;
pub mod ext2;
#[path = "../../../kernel/src/fs/attrs.rs"]
pub mod attrs;
#[path = "../../../kernel/src/fs/errno.rs"]
pub mod fs_errno;
#[path = "../../../kernel/src/syscall/errno.rs"]
pub mod syscall_errno;
pub mod syscall { pub use crate::syscall_errno as errno; }
pub mod fs {
    pub use crate::fs_errno as errno;
    pub use crate::ext2;
    pub use crate::attrs;
    pub use crate::breenfs;
    pub mod vfs { pub use crate::fiemap; }
}
#[path = "../../../kernel/src/fs/vfs/fiemap.rs"]
pub mod fiemap;
pub mod breenfs;
pub mod sync {
    pub type SpinLock<T> = spin::Mutex<T>;
    pub type SleepLock<T> = spin::Mutex<T>;
}
pub mod irq_safe_mutex {
    pub type IrqSafeMutex<T> = spin::Mutex<T>;
}
pub mod task {
    pub mod thread { include!("kill_custody.rs"); }
}
/// The host has no interrupts to mask.
pub fn arch_without_interrupts<R>(f: impl FnOnce() -> R) -> R {
    f()
}
pub mod time {
    #[cfg(test)]
    std::thread_local! {
        pub(crate) static UNIX_TIME: core::cell::Cell<u64> = const { core::cell::Cell::new(1) };
    }

    pub fn current_unix_time() -> u64 {
        #[cfg(test)]
        return UNIX_TIME.get();
        #[cfg(not(test))]
        1
    }
}

mod errno {
    use crate::{fs::errno::Errno, syscall::errno::ENOENT};

    #[test]
    fn ino_above_u32_is_enoent() {
        assert_eq!(crate::ext2::ino32(u32::MAX as u64), Ok(u32::MAX));
        for ino in [u32::MAX as u64 + 1, (1u64 << 32) + 2, u64::MAX] {
            assert_eq!(crate::ext2::ino32(ino), Err(Errno(ENOENT)), "{ino}");
        }
    }
}

mod namespace;
mod damaged;
mod indexed;
#[path = "../../test-support/damage.rs"]
mod damage;
mod images;
mod ext4_images;
mod replayed;
mod written;
mod journaled;
mod own_blocks;
mod grown;
mod trees;

#[cfg(test)]
#[path = "../../../tests/fixtures/ext2_create_io.rs"]
mod create_io;

mod mapped_transfer_tests;
#[path = "../../test-support/fail_alloc.rs"]
mod fail_alloc;
mod short_memory;
#[cfg(test)]
#[path = "../../test-support/own_process.rs"]
mod own_process;
#[cfg(test)]
use own_process::in_own_process;
mod stopped;
mod repairs;
mod attributes;
mod durability;
mod power_cut;
mod read_requests;
mod large_directories;
