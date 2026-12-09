#!/usr/bin/env python3
"""Table-aware geomean of one Linux/Breenix series pair (DEV-311(3), RIG.md "Tables").

    geomean.py LINUX_SERIES BREENIX_SERIES [--before LINUX_SERIES BREENIX_SERIES]
               [--iterations N] [--seed N]

Each row's ratio is the one the headline geomean has always used
(breenix-pair-geomean.py): for a paired sitting, the row's paired median, the
median of its round ratios (Breenix over Linux for times, Linux over Breenix for
throughput), as the Breenix sidecar's provenance.paired.rows records it and the
Breenix series' reason repeats it; for an unpaired run, the ratio of the two
series' pooled medians, inverted for throughput rows. Above 1, Breenix is slower.

Rows report in the tables of tables.TABLE_OF. The OS table's geomean is the
headline; the other tables print beside it and never enter it. Each table's
geomean is exp(mean(log ratio)) over its rows, one row per distinct measurement.

Intervals are 95% percentile bootstraps over a paired sitting's rounds: each
iteration draws the sitting's rounds with replacement, one draw for every row
of a table (a round is one Linux/Breenix pair over the whole case set), takes
each row's median over the drawn rounds' ratios, and the table's geomean of
those. Each table draws separately, so rows of one table never change another
table's interval. An unpaired run has no rounds and so no interval.

With --before, each row also shows the earlier pair's ratio and whether it moved:
it moved only if the two 95% intervals do not overlap, otherwise "no change".
"""

import argparse
import json
import math
from pathlib import Path
import random
from statistics import median

from tables import LEGACY_UNMATCHED, ROWS, TABLE_OF, TABLE_TITLES, UNMATCHED

ITERATIONS = 10_000
SEED = 311
PAIRED_NOTES = ("Paired rounds alternate which guest leads.",
                "Paired rounds alternate Linux then Breenix.")


def geomean(values):
    values = list(values)
    return math.exp(sum(math.log(value) for value in values) / len(values)) if values else None


def percentile(ordered, fraction):
    """Nearest-rank percentile of an ascending list."""
    rank = max(1, math.ceil(fraction * len(ordered)))
    return ordered[rank - 1]


def load(linux_path, breenix_path):
    """{row id: {"ratio", "rounds"}} for the measured rows of one series pair, where
    "rounds" maps each paired round to its ratio (None for an unpaired run)."""
    linux, breenix = (json.loads(Path(path).read_text()) for path in (linux_path, breenix_path))
    def provenance(path):
        path = Path(path)
        sidecar = path.with_name(path.name.removesuffix(".series.json") + ".provenance.json")
        return json.loads(sidecar.read_text())["provenance"] if sidecar.is_file() else {}

    breenix_provenance = provenance(breenix_path)
    version = breenix_provenance.get("probeVersion", 1)
    if version != provenance(linux_path).get("probeVersion", 1):
        raise ValueError("Linux and Breenix series use different bbench probe versions")
    pairing = breenix_provenance.get("paired")
    if pairing is None and any(note in (breenix.get("note") or "") for note in PAIRED_NOTES):
        raise ValueError(f"{breenix['id']}: paired sitting without paired provenance")
    rows = {}

    def measured(row_id, ratio, rounds):
        table = UNMATCHED if version == 1 and row_id in LEGACY_UNMATCHED else TABLE_OF.get(row_id)
        rows[row_id] = {"ratio": ratio, "rounds": rounds, "table": table}

    if pairing is not None:
        if pairing["linuxSeries"] != linux["id"]:
            raise ValueError(f"{breenix['id']}: paired with {pairing['linuxSeries']}, not {linux['id']}")
        prefix = f"Paired median vs {linux['id']}: "
        reasons = {row["id"]: row.get("reason") or "" for row in breenix["rows"]
                   if row.get("state") == "measured"}
        for row_id, entry in pairing["rows"].items():
            if entry["median"] is None or row_id not in reasons:
                continue
            # The series' reason carries the same number for breenix-pair-geomean.py.
            reason = reasons[row_id]
            if reason.startswith(prefix):
                stated = float(reason[len(prefix):].split(";", 1)[0])
                if not math.isclose(stated, entry["median"], rel_tol=1e-12):
                    raise ValueError(f"{row_id}: reason says {stated}, sidecar {entry['median']}")
            measured(row_id, entry["median"], dict(entry["pairs"]))
        return rows
    reference = {row["id"]: row for row in linux["rows"]}
    for row in breenix["rows"]:
        other = reference.get(row["id"])
        if (row.get("state") != "measured" or not other or other.get("state") != "measured"
                or not row.get("median") or not other.get("median")):
            continue
        ratio = (other["median"] / row["median"] if row.get("better") == "higher"
                 else row["median"] / other["median"])
        measured(row["id"], ratio, None)
    return rows


