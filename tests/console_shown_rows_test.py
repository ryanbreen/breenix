#!/usr/bin/env python3
"""DEV-144(2)(b), A3's remainder: the console's redraws take no heap allocation.

#3426's census boots attribute breengel's 816-byte slab growth to the console
render thread: 0 to 41 live blocks of 700 to 816 bytes allocated in
`render_thread` (census2 boot), 41 to 41 when the console was already drawn at
the before-reading (census boot). They are `Screen::shown`'s rows: each row the
render thread draws is recorded as a new `Vec<grid::Cell>` of the grid's
columns (about 200 cells of 4 bytes: the 816-byte class), and the old row's
vector is freed. So the console's heap depends on whether the screen was drawn
at a reading, and every redraw frees and allocates row blocks among the suite's
own allocations, spreading the 816-byte class over 21 to 30 slabs for 43 live
objects.

This test compiles the production `Screen::update` and the row record types
(kernel/src/console/mod.rs) against stand-in display, layout and raster calls,
and counts heap allocations during passes after the first. Redrawing changed
rows must allocate nothing. Behavior guards, the same on any tree: unchanged
rows are not redrawn, a moved cursor redraws its row, and a row whose write
failed is drawn again on the next pass and only then makes the screen complete.

Run with the repository's toolchain (rust-toolchain.toml): rustc --test.
"""
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]


def block(source, marker):
    """The item that starts at `marker`, through its closing brace, with its attributes."""
    start = source.index(marker)
    brace = source.index("{", start)
    depth, pos = 1, brace + 1
    while depth:
        depth += (source[pos] == "{") - (source[pos] == "}")
        pos += 1
    line_start = source.rindex("\n", 0, start) + 1
    while True:
        prev_end = line_start - 1
        prev_start = source.rfind("\n", 0, prev_end) + 1
        if source[prev_start:prev_end].strip().startswith("#["):
            line_start = prev_start
        else:
            break
    return source[line_start:pos]


console_rs = (ROOT / "kernel/src/console/mod.rs").read_text()
screen_update_rs = (ROOT / "kernel/src/console/screen_update.rs").read_text()
shown_rows_rs = (ROOT / "kernel/src/console/shown_rows.rs").read_text()
items = [block(shown_rows_rs, "struct Shown"), block(console_rs, "struct Screen {"),
         block(console_rs, "struct Snapshot {"),
         "impl Snapshot {\n" + block(console_rs, "    fn row(&self, row: usize)") + "\n}",
         "impl Screen {\n" + block(screen_update_rs, "    fn update(&mut self, snapshot: &Snapshot)") + "\n}"]
has_rows = "struct ShownRows" in shown_rows_rs
if has_rows:
    items += [block(shown_rows_rs, "struct ShownRows"), block(shown_rows_rs, "impl ShownRows")]
    new_shown = "ShownRows::new(ROWS, COLS).expect(\"row record\")"
else:
    new_shown = "{ let mut v = Vec::new(); v.resize_with(ROWS, || None); v }"

