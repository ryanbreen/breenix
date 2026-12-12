"""Drive console owner paint and readback with a divergent legacy framebuffer."""
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


class ConsoleGpuOwner(unittest.TestCase):
    def test_production_boundary(self):
        with tempfile.TemporaryDirectory() as tmp:
            binary = Path(tmp) / 'check'
            subprocess.run(['rustc', '--edition=2021', '--test', '-Dwarnings',
                            str(ROOT / 'tests/fixtures/console_gpu_owner.rs'), '-o', str(binary)], check=True)
            subprocess.run([str(binary), '--test-threads=1'], check=True)


if __name__ == '__main__':
    unittest.main()
