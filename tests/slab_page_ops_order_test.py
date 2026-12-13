#!/usr/bin/env python3
"""A reading release sees each slab page that moves around its stamp, and no other.

A reading release (`release_kept_spans`, kernel/src/memory/large_spans.rs) stamps each slab size
class's slabs and live objects (`kmem::stamp_slab_classes`), reads the free count, and is
complete only if no slab page moved between its stamp and that read: it takes a token
before the stamp (`release_slab_stamp_begin`) and checks it after the read
(`slab_pages_settled`). The slab layer's page layer, `KernelPages` in
kernel/src/memory/kmem.rs, counts each page it takes or gives back.

The review of e0ba6976a: `give_page` returned the frame and only then counted it. A
release whose free count read the returned frame, and whose check ran before the count,
was complete with a stamp that still held that slab: a page of slack credited against a
leak elsewhere. `take_page` had the same order.

The round 2 review of #3443, Major 8 (DEV-162(3)(e)), two more:
  - an operation that counted itself before the release's token, and moved its frame
    after it, escaped the check: the token already held its count. A named-cache return
    could count, stall, and give its frame back after the release had stamped;
  - a take that counted itself and then found no frame (Busy or Exhausted) moved no
    frame, yet left the release incomplete, so op 6 answered EAGAIN and churn failed.
So an operation is visible through a begin/end sequence: in flight from before its frame
can move until after it has, and counted as moved only when a frame moved.

This test compiles kmem.rs's production `take_page`, `give_page`, the page-operation
counters and helpers, `release_slab_stamp_begin` and `slab_pages_settled` against a
stand-in frame allocator. At the instant a frame moves, the stand-in runs a release's
tail: it reads the free count and asks `slab_pages_settled` of a release. The release
begins before the page operation, or just before the frame moves, inside it. A free count
that has seen the move must come with a release that is not complete, at that instant and
after the operation returns; a take that finds no frame must leave a release complete.

The review of f6fb77e57 (#3454), Major 8: a take that begins after the release's free
count, is still in flight at its check, and then finds no frame moved none, yet the check
answered "moved" and spent one of the release's four tries; four such overlaps made op 6
answer EAGAIN. Red at f6fb77e57: a second thread's take is held in flight at the check
and let go once the release waits, and the release must then be complete. Its control: the
same take finding a frame leaves the release incomplete.

The same review's Minor (DEV-166(4)): `give_page` counted a moved frame whatever
`deallocate_slab_frame` answered, so a return the frame allocator refused (a double or
stale release) moved no frame yet left a release around it incomplete. Red at 68fe555a2:
a refused return must leave the release complete. Its control: a return taken back
leaves it incomplete.

The check is asked through `settled(begin, wait)`: the production check given `wait`, to
call while an operation is in flight (it answers whether to keep waiting), or, on a
kmem.rs without a waiting check, the instant check `slab_pages_still`.

Run with the repository's toolchain (rust-toolchain.toml): rustc --test.
"""
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
KMEM = (ROOT / "kernel/src/memory/kmem.rs").read_text()


def item(source, marker):
    """The item that starts at `marker`: through `;` when that comes before any `{` (a
    static or a unit struct), otherwise through its closing brace."""
    start = source.index(marker)
    semicolon, brace = source.index(";", start), source.find("{", start)
    if brace < 0 or semicolon < brace:
        return source[start:semicolon + 1]
    depth, pos = 1, brace + 1
    while depth:
        depth += (source[pos] == "{") - (source[pos] == "}")
        pos += 1
    return source[start:pos]


# The counters and helpers kmem.rs counts a page operation with, whichever it defines.
COUNTING = ["static SLAB_PAGE_OPS:", "static SLAB_PAGE_OPS_IN_FLIGHT:", "static SLAB_PAGES_MOVED:",
            "fn count_slab_page_op", "struct SlabPageOp", "impl SlabPageOp", "impl Drop for SlabPageOp",
            "fn begin_slab_page_op"]

