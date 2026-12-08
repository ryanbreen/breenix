//! Host checks for read(2) on a regular file (#3040, E24 ledger 379).
//!
//! The kernel copies a regular file's bytes to the caller through one bounded
//! buffer in a loop (`kernel/src/syscall/regular_read.rs`). These tests run
//! that loop on the host with a test backend and a test user buffer, under an
//! allocator that refuses large blocks the way a guest kernel heap does.
#![cfg(test)]

extern crate alloc;

#[path = "../../../kernel/src/syscall/regular_read.rs"]
mod regular_read;

#[path = "../../../kernel/src/memory/user_frames.rs"]
mod user_frames;

#[test]
fn only_private_anonymous_pages_take_direct_copies() {
    // Defect: a read whose buffer is a mapping of the file it reads (or any
    // file or shared object) written through the direct map, bypassing the
    // cache's dirty tracking and its fault path.
    use user_frames::direct_vma;
    const SHARED: u32 = 0x01;
    const PRIVATE: u32 = 0x02;
    const ANONYMOUS: u32 = 0x20;
    assert!(direct_vma(PRIVATE | ANONYMOUS, false, false, false));
    assert!(!direct_vma(SHARED, true, false, false), "MAP_SHARED file mapping");
    assert!(!direct_vma(PRIVATE, true, false, false), "MAP_PRIVATE file mapping");
    assert!(!direct_vma(SHARED | ANONYMOUS, false, false, false), "shared anonymous mapping");
    assert!(!direct_vma(PRIVATE | ANONYMOUS, false, true, false), "shared-memory object");
    assert!(!direct_vma(PRIVATE | ANONYMOUS, false, false, true), "mmap still installing");
}

#[test]
fn a_window_stops_at_the_first_page_without_a_frame() {
    // Defect: a frame recorded for a page after one that does not qualify,
    // or a lookup that answers for a page the window did not resolve.
    use user_frames::{bounding_pages, FrameWindow, PAGE, WINDOW_PAGES};
    let mut window = FrameWindow::new();
    window.fill(0x10000, 0x10000 + 8 * PAGE, |page| (page != 0x10000 + 5 * PAGE).then_some(page + 0x8000_0000));
    assert_eq!(window.frame(0x10000 + 4 * PAGE), Some(0x8001_4000));
    assert_eq!(window.frame(0x10000 + 5 * PAGE), None);
    assert_eq!(window.frame(0x10000 + 6 * PAGE), None);
    assert_eq!(window.frame(0x10000 - PAGE), None);
    window.fill(0, u64::MAX, Some);
    assert_eq!(window.frame((WINDOW_PAGES as u64 - 1) * PAGE), Some((WINDOW_PAGES as u64 - 1) * PAGE));
    assert_eq!(window.frame(WINDOW_PAGES as u64 * PAGE), None);
    window.clear();
    assert_eq!(window.frame(0), None);
    assert_eq!(bounding_pages(0x1ff0, 0x20), (0x1000, 0x2000));
    assert_eq!(bounding_pages(0x2000, 1), (0x2000, 0x2000));
}

use regular_read::{read, Direct, Failure, CHUNK};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! {
    /// While set, allocations on this thread above this size fail.
    static REFUSE_ABOVE: Cell<Option<usize>> = const { Cell::new(None) };
    /// The largest allocation requested on this thread while armed.
    static LARGEST: Cell<usize> = const { Cell::new(0) };
}

struct Heap;

unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let refuse = REFUSE_ABOVE.try_with(|limit| limit.get()).ok().flatten();
        if let Some(limit) = refuse {
            let _ = LARGEST.try_with(|largest| largest.set(largest.get().max(layout.size())));
            if layout.size() > limit {
                return std::ptr::null_mut();
            }
        }
        System.alloc(layout)
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout)
    }
}

#[global_allocator]
static HEAP: Heap = Heap;

/// Runs `body` with allocations above `limit` refused; returns its result and
/// the largest allocation it asked for.
fn with_heap_limit<T>(limit: usize, body: impl FnOnce() -> T) -> (T, usize) {
    LARGEST.with(|largest| largest.set(0));
    REFUSE_ABOVE.with(|refuse| refuse.set(Some(limit)));
    let result = body();
    REFUSE_ABOVE.with(|refuse| refuse.set(None));
    (result, LARGEST.with(|largest| largest.get()))
}

/// File contents: a period (251) that does not divide any chunk size, so a
/// byte delivered at the wrong offset is caught.
fn byte_at(offset: u64) -> u8 {
    (offset % 251) as u8
}

