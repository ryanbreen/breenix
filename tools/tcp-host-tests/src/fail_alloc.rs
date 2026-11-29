//! Count or refuse allocations on the calling thread.
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! {
    static COUNT: Cell<Option<usize>> = const { Cell::new(None) };
    static REMAINING: Cell<Option<usize>> = const { Cell::new(None) };
}

struct TestAllocator;

fn fails_now() -> bool {
    let _ = COUNT.try_with(|count| {
        if let Some(n) = count.get() {
            count.set(Some(n + 1));
        }
    });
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
        if fails_now() {
            return std::ptr::null_mut();
        }
        System.alloc(layout)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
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

pub fn count<T>(f: impl FnOnce() -> T) -> (T, usize) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            COUNT.set(None);
        }
    }
    assert!(COUNT.replace(Some(0)).is_none());
    let reset = Reset;
    let result = f();
    let count = COUNT.get().unwrap();
    drop(reset);
    (result, count)
}
