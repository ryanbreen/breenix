use super::status::SuiteStatus;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

#[global_allocator]
static ALLOCATOR: RefusingAllocator = RefusingAllocator;
struct RefusingAllocator;
thread_local! {
    static FAIL_AT: Cell<usize> = const { Cell::new(0) };
    static ATTEMPTS: Cell<usize> = const { Cell::new(0) };
}

unsafe impl GlobalAlloc for RefusingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let refuse = FAIL_AT.try_with(|at| {
            let n = ATTEMPTS.get() + 1;
            ATTEMPTS.set(n);
            at.get() == n
        }).unwrap_or(false);
        if refuse { std::ptr::null_mut() } else { unsafe { System.alloc(layout) } }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[test]
fn refused_case_preserves_console_status() {
    const START: &[u8] = b"SUITE gpu START cases=1";
    const CASE: &[u8] = b"SUITE gpu CASE display/present SKIP msg=fixture";
    let mut initial = SuiteStatus::new();
    assert!(initial.observe(START, 100));
    let mut control = initial.clone();
    ATTEMPTS.set(0);
    let admitted = control.observe(CASE, 200);
    let count = ATTEMPTS.get();
    assert!(admitted);
    assert_eq!((control.pending(), control.skipped()), (0, 1));
    assert_eq!(control.current_case(), Some("display/present"));
    assert!(count > 0);
    for ordinal in 1..=count {
        let mut state = initial.clone();
        ATTEMPTS.set(0);
        FAIL_AT.set(ordinal);
        let admitted = state.observe(CASE, 200);
        FAIL_AT.set(0);
        assert!(!admitted);
        assert_eq!(state, initial);
        assert!(state.observe(CASE, 200));
        assert_eq!(state, control);
    }
}

#[test]
fn panel_refusal_preserves_the_previous_render() {
    use super::panel::Panel;
    use super::raster::{Font, Layout};

    let layout = Layout {
        width: 1280,
        height: 800,
        bytes_per_pixel: 4,
        stride_bytes: 5120,
        reserved: 255,
        bgr: true,
        font: Font::for_display(1280, 800),
    };
    let mut suite = SuiteStatus::new();
    assert!(suite.observe(b"SUITE gpu START cases=1", 100));
    let initial = Panel::new(&layout, suite.clone(), vec![true, false], false, 100)
        .expect("initial panel");
    assert!(suite.observe(b"SUITE gpu CASE display/present SKIP msg=fixture", 200));
    let fresh = suite.clone();
    let reached = vec![true, true];
    ATTEMPTS.set(0);
    let wanted = Panel::new(&layout, fresh, reached, false, 200).expect("updated panel");
    let count = ATTEMPTS.get();
    assert!(count > 0);
    assert!(initial != wanted);
    // Fail the heading character buffer before the formatted heading itself.
    // The old implementation aborts at its last allocation.
    for ordinal in (1..=count).rev() {
        let fresh = suite.clone();
        let reached = vec![true, true];
        ATTEMPTS.set(0);
        FAIL_AT.set(ordinal);
        let refused = Panel::new(&layout, fresh, reached, false, 200);
        FAIL_AT.set(0);
        assert!(refused.is_none(), "a failed allocation produced a panel");
        let retry = Panel::new(&layout, suite.clone(), vec![true, true], false, 200);
        assert!(retry.as_ref() == Some(&wanted));
    }
}
