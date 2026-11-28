"""Check complete PRAMIN reads, their bank cost, and the production pair seam."""
import unittest

from gt710_gr_live_unwind_test import item
from gt710_synthetic import ROOT, run_gpu_host_test


class ProbeStartup(unittest.TestCase):
    def test_snapshot_reads_each_byte_with_bank_scaled_selector_cost(self):
        # The live adapter must use the same two-word Access default exercised
        # by the register model. A manual MMIO implementation needs its own test.
        source = (ROOT / 'kernel/src/gpu/gk208/mod.rs').read_text()
        adapter = item(source, 'impl memory::Access for Registers')
        self.assertNotIn('fn read_pair', adapter)
        run_gpu_host_test('gk208_pramin')


if __name__ == '__main__':
    unittest.main()
