#!/usr/bin/env python3
"""Exercise production filesystem ancestry and ext2 generation-mount registration."""
import os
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
            # Four here, and the eight of the attrs module it includes.
            self.assertIn(" 12 passed", result.stdout)

    def test_ext2_registers_generation_and_binds(self):
        case = "mount_table_tests::generation_root_hides_record_and_registers_shared_binds"
        result = subprocess.run(
            ["cargo", "test", "--manifest-path", "tools/vfs-host-tests/Cargo.toml",
             "--lib", case, "--", "--exact"],
            cwd=ROOT, env={**os.environ, "CARGO_BUILD_JOBS": "4"},
            capture_output=True, text=True, timeout=180,
        )
        self.assertEqual(result.returncode, 0, result.stderr + result.stdout)
        self.assertIn(f"test {case} ... ok", result.stdout)


if __name__ == "__main__":
    unittest.main()
