"""Drive the production target bind with scripted GPU completions."""
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


class ConsoleBindingFence(unittest.TestCase):
    def test_production_boundary(self):
        with tempfile.TemporaryDirectory() as tmp:
            binary = Path(tmp) / 'check'
            subprocess.run(['rustc', '--edition=2021', '--test', '-Dwarnings',
                            str(ROOT / 'tests/fixtures/console_binding_fence.rs'), '-o', str(binary)], check=True)
            subprocess.run([str(binary), '--test-threads=1'], check=True)


if __name__ == '__main__':
    unittest.main()
