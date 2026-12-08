"""attr.py DIR SIDE: per-piece cost of disk.create (open O_CREAT + 128-byte
write + close) and disk.unlink per file, medians over small-files samples of
per-sample means, against Linux's per-call time on the rig (rig check 2,
both halves' Linux medians averaged: create 4.18 us, unlink 2.82 us)."""
import json
import pathlib
import statistics
import sys

LINUX = {"create": 4.18, "unlink": 2.82}
SYSCALL, FD_INSTALL = 0.126, 0.390
root = pathlib.Path(sys.argv[1])
side = sys.argv[2]
samples = []
for path in sorted(root.glob(f"{side}[0-9]*.json")):
    samples += [s for s in json.load(open(path))["samples"] if s["case"] == "small-files"]
FILES = 10_000


def per_file(s, key):
    return s["detail"].get(key, 0) / FILES / 1000


def rows_of(s):
    g = lambda k: per_file(s, k)
    ns = lambda k: g(f"span.{k}.ns")
    create = {
        "syscall entry and exit (3, modeled)": 3 * SYSCALL,
        "namei (open's path walk)": g("sys.open.namei.ns"),
        "path copy and open's own work": g("sys.open.ns") - g("sys.open.namei.ns") - g("sys.open.create.ns") - SYSCALL - FD_INSTALL,
        "mount lock (open and write)": ns("create.wait") + ns("write.wait"),
        "front checks, grant and room": ns("create.front-check") + ns("create.reservation") + ns("create.front-room"),
        "overlay update": ns("create.front-namespace") - ns("create.front-node") - g("journal.create.ns"),
        "journal records (create, inode)": g("journal.create.ns") + g("journal.inode.ns"),
        "descriptor work (node, install, close)": ns("create.front-node") + FD_INSTALL + g("sys.close.ns"),
        "edit signal": ns("create.front-signal"),
        "open state, path-cache publish, unlock": ns("create.front-finish"),
        "create_open other": g("sys.open.create.ns") - ns("create.wait") - ns("create.front-check") - ns("create.reservation")
            - ns("create.front-room") - ns("create.front-namespace") - ns("create.front-signal") - ns("create.front-finish"),
        "write data path (after lock, less journal)": g("sys.write.ns") - SYSCALL - ns("write.wait") - g("journal.inode.ns"),
    }
    unlink = {
        "syscall entry and exit (modeled)": SYSCALL,
        "namei (parent walk) and path copy": g("sys.unlink.ns") - g("sys.unlink.fs.ns") - SYSCALL,
        "mount lock": ns("unlink.wait"),
        "front checks (victim lookup, open check) and grant": ns("unlink.front-check") + ns("unlink.reservation"),
        "overlay update and path-cache invalidation": ns("unlink.front-namespace") - g("journal.remove.ns"),
        "journal record": g("journal.remove.ns"),
        "edit signal": ns("unlink.front-signal"),
        "orphan pin, cache forget, unlock": ns("unlink.front-finish"),
        "unlink_file other": g("sys.unlink.fs.ns") - ns("unlink.wait") - ns("unlink.front-check") - ns("unlink.reservation")
            - ns("unlink.front-namespace") - ns("unlink.front-signal") - ns("unlink.front-finish"),
    }
    shared = {
        "checkpoint share: lock waits behind the worker": g("locks.fg_mount_wait_ns") / 1,
        "checkpoint share: foreground materialization": ns("foreground.foreground-materialize"),
    }
    return create, unlink, shared


tables = [rows_of(s) for s in samples]
print(f"{side}: {len(samples)} samples, create {statistics.median(s['value'] for s in samples):.3f} us/file, "
      f"unlink {statistics.median(s['unlink_us'] for s in samples):.3f} us/file")
for t, name in ((0, "create"), (1, "unlink"), (2, "shared")):
    print(f"\n| {name} piece | sim us/file | of Linux's call |")
    print("|---|---|---|")
    total = 0
    for key in tables[0][t]:
        v = statistics.median(tab[t][key] for tab in tables)
        total += v
        lin = LINUX.get(name)
        print(f"| {key} | {v:.3f} | {v / lin:.2f} |" if lin else f"| {key} | {v:.3f} | |")
    if name in LINUX:
        print(f"| sum of medians | {total:.3f} | {total / LINUX[name]:.2f} (Linux {LINUX[name]} us) |")
