#!/usr/bin/env python3
"""Print exact three-round bootstrap intervals from T-C's retained receipts."""
from collections import defaultdict
from itertools import product
import json
from pathlib import Path
from statistics import median, quantiles
import sys

CASES = ("bcc", "bld", "bmake", "bobj")
CACHE = Path.home() / "Library/Caches"
SERIES = CACHE / "breenix-devbox/bench-series"
RUNS = CACHE / "breenix-bench/runs"
USER = "compiler_tree_user_us"


def interval(rounds):
    assert len(rounds) == 3, f"expected three completed pairs, got {rounds}"
    bootstrap = sorted(median(sample) for sample in product(rounds, repeat=len(rounds)))
    low, *_, high = quantiles(bootstrap, n=40, method="inclusive")
    return median(rounds), low, high


def compact(values, digits=3):
    mid, low, high = interval(values)
    return f"{mid:.{digits}f} [{low:.{digits}f}, {high:.{digits}f}]"


def facts(run, system):
    path = SERIES / f"{run}-{system}.provenance.json"
    return json.loads(path.read_text())


def receipts(run, system, case):
    prefix = f"{run}-{'crossover-' if system == 'crossover-linux' else ''}{case}-"
    found = {}
    for path in (RUNS / run / system).glob(f"{prefix}*.json"):
        value = json.loads(path.read_text())
        if value["error"] is None:
            found[int(value["sample"].removeprefix(prefix))] = value
    return found


def same_positions(groups, size):
    ordinals = sorted(set.intersection(*(set(group) for group in groups)))
    rounds = defaultdict(list)
    for index in ordinals:
        rounds[(index - 1) // size].append([group[index] for group in groups])
    if set(rounds) != {0, 1, 2}:
        raise ValueError(f"incomplete three-pair receipts: {ordinals}")
    return [rounds[index] for index in range(3)]


def usage(run, case, size):
    systems = ("linux", "crossover-linux", "breenix")
    groups = [receipts(run, system, case) for system in systems]
    native = same_positions([groups[0], groups[2]], size)
    native_ratios = []
    for samples in native:
        linux, breenix = [median(sample["metrics"][USER] for sample in group)
                          for group in zip(*samples)]
        native_ratios.append(breenix / linux)
    if not groups[1] or {((index - 1) // size) for index in groups[1]} != {0, 1, 2}:
        print(f"{case}: native user CPU {compact(native_ratios)}. Crossover incomplete.")
        return
    ratios, users, shares, excesses, forecasts = [], [], [], [], []
    for samples in same_positions(groups, size):
        for _, cross, breenix in samples:
            if cross["metrics"]["compiler_invocations"] != breenix["metrics"]["compiler_invocations"]:
                raise ValueError(f"{case}: crossover and Breenix built different numbers of crates")
        linux, cross, breenix = [
            median(sample["metrics"][USER] for sample in group) / 1e6 for group in zip(*samples)
        ]
        native_wall, _, breenix_wall = [
            median(sample["wall_ns"] for sample in group) / 1e9 for group in zip(*samples)
        ]
        ratios.append((cross / linux, breenix / cross, breenix / linux))
        users.append((linux, cross, breenix))
        toolchain_excess = cross - linux
        guest_excess = breenix - cross
        excesses.append((toolchain_excess, guest_excess))
        if breenix != linux:
            shares.append(toolchain_excess / (breenix - linux))
        half = toolchain_excess / 2
        forecasts.append((half, 100 * half / breenix_wall,
                          (breenix_wall - half) / native_wall,
                          (breenix_wall - toolchain_excess) / native_wall))
    print("|", case, "|", " | ".join(compact(reps) for reps in zip(*ratios)), "|")
    print("  CPU s Linux nightly, Linux fork, Breenix fork:",
          ", ".join(compact(reps) for reps in zip(*users)))
    print("  Excess CPU s for toolchain, guest:",
          ", ".join(compact(reps) for reps in zip(*excesses)))
    if len(shares) == 3:
        print("  Toolchain share of signed CPU gap:", compact(shares))
    print("  Half-recovery seconds and wall percent, half/full wall ratios:",
          ", ".join(compact(reps) for reps in zip(*forecasts)))
    for system, group in zip(systems, groups):
        fields = ("compiler_tree_system_us", "compiler_tree_translated_threads")
        if system != "breenix":
            fields += ("compiler_tree_minor_faults", "compiler_tree_major_faults")
        print(f"  {system} counters:",
              {field.removeprefix("compiler_tree_"): median(sample["metrics"][field]
                                                          for sample in group.values())
               for field in fields})
        timer, cow = [], []
        for sample in group.values():
            counters = {}
            for boundary in ("before", "after"):
                data = sample[boundary]
                rows = data.get("/proc/interrupts", "").splitlines()
                for row in rows:
                    if row.endswith(" timer") or row.endswith(" arch_timer"):
                        counters[boundary] = sum(map(int, row.split()[1:5]))
            if len(counters) == 2:
                timer.append(counters["after"] - counters["before"])
            if system == "breenix":
                before, after = [sample[boundary].get("/proc/cowinfo", "").split()
                                 for boundary in ("before", "after")]
                if before[:1] == after[:1] == ["total_faults"]:
                    cow.append(int(after[1]) - int(before[1]))
        print("    median timer interrupts:", median(timer) if timer else "unavailable")
        if cow:
            print("    median system-wide COW faults:", median(cow))


def main(before, after):
    halves = [facts(run, "breenix")["provenance"]["paired"] for run in (before, after)]
    print("Rig paired wall median [95% interval], before then after")
    for case in CASES:
        rows = [half["rows"][f"compile.{case}"] for half in halves]
        estimates = [interval(list(row["pairs"].values())) for row in rows]
        if any(estimate[0] != row["median"] for estimate, row in zip(estimates, rows)):
            raise ValueError(f"{case}: computed median differs from the rig")
        first, second = estimates
        moved = first[2] < second[1] or second[2] < first[1]
        print(f"| {case} |", " | ".join(compact(list(row["pairs"].values())) for row in rows),
              f"| {'moved' if moved else 'no change'} |")

    for run, half in zip((before, after), halves):
        print(f"\n{run}: Linux fork/Linux nightly, Breenix fork/Linux fork, Breenix fork/Linux nightly")
        for case in CASES:
            usage(run, case, half["roundSize"])
        for system in ("linux", "breenix"):
            print(system, facts(run, system)["provenance"]["facts"])


if __name__ == "__main__":
    main(*sys.argv[1:])
