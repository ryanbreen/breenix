#!/usr/bin/env python3
"""breengel windows/capture-across-destroy judges MemFree net of the measurers' copies.

Sweep 1 at 3b3cd6554 on ARM64 QEMU: "after 20 windows of 2 MiB were destroyed under
captures, 136 kB fewer are free (first moved: site 4365 memory/cow_stats.rs:31 -> 4399
memory/cow_stats.rs:31 ...)". All 34 pages were at the copy-on-write copy site. The
runner that forked the case redraws its strip at 66 ms intervals while it waits
(libbreenix suite `FRAME_MS`), and its first redraw after the fork copies each page it
writes that it still shares with the case. When that redraw falls inside the rounds, the
copies count against the windows' buffers. Over the boots in Vigil's store the case read
0 to -16 kB on a clean run; this one read -136 kB.

The case now reads the copies the case process and its runner counted (`CowCopies:` in
each one's /proc status) inside its two MemFree reads, and credits no more of them than
the frames the copy site gained between its frames reports (`copies_held`): a copy whose
frame was given back earns nothing, and a frame at any other site counts in full. This
test compiles the case's judgment (`rounds_freed`, `copies_held` and the report parsers
they use) from userspace/programs/src/suite_breengel/window_cases/windows.rs, and checks
that the case reads the copies inside the MemFree reads:
  - the recorded run, 34 copies at the copy site and 136 kB fewer free: PASS;
  - the same drop with no copies counted: FAIL;
  - 34 copies counted but none held at the copy site: FAIL;
  - 17 more pages kept elsewhere beside the 34 copies: FAIL.
At 3b3cd6554 the case has no such judgment, and this test fails.
"""

from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
windows_rs = (ROOT / "userspace/programs/src/suite_breengel/window_cases/windows.rs").read_text()


def block(source, marker):
    """The item that starts at `marker`, through its closing brace."""
    start = source.index(marker)
    brace = source.index("{", start)
    depth, pos = 1, brace + 1
    while depth:
        depth += (source[pos] == "{") - (source[pos] == "}")
        pos += 1
    return source[start:pos]


names = ["rounds_freed", "copies_held", "frame_sites", "cow_site"]
missing = [n for n in names if "fn " + n + "(" not in windows_rs]
if missing:
    sys.exit(f"FAIL: windows.rs defines no {', '.join(missing)}: capture-across-destroy does not judge the copies")

# The case reads the copies inside its MemFree reads, so a copy counted is in the drop.
case = block(windows_rs, "fn windows_capture_across_destroy(")
order = ["let free_before = mem_free_kb()", "let copies_before = measurer_copies(", "outcome_of_rounds = round(r)",
         "let copies_after = measurer_copies(", "let free_after = mem_free_kb()", "rounds_freed("]
at = [case.find(step) for step in order]
if -1 in at or at != sorted(at):
    sys.exit(f"FAIL: capture-across-destroy does not read the copies inside its MemFree reads: {list(zip(order, at))}")

harness = r'''
#![allow(dead_code)]
@@CASE@@

/// A frames report with the copy site at `cow` frames and the page-table site at `tables`.
fn report(cow: i64, tables: i64) -> Vec<u8> {
    format!("owner process 50\nsite {tables} 0 0 memory/paging.rs:77\nsite {cow} {cow} 0 memory/cow_stats.rs:31\n").into_bytes()
}

#[test]
fn the_recorded_run_passes() {
    let copied = copies_held(34, &report(4365, 900), &report(4399, 900));
    assert_eq!(copied, 34);
    assert!(rounds_freed(90_000, 90_000 - 136, copied), "34 copies at the copy site and 136 kB fewer free failed");
}

#[test]
fn the_drop_with_no_copies_counted_fails() {
    let copied = copies_held(0, &report(4365, 900), &report(4399, 900));
    assert_eq!(copied, 0);
    assert!(!rounds_freed(90_000, 90_000 - 136, copied), "136 kB fewer free with no copies counted passed");
}

#[test]
fn copies_whose_frames_went_back_earn_nothing() {
    let copied = copies_held(34, &report(4365, 934), &report(4365, 934));
    assert_eq!(copied, 0);
    assert!(!rounds_freed(90_000, 90_000 - 136, copied), "34 frames kept elsewhere passed as copies");
}

#[test]
fn pages_kept_beside_the_copies_fail() {
    let copied = copies_held(34, &report(4365, 900), &report(4399, 917));
    assert_eq!(copied, 34);
    assert!(!rounds_freed(90_000, 90_000 - 136 - 68, copied), "17 pages kept beside 34 copies passed");
    assert!(rounds_freed(90_000, 90_000 - 64 - 136, copied), "the 64 kB allowance beside the copies failed");
}
'''

with tempfile.TemporaryDirectory(prefix="breenix-capture-copies-") as tmp:
    source = Path(tmp) / "capture_copies.rs"
    source.write_text(harness.replace("@@CASE@@", "\n\n".join(block(windows_rs, "fn " + n + "(") for n in names)))
    binary = Path(tmp) / "capture_copies"
    subprocess.run(["rustc", "--edition=2021", "--test", str(source), "-o", str(binary)], check=True)
    sys.exit(subprocess.run([str(binary), "--test-threads=1", *sys.argv[1:]]).returncode)