harness = r'''
#![allow(dead_code, unused_imports, unused_variables, unused_mut, unexpected_cfgs)]
use std::alloc::{GlobalAlloc, Layout as AllocLayout, System};
use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};

thread_local! {
    static COUNTING: Cell<bool> = const { Cell::new(false) };
    static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
    static DRAWN: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
    static FAIL_ROW: Cell<Option<usize>> = const { Cell::new(None) };
}

struct Counting;
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: AllocLayout) -> *mut u8 {
        if COUNTING.with(|c| c.get()) { ALLOCATIONS.with(|a| a.set(a.get() + 1)); }
        System.alloc(l)
    }
    unsafe fn dealloc(&self, p: *mut u8, l: AllocLayout) { System.dealloc(p, l) }
}
#[global_allocator]
static ALLOCATOR: Counting = Counting;

mod grid {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Cell { pub glyph: u16, pub colours: u8, pub flags: u8 }
    pub const BLANK: Cell = Cell { glyph: b' ' as u16, colours: 7, flags: 0 };
}

const LINE: usize = 16;
#[derive(Clone, Copy)]
pub struct Font;
impl Font { fn line_height(&self) -> usize { LINE } }
#[derive(Clone, Copy)]
pub struct Layout { height: usize, font: Font }
impl Layout { fn band(&self, row: usize) -> Range<usize> { row * LINE..(row + 1) * LINE } }
type Shadow = Vec<u8>;

pub struct Display;
impl Display {
    fn write(&self, _shadow: &[u8], lines: Range<usize>, _allowed: fn() -> bool) -> bool {
        FAIL_ROW.with(|f| f.get()).is_none_or(|row| lines.start != row * LINE || lines.end != (row + 1) * LINE)
    }
    fn flush(&self, _lines: Range<usize>) -> Result<(), &'static str> { Ok(()) }
}
extern crate alloc;
mod raster {
    #[derive(Default)]
    pub struct Typeface;
    pub type Palette = [[u8; 3]; 16];
    pub fn draw_text(frame: &mut [u8], layout: &super::Layout, row: usize, text: &[super::grid::Cell], cursor: Option<usize>, _: &Typeface, _: &Palette) {
        draw_row(frame, layout, row, text, cursor)
    }
    pub fn clear_to(_frame: &mut [u8], _layout: &super::Layout, _background: [u8; 3]) {}
    pub fn draw_row(_frame: &mut [u8], _layout: &super::Layout, row: usize, _text: &[super::grid::Cell], _cursor: Option<usize>) {
        super::DRAWN.with(|d| d.borrow_mut().push(row));
    }
}
mod panel {
    pub struct Panel;
    impl Panel {
        pub fn paint(&self, _shadow: &mut super::Shadow, _layout: &super::Layout) {}
        pub fn rows(&self) -> core::ops::Range<usize> { 0..0 }
    }
}
fn may_draw() -> bool { true }
fn may_draw_panel() -> bool { true }
static SHOWN_HEAP_BYTES: AtomicUsize = AtomicUsize::new(0);

@@ITEMS@@

const ROWS: usize = 4;
const COLS: usize = 200;

fn screen() -> Screen {
    Screen {
        face: None,
        palette: [[0; 3]; 16],
        display: Box::leak(Box::new(Display)),
        layout: Layout { height: ROWS * LINE, font: Font },
        shadow: vec![0u8; 64],
        shown: @@NEW_SHOWN@@,
        cleared: true,
        frames: 0,
        complete: false,
        last_failure: None,
        panel: None,
        panel_dirty: false,
        panel_updated_ms: None,
        ribbon_drop: false,
    }
}

fn snapshot(seed: u16) -> Snapshot {
    let cells = (0..ROWS * COLS).map(|i| grid::Cell { glyph: b'a' as u16 + seed + (i / COLS) as u16, colours: 7, flags: 0 }).collect();
    Snapshot { cols: COLS, rows: ROWS, cells, cursor_visible: false, cursor: (0, 0), generation: 0, fg: 0, epoch: 0, blank: false }
}

/// One pass: the rows it drew and the allocations it made.
fn pass(screen: &mut Screen, snapshot: &Snapshot) -> (Vec<usize>, usize) {
    DRAWN.with(|d| d.borrow_mut().clear());
    ALLOCATIONS.with(|a| a.set(0));
    COUNTING.with(|c| c.set(true));
    screen.update(snapshot);
    COUNTING.with(|c| c.set(false));
    (DRAWN.with(|d| d.borrow().clone()), ALLOCATIONS.with(|a| a.get()))
}

#[test]
fn redrawing_changed_rows_allocates_nothing() {
    let mut s = screen();
    let mut snap = snapshot(0);
    pass(&mut s, &snap);
    for (k, row) in [1usize, 3, 0, 2, 1].into_iter().enumerate() {
        snap.cells[row * COLS] = grid::Cell { glyph: b'0' as u16 + k as u16, colours: 7, flags: 0 };
        let (drawn, allocations) = pass(&mut s, &snap);
        assert_eq!(drawn, vec![row], "pass {k} drew rows {drawn:?}; row {row} changed");
        assert_eq!(allocations, 0, "redrawing row {row} took {allocations} heap allocations");
    }
}

#[test]
fn unchanged_rows_are_not_redrawn() {
    let mut s = screen();
    let snap = snapshot(0);
    assert_eq!(pass(&mut s, &snap).0, vec![0, 1, 2, 3]);
    assert!(s.complete);
    assert_eq!(pass(&mut s, &snap).0, Vec::<usize>::new());
}

#[test]
fn a_moved_cursor_redraws_its_rows() {
    let mut s = screen();
    let mut snap = snapshot(0);
    snap.cursor_visible = true;
    snap.cursor = (1, 4);
    pass(&mut s, &snap);
    snap.cursor = (2, 4);
    assert_eq!(pass(&mut s, &snap).0, vec![1, 2]);
    snap.cursor = (2, 5);
    assert_eq!(pass(&mut s, &snap).0, vec![2]);
}

#[test]
fn a_failed_row_write_is_drawn_again() {
    let mut s = screen();
    let snap = snapshot(0);
    FAIL_ROW.with(|f| f.set(Some(2)));
    assert_eq!(pass(&mut s, &snap).0, vec![0, 1, 2, 3]);
    FAIL_ROW.with(|f| f.set(None));
    assert!(!s.complete, "a pass with a failed row write left the screen complete");
    assert_eq!(pass(&mut s, &snap).0, vec![2]);
    assert!(s.complete);
}
'''

harness = harness.replace("@@ITEMS@@", "\n\n".join(items)).replace("@@NEW_SHOWN@@", new_shown)
with tempfile.TemporaryDirectory(prefix="breenix-console-rows-") as tmp:
    test = Path(tmp) / "console_rows.rs"
    test.write_text(harness)
    binary = Path(tmp) / "console_rows"
    subprocess.run(["rustc", "--edition=2021", "--test", str(test), "-o", str(binary)], cwd=ROOT, check=True)
    sys.exit(subprocess.run([str(binary), "--test-threads=1", *sys.argv[1:]]).returncode)
