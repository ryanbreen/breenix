//! Count or refuse allocations on the calling thread.
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! {
    static COUNT: Cell<Option<usize>> = const { Cell::new(None) };
    static FAILURE: Cell<Option<Failure>> = const { Cell::new(None) };
}

#[derive(Clone, Copy)]
enum Failure {
    Nth(usize),
    Size(usize),
}

struct TestAllocator;

fn fails_now(size: usize) -> bool {
    let _ = COUNT.try_with(|count| {
        if let Some(n) = count.get() {
            count.set(Some(n + 1));
        }
    });
    FAILURE
        .try_with(|failure| match failure.get() {
            Some(Failure::Nth(0)) => {
                failure.set(None);
                true
            }
            Some(Failure::Nth(n)) => {
                failure.set(Some(Failure::Nth(n - 1)));
                false
            }
            Some(Failure::Size(bytes)) if size == bytes => {
                failure.set(None);
                true
            }
            _ => false,
        })
        .unwrap_or(false)
}

unsafe impl GlobalAlloc for TestAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if fails_now(layout.size()) {
            return std::ptr::null_mut();
        }
        System.alloc(layout)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        if fails_now(size) {
            return std::ptr::null_mut();
        }
        System.realloc(ptr, layout, size)
    }
}

#[global_allocator]
static ALLOCATOR: TestAllocator = TestAllocator;

pub fn fail_nth<T>(n: usize, operation: impl FnOnce() -> T) -> (T, bool) {
    fail(Failure::Nth(n), operation)
}

pub fn fail_size<T>(bytes: usize, operation: impl FnOnce() -> T) -> (T, bool) {
    fail(Failure::Size(bytes), operation)
}

fn fail<T>(rule: Failure, operation: impl FnOnce() -> T) -> (T, bool) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            FAILURE.set(None);
        }
    }

    assert!(FAILURE.replace(Some(rule)).is_none());
    let reset = Reset;
    let result = operation();
    let failed = FAILURE.get().is_none();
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
