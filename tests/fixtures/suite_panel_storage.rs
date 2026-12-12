use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicIsize, Ordering};
static PAGES: AtomicIsize = AtomicIsize::new(0);
struct PageCount;
unsafe impl GlobalAlloc for PageCount {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = System.alloc(l);
        if !p.is_null() {
            PAGES.fetch_add(l.size().div_ceil(4096) as isize, Ordering::Relaxed);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        PAGES.fetch_sub(l.size().div_ceil(4096) as isize, Ordering::Relaxed);
        System.dealloc(p, l);
    }
}
#[global_allocator]
static ALLOC: PageCount = PageCount;
const MSG_MAX: usize = 160;
#[path = "../../libs/libbreenix/src/suite_outcome.rs"]
mod outcome;
use outcome::{publish_outcome, Counts, Outcome, ReasonPanels, State};
include!("../../libs/libbreenix/src/suite_panel_reasons.rs");

#[test]
fn retained_panel() {
    let case_count = std::env::var("PANEL_CASES")
        .unwrap()
        .parse::<usize>()
        .unwrap();
    let mut states: Vec<Vec<State>> = vec![(0..case_count).map(|_| State::Pending).collect()];
    let mut panel_reasons = panel_reason_storage(&states, true);
    assert!(case_count > 48, "the fixture must exercise the page limit");
    let mut counts = Counts::default();
    let before = PAGES.load(Ordering::Relaxed);
    for k in 0..case_count {
        states[0][k] = State::Running;
        let result = if k % 10 == 0 {
            Outcome::Pass { ms: 3 }
        } else if k % 10 == 1 {
            Outcome::Skip {
                msg: "pending target".into(),
            }
        } else {
            Outcome::Fail {
                ms: 7,
                msg: "exact failure reason including UTF-8: café".into(),
            }
        };
        states[0][k] = publish_outcome(
            &mut counts,
            "",
            result,
            ReasonPanels {
                gui: false,
                text: true,
                deferred: false,
            },
            |_| {},
        );
        retain_panel_reason(&mut states[0][k], &mut panel_reasons[0][k]);
    }
    let growth = PAGES.load(Ordering::Relaxed) - before;
    assert!(
        growth <= 48,
        "retained panel reasons grew by {growth} pages"
    );
    for (k, s) in states[0].iter().enumerate() {
        match s {
            State::Done(Outcome::Pass { ms }) => {
                assert_eq!(k % 10, 0);
                assert_eq!(*ms, 3)
            }
            State::Done(Outcome::Skip { msg }) => {
                assert_eq!(k % 10, 1);
                assert_eq!(msg, "pending target")
            }
            State::Done(Outcome::Fail { ms, msg }) => {
                assert_eq!(*ms, 7);
                assert_eq!(msg, "exact failure reason including UTF-8: café")
            }
            _ => panic!("outcome lost"),
        }
    }
}
