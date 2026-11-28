"""Verify that normal submissions use the native request batcher."""
import re
import unittest

from gt710_gr_live_unwind_test import item
from gt710_synthetic import ROOT, run_gpu_host_test


class Batch(unittest.TestCase):
    def test_normal_submit_uses_the_bounded_request_batcher(self):
        submit = item((ROOT / 'kernel/src/gpu/mod.rs').read_text(), 'fn submit_stream(')
        native = submit.split('encode::translate_resident_traced(', 1)[1]
        operations = [r'frame\.compact\(\)', r'frame\.batch_draws\(1400\)',
                      r'encode::prepare_traced\(frame,\s*backing,']
        offsets = [re.search(operation, native).start() for operation in operations]
        self.assertEqual(offsets, sorted(offsets), 'native submit must batch compacted, unrelocated packets')
        run_gpu_host_test('gt710_draw_encode',
                          'native_requests_batch_ten_thousand_rectangles_without_losing_packets')


if __name__ == '__main__':
    unittest.main()
