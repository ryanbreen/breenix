#!/usr/bin/env python3
"""Force the PCI block driver's admission, publication and flush interleavings."""
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


class VirtioBlkPciDriver(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        directory = tempfile.TemporaryDirectory(prefix="virtio-blk-pci-")
        cls.addClassCleanup(directory.cleanup)
        cls.model = Path(directory.name) / "model"
        subprocess.run(
            ["rustc", "--edition=2021", "--test", "-O",
             str(ROOT / "tests/fixtures/virtio_blk_pci_host.rs"), "-o", str(cls.model)],
            check=True, timeout=120,
        )

    def run_case(self, name):
        result = subprocess.run(
            [str(self.model), "pci_interleaving"], env={**os.environ, "VIRTIO_PCI_CASE": name},
            capture_output=True, text=True, timeout=60,
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("1 passed", result.stdout)

    def test_fsync_after_a_write_another_caller_published(self):
        self.run_case("shared_publish")

    def test_a_waiting_flush_is_not_overtaken(self):
        self.run_case("flush_turn")

    def test_the_next_free_chain_slot_is_the_waiting_flushs(self):
        self.run_case("flush_slot")

    def test_contended_write_survives_refused_waiter_allocation(self):
        self.run_case("write_under_refusal")

    def test_a_killed_commit_keeps_its_place_and_a_plain_write_leaves(self):
        self.run_case("killed_commit")

    def test_a_stopped_queue_wakes_range_and_chain_writers(self):
        self.run_case("stop_wakes_writers")

    def test_a_broken_used_ring_wakes_range_and_chain_writers(self):
        self.run_case("broken_ring_wakes_writers")

    def test_a_scsi_disk_loses_nothing_silently(self):
        self.run_case("scsi_disk")

    def test_disks_with_blocks_of_4096_bytes(self):
        self.run_case("blocks_of_4096")


if __name__ == "__main__":
    unittest.main()
