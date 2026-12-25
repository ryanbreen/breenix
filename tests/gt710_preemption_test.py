"""Check native owner lock custody across nesting and early return."""
import unittest

from gt710_gr_live_unwind_test import item
from gt710_synthetic import ROOT, run_gpu_host_test


class NativePreemption(unittest.TestCase):
    def test_session_and_pramin_pin_the_holder(self):
        native = ROOT / 'kernel/src/gpu/gk208'
        for path, name in [('mod.rs', 'PRAMIN_LOCK'), ('ce/process.rs', 'SESSION')]:
            with self.subTest(lock=name):
                source = (native / path).read_text()
                self.assertRegex(source, rf'(?m)^static {name}:\s*(?:super::)*lock::Mutex<')
        # The host seam records entry and release of the guard. Check that the
        # kernel's guard pins the holder, rather than substituting a bare lock.
        panic = (ROOT / 'kernel/src/gpu/panic.rs').read_text()
        self.assertIn('per_cpu::preemption_hold()', item(panic, 'impl Access {'))
        self.assertIn('per_cpu::preemption_release()', item(panic, 'impl Drop for Access {'))
        run_gpu_host_test('gk208_owner_lock')


if __name__ == '__main__':
    unittest.main()