/// A backend holding `size` bytes of `byte_at` content.
fn file(size: u64) -> impl FnMut(u64, &mut [u8]) -> Result<usize, i32> {
    move |offset, buf| {
        let available = size.saturating_sub(offset).min(buf.len() as u64) as usize;
        for (i, slot) in buf[..available].iter_mut().enumerate() {
            *slot = byte_at(offset + i as u64);
        }
        Ok(available)
    }
}

/// A filesystem that reads only through the kernel buffer.
fn staged() -> impl FnMut(u64, usize, usize) -> Option<Result<Direct, i32>> {
    |_, _, _| None
}

/// A caller's buffer of 4 KiB pages: `direct` writes reach only resident
/// pages, and a delivery through the kernel buffer faults a page in unless it
/// is unmapped (EFAULT). The file holds `byte_at` content.
struct Caller {
    bytes: Vec<u8>,
    resident: Vec<bool>,
    unmapped: Vec<bool>,
    directs: Vec<(usize, usize)>,
    fills: Vec<(u64, usize)>,
}

impl Caller {
    fn new(len: usize, absent: &[usize], unmapped: &[usize]) -> Self {
        let pages = len.div_ceil(4096);
        Self {
            bytes: vec![0xee; len],
            resident: (0..pages).map(|page| !absent.contains(&page) && !unmapped.contains(&page)).collect(),
            unmapped: (0..pages).map(|page| unmapped.contains(&page)).collect(),
            directs: Vec::new(),
            fills: Vec::new(),
        }
    }

    /// `FileSystem::read_direct` over this buffer: byte by byte, stopping at
    /// the first byte whose page is not resident.
    fn direct(&mut self, offset: u64, at: usize, len: usize) -> Direct {
        self.directs.push((at, len));
        for i in 0..len {
            if !self.resident[(at + i) / 4096] {
                return Direct::Blocked(i);
            }
            self.bytes[at + i] = byte_at(offset + i as u64);
        }
        Direct::Done(len)
    }

    /// `deliver` through the fault-handling user copy.
    fn deliver(&mut self, at: usize, bytes: &[u8]) -> Result<(), ()> {
        for (i, byte) in bytes.iter().enumerate() {
            let page = (at + i) / 4096;
            if self.unmapped[page] {
                return Err(());
            }
            self.resident[page] = true;
            self.bytes[at + i] = *byte;
        }
        Ok(())
    }
}

#[test]
fn a_page_the_direct_copy_cannot_write_goes_through_the_buffer_once() {
    // Defect: a blocked direct copy that loses, repeats or reorders bytes, or
    // fails to resume direct copies after the fault-in.
    use std::cell::RefCell;
    const LEN: usize = 10 * 4096 + 100;
    let position = 333u64;
    let caller = RefCell::new(Caller::new(LEN, &[2, 3], &[]));
    let mut backend = file(position + LEN as u64);
    let result = read(
        position,
        LEN,
        4096,
        |offset, at, len| Some(Ok(caller.borrow_mut().direct(offset, at, len))),
        |offset, buf: &mut [u8]| {
            caller.borrow_mut().fills.push((offset, buf.len()));
            backend(offset, buf)
        },
        |at, bytes| caller.borrow_mut().deliver(at, bytes),
    );
    assert_eq!(result, Ok(LEN));
    let caller = caller.into_inner();
    assert!(caller.bytes.iter().enumerate().all(|(i, byte)| *byte == byte_at(position + i as u64)));
    // Direct to page 2, one buffered piece faults page 2 in, direct again to
    // page 3, one more piece, then direct to the end.
    assert_eq!(caller.directs, [(0, LEN), (3 * 4096, LEN - 3 * 4096), (4 * 4096, LEN - 4 * 4096)]);
    assert_eq!(caller.fills, [(position + 2 * 4096, 4096), (position + 3 * 4096, 4096)]);

    // An unmapped page in the middle is EFAULT, with the bytes before it
    // already delivered; the bytes past it keep their old value.
    let caller = RefCell::new(Caller::new(LEN, &[], &[5]));
    let result = read(
        position,
        LEN,
        4096,
        |offset, at, len| Some(Ok(caller.borrow_mut().direct(offset, at, len))),
        file(position + LEN as u64),
        |at, bytes| caller.borrow_mut().deliver(at, bytes),
    );
    assert_eq!(result, Err(Failure::Fault));
    let caller = caller.into_inner();
    assert!(caller.bytes[..5 * 4096].iter().enumerate().all(|(i, byte)| *byte == byte_at(position + i as u64)));
    assert!(caller.bytes[5 * 4096..].iter().all(|byte| *byte == 0xee));
}

