#!/usr/bin/env python3
"""Drive the production NVMe writer through a busy gate and a synthetic CQ."""

import os
from pathlib import Path
import re
import subprocess
import tempfile
import unittest

from virtio_blk_mmio_driver_test import item


ROOT = Path(os.environ.get("NVME_DRIVER_ROOT") or Path(__file__).resolve().parents[1])
FIXTURE = Path(__file__).with_name("fixtures") / "nvme_write_admission_host.rs.in"


class NvmeWriteAdmission(unittest.TestCase):
    def test_contended_write_survives_refused_waiter_allocation(self):
        driver = ROOT / "kernel/src/drivers/nvme"
        source = (driver / "mod.rs").read_text()
        constants = [
            "PAGE_SIZE", "IO_QUEUE_DEPTH", "IO_QUEUE_ID", "NO_STATUS",
            "POLL_SPIN_NS", "POLL_SLEEP_NS", "IO_COMPLETION_TIMEOUT_NS",
            "EARLY_IO_COMPLETION_TIMEOUT_NS",
        ]
        methods = [
            "fn read32(", "fn write32(", "fn sq_doorbell(", "fn cq_doorbell(",
            "pub fn capacity(", "pub fn logical_bytes(", "pub fn blocks_per_command(",
            "fn drain_io_cq(", "fn next_completion_token(", "fn irq_completion_available(",
            "fn poll_io_completion(", "fn execute_io<'a>(", "fn check_range(",
            "pub fn write_sectors(",
        ]
        with tempfile.TemporaryDirectory(prefix="nvme-write-admission-") as directory:
            path = Path(directory)
            parts = [re.search(rf"^const {name}: [^;]+;", source, re.M)[0] for name in constants]
            parts.extend([
                "#[allow(dead_code)] // The model takes a write of any size.",
                f'#[path = "{driver / "identify.rs"}"] mod identify;',
                item(source, "struct DmaPage"),
                "#[derive(Default)] " + item(source, "struct Command"),
                item(source, "impl Command"),
                item(source, "fn completion_status("),
                item(source, "fn now_ns("),
                item(source, "fn io_timeout_ns("),
                item(source, "struct RequestGate"),
                item(source, "struct RequestGuard<'a>"),
                item(source, "impl RequestGate"),
                item(source, "impl RequestGuard<'_>"),
                item(source, "impl Drop for RequestGuard<'_>"),
                # Attachment fields and register constants outside this I/O path.
                '#[allow(dead_code)] ' + item(source, "pub struct NvmeController"),
                '#[allow(dead_code)] ' + item(source, "mod reg"),
                '#[allow(dead_code)] ' + item(source, "mod io_op"),
                "impl NvmeController {",
                *(item(source, method) for method in methods),
                "}",
            ])
            (path / "production.rs").write_text("\n".join(parts))
            (path / "block_wait_host.rs").symlink_to(FIXTURE.with_name("block_wait_host.rs"))
            (path / "block_wait.rs").symlink_to(driver.parent / "block_wait.rs")
            (path / "block").mkdir()
            (path / "block/read_failure.rs").symlink_to(ROOT / "kernel/src/block/read_failure.rs")
            (path / "model.rs").write_text(FIXTURE.read_text())
            model = path / "model"
            subprocess.run(
                ["rustc", "--edition=2021", "-Dwarnings", str(path / "model.rs"), "-o", str(model)],
                check=True, timeout=120,
            )
            # A killed writer leaves the queue, unless a commit's section holds it.
            for case in ("release", "wedge", "killed", "killed-then-chosen", "killed-commit"):
                with self.subTest(case=case):
                    result = subprocess.run([str(model), case], capture_output=True, text=True, timeout=10)
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)


if __name__ == "__main__":
    unittest.main()
