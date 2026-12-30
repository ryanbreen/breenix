use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::Relaxed};
use std::sync::{Condvar, Mutex};

pub mod syscall {
    pub mod nr {
        pub const MADVISE: u64 = 0;
        pub const FUTEX: u64 = 1;
        pub const MMAP: u64 = 2;
        pub const MUNMAP: u64 = 3;
        pub const MREMAP: u64 = 4;
    }
}

static SYSCALLS: AtomicUsize = AtomicUsize::new(0);
static CLEARS: AtomicUsize = AtomicUsize::new(0);
static FUTEX_LOCK: Mutex<()> = Mutex::new(());
static FUTEX_READY: Condvar = Condvar::new();
static CONTENDED: Mutex<Option<std::sync::mpsc::SyncSender<bool>>> = Mutex::new(None);
// Runs once in the next futex waiter to wake, before it returns to the lock.
static AFTER_WAKE: Mutex<Option<Box<dyn FnOnce() + Send>>> = Mutex::new(None);

fn report_contended(waited: bool) {
    if let Some(sender) = CONTENDED.lock().unwrap().take() {
        sender.send(waited).unwrap();
    }
}

pub mod raw {
    use super::*;

    pub unsafe fn syscall6(
        number: u64,
        addr: u64,
        op: u64,
        val: u64,
        timeout: u64,
        a4: u64,
        a5: u64,
    ) -> u64 {
        if number == crate::syscall::nr::MMAP {
            let mapped = mmap(
                addr as *mut u8,
                op as usize,
                val as i32,
                timeout as i32,
                a4 as i32,
                a5 as i64,
            );
            return if mapped == MAP_FAILED {
                (-12i64) as u64
            } else {
                mapped as u64
            };
        }
        assert_eq!((number, timeout), (crate::syscall::nr::FUTEX, 0));
        SYSCALLS.fetch_add(1, Relaxed);
        let word = &*(addr as *const AtomicU32);
        let mut guard = FUTEX_LOCK.lock().unwrap();
        match op & !128 {
            0 => {
                report_contended(true);
                while word.load(Relaxed) == val as u32 {
                    guard = FUTEX_READY.wait(guard).unwrap();
                }
                drop(guard);
                let after = AFTER_WAKE.lock().unwrap().take();
                if let Some(after) = after {
                    after();
                }
            }
            1 => FUTEX_READY.notify_all(),
            _ => panic!("unexpected futex op {op}"),
        }
        0
    }

    pub unsafe fn syscall2(number: u64, addr: u64, len: u64) -> u64 {
        assert_eq!(number, crate::syscall::nr::MUNMAP);
        munmap(addr as *mut u8, len as usize) as u64
    }

    /// A mapping always moves, as one may with MREMAP_MAYMOVE.
    pub unsafe fn syscall4(number: u64, addr: u64, old: u64, new: u64, flags: u64) -> u64 {
        assert_eq!((number, flags), (crate::syscall::nr::MREMAP, 1));
        let moved = mmap(std::ptr::null_mut(), new as usize, 0, 0, -1, 0);
        if moved == MAP_FAILED {
            return (-12i64) as u64;
        }
        std::ptr::copy_nonoverlapping(addr as *const u8, moved, old.min(new) as usize);
        munmap(addr as *mut u8, old as usize);
        moved as u64
    }

    pub unsafe fn syscall3(number: u64, addr: u64, len: u64, advice: u64) -> u64 {
        SYSCALLS.fetch_add(1, Relaxed);
        assert_eq!((number, advice), (crate::syscall::nr::MADVISE, 4));
        assert_eq!((addr % 4096, len % 4096), (0, 0));
        let mappings = crate::MAPPINGS.lock().unwrap();
        assert!(mappings.iter().any(|&(base, requested)| {
            addr as usize >= base
                && (addr + len) as usize <= base + requested.next_multiple_of(4096)
        }));
        crate::DISCARDED
            .lock()
            .unwrap()
            .push((addr as usize, len as usize));
        (addr as *mut u8).write_bytes(0, len as usize);
        0
    }
}

