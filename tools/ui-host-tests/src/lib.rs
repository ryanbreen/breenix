//! Host support shared by the UI integration targets.

#[cfg(not(test))]
extern crate self as libbreenix;

#[cfg(not(test))]
#[path = "../../../libs/libbreenix-libc/src/stdlib/alloc_cache.rs"]
#[allow(dead_code)] // Request retirement uses the cache without fork and realloc support.
pub mod alloc_cache;

#[cfg(not(test))]
pub mod syscall {
    pub mod nr {
        pub const FUTEX: u64 = 1;
    }
}

#[cfg(not(test))]
pub mod raw {
    pub unsafe fn syscall6(_: u64, _: u64, _: u64, _: u64, _: u64, _: u64, _: u64) -> u64 {
        panic!("the single-client request fixture should never contend for the allocator");
    }
}

#[cfg(not(test))]
fn malloc_thread_id() -> u32 {
    1
}

#[cfg(not(test))]
fn fork_child_thread_id() -> u32 {
    panic!("the request fixture should never fork");
}

#[cfg(not(test))]
mod string {
    pub unsafe fn memset(ptr: *mut u8, byte: i32, len: usize) {
        unsafe { ptr.write_bytes(byte as u8, len) };
    }
}
