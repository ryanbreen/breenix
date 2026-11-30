"""F4: lifecycle records wait on no UART; the census is written ahead of the next record."""
import unittest

from fixtures.serial_line_host import run_cases


class LifecycleRecords(unittest.TestCase):
    def test_lifecycle_records(self):
        run_cases("serial_lifecycle", 10)


if __name__ == "__main__":
    unittest.main()
