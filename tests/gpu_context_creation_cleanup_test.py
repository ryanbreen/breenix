"""Interrupted context creation must not unref internal resources never created."""
from pathlib import Path
import unittest

from gpu_context_sync_lifetime_test import run_retire_fixture

ROOT = Path(__file__).resolve().parents[1]


class CreationCleanup(unittest.TestCase):
    def test_partial_creation_retires_only_acknowledged_resources(self):
        # Context creation registers its internal resources through this production step.
        source = (ROOT / 'kernel/src/gpu/mod.rs').read_text()
        creation = source.split('fn create_context_with_requirements(', 1)[1].split('\nfn ', 1)[0]
        self.assertLess(creation.index('c.insert_resources(['),
                        creation.index('c.await_creation([vb, scratch, scratch_texture]);'))
        self.assertLess(creation.index('c.await_creation([vb, scratch, scratch_texture]);'),
                        creation.index('create_device_context('))
        run_retire_fixture(self, 'kill_after_first_resource_ack_does_not_reset_surviving_fronts')


if __name__ == '__main__':
    unittest.main()
