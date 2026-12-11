#!/usr/bin/env python3
"""breengel windows/capture-across-destroy takes its baseline after the runner's copies.

Sweep 1 at 3b3cd6554 on ARM64 QEMU: "after 20 windows of 2 MiB were destroyed under
captures, 136 kB fewer are free (first moved: site 4365 memory/cow_stats.rs:31 -> 4399
memory/cow_stats.rs:31 ...)". All 34 pages were at the copy-on-write copy site. The
runner that forked the case redraws its strip at 66 ms intervals while it waits
(libbreenix suite `FRAME_MS`), and its first redraw after the fork copies each page it
writes that it still shares with the case. When that redraw falls inside the rounds, the
copies count against the windows' buffers. Over the boots in Vigil's store the case read
0 to -16 kB on a clean run; this one read -136 kB.

The case now waits, before its baseline, until the copies the case process and its
runner counted (`CowCopies:` in each one's /proc status) read the same across 200 ms,
three of the runner's frames (`settle_copies`), and judges the rounds on MemFree alone
with the 64 kB allowance it had (`rounds_freed`). This test compiles both from
userspace/programs/src/suite_breengel/window_cases/windows.rs and checks:
  - the case settles the copies before its first MemFree read;
  - a runner whose first redraw comes 66 ms after the fork, 26 ms after a 40 ms warm-up,
    copies its 34 pages before the baseline, and the rounds see none of them;
  - a runner that keeps copying ends the wait at its limit, unsettled;
  - 136 kB fewer free fails the rounds, and 64 kB passes, as before the copies.
At 3b3cd6554 the case has no settle_copies, and this test fails.
"""

from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
windows_rs = (ROOT / "userspace/programs/src/suite_breengel/window_cases/windows.rs").read_text()


def block(source, marker):
    """The item that starts at `marker`, through its closing brace or semicolon."""
    start = source.index(marker)
    if marker.startswith("const "):
        return source[start:source.index(";", start) + 1]
    brace = source.index("{", start)
    depth, pos = 1, brace + 1
    while depth:
        depth += (source[pos] == "{") - (source[pos] == "}")
        pos += 1
    return source[start:pos]


items = ["fn rounds_freed(", "fn settle_copies(", "const SETTLE_MS:", "const SETTLE_LIMIT_MS:"]
missing = [item for item in items if item not in windows_rs]
if missing:
    sys.exit(f"FAIL: windows.rs defines no {', '.join(missing)}: capture-across-destroy does not settle the copies")

# The case settles the copies before its MemFree reads, and judges the rounds on them alone.
case = block(windows_rs, "fn windows_capture_across_destroy(")
order = ["settle_copies(", "let free_before = mem_free_kb()", "outcome_of_rounds = round(r)",
         "let free_after = mem_free_kb()", "rounds_freed(free_before, free_after)"]
at = [case.find(step) for step in order]
if -1 in at or at != sorted(at):
    sys.exit(f"FAIL: capture-across-destroy does not settle the copies before its MemFree reads: {list(zip(order, at))}")

harness = r'''
#![allow(dead_code)]
use std::cell::Cell;
@@CASE@@

/// A runner that forked the case at time 0 and copies `pages` on its redraws at
/// `copying` (ms after the fork), as the clock `now` reads it.
fn runner<'a>(now: &'a Cell<u64>, copying: &[u64], pages: i64) -> impl FnMut() -> Result<i64, String> + 'a {
    let copying = copying.to_vec();
    move || Ok(copying.iter().filter(|&&at| at <= now.get()).count() as i64 * pages)
}

#[test]
fn a_redraw_after_the_warm_up_lands_before_the_baseline() {
    // The warm-up rounds end 40 ms after the fork; the first redraw copies at 66 ms.
    let now = Cell::new(40);
    let settled = settle_copies(runner(&now, &[66], 34), |ms| now.set(now.get() + ms), || now.get()).unwrap();
    assert!(settled);
    let baseline = now.get();
    assert!(baseline > 66, "the baseline at {baseline} ms came before the redraw at 66 ms");
    // MemFree before the baseline already lost the 34 copies; the rounds lose none.
    let free = |at: u64| 90_000 - if at >= 66 { 136 } else { 0 };
    assert!(rounds_freed(free(baseline), free(baseline + 500)), "the rounds after the baseline counted the copies");
    // The baseline the case took right after its warm-up counted them in the rounds.
    assert!(!rounds_freed(free(40), free(540)), "a baseline before the redraw passed");
}

#[test]
fn copies_that_hold_still_settle_at_once() {
    let now = Cell::new(500);
    let settled = settle_copies(runner(&now, &[66], 34), |ms| now.set(now.get() + ms), || now.get()).unwrap();
    assert!(settled);
    assert_eq!(now.get(), 500 + SETTLE_MS);
}

#[test]
fn a_runner_that_keeps_copying_does_not_settle() {
    let now = Cell::new(40);
    let frames: Vec<u64> = (1..100).map(|frame| frame * 66).collect();
    let settled = settle_copies(runner(&now, &frames, 2), |ms| now.set(now.get() + ms), || now.get()).unwrap();
    assert!(!settled);
    assert!(now.get() >= 40 + SETTLE_LIMIT_MS && now.get() < 40 + SETTLE_LIMIT_MS + SETTLE_MS);
}

#[test]
fn a_failed_read_ends_the_wait() {
    let now = Cell::new(0);
    let got = settle_copies(|| Err(String::from("no CowCopies row")), |ms| now.set(now.get() + ms), || now.get());
    assert_eq!(got, Err(String::from("no CowCopies row")));
}

#[test]
fn the_rounds_keep_their_64_kb_allowance() {
    assert!(!rounds_freed(90_000, 90_000 - 136), "136 kB fewer free passed");
    assert!(!rounds_freed(90_000, 90_000 - 68), "68 kB fewer free passed");
    assert!(rounds_freed(90_000, 90_000 - 64), "64 kB fewer free failed");
    assert!(rounds_freed(90_000, 90_100), "more free failed");
}
'''

with tempfile.TemporaryDirectory(prefix="breenix-capture-copies-") as tmp:
    source = Path(tmp) / "capture_copies.rs"
    source.write_text(harness.replace("@@CASE@@", "\n\n".join(block(windows_rs, item) for item in items)))
    binary = Path(tmp) / "capture_copies"
    subprocess.run(["rustc", "--edition=2021", "--test", str(source), "-o", str(binary)], check=True)
    sys.exit(subprocess.run([str(binary), "--test-threads=1", *sys.argv[1:]]).returncode)
