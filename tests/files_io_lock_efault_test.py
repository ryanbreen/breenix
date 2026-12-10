#!/usr/bin/env python3
"""files-io fcntl/lock-efault reads its struct flock from an address that is still unmapped.

The ARM64 regression run of 2026-12-10 (main d977ae6ba) failed the case with "F_SETLK with
an unmapped struct flock: expected EFAULT (14), got EINVAL", after F_GETLK on the same
address had answered EFAULT. The kernel's F_GETLK and F_SETLK share one path up to the
copy of the struct (kernel/src/syscall/handlers.rs fcntl_record_lock), and past the copy
EINVAL comes only from the struct's contents. So the second call read a mapped page.

The case unmapped its page and then, between the two calls, ran `expect_errno`, which
allocates. libc's malloc takes size-class arenas from mmap (libs/libbreenix-libc
src/stdlib/malloc.rs `map`), and mmap places a mapping at the top of the highest free gap
that fits (kernel/src/syscall/memory_common.rs `MmapGaps::highest_fit`). The page the case
had just unmapped was the top of that gap, so the next mapping of any length ends on it,
and the allocator's data sits where F_SETLK reads its struct. POSIX lets munmap's addresses
be reused; the case's premise, not the kernel, failed.

This test compiles the production case (`fcntl_lock_efault` and `expect_errno` from
userspace/programs/src/suite_files_io.rs) against a stand-in kernel with that placement:
munmap frees the page for reuse, and the first allocation after it maps an arena over it,
filled with nonzero bytes (an l_type no lock has). F_GETLK and F_SETLK answer EFAULT for an
unmapped page and read the struct from a mapped one, as the kernel does.
  - the clean kernel: PASS (red on the case at d977ae6ba, whose F_SETLK read the arena);
  - a kernel whose F_SETLK answers EINVAL for an unmapped page: FAIL, so the case still
    measures the errno.

usage: tests/files_io_lock_efault_test.py [SUITE_FILES_IO_RS]   (default: this tree's)
Run with the repository's toolchain (rust-toolchain.toml): rustc --test.
"""
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]


def block(source, marker):
    """The item that starts at `marker`, through its closing brace."""
    start = source.index(marker)
    brace = source.index("{", start)
    depth, pos = 1, brace + 1
    while depth:
        depth += (source[pos] == "{") - (source[pos] == "}")
        pos += 1
    return source[start:pos]


args = sys.argv[1:]
source_path = Path(args.pop(0)) if args and not args[0].startswith("-") else \
    ROOT / "userspace/programs/src/suite_files_io.rs"
source = source_path.read_text()
case = "\n\n".join(block(source, marker) for marker in ("fn fcntl_lock_efault(", "fn expect_errno<"))

