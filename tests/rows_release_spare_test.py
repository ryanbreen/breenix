#!/usr/bin/env python3
"""DEV-144(2)(b), A3's remainder: window and GPU tables give back a peak's capacity.

The first acceptance boot of this item (breengel at 788d634cb) read 401 of 401
cases but memory/reclaimed 52 pages short against 48, `other` +46. #3426's
census2 boot names the live heap growth across breengel in the window and GPU
path: tables whose capacity grew to the suite's peak and stayed there.
`insert_res` (the GPU core's resources, +59392 B against -29696 B: one
doubling), `queue_sync` (the core's sync receipts and answers, +40960/-20480 B
and +34816/-8704 B) and the window registry's `create` (+31232 B). They are
`gpu::rows::Rows` tables, a sorted `Vec` that grows and never shrinks.

This test compiles kernel/src/gpu/rows.rs on the host, grows a table to 200 rows,
removes 196 of them, and lets it settle the way the production removal sites do
(`Rows::release_spare` when the tree has it). The table must keep at most 16
rows of capacity, with its rows intact and in order. Guards: a table a quarter
full or more keeps its capacity (no reallocation churn around one size); a
table never shrinks below its rows.

A source check requires the removal sites of the tables whose reservations are
consumed in the same critical section to settle: the core's resources
(`retire_if_unused`), sync receipts (`sync_ended`) and answers (`abandon`,
`take_done`), and the window registry (DESTROY, `group_gone`). The per-process
handle table and the remnant table keep their capacity: a reservation there is
made in one critical section and used in a later one.

Run with the repository's toolchain (rust-toolchain.toml): rustc --test.
"""
from pathlib import Path
import re
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]


def block(source, marker):
    start = source.index(marker)
    brace = source.index("{", start)
    depth, pos = 1, brace + 1
    while depth:
        depth += (source[pos] == "{") - (source[pos] == "}")
        pos += 1
    return source[start:pos]


rows_rs = (ROOT / "kernel/src/gpu/rows.rs").read_text()
gpu_rs = (ROOT / "kernel/src/gpu/mod.rs").read_text()
ops_rs = (ROOT / "kernel/src/window/ops.rs").read_text()
has_release = "fn release_spare(" in rows_rs

SITES = [
    (gpu_rs, "fn retire_if_unused(", r"self\.resources\.release_spare\(\)"),
    (gpu_rs, "fn sync_ended(", r"self\.syncs\.release_spare\(\)"),
    (gpu_rs, "fn abandon(", r"self\.done\.release_spare\(\)"),
    (gpu_rs, "fn take_done(", r"self\.done\.release_spare\(\)"),
    (ops_rs, "pub fn destroy(", r"reg\.windows\.release_spare\(\)"),
    (ops_rs, "pub fn group_gone(", r"reg\.windows\.release_spare\(\)"),
]
missing = [marker.split("(")[0].replace("pub ", "") for source, marker, pattern in SITES
           if not re.search(pattern, block(source, marker))]
# A table whose reservation outlives its critical section must not shrink.
for source, pattern, name in [
    (gpu_rs, r"p\.resources\.release_spare\(", "a process's handle table"),
    (ops_rs, r"remnants\.release_spare\(", "the remnant table"),
]:
    if re.search(pattern, source):
        missing.append(name + " (shrinks under a reservation)")

settle = "t.release_spare();" if has_release else ""
harness = r'''
#![allow(dead_code, unused_imports)]
extern crate alloc;
mod rows {
@@ROWS@@
}
use rows::Rows;

/// What a production removal site does after removing.
fn settle(t: &mut Rows<u32, u64>) { @@SETTLE@@ }

fn grown(n: u32) -> Rows<u32, u64> {
    let mut t = Rows::new();
    for k in 0..n { t.try_insert(k, k as u64 * 3).unwrap(); }
    t
}

#[test]
fn a_drained_table_gives_back_its_peak() {
    let mut t = grown(200);
    for k in 0..200 {
        if k % 50 != 7 {
            t.remove(&k);
            settle(&mut t);
        }
    }
    assert_eq!(t.len(), 4);
    let keys: Vec<u32> = t.keys().copied().collect();
    assert_eq!(keys, vec![7, 57, 107, 157], "the rows left are not intact and in order");
    assert!(t.values().copied().eq([21u64, 171, 321, 471]), "a row's value changed");
    let capacity = t.capacity();
    assert!(capacity <= 16, "a table drained from 200 rows to 4 keeps capacity for {capacity}");
}

#[test]
fn a_quarter_full_table_keeps_its_capacity() {
    let mut t = grown(64);
    let before = t.capacity();
    // One row more than a quarter of its capacity stays.
    for k in 0..(64 - before / 4 - 1) as u32 {
        t.remove(&k);
        settle(&mut t);
    }
    assert_eq!(t.capacity(), before, "a table a quarter full or more was reallocated");
}

#[test]
fn a_table_never_shrinks_below_its_rows() {
    let mut t = grown(40);
    for k in 0..36 { t.remove(&k); settle(&mut t); }
    assert!(t.capacity() >= t.len());
    // It still takes reserved inserts after settling.
    t.try_reserve(3).unwrap();
    for k in 100..103 { assert!(t.insert_reserved(k, 0).is_none()); }
}
'''

rows_src = rows_rs
if "pub fn capacity(" not in rows_src:
    # The old table had no capacity accessor: read it through a test-only extension.
    rows_src += "\nimpl<K: Ord, V> Rows<K, V> { pub fn capacity(&self) -> usize { self.0.capacity() } }\n"
harness = harness.replace("@@ROWS@@", rows_src).replace("@@SETTLE@@", settle)
with tempfile.TemporaryDirectory(prefix="breenix-rows-spare-") as tmp:
    test = Path(tmp) / "rows_spare.rs"
    test.write_text(harness)
    binary = Path(tmp) / "rows_spare"
    subprocess.run(["rustc", "--edition=2021", "--test", str(test), "-o", str(binary)], cwd=ROOT, check=True)
    behavior = subprocess.run([str(binary), "--test-threads=1", *sys.argv[1:]]).returncode

if missing:
    print("FAIL: these table removal sites do not give back spare capacity, or a reserved table shrinks: "
          + ", ".join(missing))
sys.exit(1 if behavior or missing else 0)
