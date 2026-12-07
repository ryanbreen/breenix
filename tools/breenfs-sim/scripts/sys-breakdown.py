"""Per-syscall and per-span virtual time in a full.json, one counter per line.

Usage: sys-breakdown.py FULL.json
Prints each `sys.<name>.{n,ns}` and `span.*` counter of each case as stored
(totals over the case; divide `.ns` by `.n` for a per-call figure).
"""
import json
import sys


def walk(value, path=""):
    if isinstance(value, dict):
        for key, child in value.items():
            yield from walk(child, f"{path}.{key}" if path else key)
    elif isinstance(value, list):
        for index, child in enumerate(value):
            yield from walk(child, f"{path}[{index}]")
    else:
        yield path, value


d = json.load(open(sys.argv[1]))
hits = [(p, v) for p, v in walk(d) if ("sys." in p or "span." in p) and isinstance(v, (int, float))]
for path, value in hits:
    print(path, value)
