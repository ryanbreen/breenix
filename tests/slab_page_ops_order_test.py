#!/usr/bin/env python3
"""The review of e0ba6976a: a slab page's move is counted before the free count can see it.

A reading release (`release_kept_spans`, kernel/src/memory/large.rs) stamps each slab size
class's slabs and live objects (`kmem::stamp_slab_classes`), reads the free count, and is
complete only if no slab page moved between its stamp and that read: it loads
`SLAB_PAGE_OPS` before the stamp (`release_slab_stamp_begin`) and compares it after the
read (`slab_pages_still`). The slab layer's page layer, `KernelPages` in
kernel/src/memory/kmem.rs, counts each page it takes or gives back.

The review's Major: `give_page` returned the frame and only then counted it. A release
whose free count read the returned frame, and whose check ran before the count, was
complete with a stamp that still held that slab: a page of slack credited against a
leak elsewhere. `take_page` had the same order.

This test compiles kmem.rs's production `take_page`, `give_page`, `SLAB_PAGE_OPS`,
`release_slab_stamp_begin` and `slab_pages_still` against a stand-in frame allocator.
At the instant a frame moves, the stand-in runs a release's tail: it reads the free
count and asks `slab_pages_still` of a release that began before the page operation. A
free count that has seen the move must come with a release that is not complete.

Run with the repository's toolchain (rust-toolchain.toml): rustc --test.
"""
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
KMEM = (ROOT / "kernel/src/memory/kmem.rs").read_text()


def item(source, marker):
    """The item that starts at `marker`: through `;` for a static, otherwise through its
    closing brace."""
    start = source.index(marker)
    if marker.startswith("static ") or marker.startswith("pub(super) static "):
        return source[start:source.index(";", start) + 1]
    brace = source.index("{", start)
    depth, pos = 1, brace + 1
    while depth:
        depth += (source[pos] == "{") - (source[pos] == "}")
        pos += 1
    return source[start:pos]


impl_start = KMEM.index("impl Backing for KernelPages")
pages_impl = KMEM[impl_start:]
production = "\n\n".join([
    item(KMEM, "static SLAB_PAGE_OPS"),
    item(KMEM, "static HEAP_FRAMES"),
    item(KMEM, "static HEAP_PEAK_FRAMES"),
    item(KMEM, "pub(super) fn note_heap_frames"),
    item(KMEM, "fn frame_of"),
    item(KMEM, "pub(super) fn release_slab_stamp_begin"),
    item(KMEM, "pub(super) fn slab_pages_still"),
    # Whatever helper kmem.rs counts a page operation with.
    *[item(KMEM, marker) for marker in ["fn count_slab_page_op"] if marker in KMEM],
    # The trait's methods, as inherent ones the test can call.
    "impl KernelPages {\n    pub " + item(pages_impl, "fn take_page") + "\n\n    pub " + item(pages_impl, "fn give_page") + "\n}",
]).replace("pub(super) ", "pub ")

harness = r'''
#![allow(dead_code)]
use std::cell::Cell;

thread_local! {
    /// Free frames, as the frame allocator's free count reads them.
    static FREE: Cell<i64> = const { Cell::new(1000) };
    /// A reading release that began (`release_slab_stamp_begin`) before the page operation.
    static BEGUN: Cell<Option<u64>> = const { Cell::new(None) };
    /// At each frame move: the free count the release's read saw, and whether its check
    /// found no slab page moved.
    static SEEN: Cell<Option<(i64, bool)>> = const { Cell::new(None) };
}

/// A release's read of the free count and its check, at the instant the frame moved.
fn release_tail() {
    if let Some(begin) = BEGUN.with(Cell::get) {
        let free = FREE.with(Cell::get);
        SEEN.with(|seen| seen.set(Some((free, memory::kmem::slab_pages_still(begin)))));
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
        use super::super::{release_tail, PhysFrame, FREE};
        pub enum SlabFrameMiss { Busy, Exhausted }
        /// Takes a frame: the free count falls, then the release's tail runs.
        pub fn allocate_slab_frame(_wait: bool) -> Result<PhysFrame, SlabFrameMiss> {
            FREE.with(|free| free.set(free.get() - 1));
            release_tail();
            Ok(PhysFrame(0x8000))
        }
        /// Returns a frame: the free count rises, then the release's tail runs.
        pub fn deallocate_slab_frame(_frame: PhysFrame) {
            FREE.with(|free| free.set(free.get() + 1));
            release_tail();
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

#[test]
fn a_page_given_back_is_counted_before_the_free_count_sees_it() {
    let page = KernelPages.take_page(true).expect("a page");
    BEGUN.with(|begun| begun.set(Some(memory::kmem::release_slab_stamp_begin())));
    SEEN.with(|seen| seen.set(None));
    let before = FREE.with(Cell::get);
    KernelPages.give_page(page);
    let (free, still) = SEEN.with(Cell::get).expect("the frame moved");
    assert_eq!(free, before + 1, "the release's read saw the frame given back");
    assert!(!still, "a release read the free count with the page given back, and found no slab page moved");
}

#[test]
fn a_page_taken_is_counted_before_the_free_count_sees_it() {
    BEGUN.with(|begun| begun.set(Some(memory::kmem::release_slab_stamp_begin())));
    SEEN.with(|seen| seen.set(None));
    let before = FREE.with(Cell::get);
    let page = KernelPages.take_page(true).expect("a page");
    let (free, still) = SEEN.with(Cell::get).expect("the frame moved");
    assert_eq!(free, before - 1, "the release's read saw the frame taken");
    assert!(!still, "a release read the free count with the page taken, and found no slab page moved");
    BEGUN.with(|begun| begun.set(None));
    KernelPages.give_page(page);
}
'''

with tempfile.TemporaryDirectory(prefix="breenix-slab-page-ops-") as tmp:
    test = Path(tmp) / "slab_page_ops.rs"
    test.write_text(harness.replace("@@PRODUCTION@@", production))
    binary = Path(tmp) / "slab_page_ops"
    subprocess.run(["rustc", "--edition=2021", "--test", "-Dwarnings", str(test), "-o", str(binary)], cwd=ROOT, check=True)
    sys.exit(subprocess.run([str(binary), "--test-threads=1", *sys.argv[1:]]).returncode)