#[test]
fn large_read_needs_no_allocation_the_size_of_the_request() {
    // The fill case's observer reads a 48 MiB file in one read(2); a kernel
    // heap that cannot hand out a block that large must still serve it.
    const SIZE: usize = 48 * 1024 * 1024;
    let position = 4096u64;
    let mut delivered = 0usize;
    let (result, largest) = with_heap_limit(1024 * 1024, || {
        read(position, SIZE, CHUNK, staged(), file(position + SIZE as u64), |at, bytes| {
            assert_eq!(at, delivered, "chunks reach the user buffer in order");
            assert!(bytes
                .iter()
                .enumerate()
                .all(|(i, byte)| *byte == byte_at(position + (at + i) as u64)));
            delivered += bytes.len();
            Ok(())
        })
    });
    assert_eq!(result, Ok(SIZE));
    assert_eq!(delivered, SIZE);
    assert!(largest <= CHUNK, "largest kernel allocation {largest} exceeds {CHUNK}");
}

#[test]
fn short_read_eof_and_offsets() {
    // The file holds 9000 bytes past the offset but the caller asked for
    // 20000 (a truncation after the size check): a short read, no more calls.
    let mut fills = Vec::new();
    let mut deliveries = Vec::new();
    let mut backend = file(1000 + 9000);
    let result = read(1000, 20_000, 4096, staged(), |offset, buf: &mut [u8]| {
        fills.push((offset, buf.len()));
        backend(offset, buf)
    }, |at, bytes| {
        deliveries.push((at, bytes.len()));
        Ok(())
    });
    assert_eq!(result, Ok(9000));
    assert_eq!(fills, [(1000, 4096), (5096, 4096), (9192, 4096)]);
    assert_eq!(deliveries, [(0, 4096), (4096, 4096), (8192, 808)]);

    // A request that ends on a chunk boundary makes no extra call.
    let mut calls = 0;
    let mut backend = file(1 << 20);
    assert_eq!(read(0, 8192, 4096, staged(), |offset, buf: &mut [u8]| {
        calls += 1;
        backend(offset, buf)
    }, |_, _| Ok(())), Ok(8192));
    assert_eq!(calls, 2);

    // At end of file the backend is still asked once and the copy is skipped,
    // so an unwritable buffer reads 0 rather than EFAULT.
    let mut asked = Vec::new();
    assert_eq!(read(77, 0, 4096, staged(), |offset, buf: &mut [u8]| {
        asked.push((offset, buf.len()));
        Ok::<usize, i32>(0)
    }, |_, _| Err(())), Ok(0));
    assert_eq!(asked, [(77, 0)]);
}

#[test]
fn faults_and_backend_errors() {
    let size = 1u64 << 20;
    // An unwritable user buffer is EFAULT wherever it fails; the caller then
    // leaves the file offset unchanged, as it did for a single copy.
    for failing in [0usize, 4096] {
        let result = read(0, 3 * 4096, 4096, staged(), file(size), |at, _| {
            if at == failing { Err(()) } else { Ok(()) }
        });
        assert_eq!(result, Err(Failure::Fault));
    }
    // A backend error before any byte moves is the call's error.
    assert_eq!(read(0, 3 * 4096, 4096, staged(), |_, _| Err(5), |_, _| Ok(())), Err(Failure::Backend(5)));
    // After progress the bytes already delivered are the result; the error
    // is reported by the next read, at the offset where it occurs.
    let mut backend = file(size);
    let mut calls = 0;
    let result = read(0, 3 * 4096, 4096, staged(), |offset, buf: &mut [u8]| {
        calls += 1;
        if offset == 4096 { Err(5) } else { backend(offset, buf) }
    }, |_, _| Ok(()));
    assert_eq!(result, Ok(4096));
    assert_eq!(calls, 2);
}

#[test]
fn no_buffer_is_enomem() {
    let mut called = false;
    let (result, _) = with_heap_limit(1024, || {
        read(0, 1 << 20, 4096, staged(), |_, _| {
            called = true;
            Ok::<usize, i32>(0)
        }, |_, _| Ok(()))
    });
    assert_eq!(result, Err(Failure::NoMemory));
    assert!(!called);
}
