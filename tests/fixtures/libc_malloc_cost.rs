// Cost fixture for the allocator's fast path: the thread cache is reached as
// libc reaches it (a ready flag, then the descriptor the thread pointer names),
// and mappings come from the host. One thread runs at a time.
extern crate self as libbreenix;
use std::sync::atomic::{AtomicBool, Ordering::*};
use allocation_string as string;

pub mod syscall {
    pub mod nr {
        pub const MADVISE: u64 = 0;
        pub const FUTEX: u64 = 1;
        pub const MMAP: u64 = 2;
        pub const MUNMAP: u64 = 3;
    }
}

extern "C" {
    #[link_name = "mmap"]
    fn host_mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> *mut u8;
    #[link_name = "munmap"]
    fn host_munmap(addr: *mut u8, len: usize) -> i32;
    fn proc_pid_rusage(pid: i32, flavor: i32, buffer: *mut u64) -> i32;
    fn getpid() -> i32;
}

const PROT_READ: i32 = 1;
const PROT_WRITE: i32 = 2;
const MAP_PRIVATE: i32 = 2;
// The host is macOS (tests/libc_malloc_cost_test.py runs only there).
const MAP_ANONYMOUS: i32 = 0x1000;

pub mod raw {
    pub unsafe fn syscall6(number: u64, addr: u64, len: u64, prot: u64, flags: u64, fd: u64, off: u64) -> u64 {
        assert_eq!(number, crate::syscall::nr::MMAP, "the single-thread cost loop never waits");
        // malloc.rs passes this fixture's MAP_* values, which are the host's.
        let p = crate::host_mmap(addr as *mut u8, len as usize, prot as i32, flags as i32, fd as i32, off as i64);
        if p as isize == -1 {
            (-12i64) as u64
        } else {
            p as u64
        }
    }
    pub unsafe fn syscall2(number: u64, addr: u64, len: u64) -> u64 {
        assert_eq!(number, crate::syscall::nr::MUNMAP);
        crate::host_munmap(addr as *mut u8, len as usize) as u64
    }
    pub unsafe fn syscall3(_: u64, _: u64, _: u64, _: u64) -> u64 {
        0
    }
}

static mut ERRNO: i32 = 0;
fn set_errno(e: i32) {
    unsafe { ERRNO = e };
}
fn errno() -> i32 {
    unsafe { ERRNO }
}
fn malloc_thread_id() -> u32 {
    1
}
#[allow(dead_code)]
fn fork_child_thread_id() -> u32 {
    1
}
#[allow(dead_code)] // Read only by the fork hook, which the cost loop never calls.
fn fork_parent_thread_id() -> u64 {
    0
}

// libc reads RUNTIME_READY with Acquire, then the descriptor through the
// thread pointer. The descriptor here is one static, reached the same way.
static READY: AtomicBool = AtomicBool::new(false);
static mut DESCRIPTOR: *const stdlib::alloc_cache::ThreadCache = std::ptr::null();
#[inline]
fn malloc_thread_cache() -> *const stdlib::alloc_cache::ThreadCache {
    if !READY.load(Acquire) {
        return std::ptr::null();
    }
    unsafe { std::ptr::read_volatile(&raw const DESCRIPTOR) }
}

mod allocation_string {
    pub unsafe fn memset(p: *mut u8, c: i32, n: usize) {
        p.write_bytes(c as u8, n);
    }
    pub unsafe fn memcpy(d: *mut u8, s: *const u8, n: usize) {
        std::ptr::copy_nonoverlapping(s, d, n);
    }
}

#[allow(dead_code)] // The C entry points beyond malloc and free are outside this check.
mod stdlib {
    pub(crate) use crate::{errno, set_errno};
    pub const EINVAL: i32 = 22;
    pub const ENOMEM: i32 = 12;
    pub mod alloc_cache;
    pub mod malloc;
}

fn instructions() -> u64 {
    // struct rusage_info_v4: a 16-byte UUID, then 64-bit fields; ri_instructions
    // is word 31 and ri_cycles word 32.
    const RUSAGE_INFO_V4: i32 = 4;
    let mut info = [0u64; 64];
    assert_eq!(unsafe { proc_pid_rusage(getpid(), RUSAGE_INFO_V4, info.as_mut_ptr()) }, 0);
    info[31]
}

fn install_cache() {
    let cache = Box::leak(Box::new(stdlib::alloc_cache::ThreadCache::new()));
    cache.bind_to_caller();
    unsafe { DESCRIPTOR = cache };
    READY.store(true, Release);
}

/// Best of seven runs of a million warm pairs: instructions and ns per pair.
fn measure() -> (u64, f64) {
    const PAIRS: u64 = 1_000_000;
    let malloc: unsafe extern "C" fn(usize) -> *mut u8 = std::hint::black_box(stdlib::malloc::malloc);
    let free: unsafe extern "C" fn(*mut u8) = std::hint::black_box(stdlib::malloc::free);
    let size = std::hint::black_box(64usize);
    unsafe {
        let warm = malloc(size);
        free(warm);
    }
    let mut best = u64::MAX;
    let mut best_ns = f64::MAX;
    for _ in 0..7 {
        let clock = std::time::Instant::now();
        let start = instructions();
        for _ in 0..PAIRS {
            unsafe {
                let p = malloc(size);
                std::hint::black_box(p);
                free(p);
            }
        }
        let spent = instructions() - start;
        best_ns = best_ns.min(clock.elapsed().as_nanos() as f64 / PAIRS as f64);
        best = best.min(spent / PAIRS);
    }
    (best, best_ns)
}

fn main() {
    install_cache();
    let (cached, cached_ns) = measure();
    println!("instructions per malloc/free pair: {cached}");
    println!("ns per pair on this host: {cached_ns:.2}");
    // The same pairs from another thread that reaches this descriptor, as a
    // raw clone without CLONE_SETTLS does: it is not the cache's owner, so
    // each pair takes the central heap's lock and arena path, the
    // out-of-line work a warm pair must not reach. This thread waits.
    let (central, central_ns) = std::thread::spawn(measure).join().unwrap();
    println!("instructions per central malloc/free pair: {central}");
    println!("ns per central pair on this host: {central_ns:.2}");
}
