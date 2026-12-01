#!/usr/bin/env python3
"""DEV-141(2)(4): a failing memory reading names each outstanding receipt and what it waits on.

Phase 2's threads suite failed its reading with `receipts pending=1` and
`reclaim outstanding=1`, and no line said whose receipt it was or why the drain
left it. The cause had to be found two suites later in the serial
(`[TTBR_GONE_K] tid=15498`, 15500, 15501 during terminals).

`/proc/breenix/frames` gains one row per queued or parked receipt, and the
suite runner already copies every row of that file into SUITE_MEMORY_DETAIL
when a reading fails (`memory_failure_detail` in libs/libbreenix/src/suite.rs).
A row names the receipt's process row, its queue and failed proofs, and the
first proof leg that holds it, in the order the drain tests them: the two-epoch
fence (and the CPU short of it), this CPU's hardware root, a CPU's root shadow,
a thread that has not terminated and caches a root (its ID and state), or a
live row naming a root (its process ID).

The row's decision and text (`kernel/src/task/receipt_census.rs`) are
compiled here as they are. The cases: the reading phase 2 lacked (a thread
blocked in I/O caching the root) gives the row that would have named it; each
leg wins over the legs the drain tests after it, and a later leg's probe is not
asked once an earlier one holds; a clear receipt says so. Source checks: the
frames file writes the rows after its receipts row, and no row can be read by
the runner as the receipts count row or the outstanding row.

Run with the repository's toolchain (rust-toolchain.toml): rustc --test.
"""
from pathlib import Path
import os
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
CENSUS = ROOT / "kernel/src/task/receipt_census.rs"

if not CENSUS.exists():
    sys.exit("FAIL: kernel/src/task/receipt_census.rs is missing: a failing reading names no receipt "
             "and no proof leg it waits on")

procfs = (ROOT / "kernel/src/fs/procfs/mod.rs").read_text()
frames = procfs[procfs.index("fn generate_frames("):]
frames = frames[:frames.index("\n}\n")]
if "reclaim_receipt_census()" not in frames:
    sys.exit("FAIL: /proc/breenix/frames does not write the receipt census")
if frames.index("receipts pending=") > frames.index("reclaim_receipt_census()"):
    sys.exit("FAIL: the receipt rows come before the receipts count row")
suite = (ROOT / "libs/libbreenix/src/suite.rs").read_text()
detail = suite[suite.index("fn memory_failure_detail("):]
if 'for line in frames.lines()' not in detail[:detail.index("\n}\n")]:
    sys.exit("FAIL: a failing reading no longer copies every /proc/breenix/frames row")

harness = r'''
#![allow(dead_code)]
#[path = "@CENSUS@"]
mod receipt_census;
use receipt_census::{classify, LockFree, Queue, Row, Wait};
use std::cell::Cell;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State { Running, BlockedOnIO }

fn row(pid: u64, queue: Queue, failures: u8, wait: Wait<State>) -> String {
    Row { pid, queue, failures, wait }.to_string()
}

#[test]
fn the_phase_2_reading_names_the_thread_holding_the_receipt() {
    let wait = classify(LockFree::Clear, || Some((15498, State::BlockedOnIO)), || None);
    assert_eq!(
        row(13025, Queue::Pending, 2, wait),
        "receipt pid=13025 queue=pending failures=2 waits=cached thread=15498 state=BlockedOnIO"
    );
}

#[test]
fn each_leg_holds_before_the_legs_tested_after_it() {
    let asked = Cell::new(0);
    let cached = || { asked.set(asked.get() + 1); Some((7, State::Running)) };
    let live = || { asked.set(asked.get() + 1); Some(9) };
    assert_eq!(classify(LockFree::Epoch(Some(3)), cached, live), Wait::Epoch(Some(3)));
    assert_eq!(asked.get(), 0, "a later leg was probed after the epoch held");
    assert_eq!(classify(LockFree::Hardware, || Some((7, State::Running)), || Some(9)), Wait::Hardware);
    assert_eq!(classify(LockFree::Shadow, || Some((7, State::Running)), || Some(9)), Wait::Shadow);
    let asked = Cell::new(0);
    let live = || { asked.set(asked.get() + 1); Some(9) };
    assert_eq!(classify(LockFree::Clear, || Some((7, State::Running)), live), Wait::Cached { tid: 7, state: State::Running });
    assert_eq!(asked.get(), 0, "the live-row leg was probed after a cached root held");
    assert_eq!(classify::<State>(LockFree::Clear, || None, || Some(9)), Wait::LiveRow { pid: 9 });
}

#[test]
fn every_wait_has_its_own_words() {
    assert_eq!(row(5, Queue::Parked, 3, Wait::Epoch(Some(1))), "receipt pid=5 queue=parked failures=3 waits=epoch cpu=1");
    assert_eq!(row(5, Queue::Pending, 0, Wait::Epoch(None)), "receipt pid=5 queue=pending failures=0 waits=epoch cpu=none");
    assert_eq!(row(5, Queue::Pending, 0, Wait::Hardware), "receipt pid=5 queue=pending failures=0 waits=hardware");
    assert_eq!(row(5, Queue::Pending, 0, Wait::Shadow), "receipt pid=5 queue=pending failures=0 waits=shadow");
    assert_eq!(row(5, Queue::Pending, 1, Wait::LiveRow { pid: 8 }), "receipt pid=5 queue=pending failures=1 waits=live-row row=8");
    assert_eq!(row(5, Queue::Pending, 0, classify::<State>(LockFree::Clear, || None, || None)),
               "receipt pid=5 queue=pending failures=0 waits=nothing");
}

#[test]
fn a_row_is_not_read_as_the_count_rows() {
    // libbreenix's suite_memory::read takes `receipts pending=N parked=M` and
    // `reclaim outstanding=N` by their words.
    let text = row(13025, Queue::Pending, 2, Wait::Cached { tid: 15498, state: State::BlockedOnIO });
    let words: Vec<&str> = text.split_whitespace().collect();
    assert_ne!(words[0], "receipts");
    assert_ne!(words[0], "reclaim");
    assert_ne!(words[0], "owner");
}
'''.replace("@CENSUS@", str(CENSUS))

with tempfile.TemporaryDirectory(prefix="breenix-receipt-detail-") as tmp:
    test = Path(tmp) / "receipt_detail.rs"
    test.write_text(harness)
    binary = Path(tmp) / "receipt_detail"
    env = dict(os.environ, CARGO_BUILD_JOBS="4")
    subprocess.run(["rustc", "--edition=2021", "--test", str(test), "-o", str(binary)], cwd=ROOT, env=env, check=True)
    subprocess.run([str(binary), "--test-threads=1", *sys.argv[1:]], check=True)
