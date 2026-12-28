//! Fail exactly one allocation on the calling thread, including reallocations.
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! {
    static REMAINING: Cell<Option<usize>> = const { Cell::new(None) };
    static PAGE_ALIGNED: Cell<isize> = const { Cell::new(0) };
    static ASKED: Cell<usize> = const { Cell::new(0) };
}

/// What `operation` returns, and all the bytes it asked for.
#[allow(dead_code)]
pub fn bytes_asked<T>(operation: impl FnOnce() -> T) -> (T, usize) {
    let before = ASKED.get();
    let result = operation();
    (result, ASKED.get() - before)
}

fn note_asked(size: usize) {
    let _ = ASKED.try_with(|asked| asked.set(asked.get().wrapping_add(size)));
}

/// Bytes this thread holds in page-aligned allocations, which a host fixture
/// uses as its stand-in for frames.
#[allow(dead_code)]
pub fn page_aligned_bytes() -> isize {
    PAGE_ALIGNED.with(Cell::get)
}

fn note_page_aligned(layout: Layout, sign: isize) {
    if layout.align() >= 4096 {
        let _ = PAGE_ALIGNED.try_with(|bytes| bytes.set(bytes.get() + sign * layout.size() as isize));
    }
}

struct TestAllocator;

fn fails_now() -> bool {
    REMAINING
        .try_with(|remaining| match remaining.get() {
            None => false,
            Some(0) => {
                remaining.set(None);
                true
            }
            Some(n) => {
                remaining.set(Some(n - 1));
                false
            }
        })
        .unwrap_or(false)
}

unsafe impl GlobalAlloc for TestAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note_asked(layout.size());
        if fails_now() {
            return std::ptr::null_mut();
        }
        let ptr = System.alloc(layout);
        if !ptr.is_null() {
            note_page_aligned(layout, 1);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        note_page_aligned(layout, -1);
        System.dealloc(ptr, layout);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        note_asked(size);
        if fails_now() {
            return std::ptr::null_mut();
        }
        System.realloc(ptr, layout, size)
    }
}

#[global_allocator]
static ALLOCATOR: TestAllocator = TestAllocator;

pub fn fail_nth<T>(n: usize, operation: impl FnOnce() -> T) -> (T, bool) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            REMAINING.set(None);
        }
    }

    assert!(REMAINING.replace(Some(n)).is_none());
    let reset = Reset;
    let result = operation();
    let failed = REMAINING.get().is_none();
    drop(reset);
    (result, failed)
}