def tables(rows):
    """{table: [row id, ...]} in ROWS order, for the rows measured."""
    grouped = {table: [] for table in TABLE_TITLES}
    for row in ROWS:
        if row.id not in rows:
            continue
        table = rows[row.id].get("table", TABLE_OF[row.id])
        if table is not None:
            grouped[table].append(row.id)
    return grouped


def bootstrap(rows, iterations=ITERATIONS, seed=SEED):
    """95% percentile intervals: {"rows": {id: (low, high)}, "tables": {table: (low, high)}},
    empty when the rows have no rounds."""
    def interval(values):
        ordered = sorted(values)
        return percentile(ordered, 0.025), percentile(ordered, 0.975)

    result = {"rows": {}, "tables": {}}
    # Each table draws on its own, so a row missing from rounds in one table does
    # not condition another table's draws (#3640 review).
    for table, ids in tables(rows).items():
        paired = {row_id: rows[row_id]["rounds"] for row_id in ids if rows[row_id]["rounds"]}
        rounds = sorted({key for ratios in paired.values() for key in ratios}, key=int)
        if not rounds or len(paired) != len(ids):
            continue
        generator = random.Random(seed)
        row_draws = {row_id: [] for row_id in paired}
        table_draws = []
        while len(table_draws) < iterations:
            draw = generator.choices(rounds, k=len(rounds))
            medians = {}
            for row_id, ratios in paired.items():
                drawn = [ratios[key] for key in draw if key in ratios]
                if not drawn:
                    break  # A row with no ratio in this draw: draw the iteration again.
                medians[row_id] = median(drawn)
            else:
                for row_id, value in medians.items():
                    row_draws[row_id].append(value)
                table_draws.append(geomean(medians.values()))
        result["rows"].update((row_id, interval(values)) for row_id, values in row_draws.items())
        result["tables"][table] = interval(table_draws)
    return result


def summary(rows, iterations=ITERATIONS, seed=SEED):
    intervals = bootstrap(rows, iterations, seed)
    result = {}
    for table, ids in tables(rows).items():
        if not ids:
            continue
        ratios = [rows[row_id]["ratio"] for row_id in ids]
        result[table] = {
            "geomean": geomean(ratios), "median": median(ratios),
            "interval": intervals["tables"].get(table),
            "rows": {row_id: {"ratio": rows[row_id]["ratio"],
                              "interval": intervals["rows"].get(row_id),
                              "rounds": len(rows[row_id]["rounds"] or {})} for row_id in ids},
        }
    return result


def overlap(left, right):
    return left is None or right is None or (left[0] <= right[1] and right[0] <= left[1])


def text(after, before=None):
    def span(interval):
        return f" [{interval[0]:.3f}, {interval[1]:.3f}]" if interval else ""

    earlier_rows = {row_id: row for entry in (before or {}).values()
                    for row_id, row in entry["rows"].items()}
    lines = []
    for table, entry in after.items():
        lines.append(f"{TABLE_TITLES[table]}: geomean {entry['geomean']:.3f}"
                     f"{span(entry['interval'])}, median {entry['median']:.3f}, "
                     f"{len(entry['rows'])} rows")
        for row_id, row in entry["rows"].items():
            line = f"  {row_id} {row['ratio']:.3f}{span(row['interval'])} ({row['rounds']} rounds)"
            earlier = earlier_rows.get(row_id)
            if before is not None:
                if earlier is None:
                    line += "; before: not measured"
                else:
                    verdict = ("no change" if overlap(row["interval"], earlier["interval"])
                               else "moved")
                    line += f"; before {earlier['ratio']:.3f}{span(earlier['interval'])}: {verdict}"
            lines.append(line)
    return "\n".join(lines)


def arguments():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("linux")
    parser.add_argument("breenix")
    parser.add_argument("--before", nargs=2, metavar=("LINUX", "BREENIX"))
    parser.add_argument("--iterations", type=int, default=ITERATIONS)
    parser.add_argument("--seed", type=int, default=SEED)
    return parser


def main(argv=None):
    args = arguments().parse_args(argv)
    after = summary(load(args.linux, args.breenix), args.iterations, args.seed)
    before = (summary(load(*args.before), args.iterations, args.seed) if args.before else None)
    print(text(after, before))


if __name__ == "__main__":
    main()
