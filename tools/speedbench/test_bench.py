import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import bench


def pair(ours, ref):
    return {"ours": {"wall": ours, "cpu": ours}, "ref": {"wall": ref, "cpu": ref}}


class BenchTest(unittest.TestCase):
    def test_reference_first_pair(self):
        data = "110 120\n0.1 0.2\n800000\n0.2 0.3\n400000\n"
        result = bench.parse(data, "R")
        self.assertEqual(result["ratio"], 0.5)
        self.assertEqual(result["ours_cpu"], 0.5)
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
        for ours, bar in ((1.0001, "pass"), (1.2, "pass"), (1.2001, "miss")):
            result = bench.summary([pair(ours, 1)] * 5, 100, 100)
            self.assertEqual(result["bar"], bar, ours)
        # A median inside the bar does not pass when the interval crosses it.
        wide = [pair(1.1, 1)] * 3 + [pair(1.3, 1)] * 2
        result = bench.summary(wide, 100, 100)
        self.assertEqual((result["ratio"], result["bar"]), (1.1, "miss"))

    def test_one_minute_load(self):
        with patch("bench.subprocess.check_output", return_value="{ 9.00 14.00 12.00 }"):
            self.assertEqual(bench.load_gate(), 9)
        with patch("bench.subprocess.check_output", return_value="{ 9.01 1.00 2.00 }"):
            with self.assertRaisesRegex(ValueError, "9.01"):
                bench.load_gate()

    def test_wrong_bytes_rejected_before_timing(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            source = root / "source"
            source.write_bytes(b"unsafe\nsafe\n")
            # Both programs exit successfully and produce different bytes.
            run = subprocess.run(["bash", bench.WORKER, source, "/usr/bin/head", "/usr/bin/tail",
                                  "grep", "O", "-1"], cwd=root, capture_output=True)
            self.assertNotEqual(run.returncode, 0)
            self.assertIn(b"grep output mismatch", run.stderr)
            self.assertEqual(run.stdout, b"")

    def test_wrong_bytes_rejected_during_timing(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            source = root / "source"
            source.write_bytes(b"good\n")
            # Skip /dev/null, then corrupt only the first timed file, keeping its size.
            candidate = root / "tool"
            candidate.write_text(
                "#!/bin/sh\n"
                "test -f /dev/stdout || exit 0\n"
                "printf x >>calls\n"
                'if [ "$(cat calls)" = xxx ]; then echo oops; else cat; fi\n'
            )
            candidate.chmod(0o755)
            run = subprocess.run(["bash", bench.WORKER, source, candidate, "/bin/cat",
                                  "grep", "RO"], cwd=root, capture_output=True)
            self.assertNotEqual(run.returncode, 0)
            self.assertIn(b"timed candidate output mismatch", run.stderr)
            self.assertEqual((root / "calls").read_bytes(), b"xxx")
