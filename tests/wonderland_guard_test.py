"""The Wonderland import guard on this tree: scripts/wonderland-import.py --check.

userland/Cargo.toml must be Breenix Wonderland's part followed by Breenix's overlay,
userland/Cargo.lock must be current, and, once userland/WONDERLAND pins a commit, every
imported path must be that commit's.
"""

from pathlib import Path
import subprocess
import sys
import unittest

ROOT = Path(__file__).resolve().parents[1]


class WonderlandGuardTest(unittest.TestCase):
    def test_this_tree_passes_the_guard(self):
        result = subprocess.run([sys.executable, ROOT / "scripts/wonderland-import.py", "--check"],
                                cwd=ROOT, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)


if __name__ == "__main__":
    unittest.main()
