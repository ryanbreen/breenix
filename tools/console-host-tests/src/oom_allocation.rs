use super::status::SuiteStatus;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

#[global_allocator]
static ALLOCATOR: RefusingAllocator = RefusingAllocator;
struct RefusingAllocator;
thread_local! {
    static FAIL_AT: Cell<usize> = const { Cell::new(0) };
    static ATTEMPTS: Cell<usize> = const { Cell::new(0) };
    // Compare deltas on the calling test thread, even when tests run in parallel.
    static LIVE: Cell<isize> = const { Cell::new(0) };
}

unsafe impl GlobalAlloc for RefusingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let refuse = FAIL_AT.try_with(|at| {
            let n = ATTEMPTS.get() + 1;
            ATTEMPTS.set(n);
            at.get() == n
        }).unwrap_or(false);
        if refuse { return std::ptr::null_mut(); }
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            LIVE.set(LIVE.get() + layout.size() as isize);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.set(LIVE.get() - layout.size() as isize);
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[test]
fn kd_tty1_returns_to_boot_storage() {
    use super::grid::{Grid, Resize, BLANK, HISTORY_LINES};
    // The restored grid from #3941 and a wider FONTX grid at the same display width.
    let (cols, rows) = (142, 42);
    let mut tty = Grid::new();
    tty.set_storage(vec![BLANK; cols * rows].leak(), vec![BLANK; cols * rows].leak());
    tty.set_size(cols, rows);
    tty.set_history(vec![BLANK; cols * HISTORY_LINES].leak());
    let before = LIVE.get();
    let resize = |tty: &mut Grid, width, height| {
        let mut plan = Resize::prepare(1, width, height).unwrap();
        plan.commit(std::iter::once(tty));
    };
    resize(&mut tty, 1280 / 8, rows + 1);
    tty.write(b"history\r\nmain\x1b[?1049halt");
    resize(&mut tty, cols, rows);
    assert_eq!(LIVE.get() - before, 0, "heap bytes retained after reset");
    assert_eq!(tty.row(0)[0].character(), 'a');
    tty.write(b"\x1b[?1049l");
    assert_eq!(tty.row(1)[0].character(), 'm');
    // Shrinking within the boot buffers must keep using them too.
    resize(&mut tty, cols - 1, 1);
    assert_eq!(LIVE.get(), before);
    assert_eq!(tty.row(0)[0].character(), 'm');
    assert!(tty.scroll_view(1));
    assert_eq!(tty.view_row(0)[0].character(), 'h');
}

#[test]
fn kd_resize_allocates_only_for_live_grids() {
    use super::grid::{Grid, Resize};
    // A hole followed by an open spare, using the KC resize fixture dimensions.
    let mut grids = [Grid::allocated(6, 4).unwrap(), Grid::new(), Grid::allocated(6, 4).unwrap()];
    let before = LIVE.get();
    let control = Resize::prepare(2, 4, 2).unwrap();
    let two = LIVE.get() - before;
    drop(control);
    let mut plan = Resize::prepare(Resize::count(grids.iter()), 4, 2).unwrap();
    assert_eq!(LIVE.get() - before, two);
    plan.commit(grids.iter_mut());
    assert_eq!(grids.each_ref().map(|g| g.cols()), [4, 0, 4]);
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

#[test]
fn kc_resize_keeps_both_screens_and_fails_atomically() {
    use super::grid::{Grid, Resize, BLANK, HISTORY_LINES};
    let mut boot = Grid::new();
    boot.set_storage(vec![BLANK; 24].leak(), vec![BLANK; 24].leak());
    boot.set_size(6, 4);
    boot.set_history(vec![BLANK; 6 * HISTORY_LINES].leak());
    let mut grids = [boot, Grid::allocated(6, 4).unwrap()];
    for g in &mut grids {
        g.write(b"one\r\ntwo\r\nred\r\nlast\x1b[?1049halt");
    }
    let resize = |grids: &mut [Grid], cols, rows| {
        let mut plan = Resize::prepare(grids.len(), cols, rows)?;
        plan.commit(grids.iter_mut());
        Ok::<_, i32>(())
    };
    ATTEMPTS.set(0);
    FAIL_AT.set(5); // second terminal, after the first three buffers
    let result = resize(&mut grids, 4, 2);
    FAIL_AT.set(0);
    assert_eq!(result, Err(12));
    for g in &grids {
        assert_eq!((g.cols(), g.rows(), g.cursor()), (6, 4, (0, 3)));
    }
    resize(&mut grids, 4, 2).unwrap();
    let row = |g: &Grid, r| g.view_row(r).iter().map(|c| c.character()).collect::<String>();
    for g in &mut grids {
        assert_eq!(row(g, 0), "alt ");
        g.write(b"\x1b[?1049l");
        assert_eq!(row(g, 1), "last");
        g.scroll_view(2);
        assert_eq!(row(g, 0), "one ");
        g.scroll_view(-2);
    }
    resize(&mut grids, 9, 5).unwrap();
    for g in &mut grids {
        assert_eq!(row(g, 0), "red      ");
        assert_eq!(row(g, 1), "last     ");
        g.write(b"\x1b[5;9HX");
        assert_eq!(row(g, 4), "        X");
    }
}