harness = r'''
#![allow(dead_code, unused_imports, unused_variables)]
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

const PAGE: u64 = 4096;
/// The stand-in's pages, top-down from here: (address, readable, writable, nonzero bytes).
const TOP: u64 = 0x7000_0010_0000;
const SLOTS: usize = 16;

thread_local! {
    static PAGES: Cell<[(u64, bool, bool, bool); SLOTS]> = const { Cell::new([(0, false, false, false); SLOTS]) };
    /// The lowest address handed out so far; the next fresh mapping ends here.
    static LOW: Cell<u64> = const { Cell::new(TOP) };
    /// The page munmap last freed, the top of the highest free gap.
    static HOLE: Cell<u64> = const { Cell::new(0) };
    /// Whether the next allocation maps an arena (set by munmap, as the case's first
    /// allocation after it takes a new arena).
    static ARMED: Cell<bool> = const { Cell::new(false) };
    /// A defective kernel: F_SETLK answers EINVAL for an unmapped page.
    static SETLK_EINVAL: Cell<bool> = const { Cell::new(false) };
}

fn page_at(addr: u64) -> Option<(u64, bool, bool, bool)> {
    PAGES.with(|p| p.get().into_iter().find(|&(a, ..)| a != 0 && a == addr & !(PAGE - 1)))
}
fn set_page(entry: (u64, bool, bool, bool)) {
    PAGES.with(|p| {
        let mut pages = p.get();
        let slot = pages.iter().position(|&(a, ..)| a == entry.0).or_else(|| pages.iter().position(|&(a, ..)| a == 0));
        pages[slot.expect("stand-in page slots")] = entry;
        p.set(pages);
    });
}
fn drop_page(addr: u64) {
    PAGES.with(|p| {
        let mut pages = p.get();
        for page in pages.iter_mut().filter(|page| page.0 == addr) {
            *page = (0, false, false, false);
        }
        p.set(pages);
    });
}

/// Place `pages` pages top-down: over the freed hole when there is one (the highest gap's
/// top), else below everything mapped.
fn place(pages: u64) -> u64 {
    let hole = HOLE.with(|h| h.replace(0));
    if hole != 0 {
        return hole + PAGE - pages * PAGE;
    }
    let base = LOW.with(|l| l.get()) - pages * PAGE;
    LOW.with(|l| l.set(base));
    base
}

struct Arena;
unsafe impl GlobalAlloc for Arena {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        if ARMED.with(|a| a.replace(false)) {
            // libc's new size-class arena: 16 pages of allocator data.
            let base = place(16);
            for i in 0..16 {
                set_page((base + i * PAGE, true, true, true));
            }
        }
        System.alloc(l)
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) { System.dealloc(p, l) }
}
#[global_allocator]
static ALLOCATOR: Arena = Arena;

#[derive(Debug)]
pub enum CaseError { Fail(String) }
type CaseResult = Result<(), CaseError>;
impl From<String> for CaseError { fn from(s: String) -> Self { CaseError::Fail(s) } }
impl From<Error> for CaseError { fn from(e: Error) -> Self { CaseError::Fail(e.to_string()) } }
fn fail(msg: String) -> CaseResult { Err(CaseError::Fail(msg)) }
fn check(condition: bool, msg: &str) -> CaseResult { if condition { Ok(()) } else { fail(msg.to_string()) } }

#[derive(Debug)]
pub struct Error(i64);
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "errno {}", self.0) }
}

const F_GETLK: i32 = 5;
const F_SETLK: i32 = 6;
const EFAULT: i64 = 14;
const EINVAL: i64 = 22;

struct Fixture;
impl Fixture {
    fn new(_bytes: &[u8]) -> Result<Self, String> { Ok(Fixture) }
    fn fd(&self) -> i32 { 3 }
}

mod libbreenix {
    pub struct Errno(i64);
    impl Errno { pub fn from_raw(n: i64) -> Self { Errno(n) } }
    impl std::fmt::Debug for Errno {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self.0 { 14 => write!(f, "EFAULT"), 22 => write!(f, "EINVAL"), n => write!(f, "Errno({n})") }
        }
    }
    pub mod memory {
        use super::super::*;
        pub const PROT_READ: i32 = 1;
        pub const PROT_WRITE: i32 = 2;
        pub const MAP_PRIVATE: i32 = 2;
        pub const MAP_ANONYMOUS: i32 = 0x20;
        /// A fresh anonymous page, zeroed, placed top-down.
        pub fn mmap(_at: *mut u8, len: usize, prot: i32, _flags: i32, _fd: i32, _off: i64) -> Result<*mut u8, Error> {
            assert_eq!(len, 4096);
            let base = place(1);
            set_page((base, prot & PROT_READ != 0, prot & PROT_WRITE != 0, false));
            Ok(base as *mut u8)
        }
        /// The page is freed for reuse: it is the highest gap's top, and the case's next
        /// allocation takes an arena.
        pub fn munmap(at: *mut u8, len: usize) -> Result<(), Error> {
            assert_eq!(len, 4096);
            drop_page(at as u64);
            HOLE.with(|h| h.set(at as u64));
            ARMED.with(|a| a.set(true));
            Ok(())
        }
    }
}
use libbreenix::memory;

mod io {
    use super::*;
    /// fcntl_record_lock: copy the struct (EFAULT unless readable), check its type (a
    /// nonzero page is no lock type: EINVAL), then F_GETLK writes its answer back (EFAULT
    /// unless writable).
    pub fn fcntl(_fd: i32, cmd: i32, arg: i64) -> Result<i64, Error> {
        match page_at(arg as u64) {
            None | Some((_, false, _, _)) => {
                if cmd == F_SETLK && SETLK_EINVAL.with(|s| s.get()) { Err(Error(EINVAL)) } else { Err(Error(EFAULT)) }
            }
            Some((_, true, _, true)) => Err(Error(EINVAL)),
            Some((_, true, writable, false)) => if cmd == F_GETLK && !writable { Err(Error(EFAULT)) } else { Ok(0) },
        }
    }
}

@@CASE@@

fn run(setlk_einval: bool) -> CaseResult {
    PAGES.with(|p| p.set([(0, false, false, false); SLOTS]));
    LOW.with(|l| l.set(TOP));
    HOLE.with(|h| h.set(0));
    ARMED.with(|a| a.set(false));
    SETLK_EINVAL.with(|s| s.set(setlk_einval));
    fcntl_lock_efault()
}

#[test]
fn both_calls_read_an_unmapped_page() {
    if let Err(e) = run(false) {
        panic!("the case failed against a kernel that answers EFAULT for an unmapped struct flock: {e:?}");
    }
}

#[test]
fn a_kernel_whose_setlk_answers_einval_fails() {
    let Err(CaseError::Fail(msg)) = run(true) else {
        panic!("the case passed a kernel whose F_SETLK answers EINVAL for an unmapped struct flock")
    };
    assert!(msg.contains("F_SETLK with an unmapped struct flock"), "the failure names another call: {msg}");
}
'''

with tempfile.TemporaryDirectory(prefix="breenix-lock-efault-") as tmp:
    test = Path(tmp) / "lock_efault.rs"
    test.write_text(harness.replace("@@CASE@@", case))
    binary = Path(tmp) / "lock_efault"
    subprocess.run(["rustc", "--edition=2021", "--test", str(test), "-o", str(binary)], cwd=ROOT, check=True)
    sys.exit(subprocess.run([str(binary), "--test-threads=1", *args]).returncode)
