#!/usr/bin/env python3
"""A lost AHCI completion notification fails the run that printed it.

The slot-0 driver's interrupt completion, lost-notification resolution,
timeout retirement and port recovery are driven on hardware by the R240
files-io suite's disk cases (sync/sync, mmap/msync-disk, mmap/fsync-disk,
mmap/fdatasync-disk), whose diskChecks read the written bytes back from the
physical disk before any filesystem mount. These cases pin the scorers'
refusal of the driver's AHCI_LOST_NOTIFICATION line (DEV-359(4)(b)).
"""

from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

from suite_verdict_test import FIXTURES, MANIFEST, SCORER

ROOT = Path(__file__).resolve().parents[1]
LOST_NOTIFICATION = "AHCI_LOST_NOTIFICATION port=0 token=51849 CI=0x0 IS=0x21 TFD=0x50 HBA_IS=0x1\n"


class AhciCompletion(unittest.TestCase):
    def test_lost_notification_refuses_an_otherwise_passing_suite(self):
        passing = (FIXTURES / "all-pass.txt").read_text()
        with tempfile.TemporaryDirectory() as directory:
            serial = Path(directory) / "serial.txt"
            serial.write_text(passing)
            self.assertTrue(SCORER.verdict(MANIFEST, serial, [serial])[0])
            serial.write_text(passing + LOST_NOTIFICATION)
            ok, detail = SCORER.verdict(MANIFEST, serial, [serial])
            self.assertFalse(ok, detail)
            self.assertIn("AHCI_LOST_NOTIFICATION", detail)

    def test_lost_notification_refuses_a_testing_kernel_capture(self):
        import json

        with patch.object(sys, "path", [str(ROOT / "scripts/metal"), *sys.path]):
            import metal_score

        def read(name):
            return json.loads((ROOT / name.removeprefix("definition/")).read_text())

        with tempfile.TemporaryDirectory() as directory, patch.object(
            metal_score, "tests_verdict", return_value=(True, "complete test report")
        ):
            capture = Path(directory)
            (capture / "events.jsonl").write_text("")
            serial = capture / "serial.txt"
            start = "[init] boot\n"
            done = "USERSPACE TEST REPORT DONE\n"
            serial.write_text(start + done)
            verdict = metal_score.score_tests(capture, {}, read)
            self.assertTrue(verdict["testReport"]["passed"])
            serial.write_text(start + LOST_NOTIFICATION + done)
            verdict = metal_score.score_tests(capture, {}, read)
            self.assertEqual(
                verdict["testReport"], {"passed": False, "reason": "fatal kernel output"}
            )


if __name__ == "__main__":
    unittest.main()
