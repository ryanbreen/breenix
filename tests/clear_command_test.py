"""Check clear's exact stdout bytes using a native build of its package."""
import os
from pathlib import Path
import subprocess
import sys
import unittest

ROOT = Path(__file__).resolve().parents[1]


class ClearCommandTest(unittest.TestCase):
    def test_writes_home_display_and_scrollback_sequences(self):
        self.assertTrue((ROOT / 'userland/clear/Cargo.toml').is_file(), 'clear command is missing')
        # Cargo builds the clear package with its library and dependencies, as the
        # host checks do, and host_safety refuses a closure that includes libbreenix.
        # clear reads $TERM's description; the suite's cases name the same terminal.
        result = subprocess.run(
            [sys.executable, '../scripts/host_safety.py', 'run', '-p', 'clear', '--bin', 'clear',
             '--offline', '--locked', '--quiet', '-j', '8'],
            cwd=ROOT / 'userland', env={**os.environ, 'TERM': 'xterm-256color'},
            capture_output=True, timeout=600)
        self.assertEqual(result.returncode, 0, result.stderr.decode(errors='replace'))
        self.assertEqual(result.stdout, b'\x1b[H\x1b[2J\x1b[3J')


if __name__ == '__main__':
    unittest.main()
