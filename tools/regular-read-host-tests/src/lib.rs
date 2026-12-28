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

use regular_read::{read, read_whole, Direct, Failure, CHUNK};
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
    fn deliver(&mut self, at: usize, bytes: &[u8]) -> usize {
        for (i, byte) in bytes.iter().enumerate() {
            let page = (at + i) / 4096;
            if self.unmapped[page] {
                return i;
            }
            self.resident[page] = true;
            self.bytes[at + i] = *byte;
        }
        bytes.len()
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

    // An unmapped page in the middle ends the read with the bytes before it,
    // which the count reports; the bytes past it keep their old value.
    let caller = RefCell::new(Caller::new(LEN, &[], &[5]));
    let result = read(
        position,
        LEN,
        4096,
        |offset, at, len| Some(Ok(caller.borrow_mut().direct(offset, at, len))),
        file(position + LEN as u64),
        |at, bytes| caller.borrow_mut().deliver(at, bytes),
    );
    assert_eq!(result, Ok(5 * 4096));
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
            bytes.len()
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
        bytes.len()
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
    }, |_, bytes| bytes.len()), Ok(8192));
    assert_eq!(calls, 2);

    // At end of file the backend is still asked once and the copy is skipped,
    // so an unwritable buffer reads 0 rather than EFAULT.
    let mut asked = Vec::new();
    assert_eq!(read(77, 0, 4096, staged(), |offset, buf: &mut [u8]| {
        asked.push((offset, buf.len()));
        Ok::<usize, i32>(0)
    }, |_, _| 0), Ok(0));
    assert_eq!(asked, [(77, 0)]);
}

#[test]
fn faults_and_backend_errors() {
    let size = 1u64 << 20;
    // A user buffer that takes nothing is EFAULT. One that takes some bytes
    // gets their count, also where the copy stops inside a piece: the file
    // offset then follows what the caller has.
    for (writable, expected) in [(0, Err(Failure::Fault)), (100, Ok(100)), (4096, Ok(4096)), (5000, Ok(5000))] {
        let result = read(0, 3 * 4096, 4096, staged(), file(size), |at, bytes| bytes.len().min(writable - at));
        assert_eq!(result, expected);
    }
    // A backend error before any byte moves is the call's error.
    assert_eq!(
        read(0, 3 * 4096, 4096, staged(), |_, _| Err(5), |_, bytes| bytes.len()),
        Err(Failure::Backend(5)),
    );
    // After progress the bytes already delivered are the result; the error
    // is reported by the next read, at the offset where it occurs.
    let mut backend = file(size);
    let mut calls = 0;
    let result = read(0, 3 * 4096, 4096, staged(), |offset, buf: &mut [u8]| {
        calls += 1;
        if offset == 4096 { Err(5) } else { backend(offset, buf) }
    }, |_, bytes| bytes.len());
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
        }, |_, bytes| bytes.len())
    });
    assert_eq!(result, Err(Failure::NoMemory));
    assert!(!called);
    assert_eq!([Failure::NoMemory, Failure::Backend(5u64), Failure::Fault].map(Failure::errno), [12, 5, 14]);
}

/// Defect: a pread(2), readv(2), or preadv(2) that asks the file twice, between
/// which another opener can replace all of it, or that asks for a kernel buffer
/// of its size (#3044).
#[test]
fn a_whole_read_asks_the_file_once() {
    use std::cell::RefCell;
    const LEN: usize = 3 * CHUNK + 777;
    let position = 333u64;
    let run = |caller: &RefCell<Caller>, blocks: bool, most: usize, size: u64| {
        let mut asked = 0;
        let (result, largest) = with_heap_limit(CHUNK, || {
            read_whole(
                position,
                LEN,
                most,
                |offset, at, len| blocks.then(|| Ok(caller.borrow_mut().direct(offset, at, len))),
                |offset, pieces: &mut [Vec<u8>]| {
                    asked += 1;
                    let mut backend = file(size);
                    let mut done = 0;
                    for piece in pieces {
                        done += backend(offset + done as u64, piece)?;
                    }
                    Ok::<usize, i32>(done)
                },
                |at, bytes| caller.borrow_mut().deliver(at, bytes),
            )
        });
        assert!(largest <= CHUNK);
        (result, asked)
    };
    let right = |bytes: &[u8]| bytes.iter().enumerate().all(|(i, byte)| *byte == byte_at(position + i as u64));
    let end = position + LEN as u64;

    // All of it straight into the caller's pages: one read, without `fill`.
    let caller = RefCell::new(Caller::new(LEN, &[], &[]));
    assert_eq!(run(&caller, true, usize::MAX, end), (Ok(LEN), 0));
    assert!(right(&caller.borrow().bytes));
    // A page is absent: the bytes before it are read again with the rest.
    let caller = RefCell::new(Caller::new(LEN, &[20], &[]));
    assert_eq!(run(&caller, true, usize::MAX, end), (Ok(LEN), 1));
    assert_eq!(caller.borrow().directs.len(), 1);
    assert!(right(&caller.borrow().bytes));
    // Defect: the file has fewer bytes, cannot be read, or finds no memory by
    // then, and the call reports less than what had reached the caller.
    let direct = 20 * 4096;
    for (heap, size) in [(CHUNK, Ok(position)), (CHUNK, Ok(position + direct as u64 - 1)), (CHUNK, Err(5)), (100, Ok(end)), (64, Ok(end))] {
        let caller = RefCell::new(Caller::new(LEN, &[20], &[]));
        let (result, _) = with_heap_limit(heap, || {
            read_whole(
                position,
                LEN,
                usize::MAX,
                |offset, at, len| Some(Ok(caller.borrow_mut().direct(offset, at, len))),
                |offset, pieces: &mut [Vec<u8>]| {
                    let mut backend = file(size?);
                    let mut done = 0;
                    for piece in pieces {
                        piece.fill(0xdd);
                        done += backend(offset + done as u64, piece)?;
                    }
                    Ok::<usize, i32>(done)
                },
                |at, bytes| caller.borrow_mut().deliver(at, bytes),
            )
        });
        let caller = caller.borrow();
        assert_eq!(result, Ok(direct), "{heap} {size:?}");
        assert!(right(&caller.bytes[..direct]));
        assert!(caller.bytes[direct..].iter().all(|byte| *byte == 0xee));
    }
    // The file ends sooner, or the kernel holds no more.
    for (most, size, expected) in [(usize::MAX, position + 70_000, 70_000), (CHUNK + 5, end, CHUNK + 5)] {
        let caller = RefCell::new(Caller::new(LEN, &[], &[]));
        assert_eq!(run(&caller, false, most, size), (Ok(expected), 1));
        assert!(right(&caller.borrow().bytes[..expected]));
        assert!(caller.borrow().bytes[expected..].iter().all(|byte| *byte == 0xee));
    }
    // Memory that cannot be written ends it, inside a piece also.
    for (page, expected) in [(0, Err(Failure::Fault)), (17, Ok(17 * 4096))] {
        let caller = RefCell::new(Caller::new(LEN, &[], &[page]));
        assert_eq!(run(&caller, false, usize::MAX, end), (expected, 1));
    }
}
