"""Check the shared validator and GK208 reservation before submission publication."""
import unittest

from gt710_gr_live_unwind_test import item
from gt710_synthetic import ROOT, run_gpu_host_test


class StreamOverflow(unittest.TestCase):
    def test_native_boundaries_and_whole_stream_refusals(self):
        submit = item((ROOT / 'kernel/src/gpu/mod.rs').read_text(), 'fn submit_stream(')
        operations = ['stream::validate(', 'let admitted =',
                      'encode::reservation_bytes(', 'encode::translate_resident_traced(']
        offsets = [submit.index(operation) for operation in operations]
        self.assertEqual(offsets, sorted(offsets))
        run_gpu_host_test('gk208_submit')


if __name__ == '__main__':
    unittest.main()
