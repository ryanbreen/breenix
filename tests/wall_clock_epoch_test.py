"""Drive the x86 coarse wall clock with a timer started after calibration."""
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


class WallClockEpochTest(unittest.TestCase):
    def test_coarse_wall_time_advances_across_a_read(self):
        host = subprocess.check_output(["rustc", "-vV"], text=True).split("host: ")[1].splitlines()[0]
        target = "x86_64-" + host.split("-", 1)[1]
        with tempfile.TemporaryDirectory() as tmp:
            binary = Path(tmp) / "check"
            subprocess.run(["rustc", "--edition=2021", "-Dwarnings", "--target", target,
                            str(ROOT / "tests/fixtures/wall_clock_epoch.rs"), "-o", str(binary)],
                           cwd=ROOT, check=True, timeout=30)
            subprocess.run([str(binary)], capture_output=True, text=True, check=True, timeout=5)


if __name__ == "__main__":
    unittest.main()
