"""The direct query agrees with the proc snapshot and has bounded work."""
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


class OutcomeQuery(unittest.TestCase):
    def test_production_boundary(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp)
            binary = path / 'check'
            subprocess.run(['rustc', '--edition=2021', '--crate-name', 'input_abi', '--crate-type', 'rlib',
                            str(ROOT / 'libs/input-abi/src/lib.rs'), '--out-dir', str(path)], check=True)
            subprocess.run(['rustc', '--edition=2021', '--test', '-Dwarnings',
                            '--extern', f'input_abi={path / "libinput_abi.rlib"}',
                            str(ROOT / 'tests/fixtures/input_stream_host.rs'), '-o', str(binary)], check=True)
            subprocess.run([str(binary), '--test-threads=1', 'lookup_work_and_proc_equivalence'], check=True)


if __name__ == '__main__':
    unittest.main()
