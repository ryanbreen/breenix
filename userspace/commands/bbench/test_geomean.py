#!/usr/bin/env python3
"""geomean.py: the headline is the OS table's geomean of paired medians, other tables
stay out of it, and each row has a table (DEV-311(3)).

Defects these catch: a new row with no table silently left out of every geomean; a
user-space or phase row leaking into the headline; a throughput ratio not inverted;
a bootstrap whose interval does not hold its own point estimate or changes run to run.
"""
import json
import math
from pathlib import Path
import tempfile
import unittest

import geomean
from tables import COMPUTE, OS, PHASES, ROWS, TABLE_OF, UNMATCHED


def write_pair(directory, rows, paired=True, version=1):
    """Write a series pair. `rows` maps a row id to its round ratios (paired) or to
    (linux median, breenix median, better) (unpaired)."""
    linux = {"id": "s-linux", "rows": []}
    breenix = {"id": "s-breenix", "note": "", "rows": []}
    sidecar_rows = {}
    provenance = {"probeVersion": version}
    for row_id, value in rows.items():
        if paired:
            ratio = geomean.median(value)
            sidecar_rows[row_id] = {"median": ratio, "pairs": {str(i + 1): r for i, r in enumerate(value)}}
            breenix["rows"].append({"id": row_id, "state": "measured",
                                    "reason": f"Paired median vs s-linux: {ratio}"})
        else:
            left, right, better = value
            linux["rows"].append({"id": row_id, "state": "measured", "median": left, "better": better})
            breenix["rows"].append({"id": row_id, "state": "measured", "median": right, "better": better})
    if paired:
        breenix["note"] = "Paired rounds alternate which guest leads. Rest of note."
        provenance["paired"] = {"linuxSeries": "s-linux", "rows": sidecar_rows}
        (directory / "s-breenix.provenance.json").write_text(json.dumps(
            {"provenance": provenance}))
        (directory / "s-linux.provenance.json").write_text(json.dumps(
            {"provenance": {"probeVersion": version}}))
    (directory / "s-linux.series.json").write_text(json.dumps(linux))
    (directory / "s-breenix.series.json").write_text(json.dumps(breenix))
    return directory / "s-linux.series.json", directory / "s-breenix.series.json"


class GeomeanTest(unittest.TestCase):
    def test_every_row_reports_in_one_table(self):
        self.assertEqual(set(TABLE_OF), {row.id for row in ROWS})
        # One row per distinct measurement: the map-and-touch window holds the other two.
        self.assertEqual(TABLE_OF["memory.driver-map-touch"], OS)
        self.assertEqual(TABLE_OF["memory.driver-touch"], PHASES)
        self.assertEqual(TABLE_OF["ssh.aes256-gcm-o3"], COMPUTE)

    def test_headline_is_the_os_rows_geomean_of_paired_medians(self):
        rounds = {"process.getpid": [1.2, 1.3, 1.25], "disk.fsync": [0.3, 0.35, 0.32],
                  "memory.driver-touch": [5.0, 5.0, 5.0], "ssh.aes256-gcm-o3": [0.07, 0.08, 0.075]}
        with tempfile.TemporaryDirectory() as temp:
            paths = write_pair(Path(temp), rounds)
            first = geomean.summary(geomean.load(*paths), iterations=2000)
            again = geomean.summary(geomean.load(*paths), iterations=2000)
        self.assertEqual(first, again)
        os_table = first[OS]
        self.assertEqual(set(os_table["rows"]), {"process.getpid", "disk.fsync"})
        self.assertAlmostEqual(os_table["geomean"], math.sqrt(1.25 * 0.32))
        low, high = os_table["interval"]
        self.assertLessEqual(low, os_table["geomean"])
        self.assertLessEqual(os_table["geomean"], high)
        self.assertAlmostEqual(first[COMPUTE]["geomean"], 0.075)
        self.assertEqual(first[COMPUTE]["rows"]["ssh.aes256-gcm-o3"]["interval"], (0.07, 0.08))
        # Separated intervals move a row; overlapping ones do not.
        self.assertIn("process.getpid 1.250 [1.200, 1.300] (3 rounds); before 0.320 "
                      "[0.300, 0.350]: moved",
                      geomean.text(first, {OS: {"rows": {"process.getpid": os_table["rows"]["disk.fsync"]}}}))

    def test_headline_rows_run_matched_user_code_to_the_end_of_their_work(self):
        # Reclassify the matched measurements, preserving old headlines and
        # allowing a before/after comparison across the changed table assignment.
        rounds = {"process.fork-exec": [2.0], "disk.walk": [2.0]}
        with tempfile.TemporaryDirectory() as temp:
            directory = Path(temp)
            before = geomean.summary(geomean.load(*write_pair(directory, rounds)), iterations=10)
            after = geomean.summary(geomean.load(*write_pair(directory, rounds, version=2)), iterations=10)
        self.assertEqual(set(before[UNMATCHED]["rows"]), set(rounds))
        self.assertEqual(set(after[OS]["rows"]), set(rounds))
        self.assertIn("disk.walk 2.000 [2.000, 2.000] (1 rounds); before 2.000 "
                      "[2.000, 2.000]: no change", geomean.text(after, before))
        self.assertEqual(TABLE_OF["disk.walk-teardown"], OS)
        fields = {row.id: row.fields for row in ROWS}
        self.assertEqual(fields["memory.driver-map-touch"], ("map_ns", "touch_ns", "unmap_ns"))

    def test_a_sparse_row_in_another_table_leaves_the_headline_interval_alone(self):
        # #3640 review: three rows of another table, measured in rounds 1, 2 and 3
        # respectively, made the bootstrap redraw until a draw held rounds 1, 2 and 3,
        # collapsing the OS interval from [1, 4] to [2, 2].
        alone = {"process.getpid": {"ratio": 2, "rounds": {"1": 1, "2": 2, "3": 4}}}
        sparse = {**alone, **{row_id: {"ratio": 0.1, "rounds": {str(number): 0.1}}
                              for number, row_id in enumerate(
                                  ("ssh.aes256-gcm-oz", "ssh.aes256-gcm-o3", "ssh.hmac-sha256-oz"), 1)}}
        expected = geomean.summary(alone, iterations=2000)[OS]
        self.assertEqual(expected["interval"], (1, 4))
        self.assertEqual(geomean.summary(sparse, iterations=2000)[OS], expected)

    def test_unpaired_ratios_invert_throughput(self):
        rows = {"process.getpid": (100.0, 80.0, "lower"),
                "network.tcp-guest-to-host": (900.0, 1000.0, "higher")}
        with tempfile.TemporaryDirectory() as temp:
            loaded = geomean.load(*write_pair(Path(temp), rows, paired=False))
        self.assertAlmostEqual(loaded["process.getpid"]["ratio"], 0.8)
        self.assertAlmostEqual(loaded["network.tcp-guest-to-host"]["ratio"], 0.9)
        self.assertIsNone(geomean.summary(loaded)[OS]["interval"])


if __name__ == "__main__":
    unittest.main()
