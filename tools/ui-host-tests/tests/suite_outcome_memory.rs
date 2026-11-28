//! Exercise real outcome publication with page-granular accounting.
#[path = "../../../libs/libbreenix/src/suite_outcome.rs"]
mod outcome;

use outcome::{publish_outcome, Counts, Outcome, ReasonPanels, State};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
};

thread_local! {
    static PAGES: Cell<isize> = const { Cell::new(0) };
}

struct PageCount;
unsafe impl GlobalAlloc for PageCount {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            PAGES.set(PAGES.get() + layout.size().div_ceil(4096) as isize);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        PAGES.set(PAGES.get() - layout.size().div_ceil(4096) as isize);
        unsafe { System.dealloc(ptr, layout) };
    }
}

#[global_allocator]
static ALLOCATOR: PageCount = PageCount;
const REASON: &str = "missing the GPU core with a device admitted to the profile (G1): CAPS status 1 (no GPU core backend)";

#[test]
fn serial_and_panels_keep_results_without_unused_message_pages() {
    let mut emitted = 0;
    for (gui, text, deferred) in [
        (false, false, false),
        (false, true, false),
        (true, false, false),
        (false, false, true),
    ] {
        let retain = gui || text || deferred;
        let mut counts = Counts::default();
        let mut states: Vec<Vec<State>> = [12, 22, 19, 19, 22, 26, 25, 16, 9]
            .into_iter()
            .map(|n| (0..n).map(|_| State::Pending).collect())
            .collect();
        let before = PAGES.get();
        for (category, cases) in states.iter_mut().enumerate() {
            for (case, state) in cases.iter_mut().enumerate() {
                *state = State::Running;
                let result = Outcome::Fail {
                    ms: 7,
                    msg: REASON.into(),
                };
                let line = format!("SUITE gpu CASE {category}/{case} FAIL ms=7 msg={REASON}");
                *state = publish_outcome(
                    &mut counts,
                    &line,
                    result,
                    ReasonPanels {
                        gui,
                        text,
                        deferred,
                    },
                    |line| {
                        assert!(line.ends_with(REASON));
                        emitted += 1;
                    },
                );
            }
        }
        let growth = PAGES.get() - before;
        assert_eq!((counts.passed, counts.failed, counts.skipped), (0, 170, 0));
        if retain {
            assert!(growth >= 170, "text panel must keep its reasons");
        } else {
            assert!(growth <= 48, "unused messages retained {growth} pages");
        }
        for state in states.iter().flatten() {
            let State::Done(Outcome::Fail { ms, msg }) = state else {
                panic!("failed outcome lost");
            };
            assert_eq!(*ms, 7);
            assert_eq!(msg, if retain { REASON } else { "" });
        }
    }
    assert_eq!(emitted, 680);

    let mut counts = Counts::default();
    let pass = publish_outcome(
        &mut counts,
        "pass",
        Outcome::Pass { ms: 1 },
        ReasonPanels {
            gui: false,
            text: false,
            deferred: false,
        },
        |line| assert_eq!(line, "pass"),
    );
    let skip = publish_outcome(
        &mut counts,
        "skip",
        Outcome::Skip { msg: REASON.into() },
        ReasonPanels {
            gui: false,
            text: false,
            deferred: false,
        },
        |line| assert_eq!(line, "skip"),
    );
    assert!(matches!(pass, State::Done(Outcome::Pass { ms: 1 })));
    assert!(matches!(skip, State::Done(Outcome::Skip { msg }) if msg.is_empty()));
    assert_eq!((counts.passed, counts.failed, counts.skipped), (1, 0, 1));
}
