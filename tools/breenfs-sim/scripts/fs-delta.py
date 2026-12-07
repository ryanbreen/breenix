#!/usr/bin/env python3
"""Per op/phase deltas between two mutation-cost dumps (a profile's
CASE.fs-before.txt and CASE.fs-after.txt, or two BREENFS_SIM_DUMP snapshots).

usage: fs-delta.py BEFORE AFTER [--op OP]
"""
import re
import sys


def load(path):
    spans = {}
    for line in open(path):
        if not line.startswith("mutation_cost "):
            continue
        fields = dict(kv.split("=", 1) for kv in line.split()[1:] if "=" in kv)
        key = (fields.get("op"), fields.get("phase"))
        spans[key] = (int(fields.get("completed", 0)), int(fields.get("total_ns", 0)))
    return spans


def main():
    args = sys.argv[1:]
    op = None
    if "--op" in args:
        i = args.index("--op")
        op = args[i + 1]
        del args[i:i + 2]
    before, after = load(args[0]), load(args[1])
    print(f"{'op/phase':40} {'n':>9} {'total ms':>10} {'us each':>9}")
    for key in sorted(after):
        if op and key[0] != op:
            continue
        n0, t0 = before.get(key, (0, 0))
        n1, t1 = after[key]
        n, t = n1 - n0, t1 - t0
        if n == 0 and t == 0:
            continue
        each = t / n / 1000 if n else 0.0
        print(f"{key[0] + '/' + key[1]:40} {n:9d} {t / 1e6:10.3f} {each:9.2f}")


if __name__ == "__main__":
    main()
