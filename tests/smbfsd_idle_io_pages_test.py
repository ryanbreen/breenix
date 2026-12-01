#!/usr/bin/env python3
"""smbfsd gives back the I/O buffer pages a large request used before it waits.

gui-apps' large SMB saves and reads write up to 17 pages of each of the daemon's two
64 KiB I/O buffers (`MAX_MESSAGE` each, zero-filled mappings whose pages are
resident once written), and the pages stayed resident while the daemon waited
for its next request: the read-write mount's smbfsd held 15 user pages before
the suite and 48 after, and the read-only mount's, which served only small
reads, 15 and 16 (DEV-141(3)). Growth in a daemon that lives through both
readings is the suite's memory, so before each blocking read the loop gives
back the whole pages of each buffer that the last request and reply used.

The production request loop runs here against a fixture device; no guest is
involved.
"""
from pathlib import Path
import os
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
HARNESS = r'''
use std::cell::RefCell;
use std::io::{self, Read, Write};
use std::rc::Rc;
use ufs_abi::{Op, Reply, Request, MAX_MESSAGE};
#[path = "@ROOT@/userspace/programs/src/smbfsd/request_loop.rs"]
mod request_loop;

const PAGE: usize = 4096;
/// A write request near `MAX_WRITE`, and a read reply of the same size.
const LARGE: usize = 60_000;

/// Whole pages discarded since the reply: (start, length) ranges.
type Discards = Rc<RefCell<Vec<(usize, usize)>>>;

/// One large write request, then, at the daemon's next blocking read, a
/// check of the pages it gave back.
struct Device {
    discards: Discards,
    input: Option<(usize, usize)>,
    output: Option<(usize, usize)>,
    checked: bool,
}

impl Device {
    /// Each whole page of the buffer at `start` that the message's first
    /// `used` bytes reached must have been discarded.
    fn check(&self, (start, used): (usize, usize), what: &str) {
        let end = start + MAX_MESSAGE;
        let discards = self.discards.borrow();
        let mut page = start.next_multiple_of(PAGE);
        let mut pages = 0;
        while page + PAGE <= end && page < start + used {
            assert!(
                discards.iter().any(|&(from, len)| from <= page && page + PAGE <= from + len),
                "{what}: page {page:#x}, which the last message used, is still resident while the daemon waits"
            );
            page += PAGE;
            pages += 1;
        }
        assert!(pages >= 13, "{what}: the fixture message reached only {pages} whole pages");
    }
}

impl Read for Device {
    fn read(&mut self, input: &mut [u8]) -> io::Result<usize> {
        if let Some(request) = self.input {
            let reply = self.output.expect("the request had a reply");
            self.check(request, "request buffer");
            self.check(reply, "reply buffer");
            // Only whole pages inside the two buffers may be discarded: the
            // allocator may place other data beside them.
            for &(from, len) in self.discards.borrow().iter() {
                assert!(from % PAGE == 0 && len % PAGE == 0 && len != 0, "discard {from:#x}+{len:#x} is not whole pages");
                let inside = |(start, _): (usize, usize)| from >= start && from + len <= start + MAX_MESSAGE;
                assert!(inside(request) || inside(reply), "discard {from:#x}+{len:#x} leaves the I/O buffers");
            }
            self.checked = true;
            return Ok(0);
        }
        let payload = vec![7; LARGE];
        let n = Request { id: 3, op: Op::Write, node: 2, payload: &payload }.encode(input).unwrap();
        self.input = Some((input.as_ptr() as usize, n));
        Ok(n)
    }
}

impl Write for Device {
    fn write(&mut self, output: &[u8]) -> io::Result<usize> {
        let reply = Reply::decode(output).unwrap();
        assert_eq!((reply.id, reply.payload.len()), (3, LARGE));
        self.output = Some((output.as_ptr() as usize, output.len()));
        self.discards.borrow_mut().clear();
        Ok(output.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn idle_gives_back_the_io_pages_a_large_request_used() {
    let discards = Discards::default();
    let mut device = Device { discards: discards.clone(), input: None, output: None, checked: false };
    request_loop::serve_requests(
        &mut device,
        |request, _| (Ok(vec![9; request.payload.len()]), 0),
        || {},
        |ptr: *mut u8, len: usize| discards.borrow_mut().push((ptr as usize, len)),
    )
    .unwrap();
    assert!(device.checked, "the daemon never waited for a second request");
}
'''


class IdleIoPages(unittest.TestCase):
    def test_idle_gives_back_the_io_pages_a_large_request_used(self):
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
