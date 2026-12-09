#!/usr/bin/env python3
"""Split the driver-mmap row's timed window from user to user (ruling DEV-310(5)).

bbench's file-map case times one mmap between two `Instant::now()` calls, each a
clock_gettime syscall on Breenix. A profile kernel's whole-call trace
(`kernel/src/profile/calltrace.rs`, dump version 5) records each point the
three syscalls pass. This report takes the bbench thread's mmap of LENGTH bytes in
each dump, the clock_gettime before it and the one after it, and splits the time
from the first one's body exit to the second one's body entry into consecutive
segments. The user's timer reads the counter inside those two bodies, so the
receipt's `map_ns` lies between the window and the window plus both clock
bodies; the report prints that closure for each sample.

Each trace record's own cost lands in the segment after its point. The two
calibration records an mmap writes after its first point measure that cost, and
the report gives the window's record count times it.

    calltrace_report.py PROFILE_DIR [--length BYTES] [--markdown OUT]

PROFILE_DIR is a profile run's output (`bench-qemu-arm64.sh profile --out`): every
`profile.bin` under its `memory.driver-mmap` directory, with the `receipt.json`
beside it, is one sample.
"""
import argparse
import json
import statistics
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import bprof_report  # noqa: E402

HANDLER_ENTER, SCOPE_ENTER, BODY_ENTER, BODY_EXIT, SCOPE_EXIT, HANDLER_EXIT, RETURN = range(1, 8)
FAULT_ENTER, FAULT_EXIT, IRQ_ENTER, IRQ_EXIT, CAL_A, CAL_B = range(8, 14)
MARK = 32
NR_MMAP = 222
NR_CLOCK_GETTIME = 113
SYSCALL_POINTS = {HANDLER_ENTER, SCOPE_ENTER, BODY_ENTER, BODY_EXIT, SCOPE_EXIT, HANDLER_EXIT,
                  CAL_A, CAL_B} | {MARK + stage for stage in range(1, 64)}

# What runs between consecutive points of the mmap body, by (from, to). The marks
# are in kernel/src/syscall/mmap.rs (1-10, 20-21) and in BreenFS's
# try_publish_lazy_private (11-19, kernel/src/fs/breenfs/vfs.rs). A dump whose
# kernel lacks some marks splits by the ones it has.
BODY_ORDER = [BODY_ENTER, MARK + 1, MARK + 2, MARK + 3, MARK + 4, *(MARK + s for s in range(11, 18)),
              MARK + 5, MARK + 6, MARK + 7, MARK + 8, MARK + 9, MARK + 18, MARK + 19, MARK + 10,
              MARK + 20, MARK + 21, BODY_EXIT]
BODY_LABELS = {
    (BODY_ENTER, MARK + 1): "descriptor check (process manager, descriptor table)",
    (MARK + 1, MARK + 2): "length check, POSIX shared-memory check",
    (MARK + 2, MARK + 3): "file_mapping (process manager, descriptor snapshot)",
    (MARK + 3, MARK + 4): "flag checks, address-space reference",
    (MARK + 4, MARK + 5): "filesystem publication guard taken",
    (MARK + 4, MARK + 11): "publication: writable and node checks",
    (MARK + 11, MARK + 12): "publication: mapping binding gate taken",
    (MARK + 11, MARK + 13): "publication: filesystem state lock taken (no binding gate)",
    (MARK + 12, MARK + 13): "publication: filesystem state lock taken",
    (MARK + 13, MARK + 14): "publication: front-end and refresh lookups",
    (MARK + 14, MARK + 15): "publication: inode lookup and checks",
    (MARK + 15, MARK + 16): "publication: node lookup",
    (MARK + 16, MARK + 17): "publication: resync_unbound",
    (MARK + 17, MARK + 5): "publication: bind closure called",
    (MARK + 5, MARK + 6): "mapping lock taken",
    (MARK + 6, MARK + 7): "limits, VMA room, placement",
    (MARK + 7, MARK + 8): "file binding registration (file_map::bind)",
    (MARK + 8, MARK + 9): "VMA insertion",
    (MARK + 9, MARK + 10): "mapping lock and publication guard released",
    (MARK + 9, MARK + 18): "mapping lock released, pin_mapping",
    (MARK + 18, MARK + 19): "publication: filesystem state lock released",
    (MARK + 19, MARK + 10): "publication: binding gate released (when held), backend return",
    (MARK + 10, BODY_EXIT): "return, request references released",
    (MARK + 10, MARK + 20): "return to sys_mmap",
    (MARK + 20, MARK + 21): "descriptor snapshot and node reference released",
    (MARK + 21, BODY_EXIT): "address-space reference released, return",
}
ENTRY_STAGES = [
    (HANDLER_ENTER, CAL_B, "instrument calibration records (2)"),
    (CAL_B, SCOPE_ENTER, "entry: preempt count, in-syscall flag, trace, profile scope"),
    (HANDLER_ENTER, SCOPE_ENTER, "entry: preempt count, in-syscall flag, trace, profile scope"),
    (SCOPE_ENTER, BODY_ENTER, "decode, class, kill custody"),
]
EXIT_STAGES = [
    (BODY_EXIT, SCOPE_EXIT, "return braking, custody release, profile scope"),
    (SCOPE_EXIT, HANDLER_EXIT, "signal check, preempt count"),
    (HANDLER_EXIT, RETURN, "return path: reschedule check, TTBR0, user time start"),
]


