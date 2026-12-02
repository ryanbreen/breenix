#!/usr/bin/env python3
"""Host checks for libc's BREENIX_MALLOC_STATS reporter (malloc_stats.rs).

The reporter is compiled against stubs of the environment, the auxiliary
vector, the counters and the raw system calls, which record what it does:
- a set-ID program (AT_SECURE set, or no AT_SECURE entry) neither counts nor
  opens the file the inherited variable names;
- exit writes to the file named at startup and reads no environment, so a
  peer's setenv or unsetenv cannot free memory it is reading;
- with the variable unset at startup, exit reads no environment and makes no
  system call.
"""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parent.parent
SOURCE = ROOT / "libs/libbreenix-libc/src/stdlib/malloc_stats.rs"

HARNESS = r"""
#![allow(dead_code)]

mod libbreenix {
    pub mod syscall {
        pub mod nr {
            pub const READ: u64 = 63;
            pub const WRITE: u64 = 64;
            pub const CLOSE: u64 = 57;
            pub const OPENAT: u64 = 56;
        }
    }
    pub mod raw {
        use super::syscall::nr;
        use std::sync::Mutex;

        #[derive(Debug, Clone, PartialEq)]
        pub enum Call {
            Open(Vec<u8>),
            Read,
            Write(Vec<u8>),
            Close,
        }
        pub static CALLS: Mutex<Vec<Call>> = Mutex::new(Vec::new());

        unsafe fn c_string(at: u64) -> Vec<u8> {
            std::ffi::CStr::from_ptr(at as *const std::ffi::c_char).to_bytes().to_vec()
        }

        pub unsafe fn syscall1(num: u64, _fd: u64) -> u64 {
            assert_eq!(num, nr::CLOSE);
            CALLS.lock().unwrap().push(Call::Close);
            0
        }
        pub unsafe fn syscall3(num: u64, _fd: u64, buffer: u64, len: u64) -> u64 {
            match num {
                nr::WRITE => {
                    let bytes = std::slice::from_raw_parts(buffer as *const u8, len as usize);
                    CALLS.lock().unwrap().push(Call::Write(bytes.to_vec()));
                    len
                }
                nr::READ => {
                    CALLS.lock().unwrap().push(Call::Read);
                    0
                }
                _ => panic!("unexpected system call {num}"),
            }
        }
        pub unsafe fn syscall4(num: u64, _dir: u64, path: u64, _flags: u64, _mode: u64) -> u64 {
            assert_eq!(num, nr::OPENAT);
            let path = c_string(path);
            let comm = path == b"/proc/self/comm";
            CALLS.lock().unwrap().push(Call::Open(path));
            if comm { (-2i64) as u64 } else { 3 }
        }
    }
}

mod env {
    use std::sync::atomic::{AtomicUsize, Ordering::*};
    use std::sync::Mutex;
    pub static VALUE: Mutex<Option<&'static [u8]>> = Mutex::new(None);
    pub static READS: AtomicUsize = AtomicUsize::new(0);
    pub(crate) fn getenv_bytes(name: &[u8]) -> Option<&'static [u8]> {
        READS.fetch_add(1, SeqCst);
        if name == b"BREENIX_MALLOC_STATS" { *VALUE.lock().unwrap() } else { None }
    }
}

mod startup_auxv {
    use std::sync::Mutex;
    pub static SECURE: Mutex<Option<u64>> = Mutex::new(Some(0));
    pub(crate) fn entry(kind: u64) -> Option<u64> {
        assert_eq!(kind, 23, "only AT_SECURE is read");
        *SECURE.lock().unwrap()
    }
}

fn getpid() -> i32 {
    7
}

mod stdlib {
    pub mod alloc_cache {
        use std::sync::atomic::{AtomicBool, Ordering::*};
        pub const CENTRAL_REASONS: [&str; 6] =
            ["no-cache", "unbound", "id-mismatch", "busy", "bin", "oversize"];
        pub static COUNTING: AtomicBool = AtomicBool::new(false);
        pub fn count_central_entries() {
            COUNTING.store(true, SeqCst);
        }
        pub fn central_entries() -> [[u64; 6]; 2] {
            [[0, 0, 0, 0, 2, 1], [0, 0, 0, 0, 3, 0]]
        }
    }
    pub mod malloc_stats {
        include!(__SOURCE__);
    }
}

use libbreenix::raw::{Call, CALLS};
use std::sync::atomic::Ordering::SeqCst;
use stdlib::{alloc_cache::COUNTING, malloc_stats};

/// One process start: the auxiliary vector's AT_SECURE and the inherited value.
fn start(secure: Option<u64>, value: Option<&'static [u8]>) {
    *startup_auxv::SECURE.lock().unwrap() = secure;
    *env::VALUE.lock().unwrap() = value;
    COUNTING.store(false, SeqCst);
    CALLS.lock().unwrap().clear();
    malloc_stats::init();
    env::READS.store(0, SeqCst);
}

fn calls() -> Vec<Call> {
    CALLS.lock().unwrap().clone()
}

#[test]
fn a_set_id_program_neither_counts_nor_writes_the_named_file() {
    for secure in [Some(1), None] {
        start(secure, Some(b"/home/user/.profile"));
        assert!(!COUNTING.load(SeqCst), "AT_SECURE {secure:?} must not start counting");
        malloc_stats::report();
        assert_eq!(calls(), vec![], "AT_SECURE {secure:?}: exit must make no system call");
    }
}

#[test]
fn exit_writes_to_the_startup_path_without_reading_the_environment() {
    start(Some(0), Some(b"/tmp/stats-at-start"));
    assert!(COUNTING.load(SeqCst));
    // A peer thread's setenv replaces the value before exit.
    *env::VALUE.lock().unwrap() = Some(b"/tmp/stats-later");
    malloc_stats::report();
    assert_eq!(env::READS.load(SeqCst), 0, "exit read the live environment");
    let calls = calls();
    let opened: Vec<_> = calls.iter().filter(|call| matches!(call, Call::Open(path)
        if path.as_slice() != b"/proc/self/comm")).collect();
    assert_eq!(opened, vec![&Call::Open(b"/tmp/stats-at-start".to_vec())]);
    let line = b"malloc-central pid=7 comm=? take: no-cache=0 unbound=0 id-mismatch=0 busy=0 \
bin=2 oversize=1 put: no-cache=0 unbound=0 id-mismatch=0 busy=0 bin=3 oversize=0\n";
    assert!(calls.contains(&Call::Write(line.to_vec())), "{calls:?}");
}

#[test]
fn exit_without_counting_reads_no_environment() {
    start(Some(0), None);
    assert!(!COUNTING.load(SeqCst));
    // A peer thread's setenv adds the variable before exit.
    *env::VALUE.lock().unwrap() = Some(b"/tmp/stats-set-later");
    malloc_stats::report();
    assert_eq!(env::READS.load(SeqCst), 0, "exit read the live environment");
    assert_eq!(calls(), vec![]);
}
"""

with tempfile.TemporaryDirectory(prefix="breenix-malloc-stats-check-") as temporary:
    directory = Path(temporary)
    source = SOURCE.read_text().replace("use libbreenix::", "use crate::libbreenix::")
    copied = directory / "malloc_stats.rs"
    # include! takes items, not inner doc comments.
    copied.write_text("\n".join(l for l in source.splitlines() if not l.startswith("//!")))
    harness = directory / "harness.rs"
    harness.write_text(HARNESS.replace("__SOURCE__", json.dumps(str(copied))))
    binary = directory / "check"
    subprocess.run(["rustc", "--edition=2021", "--test", "-Dwarnings", str(harness),
                    "-o", str(binary)], check=True)
    subprocess.run([str(binary), "--test-threads=1", *sys.argv[1:]], check=True, timeout=30)
