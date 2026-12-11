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

The case now waits, before its baseline, until four 50 ms samples have shown the runner
ran (its `CpuTimeUs:` advanced) with the copies the case process and its runner counted
(`CowCopies:` in each one's /proc status) unchanged since the first of them
(`settle_copies`); it judges the rounds on MemFree alone with the 64 kB allowance it had
(`rounds_freed`). Equal copies alone do not show the runner redrew: the review of
ed13a3440 found a runner not scheduled from 40 to 260 ms reads equal copies at 40 and
240 ms, and its redraw at 260 ms then fell in the rounds; the review of f9aa98137 found
one sample of the runner's work after the fork, followed by a long wait before its loop,
settled the copies before its redraw. This test compiles both from
userspace/programs/src/suite_breengel/window_cases/windows.rs and checks:
  - the case settles the copies before its first MemFree read;
  - a runner whose first redraw comes 66 ms after the fork, 26 ms after a 40 ms warm-up,
    copies its 34 pages before the baseline, and the rounds see none of them;
  - a runner not scheduled until 260 ms copies before the baseline (at ed13a3440 the
    baseline came at 240 ms, before it);
  - a runner seen running at 230 ms that redraws at 296 ms copies before the baseline;
  - a runner that works at 230 ms, enters its loop at 800 ms and redraws at 866 ms copies
    before the baseline (at f9aa98137 the baseline came at 450 ms, before it);
  - a runner that never runs, or keeps copying, ends the wait at its limit, unsettled;
  - 136 kB fewer free fails the rounds, and 64 kB passes, as before the copies.
At 3b3cd6554 the case has no settle_copies, and this test fails.

The R240 at 8090eef3c then failed the case at 212 kB fewer free with the case's own 53
copies and none of the runner's. Each round decodes its input PNG, whose decoded rows
libimg grows by realloc from 4096 to 196,864 bytes; libc grows that block in place over
free slots of its size class, a 48-slot run of 49 pages. The case took its reading
buffers (a 4096-byte status buffer among them) and read MemFree into a heap string after
its warm-up rounds, so the measured rounds started from another heap and their run landed
on pages the warm-up never wrote. This test checks the case takes no heap block between
the end of its warm-up and its first measured round, or between its measured rounds and
its end MemFree read; at 8090eef3c it does, and this test fails.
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


items = ["fn rounds_freed(", "fn settle_copies(", "const SETTLE_SAMPLE_MS:", "const SETTLE_WAKES:",
         "const SETTLE_LIMIT_MS:", "fn rounds_moved(", "fn moved_sites(", "fn frame_sites(", "fn cow_site("]
missing = [item for item in items if item not in windows_rs]
if missing:
    sys.exit(f"FAIL: windows.rs defines no {', '.join(missing)}: capture-across-destroy does not settle the copies")

# The case settles the copies, with the runner's CPU time, before its MemFree reads, and
# judges the rounds on them alone.
case = block(windows_rs, "fn windows_capture_across_destroy(")
order = ["settle_copies(|| measurer_state(", "let free_before = mem_free", "outcome_of_rounds = round(r)",
         "let free_after = mem_free", "rounds_freed(free_before, free_after)"]
at = [case.find(step) for step in order]
if -1 in at or at != sorted(at):
    sys.exit(f"FAIL: capture-across-destroy does not settle the copies before its MemFree reads: {list(zip(order, at))}")

# The readings take the heap blocks they use before the warm-up rounds: from the end of
# the warm-up to the first measured round, and from the measured rounds to the end
# MemFree read, the case takes none. A block taken there moves the decode's growth run
# onto pages the warm-up never wrote (tests/libc-malloc-interim-cases.rs
# a_block_taken_between_identical_rounds_moves_their_growth_onto_new_pages).
# claim-lint:ok: tests/breengel_capture_copies_test.py (this span check fails at 8090eef3c).
ALLOCATING = ["vec![", "Vec::", "String::", "format!(", ".to_vec(", ".to_string(", ".to_owned(", "Box::new(",
              "mem_free_kb(", "report_bytes(", "read_to_string", "fs::read(", "vm_size(", "vm_parts("]


def code(text):
    """`text` without its `//` comments."""
    return "\n".join(line.split("//", 1)[0] for line in text.splitlines())


warm_up = case.index("for r in 0..3 {")
measured = case.index("for r in 0..20 {")
end_read = case.index("let free_after")
spans = {"between the warm-up and the measured rounds": case[case.index("}", warm_up):measured],
         "between the measured rounds and the end MemFree read": case[measured:case.index("\n", end_read)]}
for where, span in spans.items():
    taken = [pattern for pattern in ALLOCATING if pattern in code(span)]
    if taken:
        sys.exit(f"FAIL: capture-across-destroy takes heap blocks {where}: {taken}")

harness = r'''
#![allow(dead_code)]
use std::cell::Cell;
@@CASE@@

/// A runner that forked the case at time 0, as the clock `now` reads it: it is
/// dispatched at each of `runs` (ms after the fork), each adding 30 us of CPU time, and
/// copies the pages of each `(at, pages)` of `copying` on a redraw it is dispatched for.
/// Returns its reader: the copies and the runner's CPU microseconds.
fn runner<'a>(now: &'a Cell<u64>, runs: &[u64], copying: &[(u64, i64)]) -> impl FnMut() -> Result<(i64, i64), String> + 'a {
    let (runs, copying) = (runs.to_vec(), copying.to_vec());
    move || {
        let t = now.get();
        let copies = copying.iter().filter(|(at, _)| *at <= t).map(|(_, pages)| pages).sum();
        let dispatched = runs.iter().filter(|&&at| at <= t).count() + copying.iter().filter(|(at, _)| *at <= t).count();
        Ok((copies, 30 * dispatched as i64))
    }
}

/// A runner's wakes every 66 ms from `first` up to 5 s.
fn frames(first: u64) -> Vec<u64> {
    (0..).map(|n| first + 66 * n).take_while(|&at| at < 5_000).collect()
}

fn settle(now: &Cell<u64>, runs: &[u64], copying: &[(u64, i64)]) -> bool {
    settle_copies(runner(now, runs, copying), |ms| now.set(now.get() + ms), || now.get()).unwrap()
}

/// MemFree at `at` ms when the runner's 34 copies land at `copied` ms.
fn free(at: u64, copied: u64) -> u64 {
    90_000 - if at >= copied { 136 } else { 0 }
}

#[test]
fn a_redraw_after_the_warm_up_lands_before_the_baseline() {
    // The warm-up rounds end 40 ms after the fork; the first redraw copies at 66 ms.
    let now = Cell::new(40);
    assert!(settle(&now, &frames(132), &[(66, 34)]));
    let baseline = now.get();
    assert!(baseline > 66, "the baseline at {baseline} ms came before the redraw at 66 ms");
    assert!(rounds_freed(free(baseline, 66), free(baseline + 500, 66)), "the rounds after the baseline counted the copies");
    // The baseline the case took right after its warm-up counted them in the rounds.
    assert!(!rounds_freed(free(40, 66), free(540, 66)), "a baseline before the redraw passed");
}

#[test]
fn a_runner_scheduled_late_redraws_before_the_baseline() {
    // Not scheduled from the fork until 260 ms, when it redraws and copies.
    let now = Cell::new(40);
    let mut reader = runner(&now, &frames(326), &[(260, 34)]);
    let at_40 = reader().unwrap();
    now.set(240);
    assert_eq!(reader().unwrap(), at_40, "the copies and CPU time moved before 260 ms");
    now.set(40);
    assert!(settle(&now, &frames(326), &[(260, 34)]));
    let baseline = now.get();
    assert!(baseline > 260, "the baseline at {baseline} ms came before the redraw at 260 ms");
    assert!(rounds_freed(free(baseline, 260), free(baseline + 500, 260)), "the rounds after the baseline counted the copies");
}

#[test]
fn a_runner_seen_running_before_its_redraw_waits_for_it() {
    // Dispatched at 230 ms without redrawing, then redrawing at 296 ms.
    let now = Cell::new(40);
    let runs: Vec<u64> = std::iter::once(230).chain(frames(362)).collect();
    assert!(settle(&now, &runs, &[(296, 34)]));
    let baseline = now.get();
    assert!(baseline > 296, "the baseline at {baseline} ms came before the redraw at 296 ms");
}

#[test]
fn a_runner_descheduled_after_setup_redraws_before_the_baseline() {
    // The review of f9aa98137: work after the fork at 230 ms, then not scheduled until it
    // enters its wait loop at 800 ms; its first redraw, a frame later at 866 ms, copies.
    // At f9aa98137 one sample showing that work settled the copies at 450 ms.
    let now = Cell::new(40);
    let runs: Vec<u64> = [230, 800].into_iter().chain(frames(932)).collect();
    assert!(settle(&now, &runs, &[(866, 34)]));
    let baseline = now.get();
    assert!(baseline > 866, "the baseline at {baseline} ms came before the redraw at 866 ms");
    assert!(rounds_freed(free(baseline, 866), free(baseline + 500, 866)), "the rounds after the baseline counted the copies");
}

#[test]
fn copies_that_hold_still_settle_after_the_runner_runs() {
    let now = Cell::new(500);
    assert!(settle(&now, &frames(132), &[(66, 34)]));
    // Wakes at 528, 594, 660 and 726 ms show in the samples at 550, 600, 700 and 750 ms.
    assert_eq!(now.get(), 750);
}

#[test]
fn a_runner_that_never_runs_does_not_settle() {
    let now = Cell::new(40);
    assert!(!settle(&now, &[], &[]));
    assert!(now.get() >= 40 + SETTLE_LIMIT_MS && now.get() < 40 + SETTLE_LIMIT_MS + SETTLE_SAMPLE_MS);
}

#[test]
fn a_runner_that_keeps_copying_does_not_settle() {
    let now = Cell::new(40);
    let copying: Vec<(u64, i64)> = frames(66).into_iter().map(|at| (at, 2)).collect();
    assert!(!settle(&now, &[], &copying));
    assert!(now.get() >= 40 + SETTLE_LIMIT_MS && now.get() < 40 + SETTLE_LIMIT_MS + SETTLE_SAMPLE_MS);
}

#[test]
fn a_failed_read_ends_the_wait() {
    let now = Cell::new(0);
    let got = settle_copies(|| Err(String::from("no CowCopies row")), |ms| now.set(now.get() + ms), || now.get());
    assert_eq!(got, Err(String::from("no CowCopies row")));
}

#[test]
fn a_failure_names_the_copy_site_and_the_other_site_that_grew_most() {
    let report = |cow: i64, window: i64, tables: i64| {
        format!("owner process 50\nsite {tables} 0 0 memory/paging.rs:77\nsite {cow} {cow} 0 memory/cow_stats.rs:31\n\
                 site {window} 0 0 window/mem.rs:88\n").into_bytes()
    };
    // The R240 at 04ec90518: 51 pages fewer free, 30 of them the measurers' copies.
    let (copy_site, other) = rounds_moved(&report(5582, 100, 900), &report(5612, 121, 899));
    assert_eq!(copy_site, 30);
    assert_eq!(other, Some((String::from("window/mem.rs:88"), 21)));
    let (copy_site, other) = rounds_moved(&report(5582, 100, 900), &report(5582, 100, 899));
    assert_eq!((copy_site, other), (0, None));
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
