extern crate alloc;

use breengel_abi::{errno::ENOMEM, Rect};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

#[path = "../../../kernel/src/window/damage_union.rs"]
mod damage_union;

#[global_allocator]
static ALLOCATOR: Refuse = Refuse;
struct Refuse;
thread_local! {
    static FAIL_AT: Cell<usize> = const { Cell::new(0) };
    static ATTEMPTS: Cell<usize> = const { Cell::new(0) };
}

unsafe impl GlobalAlloc for Refuse {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let refuse = FAIL_AT.try_with(|fail| {
            let attempt = ATTEMPTS.get() + 1;
            ATTEMPTS.set(attempt);
            fail.get() == attempt
        }).unwrap_or(false);
        if refuse { std::ptr::null_mut() } else { unsafe { System.alloc(layout) } }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[test]
fn normalization_never_returns_a_partial_region_on_oom() {
    let screen = Rect::new(0, 0, 50, 50);
    let damage = [Rect::new(10, 10, 15, 15), Rect::new(0, 0, 35, 35)];
    ATTEMPTS.set(0);
    let wanted = damage_union::normalized(&damage, screen).unwrap();
    let attempts = ATTEMPTS.get();
    assert_eq!(wanted.len(), 5);
    assert!(attempts > 0);
    for ordinal in 1..=attempts {
        ATTEMPTS.set(0);
        FAIL_AT.set(ordinal);
        let refused = damage_union::normalized(&damage, screen);
        FAIL_AT.set(0);
        assert_eq!(refused, Err(ENOMEM), "allocation {ordinal}");
        assert_eq!(damage_union::normalized(&damage, screen), Ok(wanted.clone()));
    }
}
