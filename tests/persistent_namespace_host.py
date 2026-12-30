#!/usr/bin/env python3
"""Exercise production filesystem ancestry. The registration of a generation mount is a test
of tools/vfs-host-tests (mount_table_tests)."""
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


class PersistentNamespace(unittest.TestCase):
    def test_native_and_bound_ancestry(self):
        with tempfile.TemporaryDirectory(prefix="persistent-namespace-") as temp:
            probe = Path(temp) / "namespace"
            subprocess.run(
                ["rustc", "--edition=2021", "--test", "-Dwarnings",
                 str(ROOT / "tests/fixtures/persistent_namespace.rs"), "-o", str(probe)],
                check=True, timeout=30,
            )
            result = subprocess.run([str(probe)], capture_output=True, text=True, timeout=10)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            # Six here, and the eight of the attrs module it includes.
            self.assertIn(" 14 passed", result.stdout)


if __name__ == "__main__":
    unittest.main()
