//! Host support shared by the UI integration targets.

#[cfg(not(test))]
extern crate self as libbreenix;

#[cfg(not(test))]
#[path = "../../../libs/libbreenix-libc/src/stdlib/alloc_cache.rs"]
#[allow(dead_code)] // Request retirement uses the cache without fork and realloc support.
pub mod alloc_cache;

#[cfg(not(test))]
pub mod host_arenas {
    use std::{
        alloc::{alloc_zeroed, dealloc, Layout},
        cell::Cell,
    };

    thread_local! {
        static MAPPINGS: Cell<usize> = const { Cell::new(0) };
    }

    fn layout(len: usize) -> Layout {
        Layout::from_size_align(len.next_multiple_of(4096), 4096).unwrap()
    }

    pub fn live_mappings() -> usize {
        MAPPINGS.get()
    }

    pub fn map(len: usize) -> *mut u8 {
        let ptr = unsafe { alloc_zeroed(layout(len)) };
        assert!(!ptr.is_null());
        MAPPINGS.set(MAPPINGS.get() + 1);
        ptr
    }

    /// `ptr` must be a live allocation from `map` with the same `len`.
    pub unsafe fn unmap(ptr: *mut u8, len: usize) -> bool {
        unsafe { dealloc(ptr, layout(len)) };
        MAPPINGS.set(MAPPINGS.get() - 1);
        true
    }
}

#[cfg(not(test))]
struct HostThreadCache(alloc_cache::ThreadCache);

#[cfg(not(test))]
impl Drop for HostThreadCache {
    fn drop(&mut self) {
        // The allocator links this descriptor while the thread owns cached slots.
        assert!(unsafe {
            alloc_cache::close_thread_cache(&self.0, false, |ptr, len| host_arenas::unmap(ptr, len))
        });
    }
}

#[cfg(not(test))]
fn malloc_thread_cache() -> *const alloc_cache::ThreadCache {
    thread_local! {
        static CACHE: HostThreadCache = {
            // Owned by the thread that first reaches it, as libc binds a
            // thread's cache when the thread starts.
            let cache = alloc_cache::ThreadCache::new();
            cache.bind_to_caller();
            HostThreadCache(cache)
        };
    }
    CACHE.with(|cache| &raw const cache.0)
}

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

#[cfg(all(not(test), target_arch = "aarch64"))]
fn fork_parent_thread_id() -> u64 {
    panic!("the request fixture should never fork");
}

#[cfg(not(test))]
mod string {
    pub unsafe fn memset(ptr: *mut u8, byte: i32, len: usize) {
        unsafe { ptr.write_bytes(byte as u8, len) };
    }
}
