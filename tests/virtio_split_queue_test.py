#!/usr/bin/env python3
"""The shared split virtqueue against a device that reads and writes its rings.

This drives the production kernel/src/drivers/virtio/queue.rs on the host (Virtio 1.0, 2.4).
"""

from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "kernel/src/drivers/virtio"
FIXTURE = ROOT / "tests/fixtures/virtio_split_queue.rs"


class SplitQueue(unittest.TestCase):
    def test_the_production_queue_against_a_device(self):
        queue = (SOURCE / "queue.rs").read_text()
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory)
            # The build host need not be an x86-64 machine.
            (path / "queue.rs").write_text(queue.replace('#[cfg(target_arch = "x86_64")]\n', ""))
            for name in ("queue_layout.rs", "blk_queue.rs"):
                (path / name).write_text((SOURCE / name).read_text())
            (path / "line.rs").write_text((ROOT / "kernel/src/sync/line.rs").read_text())
            (path / "host.rs").write_text(FIXTURE.read_text())
            subprocess.run(["rustc", "--edition=2021", "--test", str(path / "host.rs"), "-o", str(path / "host")],
                           check=True, timeout=60)
            subprocess.run([str(path / "host")], check=True, timeout=30)


if __name__ == "__main__":
    unittest.main()
