"""Replay BreenGL stage preparation and case custody through production display transitions."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from gt710_display_restore_test import fixture_source

ROOT = Path(__file__).resolve().parents[1]


class Scale2Ownership(unittest.TestCase):
    def test_runner_sequence(self):
        fixture = fixture_source(scripted_modes=True)
        fixture += f'\ninclude!({json.dumps(str(ROOT / "tests/fixtures/breengel_scale2_ownership.rs"))});\n'
        priority = ['taskpolicy', '-b'] if sys.platform == 'darwin' else []
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory)
            (path / 'case.rs').write_text(fixture)
            subprocess.run(priority + ['rustc', '--edition=2021', '--crate-name', 'gpu_abi',
                '--crate-type', 'rlib', str(ROOT / 'libs/gpu-abi/src/lib.rs'),
                '-o', str(path / 'libgpu_abi.rlib')], check=True)
            subprocess.run(priority + ['rustc', '--edition=2021', '--test', '-Dwarnings',
                '--extern', f'gpu_abi={path / "libgpu_abi.rlib"}', str(path / 'case.rs'),
                '-o', str(path / 'case')], check=True, env=dict(os.environ, BREENIX_SOURCE=str(ROOT)))
            subprocess.run([str(path / 'case'), 'breengel_', '--nocapture', '--test-threads=1'], check=True)


if __name__ == '__main__':
    unittest.main()
