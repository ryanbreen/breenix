"""Exercise TX drain and competing senders with a deterministic UART interleaving."""
import unittest

from fixtures.serial_line_host import run_cases


class Regression(unittest.TestCase):
    def test_drain_and_competing_senders(self):
        run_cases("serial_tx_drain", 2)


if __name__ == "__main__":
    unittest.main()
