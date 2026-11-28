"""Exercise the masked ARM terminal fallback with an older queued record."""
import unittest

from fixtures.serial_line_host import run_cases


class ArmRecordOrder(unittest.TestCase):
    def test_masked_fallback_keeps_queued_records_first(self):
        run_cases("serial_arm_order", 1)


if __name__ == "__main__":
    unittest.main()
