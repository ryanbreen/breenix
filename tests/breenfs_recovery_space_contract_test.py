"""Check the D10 worked window against its successor's reap estimate."""

from pathlib import Path
import re
import unittest


PLAN = Path(__file__).resolve().parents[1] / "docs/plans/breenfs-recovery-space-contract.md"


class RecoverySpaceContract(unittest.TestCase):
    def test_split_window_reprices_the_reap(self):
        window = PLAN.read_text(encoding="utf-8").split(
            "A more conservative first-window example", 1
        )[1].split("For a certified range of cuts", 1)[0]
        stock_equation = re.search(r"`([\d,]+)\+([\d,]+)=([\d,]+)` units", window)
        self.assertIsNotNone(stock_equation, "Expected the worked stock equation")
        route, window_debit, start = (
            int(number.replace(",", "")) for number in stock_equation.groups()
        )

        # Count each worst split after retiring one root, as in the plan.
        nodes = 79
        debits = []
        for level in (1, 7):
            debit = 2 * nodes + level
            debits.append(debit)
            nodes += debit - 1
        debits.append(2 * nodes + 7)

        # txn::reap_reservation_blocks and reserve::Estimate::blocks.
        # The single-reap term already hits the topology cap here.
        reap_at_third_prepare = min((2 * 441 + 2) * 8, 2 * nodes + 7)
        self.assertGreaterEqual(route, reap_at_third_prepare)
        self.assertEqual(window_debit, sum(debits))
        self.assertEqual(start, route + window_debit)


if __name__ == "__main__":
    unittest.main()
