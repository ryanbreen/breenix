#!/usr/bin/env python3
"""smbfsd's I/O buffers are resident from its first read, whatever it serves.

gui-apps' large SMB saves and reads write up to 17 pages of each of the daemon's two
64 KiB I/O buffers (`MAX_MESSAGE` each, zero-filled mappings whose pages are
resident once written), and the pages stayed resident while the daemon waited
for its next request: the read-write mount's smbfsd held 15 user pages before
the suite and 48 after, and the read-only mount's, which served only small
reads, 15 and 16 (DEV-141(3)). Growth in a daemon that lives through both
readings is the suite's memory.

Giving the pages back before each wait (the first answer) depended on where the
daemon was in a request when each reading was taken, which the sampler cannot
see: an in-flight request at the before reading and an idle daemon at the after
reading would offset a leak (the review of #3426). So the loop writes every page
of both buffers before its first read, and the buffers' resident pages are the
same at every reading.

The production request loop runs here against a fixture device, under an
allocator that maps each block of 32 KiB or more on its own, as Breenix's libc
does, so no page of it is resident until written. The device reads the pages'
residency from the host kernel (`mincore`) at each of the daemon's blocking
reads; no guest is involved.
"""
from pathlib import Path
import os
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
HARNESS = r'''
use std::alloc::{GlobalAlloc, Layout, System};
use std::io::{self, Read, Write};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use ufs_abi::{Op, Reply, Request, MAX_MESSAGE};
#[path = "@ROOT@/userspace/programs/src/smbfsd/request_loop.rs"]
mod request_loop;

/// A write request near `MAX_WRITE`, and a read reply of the same size.
const LARGE: usize = 60_000;
/// Blocks this size or larger are their own anonymous mapping.
const MAPPED: usize = 32 << 10;
const SLOTS: usize = 16;

extern "C" {
    fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut u8;
    fn munmap(addr: *mut u8, len: usize) -> i32;
    fn mincore(addr: *mut u8, len: usize, vec: *mut u8) -> i32;
    fn getpagesize() -> i32;
}
const PROT_READ_WRITE: i32 = 1 | 2;
const MAP_PRIVATE: i32 = 2;
#[cfg(target_os = "macos")]
const MAP_ANON: i32 = 0x1000;
#[cfg(target_os = "linux")]
const MAP_ANON: i32 = 0x20;

/// The mapped blocks alive now: their addresses and lengths.
static LIVE: [AtomicUsize; SLOTS] = [const { AtomicUsize::new(0) }; SLOTS];
static LENS: [AtomicUsize; SLOTS] = [const { AtomicUsize::new(0) }; SLOTS];

struct Lazy;

fn mapped(layout: Layout) -> bool {
    layout.size() >= MAPPED && layout.align() <= 4096
}

unsafe impl GlobalAlloc for Lazy {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if !mapped(layout) {
            return unsafe { System.alloc(layout) };
        }
        let ptr = unsafe { mmap(null_mut(), layout.size(), PROT_READ_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0) };
        if ptr as isize == -1 {
            return null_mut();
        }
        let slot = LIVE.iter().position(|slot| slot.compare_exchange(0, ptr as usize, SeqCst, SeqCst).is_ok());
        LENS[slot.expect("more mapped blocks than the fixture tracks")].store(layout.size(), SeqCst);
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // A fresh anonymous mapping reads as zeros.
        if mapped(layout) { unsafe { self.alloc(layout) } } else { unsafe { System.alloc_zeroed(layout) } }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if !mapped(layout) {
            return unsafe { System.dealloc(ptr, layout) };
        }
        let slot = LIVE.iter().position(|slot| slot.load(SeqCst) == ptr as usize).expect("an untracked mapped block");
        LIVE[slot].store(0, SeqCst);
        assert_eq!(unsafe { munmap(ptr, layout.size()) }, 0);
    }
}

#[global_allocator]
static ALLOCATOR: Lazy = Lazy;

/// How many of the host pages under `start..start + len` are resident, of how many.
fn residency(start: usize, len: usize) -> (usize, usize) {
    let page = unsafe { getpagesize() } as usize;
    let base = start & !(page - 1);
    let pages = (start + len - base).div_ceil(page);
    let mut vec = vec![0u8; pages];
    assert_eq!(unsafe { mincore(base as *mut u8, start + len - base, vec.as_mut_ptr()) }, 0);
    (vec.iter().filter(|&&state| state & 1 != 0).count(), pages)
}

/// At a blocking read the daemon holds only its two I/O buffers as mapped
/// blocks, and every page of both is resident.
fn check_buffers(when: &str) {
    let live: Vec<(usize, usize)> = LIVE
        .iter()
        .zip(&LENS)
        .filter(|(ptr, _)| ptr.load(SeqCst) != 0)
        .map(|(ptr, len)| (ptr.load(SeqCst), len.load(SeqCst)))
        .collect();
    assert_eq!(live.len(), 2, "{when}: the daemon holds {live:?}, not its two I/O buffers");
    for (start, len) in live {
        assert_eq!(len, MAX_MESSAGE, "{when}: a mapped block other than an I/O buffer");
        let (resident, pages) = residency(start, len);
        assert_eq!(
            resident, pages,
            "{when}: {resident} of an I/O buffer's {pages} pages are resident, so the daemon's resident set depends on what it last served"
        );
    }
}

/// One large write request, then the end of the device.
#[derive(Default)]
struct Device {
    reads: usize,
    replied: bool,
}

impl Read for Device {
    fn read(&mut self, input: &mut [u8]) -> io::Result<usize> {
        self.reads += 1;
        if self.reads > 1 {
            assert!(self.replied);
            check_buffers("at the wait after a large request and reply");
            return Ok(0);
        }
        check_buffers("at the first wait");
        let payload = vec![7; LARGE];
        Ok(Request { id: 3, op: Op::Write, node: 2, payload: &payload }.encode(input).unwrap())
    }
}

impl Write for Device {
    fn write(&mut self, output: &[u8]) -> io::Result<usize> {
        let reply = Reply::decode(output).unwrap();
        assert_eq!((reply.id, reply.payload.len()), (3, LARGE));
        self.replied = true;
        Ok(output.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn the_io_buffers_are_resident_at_every_wait() {
    let mut device = Device::default();
    request_loop::serve_requests(
        &mut device,
        |request, _| (Ok(vec![9; request.payload.len()]), 0),
        || {},
        |_: *mut u8, _: usize| {},
    )
    .unwrap();
    assert_eq!(device.reads, 2, "the daemon never waited for a second request");
}
'''


class IdleIoPages(unittest.TestCase):
    def test_the_io_buffers_are_resident_at_every_wait(self):
        with tempfile.TemporaryDirectory(prefix="breenix-smbfsd-idle-") as temporary:
            path = Path(temporary)
            test = path / "check.rs"
            test.write_text(HARNESS.replace("@ROOT@", str(ROOT)))
            rustc = [os.environ.get("RUSTC", "rustc"), "--edition=2021", "-Dwarnings"]
            library = path / "libufs_abi.rlib"
            subprocess.run(rustc + ["--crate-type", "rlib", "--crate-name", "ufs_abi",
                                    str(ROOT / "libs/ufs-abi/src/lib.rs"), "-o", str(library)], check=True)
            subprocess.run(rustc + ["--test", str(test), "--extern", f"ufs_abi={library}",
                                    "-o", str(path / "check")], check=True)
            subprocess.run([str(path / "check")], check=True)


if __name__ == "__main__":
    unittest.main()
