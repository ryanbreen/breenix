"""Check clear's exact stdout bytes using a native build of its package."""
import json
import os
from pathlib import Path
import subprocess
import sys
import unittest

ROOT = Path(__file__).resolve().parents[1]


class ClearCommandTest(unittest.TestCase):
    def test_writes_home_display_and_scrollback_sequences(self):
        userland = ROOT / 'userland'
        self.assertTrue((userland / 'clear/Cargo.toml').is_file(), 'clear command is missing')
        # host_safety refuses a closure that includes libbreenix on the hosts where it
        # guards native execution, as its own run path does.
        if sys.platform == 'darwin' or sys.platform.startswith('freebsd'):
            subprocess.run([sys.executable, '../scripts/host_safety.py', 'check', '-p', 'clear'],
                           cwd=userland, check=True, timeout=600)
        # Cargo builds the package with its library and dependencies, warnings denied,
        # in a target directory of its own so the flags leave the shared build's cache alone.
        build = subprocess.run(
            ['cargo', 'build', '-p', 'clear', '--bin', 'clear', '--offline', '--locked', '--quiet',
             '-j', '8', '--message-format=json-render-diagnostics'],
            cwd=userland, capture_output=True, timeout=600,
            env={**os.environ, 'RUSTFLAGS': '-Dwarnings',
                 'CARGO_TARGET_DIR': str(ROOT / 'target/clear-command-test')})
        self.assertEqual(build.returncode, 0, build.stderr.decode(errors='replace'))
        executables = [message['executable'] for message in map(json.loads, build.stdout.splitlines())
                       if message['reason'] == 'compiler-artifact' and message.get('executable')
                       and message['target']['name'] == 'clear']
        self.assertEqual(len(executables), 1, executables)
        # clear reads $TERM's description; the suite's cases name the same terminal.
        try:
            result = subprocess.run([executables[0]], env={**os.environ, 'TERM': 'xterm-256color'},
                                    capture_output=True, timeout=5)
        except subprocess.TimeoutExpired:
            self.fail('clear ran longer than five seconds')
        self.assertEqual(result.returncode, 0, result.stderr.decode(errors='replace'))
        self.assertEqual(result.stdout, b'\x1b[H\x1b[2J\x1b[3J')


if __name__ == '__main__':
    unittest.main()
