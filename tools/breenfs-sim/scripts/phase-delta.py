#!/usr/bin/env python3
"""Per-round phase deltas of one case from a BREENFS_SIM_DUMP directory.

usage: phase-delta.py DIR [--case-index N] [--per K] [--op OP]

Each round writes 8 snapshots (fsync, small-files, walk, sequential: before
and after each). For each round this prints the commit-path phases whose
total_ns changed across the chosen case, divided by --per (calls per case).
"""
import pathlib
import re
import sys

args = sys.argv[1:]
root = pathlib.Path(args[0])
case = int(args[args.index("--case-index") + 1]) if "--case-index" in args else 0
per = float(args[args.index("--per") + 1]) if "--per" in args else 32.0
op_filter = args[args.index("--op") + 1] if "--op" in args else None

line = re.compile(r"mutation_cost .* op=(\S+) phase=(\S+) .*total_ns=(\d+)")


def load(path):
    totals = {}
    for text in path.read_text().splitlines():
        m = line.match(text)
        if m:
            key = (m.group(1), m.group(2))
            totals[key] = totals.get(key, 0) + int(m.group(3))
    return totals


snaps = sorted(root.glob("snapshot-*.txt"))
rounds = len(snaps) // 8
table = []
for r in range(rounds):
    before = load(snaps[8 * r + 2 * case])
    after = load(snaps[8 * r + 2 * case + 1])
    delta = {k: (after.get(k, 0) - before.get(k, 0)) / per for k in after}
    table.append(delta)
keys = sorted({k for d in table for k, v in d.items() if v > 0 and (op_filter is None or k[0] == op_filter)})
print("op/phase".ljust(40) + "".join(f"r{r:<9}" for r in range(rounds)))
for k in keys:
    print(f"{k[0]}/{k[1]}".ljust(40) + "".join(f"{d.get(k, 0) / 1000:<10.1f}" for d in table))
