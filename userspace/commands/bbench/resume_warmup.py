"""How slow a paired round's first samples run after a QMP resume.

For each paired sitting it reads the per-sample receipts under
`~/Library/Caches/breenix-bench/runs/<run>/<system>/` and the sidecar's round
size. Within each guest's round of each case, every successful sample is divided
by that round's median for the case's headline row (`HEADLINE`). Positions are
counted from the first sample of the case in that round, and each round is
labelled by whether the guest led the pair (it ran the previous round itself,
except in pair 1) or went second (paused across the other guest's round), and by
whether the case ran first in the guest's round, as the save times of its
receipts order them.

    python3 userspace/commands/bbench/resume_warmup.py RUN [RUN ...]

prints, per system, lead order, case order and case, the number of rounds and
the median and maximum of each position's ratios. A sitting with resume warm-up
keeps its warm-up receipts under `warmup/`, so its positions count timed samples
only: position 1 is the first timed sample after the warm-up.
"""

import argparse
from collections import defaultdict
import json
from pathlib import Path
from statistics import median

from tables import ROWS, value

RUNS = Path.home() / "Library/Caches/breenix-bench/runs"
SERIES = Path.home() / "Library/Caches/breenix-devbox/bench-series"
SYSTEMS = ("linux", "breenix")
# The row each case's position effect is read from: the case's OS-table row.
HEADLINE = {
    "fork-exec": "process.fork-exec", "getpid": "process.getpid",
    "anonymous": "memory.anonymous-touch",
    "anonymous-descending": "memory.anonymous-touch-descending",
    "sequential": "disk.sequential-write", "small-files": "disk.small-files-sync",
    "walk": "disk.walk", "fsync": "disk.fsync", "file-map": "memory.driver-map-touch",
    "rustc-version": "compile.rustc-vv", "malloc-1t": "memory.malloc-1t",
    "malloc-4t": "memory.malloc-4t",
}
ROW = {row.id: row for row in ROWS}


def round_size(run):
    sidecar = json.loads((SERIES / f"{run}-breenix.provenance.json").read_text())
    paired = sidecar.get("paired") or sidecar.get("provenance", {}).get("paired")
    if not paired:
        raise ValueError(f"{run}: not a paired sitting")
    return paired["roundSize"]


def receipts(run, system):
    """Per case: [(ordinal, save time, receipt)] in ordinal order, timed samples only."""
    out = defaultdict(list)
    for path in (RUNS / run / system).glob(f"{run}-*.json"):
        case, _, ordinal = path.stem.removeprefix(f"{run}-").rpartition("-")
        if case in HEADLINE and ordinal.isdecimal():
            out[case].append((int(ordinal), path.stat().st_mtime, json.loads(path.read_bytes())))
    return {case: sorted(samples, key=lambda item: item[0]) for case, samples in out.items()}


def positions(run):
    """Yield (system, lead, first_case, case, position, ratio to the round median)."""
    size = round_size(run)
    for system in SYSTEMS:
        cases = receipts(run, system)
        rounds = defaultdict(dict)
        for case, samples in cases.items():
            for ordinal, saved, receipt in samples:
                rounds[(ordinal - 1) // size + 1].setdefault(case, []).append((ordinal, saved, receipt))
        for pair, by_case in rounds.items():
            # Linux leads odd pairs and Breenix leads even pairs (rig.run_paired).
            leads = (system == "linux") == (pair % 2 == 1)
            lead = "pair1" if pair == 1 else ("leads" if leads else "second")
            first = min(by_case, key=lambda case: min(saved for _, saved, _ in by_case[case]))
            for case, samples in by_case.items():
                row = ROW[HEADLINE[case]]
                timed = [(ordinal, value(receipt, row.fields, row.scale))
                         for ordinal, _, receipt in samples]
                times = [time for _, time in timed if time is not None]
                if not times:
                    continue
                middle = median(times)
                start = (pair - 1) * size + 1
                for ordinal, time in timed:
                    if time is not None and middle > 0:
                        # Throughput rows: a slower sample is a smaller value; invert so >1 is slow.
                        ratio = time / middle if row.scale else middle / time
                        yield system, lead, case == first, case, ordinal - start + 1, ratio


def table(runs):
    cells = defaultdict(list)
    for run in runs:
        for system, lead, first, case, position, ratio in positions(run):
            cells[(system, lead, "first" if first else "later", case, position)].append(ratio)
    lines = ["system  lead    case-order case                 pos  n   median  max"]
    for key in sorted(cells):
        ratios = cells[key]
        lines.append(f"{key[0]:7} {key[1]:7} {key[2]:10} {key[3]:20} {key[4]:3} {len(ratios):3} "
                     f"{median(ratios):7.3f} {max(ratios):6.3f}")
    return "\n".join(lines)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("runs", nargs="+")
    print(table(parser.parse_args().runs))
