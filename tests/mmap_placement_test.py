"""Run the kernel's address selection on the host with counted VMA reads."""

from pathlib import Path
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]


class MmapPlacement(unittest.TestCase):
    def test_kernel_placement(self):
        common = (ROOT / "kernel/src/syscall/memory_common.rs").read_text()
        self.assertIn('#[path = "mmap_placement.rs"]\nmod mmap_placement;', common)
        source = (ROOT / "tests/fixtures/mmap_placement.rs").read_text().replace("@ROOT@", str(ROOT))
        with tempfile.TemporaryDirectory(prefix="breenix-mmap-placement-") as tmp:
            fixture = Path(tmp) / "placement.rs"
            binary = fixture.with_suffix("")
            fixture.write_text(source)
            subprocess.run(
                ["rustc", "--edition=2021", "-Dwarnings", "--test", str(fixture), "-o", str(binary)],
                check=True, timeout=30,
            )
            run = subprocess.run([binary], capture_output=True, text=True, timeout=10)
            self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
            self.assertIn("2 passed", run.stdout)


if __name__ == "__main__":
    unittest.main()