class Missing(Exception):
    pass


def calls_of(records, tid):
    """The thread's syscalls in order: each a dict of number, arg, and point -> ts
    (the first time each point appears), from HANDLER_ENTER to RETURN."""
    calls = []
    current = None
    for record in records:
        if record["tid"] != tid:
            continue
        point = record["point"]
        if point == HANDLER_ENTER:
            current = {"number": record["number"], "arg": record["value"], "points": {},
                       "cpus": set()}
            calls.append(current)
        if current is None:
            continue
        if point in SYSCALL_POINTS or point == RETURN:
            current["points"].setdefault(point, record["ts"])
            current["cpus"].add(record["cpu"])
        if point == RETURN:
            current = None
    return calls


def split_sample(dump, length):
    """Segments in ticks for the mmap of `length` bytes in one dump."""
    records = sorted(dump["calls"]["records"], key=lambda record: record["ts"])
    mmaps = [record for record in records if record["point"] == HANDLER_ENTER
             and record["number"] == NR_MMAP and record["value"] == length]
    if len(mmaps) != 1:
        raise Missing(f"{len(mmaps)} mmaps of {length} bytes")
    tid = mmaps[0]["tid"]
    calls = calls_of(records, tid)
    index = next(i for i, call in enumerate(calls)
                 if call["number"] == NR_MMAP and call["arg"] == length)
    if index == 0 or index + 1 >= len(calls):
        raise Missing("no syscall before or after the mmap")
    before, mmap, after = calls[index - 1], calls[index], calls[index + 1]
    if before["number"] != NR_CLOCK_GETTIME or after["number"] != NR_CLOCK_GETTIME:
        raise Missing(f"neighbours are syscalls {before['number']} and {after['number']}")

    def at(call, point, name):
        if point not in call["points"]:
            raise Missing(f"{name} lacks point {point}")
        return call["points"][point]

    rows = []

    def segment(label, start, end):
        rows.append((label, end - start))

    for begin, end, label in EXIT_STAGES:
        segment(f"clock_gettime 1: {label}", at(before, begin, "clock 1"), at(before, end, "clock 1"))
    segment("ERET, EL0 to the mmap SVC, frame save", at(before, RETURN, "clock 1"),
            at(mmap, HANDLER_ENTER, "mmap"))
    for begin, end, label in ENTRY_STAGES:
        if begin == HANDLER_ENTER and end == SCOPE_ENTER:
            continue
        segment(f"mmap {label}", at(mmap, begin, "mmap"), at(mmap, end, "mmap"))
    body_start, body_end = at(mmap, BODY_ENTER, "mmap"), at(mmap, BODY_EXIT, "mmap")
    order = {point: rank for rank, point in enumerate(BODY_ORDER)}
    chain = sorted((point for point, ts in mmap["points"].items()
                    if point in order and body_start <= ts <= body_end),
                   key=lambda point: (mmap["points"][point], order[point]))
    for begin, end in zip(chain, chain[1:]):
        label = BODY_LABELS.get((begin, end), f"point {begin} to point {end}")
        segment(f"mmap body: {label}", mmap["points"][begin], mmap["points"][end])
    for begin, end, label in EXIT_STAGES:
        segment(f"mmap {label}", at(mmap, begin, "mmap"), at(mmap, end, "mmap"))
    segment("ERET, EL0 to the clock SVC, frame save", at(mmap, RETURN, "mmap"),
            at(after, HANDLER_ENTER, "clock 2"))
    segment(f"clock_gettime 2: {ENTRY_STAGES[2][2]}", at(after, HANDLER_ENTER, "clock 2"),
            at(after, SCOPE_ENTER, "clock 2"))
    segment(f"clock_gettime 2: {ENTRY_STAGES[3][2]}", at(after, SCOPE_ENTER, "clock 2"),
            at(after, BODY_ENTER, "clock 2"))

    window_start = at(before, BODY_EXIT, "clock 1")
    window_end = at(after, BODY_ENTER, "clock 2")
    in_window = [record for record in records if window_start <= record["ts"] < window_end]
    cpus = sorted(before["cpus"] | mmap["cpus"] | after["cpus"])
    irqs = [record for record in in_window if record["point"] == IRQ_ENTER and record["cpu"] in cpus]
    faults = [record for record in in_window if record["point"] == FAULT_ENTER and record["tid"] == tid]
    own = [record for record in in_window if record["tid"] == tid or record["cpu"] in cpus]
    return {
        "tid": tid,
        "rows": rows,
        "window": window_end - window_start,
        "clock1_body": at(before, BODY_EXIT, "clock 1") - at(before, BODY_ENTER, "clock 1"),
        "clock2_body": (after["points"].get(BODY_EXIT, window_end) - window_end),
        "calibration": at(mmap, CAL_B, "mmap") - at(mmap, CAL_A, "mmap"),
        "records": len(own),
        "irqs": len(irqs),
        "faults": len(faults),
        "migrated": len(cpus) > 1,
    }


