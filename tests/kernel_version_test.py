"""Run the kernel build script's version tests on the host."""

from pathlib import Path
import subprocess
import tempfile
import unittest


class KernelVersionTest(unittest.TestCase):
    def test_version_fields(self):
        source = Path(__file__).resolve().parents[1] / "kernel" / "build.rs"
        with tempfile.TemporaryDirectory() as directory:
            binary = Path(directory) / "kernel-build-test"
            subprocess.run(
                ["rustc", "--edition=2021", "-Dwarnings", "--test", source, "-o", binary],
                check=True,
            )
            subprocess.run([binary], check=True)


if __name__ == "__main__":
    unittest.main()
