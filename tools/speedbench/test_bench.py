import os
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import bench


def pair(ours, ref):
    return {"ours": {"wall_us": ours, "cpu_ms": ours}, "ref": {"wall_us": ref, "cpu_ms": ref}}


class BenchTest(unittest.TestCase):
    def test_reference_first_pair(self):
        data = "110 120\n0.100 0.200\n800000\n0.200 0.300\n400000\n"
        result = bench.parse(data, "R")
        self.assertEqual(result["ratio"], 0.5)
        self.assertEqual((result["ours_cpu_ms"], result["ours_wall_us"]), (500, 400000))
        self.assertEqual(result["size_ratio"], 110 / 120)
        with self.assertRaises(ValueError):
            bench.parse(data, "RO")

    def test_paired_interval_and_size(self):
        # Ratio of medians would be 1, but two of the three ratios are 0.5.
        samples = [pair(1, 2), pair(2, 4), pair(3, 1)]
        result = bench.summary(samples, 100, 100)
        self.assertEqual(result["ratio"], 0.5)
        self.assertEqual(result["ci"], [0.5, 3])
        self.assertEqual(result["bar"], "miss")
        exact = [pair(1, 1)] * 5
        self.assertEqual(bench.summary(exact, 101, 100)["bar"], "pass")
        self.assertEqual(bench.summary(exact, 102, 100)["bar"], "miss")

    def test_speed_bar_is_the_unrounded_upper_endpoint(self):
        for ours, bar in ((10001, "pass"), (12000, "pass"), (12001, "miss")):
            result = bench.summary([pair(ours, 10000)] * 5, 100, 100)
            self.assertEqual(result["bar"], bar, ours)
        # A median inside the bar does not pass when the interval crosses it.
        wide = [pair(11, 10)] * 3 + [pair(13, 10)] * 2
        result = bench.summary(wide, 100, 100)
        self.assertEqual((result["ratio"], result["bar"]), (1.1, "miss"))

    def test_one_minute_load(self):
        with patch("bench.subprocess.check_output", return_value="{ 9.00 14.00 12.00 }"):
            self.assertEqual(bench.load_gate(), 9)
        with patch("bench.subprocess.check_output", return_value="{ 9.01 1.00 2.00 }"):
            with self.assertRaisesRegex(ValueError, "9.01"):
                bench.load_gate()

    def test_decisions_at_the_exact_boundaries(self):
        # The quotients of these microseconds round to the wrong side as seconds.
        for ours, ref, gap, bar in (
                (149270, 135700, False, "pass"), (149271, 135700, True, "pass"),
                (120024, 100020, True, "pass"), (120025, 100020, True, "miss")):
            for count in (15, 16, 31):
                result = bench.summary([pair(ours, ref)] * count, 100, 100)
                self.assertEqual((result["gap"], result["bar"]), (gap, bar), (ours, ref, count))
        # The lower bound must exceed 1.00, and equality does not.
        even = [pair(100, 100)] * 7 + [pair(130, 100)] * 8
        self.assertEqual(bench.summary(even, 100, 100)["ci"][0], 1)
        self.assertFalse(bench.summary(even, 100, 100)["gap"])

    def work(self, root, candidate, reference, order, *args, env=None):
        (root / "data").mkdir()
        (root / "data/source").write_bytes(b"unsafe\nsafe\n")
        return subprocess.run(["bash", bench.WORKER, root / "data", candidate, reference, "filter",
                               order, *args], cwd=root, capture_output=True,
                              env=dict(os.environ, SB_DATA="source", **(env or {})))

    def test_wrong_bytes_rejected_before_timing(self):
        with tempfile.TemporaryDirectory() as directory:
            # Both programs exit successfully and produce different bytes.
            run = self.work(Path(directory), "/usr/bin/head", "/usr/bin/tail", "O", "-1")
            self.assertNotEqual(run.returncode, 0)
            self.assertIn(b"filter output mismatch", run.stderr)
            self.assertEqual(run.stdout, b"")

    def test_wrong_bytes_rejected_during_timing(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            # Corrupt only the first timed file, keeping its size.
            candidate = root / "tool"
            candidate.write_text(
                f"#!/bin/sh\nprintf x >>{root}/calls\n"
                f'if [ "$(cat {root}/calls)" = xxx ]; then echo oopsie; echo oops; else cat; fi\n'
            )
            candidate.chmod(0o755)
            run = self.work(root, candidate, "/bin/cat", "RO")
            self.assertNotEqual(run.returncode, 0)
            self.assertIn(b"timed candidate output mismatch", run.stderr)
            self.assertEqual((root / "calls").read_bytes(), b"xxx")

    def test_only_the_command_runs_between_the_clock_reads(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            # Bash reports its commands here, with the redirections they open.
            (root / "trace").write_text(
                f"set -T\ntrap 'echo \"$BASH_COMMAND\" >>{root}/log' DEBUG\n")
            run = self.work(root, "/bin/cat", "/bin/cat", "O", env={"BASH_ENV": str(root / "trace")})
            self.assertEqual(run.returncode, 0, run.stderr)
            regions, region = [], None
            for line in (root / "log").read_text().splitlines():
                if line == "start=$EPOCHREALTIME":
                    region = []
                elif line == "end=$EPOCHREALTIME":
                    regions.append(region)
                    region = None
                elif region is not None:
                    region.append(line)
            # Bash names the function call, its body, and the one command.
            for region in regions:
                self.assertEqual(set(region), {'"$run"', '"$tool" "${args[@]}"'})
            self.assertEqual(len(regions), 6)


if __name__ == "__main__":
    unittest.main()
