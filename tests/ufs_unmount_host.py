#!/usr/bin/env python3
"""Exercise the share server's request loop when its mount goes while it answers."""
from pathlib import Path
import os
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
harness = r'''
use std::io::{self, Read, Write};
use ufs_abi::{Op, Request, Reply};
#[path = "@ROOT@/userspace/programs/src/smbfsd/request_loop.rs"]
mod request_loop;
struct Dev { errno: i32, read: bool, wrote: bool }
impl Read for Dev {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        assert!(!self.read, "daemon must stop after the reply error");
        self.read = true;
        Ok(Request { id: 9, op: Op::Read, node: 2, payload: b"" }.encode(bytes).unwrap())
    }
}
impl Write for Dev {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let reply = Reply::decode(bytes).unwrap();
        assert!(!self.wrote);
        self.wrote = true;
        assert_eq!((reply.id, reply.errno, reply.payload), (9, 0, b"data".as_slice()));
        Err(io::Error::from_raw_os_error(self.errno))
    }
    fn flush(&mut self) -> io::Result<()> { unreachable!() }
}
#[test]
fn daemon_exits_cleanly_if_detach_races_a_reply() {
    for (errno, clean) in [(107, true), (5, false)] {
        let mut dev = Dev { errno, read: false, wrote: false };
        let result = request_loop::serve_requests(
            &mut dev,
            |request, _| {
                assert_eq!(request.id, 9);
                (Ok(b"data".to_vec()), 0)
            },
            || {},
        );
        assert_eq!(result.is_ok(), clean, "{result:?}");
        assert!(dev.read && dev.wrote);
        if !clean {
            assert!(result.unwrap_err().starts_with("write /dev/ufs:"));
        }
    }
}
'''.replace("@ROOT@", str(ROOT))
with tempfile.TemporaryDirectory(prefix="breenix-ufs-unmount-") as temporary:
    path = Path(temporary)
    test = path / "check.rs"
    test.write_text(harness)
    rustc = [os.environ.get("RUSTC", "rustc"), "--edition=2021", "-Dwarnings"]
    library = path / "libufs_abi.rlib"
    subprocess.run(rustc + ["--crate-type", "rlib", "--crate-name", "ufs_abi",
                    str(ROOT / "libs/ufs-abi/src/lib.rs"), "-o", str(library)], check=True)
    subprocess.run(rustc + ["--test", str(test), "--extern", f"ufs_abi={library}",
                    "-o", str(path / "check")], check=True)
    subprocess.run([str(path / "check")], check=True)