impl_start = KMEM.index("impl Backing for KernelPages")
pages_impl = KMEM[impl_start:]
production = "\n\n".join([
    item(KMEM, "static HEAP_FRAMES"),
    item(KMEM, "static HEAP_PEAK_FRAMES"),
    item(KMEM, "pub(super) fn note_heap_frames"),
    item(KMEM, "fn frame_of"),
    item(KMEM, "pub(super) fn release_slab_stamp_begin"),
    *[item(KMEM, marker) for marker in ["pub(super) fn slab_pages_still", "pub(super) fn slab_pages_settled"]
      if marker in KMEM],
    *[item(KMEM, marker) for marker in COUNTING if marker in KMEM],
    # The trait's methods, as inherent ones the test can call.
    "impl KernelPages {\n    pub " + item(pages_impl, "fn take_page") + "\n\n    pub " + item(pages_impl, "fn give_page") + "\n}",
]).replace("pub(super) ", "pub ")

if "fn slab_pages_settled" in KMEM:
    SETTLED = "memory::kmem::slab_pages_settled(begin, wait)"
else:
    SETTLED = "memory::kmem::slab_pages_still(begin)"

harness = r'''
#![allow(dead_code)]
use std::cell::{Cell, RefCell};
use std::sync::mpsc::{channel, Receiver, Sender};

#[derive(Clone, Copy, PartialEq)]
enum Begin {
    /// No release runs.
    Never,
    /// A release took its token before the page operation (`BEGUN`).
    Before,
    /// A release takes its token inside the page operation, just before the frame moves.
    InFlight,
}

#[derive(Clone, Copy, PartialEq)]
enum Take { Frame, Busy, Exhausted }

thread_local! {
    /// Free frames, as the frame allocator's free count reads them.
    static FREE: Cell<i64> = const { Cell::new(1000) };
    static BEGIN: Cell<Begin> = const { Cell::new(Begin::Never) };
    /// The release's token.
    static BEGUN: Cell<Option<u64>> = const { Cell::new(None) };
    /// What the stand-in's next take finds.
    static TAKE: Cell<Take> = const { Cell::new(Take::Frame) };
    /// At each frame move: the free count the release's read saw, and whether its check
    /// found no slab page moved.
    static SEEN: Cell<Option<(i64, bool)>> = const { Cell::new(None) };
    /// The refusal the stand-in's next return answers, if any.
    static REFUSE: Cell<Option<memory::frame_allocator::ReturnOutcome>> = const { Cell::new(None) };
    /// A take held in flight: it says so on the first channel, then waits on the second.
    static HOLD: RefCell<Option<(Sender<()>, Receiver<()>)>> = const { RefCell::new(None) };
}

/// The release's check of `begin`, calling `wait` while an operation is in flight.
fn settled(begin: u64, wait: &mut dyn FnMut() -> bool) -> bool {
    let _ = &wait;
    @@SETTLED@@
}

/// The release's check now, waiting for nothing.
fn still(begin: u64) -> bool {
    settled(begin, &mut || false)
}

/// Inside a page operation, before its frame moves: a release that begins now takes its
/// token.
fn release_begins_in_flight() {
    if BEGIN.with(Cell::get) == Begin::InFlight {
        BEGUN.with(|begun| begun.set(Some(memory::kmem::release_slab_stamp_begin())));
    }
}

/// A release's read of the free count and its check, at the instant the frame moved.
fn release_tail() {
    if let Some(begin) = BEGUN.with(Cell::get) {
        let free = FREE.with(Cell::get);
        SEEN.with(|seen| seen.set(Some((free, still(begin)))));
    }
}

#[derive(Clone, Copy)]
pub struct PhysAddr(u64);
impl PhysAddr {
    pub fn new(at: u64) -> Self { PhysAddr(at) }
    pub fn as_u64(self) -> u64 { self.0 }
}
#[derive(Clone, Copy)]
pub struct PhysFrame(u64);
impl PhysFrame {
    pub fn containing_address(at: PhysAddr) -> Self { PhysFrame(at.0 & !0xfff) }
    pub fn start_address(self) -> PhysAddr { PhysAddr(self.0) }
}

mod memory {
    pub fn direct_map_offset() -> Option<u64> { Some(0x4000_0000) }

    pub mod frame_allocator {
        use super::super::{release_begins_in_flight, release_tail, PhysFrame, Take, FREE, TAKE};
        pub enum SlabFrameMiss { Busy, Exhausted }
        /// Takes a frame, if the scenario has one: the free count falls, then the
        /// release's tail runs.
        pub fn allocate_slab_frame(_wait: bool) -> Result<PhysFrame, SlabFrameMiss> {
            release_begins_in_flight();
            if let Some((in_flight, go)) = super::super::HOLD.with(|hold| hold.borrow_mut().take()) {
                in_flight.send(()).expect("the test waits for the take");
                go.recv().expect("the test lets the take go");
            }
            match TAKE.with(|take| take.get()) {
                Take::Busy => return Err(SlabFrameMiss::Busy),
                Take::Exhausted => return Err(SlabFrameMiss::Exhausted),
                Take::Frame => {}
            }
            FREE.with(|free| free.set(free.get() - 1));
            release_tail();
            Ok(PhysFrame(0x8000))
        }
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub enum ReturnOutcome { Returned, RefusedDoubleRelease, RefusedStale }
        /// Returns a frame: the free count rises, then the release's tail runs. A return
        /// the scenario refuses (`REFUSE`) moves no frame, as frame_allocator.rs's
        /// generation check refuses a stale or double release.
        pub fn deallocate_slab_frame(_frame: PhysFrame) -> ReturnOutcome {
            release_begins_in_flight();
            if let Some(refusal) = super::super::REFUSE.with(|refuse| refuse.get()) {
                return refusal;
            }
            FREE.with(|free| free.set(free.get() + 1));
            release_tail();
            ReturnOutcome::Returned
        }
    }

    pub mod kmem {
        use core::ptr::NonNull;
        use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
        use super::super::{PhysAddr, PhysFrame};

        #[derive(Debug)]
        pub enum Short { Busy, NoPage }
        pub struct KernelPages;

@@PRODUCTION@@
    }
}

use memory::kmem::KernelPages;

/// Set up a release that begins `begin`, before or inside the next page operation.
fn release(begin: Begin) {
    BEGIN.with(|b| b.set(begin));
    BEGUN.with(|begun| begun.set((begin == Begin::Before).then(memory::kmem::release_slab_stamp_begin)));
    SEEN.with(|seen| seen.set(None));
}

/// The release's check now, after the page operation returned.
fn still_after() -> bool {
    still(BEGUN.with(Cell::get).expect("a release began"))
}

fn no_release() {
    BEGIN.with(|b| b.set(Begin::Never));
    BEGUN.with(|begun| begun.set(None));
}

#[test]
fn a_page_given_back_is_counted_before_the_free_count_sees_it() {
    no_release();
    let page = KernelPages.take_page(true).expect("a page");
    release(Begin::Before);
    let before = FREE.with(Cell::get);
    KernelPages.give_page(page);
    let (free, still) = SEEN.with(Cell::get).expect("the frame moved");
    assert_eq!(free, before + 1, "the release's read saw the frame given back");
    assert!(!still, "a release read the free count with the page given back, and found no slab page moved");
    assert!(!still_after(), "after the page was given back, a release begun before it found no slab page moved");
}

#[test]
fn a_page_taken_is_counted_before_the_free_count_sees_it() {
    release(Begin::Before);
    let before = FREE.with(Cell::get);
    let page = KernelPages.take_page(true).expect("a page");
    let (free, still) = SEEN.with(Cell::get).expect("the frame moved");
    assert_eq!(free, before - 1, "the release's read saw the frame taken");
    assert!(!still, "a release read the free count with the page taken, and found no slab page moved");
    assert!(!still_after(), "after the page was taken, a release begun before it found no slab page moved");
    no_release();
    KernelPages.give_page(page);
}

/// Major 8: an operation already counted when the release took its token, whose frame
/// moves after it. The release must not be complete, whether its check runs while the
/// operation is in flight or after it returned.
#[test]
fn a_page_given_back_by_an_operation_in_flight_at_the_release_is_seen() {
    no_release();
    let page = KernelPages.take_page(true).expect("a page");
    release(Begin::InFlight);
    KernelPages.give_page(page);
    let (_, still) = SEEN.with(Cell::get).expect("the frame moved");
    assert!(!still, "a page given back by an operation in flight at the release's token was missed");
    assert!(!still_after(), "after it returned, a page given back by an operation in flight at the release's token was missed");
}

#[test]
fn a_page_taken_by_an_operation_in_flight_at_the_release_is_seen() {
    release(Begin::InFlight);
    let page = KernelPages.take_page(true).expect("a page");
    let (_, still) = SEEN.with(Cell::get).expect("the frame moved");
    assert!(!still, "a page taken by an operation in flight at the release's token was missed");
    assert!(!still_after(), "after it returned, a page taken by an operation in flight at the release's token was missed");
    no_release();
    KernelPages.give_page(page);
}

/// Major 8: a take that finds no frame moves none, so a release around it stays complete.
#[test]
fn a_take_that_finds_no_frame_leaves_the_release_complete() {
    for (miss, begin) in [(Take::Busy, Begin::Before), (Take::Exhausted, Begin::Before),
                          (Take::Busy, Begin::InFlight), (Take::Exhausted, Begin::InFlight)] {
        release(begin);
        TAKE.with(|take| take.set(miss));
        let before = FREE.with(Cell::get);
        assert!(KernelPages.take_page(false).is_err(), "the stand-in had no frame");
        TAKE.with(|take| take.set(Take::Frame));
        assert_eq!(FREE.with(Cell::get), before, "no frame moved");
        assert!(still_after(), "a take that found no frame left the release incomplete");
    }
    no_release();
}

/// The review of f6fb77e57 (#3454), its Minor: a return the frame allocator refuses
/// moves no frame, so a release around it stays complete; one it takes back does not.
#[test]
fn a_refused_return_leaves_the_release_complete() {
    use memory::frame_allocator::ReturnOutcome;
    for (refusal, begin) in [(ReturnOutcome::RefusedDoubleRelease, Begin::Before), (ReturnOutcome::RefusedStale, Begin::Before),
                             (ReturnOutcome::RefusedDoubleRelease, Begin::InFlight), (ReturnOutcome::RefusedStale, Begin::InFlight)] {
        no_release();
        let page = KernelPages.take_page(true).expect("a page");
        release(begin);
        REFUSE.with(|refuse| refuse.set(Some(refusal)));
        let before = FREE.with(Cell::get);
        KernelPages.give_page(page);
        REFUSE.with(|refuse| refuse.set(None));
        assert_eq!(FREE.with(Cell::get), before, "no frame moved");
        assert!(still_after(), "a return refused as {refusal:?} left the release incomplete");
    }
    no_release();
    let page = KernelPages.take_page(true).expect("a page");
    release(Begin::Before);
    KernelPages.give_page(page);
    assert!(!still_after(), "a return the frame allocator took back left the release complete");
    no_release();
}

/// A release's check of a token taken before a second thread's take, made while that take
/// is in flight; the take finds `found` once the release begins to wait. Whether the release
/// was complete.
fn checked_while_a_take_is_in_flight(found: Take) -> bool {
    no_release();
    let begin = memory::kmem::release_slab_stamp_begin();
    let (in_flight_tx, in_flight) = channel();
    let (go, go_rx) = channel::<()>();
    let mut take = Some(std::thread::spawn(move || {
        TAKE.with(|take| take.set(found));
        HOLD.with(|hold| *hold.borrow_mut() = Some((in_flight_tx, go_rx)));
        if let Ok(page) = KernelPages.take_page(false) {
            KernelPages.give_page(page);
        }
    }));
    in_flight.recv().expect("the take is in flight");
    let complete = settled(begin, &mut || {
        if let Some(take) = take.take() {
            go.send(()).expect("the take waits");
            take.join().expect("the take ended");
        }
        true
    });
    if let Some(take) = take.take() {
        go.send(()).expect("the take waits");
        take.join().expect("the take ended");
    }
    complete
}

/// The review of f6fb77e57, Major 8: a take in flight at the release's check that then
/// finds no frame moved none, so the release is complete.
#[test]
fn a_take_in_flight_at_the_check_that_finds_no_frame_leaves_the_release_complete() {
    for miss in [Take::Busy, Take::Exhausted] {
        assert!(checked_while_a_take_is_in_flight(miss), "a take in flight at the check that found no frame left the release incomplete");
    }
}

/// Its control: the same take finding a frame moves one, so the release is not complete.
#[test]
fn a_take_in_flight_at_the_check_that_finds_a_frame_leaves_the_release_incomplete() {
    assert!(!checked_while_a_take_is_in_flight(Take::Frame), "a page taken by an operation in flight at the check was missed");
}
'''

with tempfile.TemporaryDirectory(prefix="breenix-slab-page-ops-") as tmp:
    test = Path(tmp) / "slab_page_ops.rs"
    test.write_text(harness.replace("@@PRODUCTION@@", production).replace("@@SETTLED@@", SETTLED))
    binary = Path(tmp) / "slab_page_ops"
    subprocess.run(["rustc", "--edition=2021", "--test", "-Dwarnings", str(test), "-o", str(binary)], cwd=ROOT, check=True)
    sys.exit(subprocess.run([str(binary), "--test-threads=1", *sys.argv[1:]]).returncode)