def samples(directory):
    root = Path(directory) / "memory.driver-mmap"
    for dump_path in sorted(root.rglob("profile.bin")):
        receipt_path = dump_path.with_name("receipt.json")
        receipt = json.loads(receipt_path.read_text()) if receipt_path.exists() else {}
        yield dump_path, (receipt.get("metrics") or {}).get("map_ns")


def ns(ticks, hz):
    return ticks * 1e9 / hz


def report(directory, length):
    results, problems = [], []
    hz = None
    for dump_path, map_ns in samples(directory):
        dump = bprof_report.parse_dump(dump_path.read_bytes())
        if dump.get("calls") is None:
            problems.append(f"{dump_path}: dump version has no call trace")
            continue
        hz = dump["frequency"]
        try:
            split = split_sample(dump, length)
        except Missing as error:
            problems.append(f"{dump_path}: {error}")
            continue
        split["map_ns"] = map_ns
        split["path"] = str(dump_path)
        results.append(split)
    return results, problems, hz


def render(results, problems, hz):
    lines = []
    if not results:
        return "No sample had a complete trace.\n" + "".join(f"- {p}\n" for p in problems)
    clean = [r for r in results if not r["irqs"] and not r["faults"] and not r["migrated"]]
    use = clean or results
    labels = list(dict.fromkeys(label for r in use for label, _ in r["rows"]))
    lines.append(f"{len(results)} samples traced, {len(clean)} with no IRQ, fault or migration "
                 f"in the window; the table uses {'those' if clean else 'all of them'} "
                 f"({len(use)}). Counter {hz} Hz ({1e9 / hz:.1f} ns a tick). Values in ns.\n")
    lines.append("| Segment | Median | Mean | Share of mean window |")
    lines.append("|---|---:|---:|---:|")
    mean_window = statistics.mean(ns(r["window"], hz) for r in use)
    for label in labels:
        values = [ns(dict(r["rows"]).get(label, 0), hz) for r in use]
        lines.append(f"| {label} | {statistics.median(values):.0f} | {statistics.mean(values):.0f} | "
                     f"{100 * statistics.mean(values) / mean_window:.1f}% |")
    windows = [ns(r["window"], hz) for r in use]
    lines.append(f"| **Window: clock 1 body exit to clock 2 body entry** | "
                 f"**{statistics.median(windows):.0f}** | **{mean_window:.0f}** | 100% |")
    lines.append("")
    measured = [r["map_ns"] for r in use if r["map_ns"] is not None]
    c1 = [ns(r["clock1_body"], hz) for r in use]
    c2 = [ns(r["clock2_body"], hz) for r in use]
    cal = [ns(r["calibration"], hz) for r in use]
    records = [r["records"] for r in use]
    if measured:
        lines.append(f"Receipt map_ns: median {statistics.median(measured):.0f}, mean "
                     f"{statistics.mean(measured):.0f}. Clock bodies (the timer read lies inside "
                     f"each): first {statistics.median(c1):.0f}, second {statistics.median(c2):.0f} "
                     f"(medians).")
        residual = [r["map_ns"] - ns(r["window"], hz) for r in use if r["map_ns"] is not None]
        lines.append(f"Receipt minus window: median {statistics.median(residual):.0f} ns "
                     f"(range {min(residual):.0f} to {max(residual):.0f}).")
    lines.append(f"One trace record costs {statistics.median(cal):.0f} ns (median of the "
                 f"calibration pair); the window holds {statistics.median(records):.0f} records "
                 f"(median), about {statistics.median(cal) * statistics.median(records):.0f} ns.")
    lines.append("")
    lines.append("| Sample | map_ns | Window | IRQs | Faults | Migrated |")
    lines.append("|---|---:|---:|---:|---:|---|")
    for r in results:
        lines.append(f"| {Path(r['path']).parent.name} | {r['map_ns']} | {ns(r['window'], hz):.0f} | "
                     f"{r['irqs']} | {r['faults']} | {'yes' if r['migrated'] else 'no'} |")
    for problem in problems:
        lines.append(f"- {problem}")
    return "\n".join(lines) + "\n"


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--length", type=int, default=64 * 1024 * 1024)
    parser.add_argument("--markdown", type=Path)
    args = parser.parse_args(argv)
    results, problems, hz = report(args.directory, args.length)
    text = render(results, problems, hz)
    if args.markdown:
        args.markdown.write_text(text)
    print(text, end="")
    return 0 if results else 1


if __name__ == "__main__":
    raise SystemExit(main())
