"""Drive runner wait and checkpoint supervision with a deterministic clock."""
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


class Supervision(unittest.TestCase):
    def test_production_boundary(self):
        with tempfile.TemporaryDirectory() as tmp:
            binary = Path(tmp) / 'check'
            subprocess.run(['rustc', '--edition=2021', '--test', '-Dwarnings',
                            str(ROOT / 'tests/fixtures/screen_supervision.rs'), '-o', str(binary)], check=True)
            subprocess.run([str(binary), '--test-threads=1'], check=True, timeout=10)


if __name__ == '__main__':
    unittest.main()
