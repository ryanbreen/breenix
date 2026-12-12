"""Run the native fence cases against the VirGL host device fixture."""
import os
from pathlib import Path
import subprocess
import unittest

ROOT = Path(__file__).resolve().parents[1]


class NativeFence(unittest.TestCase):
    def test_queue_order_and_backpressure(self):
        result = subprocess.run(
            ["cargo", "test", "-j", "4",
             "--manifest-path", "tools/gpu-host-tests/Cargo.toml",
             "--test", "resource_unref", "native_fence_", "--", "--test-threads=1"],
            cwd=ROOT, env={**os.environ, "RUSTFLAGS": "-Dwarnings"},
            text=True, capture_output=True,
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        for case in ("follows_queue_order", "backpressure_keeps_the_request_unchanged"):
            self.assertIn(f"test virgl::resource_unref_check::native_fence_{case} ... ok",
                          result.stdout)


if __name__ == "__main__":
    unittest.main()
