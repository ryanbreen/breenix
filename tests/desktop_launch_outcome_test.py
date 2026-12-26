"""Execute launch-each's post-attach path with a still-running System Check."""
from pathlib import Path
import os
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


class LaunchOutcome(unittest.TestCase):
    def test_system_check_completes_before_clean_close(self):
        with tempfile.TemporaryDirectory(prefix='desktop-outcome-') as tmp:
            path = Path(tmp)
            (path / 'Cargo.toml').write_text(f'[package]\nname="desktop-outcome"\nversion="0.0.0"\nedition="2021"\n[dependencies]\nlibjson={{path="{ROOT}/libs/libjson"}}\n[[bin]]\nname="desktop-outcome"\npath={str(ROOT / "tests/fixtures/desktop_launch_outcome.rs")!r}\n')
            result = subprocess.run(['cargo', 'run', '--offline', '--quiet',
                                     '--manifest-path', str(path / 'Cargo.toml')],
                                    env=dict(os.environ, CARGO_BUILD_JOBS='1', RUSTFLAGS='-Dwarnings'),
                                    capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)


if __name__ == '__main__':
    unittest.main()