thread_local!(static ERRNO: std::cell::Cell<i32> = const { std::cell::Cell::new(0) });
fn set_errno(e: i32) {
    ERRNO.with(|v| v.set(e));
}
fn errno() -> i32 {
    ERRNO.with(|v| v.get())
}
thread_local! {
    // A thread created with CLONE_VM and without CLONE_THREAD shares this
    // memory but reports its own process ID.
    static OWN_PROCESS: std::cell::Cell<Option<i32>> = const { std::cell::Cell::new(None) };
}
fn getpid() -> i32 {
    SYSCALLS.fetch_add(1, Relaxed);
    OWN_PROCESS
        .with(|own| own.get())
        .unwrap_or(std::process::id() as i32)
}
thread_local! {
    // A raw clone without CLONE_SETTLS reads its creator's descriptor, and so
    // reports its creator's allocator ID.
    static ALIAS: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}
#[allow(dead_code)] // Also drives the old allocator in the check-first run.
fn malloc_thread_id() -> u32 {
    ALIAS
        .with(|alias| alias.get())
        .unwrap_or_else(fork_child_thread_id)
}
// libc gives a fork child's survivor its new kernel thread ID. Host threads
// keep their fixture ID across fork, so the survivor's ID is unchanged.
#[allow(dead_code)]
fn fork_child_thread_id() -> u32 {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    thread_local! { static ID: u32 = NEXT.fetch_add(1, Relaxed); }
    ID.with(|id| *id)
}
// libbreenix's fork records, in the child, the thread ID its forking thread
// had in the parent; a host test that forks records it the same way.
static FORK_PARENT_THREAD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[allow(dead_code)] // Also drives the old allocator in the check-first run.
fn fork_parent_thread_id() -> u64 {
    FORK_PARENT_THREAD.swap(0, Relaxed)
}

struct HostThreadCache(alloc_cache::ThreadCache);

impl Drop for HostThreadCache {
    fn drop(&mut self) {
        unsafe {
            assert!(alloc_cache::close_thread_cache(
                &self.0,
                false,
                |p, n| munmap(p, n) == 0
            ));
        }
    }
}

thread_local! {
    // A raw clone without CLONE_SETTLS keeps its creator's thread pointer, and
    // so reaches its creator's descriptor and cache.
    static CACHE_ALIAS: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}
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
    if let Some(shared) = CACHE_ALIAS.with(|alias| alias.get()) {
        return std::ptr::with_exposed_provenance(shared);
    }
    // A thread's cache closes in its TLS destructor, and a contended central lock there
    // looks the cache up again (`Guard::acquire`). Host TLS is gone by then, where
    // libc's thread pointer still reaches the descriptor; the call then registers as
    // a thread with no cache, which `Guard::acquire` also handles.
    CACHE.try_with(|cache| &raw const cache.0).unwrap_or(std::ptr::null())
}
const MAP_ANONYMOUS: i32 = 1;
const MAP_PRIVATE: i32 = 2;
const PROT_READ: i32 = 1;
const PROT_WRITE: i32 = 2;
const MAP_FAILED: *mut u8 = usize::MAX as *mut u8;
static MAPPINGS: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());
static DISCARDED: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());
unsafe fn mmap(_: *mut u8, len: usize, _: i32, _: i32, _: i32, _: i64) -> *mut u8 {
    report_contended(false);
    SYSCALLS.fetch_add(1, Relaxed);
    let layout = std::alloc::Layout::from_size_align(len.next_multiple_of(4096), 4096).unwrap();
    let p = std::alloc::alloc_zeroed(layout);
    if p.is_null() {
        return MAP_FAILED;
    }
    MAPPINGS.lock().unwrap().push((p as usize, len));
    p
}
unsafe fn munmap(p: *mut u8, len: usize) -> i32 {
    SYSCALLS.fetch_add(1, Relaxed);
    let mut maps = MAPPINGS.lock().unwrap();
    let i = maps
        .iter()
        .position(|&(base, _)| base == p as usize)
        .unwrap();
    let (_, expected) = maps.remove(i);
    assert_eq!(len, expected, "free must release the full mapping");
    let layout = std::alloc::Layout::from_size_align(len.next_multiple_of(4096), 4096).unwrap();
    std::alloc::dealloc(p, layout);
    0
}
mod allocation_string {
    pub unsafe fn memset(p: *mut u8, c: i32, n: usize) {
        crate::CLEARS.fetch_add(n, crate::Relaxed);
        p.write_bytes(c as u8, n);
    }
    pub unsafe fn memcpy(d: *mut u8, s: *const u8, n: usize) {
        std::ptr::copy_nonoverlapping(s, d, n);
    }
}
