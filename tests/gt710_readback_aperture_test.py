"""The startup CE reader must use the relocated logical-console BAR mapping."""
import unittest

from gt710_gr_live_unwind_test import item
from gt710_synthetic import ROOT, run_gpu_host_test

class ReadbackAperture(unittest.TestCase):
    def test_reader_uses_current_table_and_bar_base(self):
        source = (ROOT / 'kernel/src/gpu/gk208/ce/readback.rs').read_text()
        reader = source[source.index('impl Reader {'):source.index('    pub(in crate::gk208) fn image(')]
        self.assertIn('bar1-table', reader)
        self.assertIn('let pte = table + (SLOT / 4096) * 8', reader)
        self.assertIn('native::console_bar_offset(console, displacement)', reader)
        self.assertIn('let bar = console.pointer - console_offset', reader)
        self.assertNotIn('let pte = native + 0x4000', reader)
        native = (ROOT / 'kernel/src/gpu/gk208/native.rs').read_text()
        self.assertRegex(item(native, 'fn console_bar_offset('),
                         r'if\s+console\.logical\s*\{\s*16\s*<<\s*20\s*\}\s*else\s*\{\s*displacement\s*\}')
        run_gpu_host_test('gk208_modeset_io', 'bar1_view_and_small_pages_preserve_the_relocated_table')

if __name__ == '__main__':
    unittest.main()
