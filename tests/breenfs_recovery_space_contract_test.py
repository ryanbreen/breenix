"""Check fixed stock traces against the D10 plan."""

from pathlib import Path
import re
import unittest


PLAN = Path(__file__).resolve().parents[1] / "docs/plans/breenfs-recovery-space-contract.md"


class RecoverySpaceContract(unittest.TestCase):
    def test_detach_cannot_raise_the_deletion_floor(self):
        plan = PLAN.read_text(encoding="utf-8")
        zero_charge = re.search(
            r"With no (eligible|durable) named root the route floor has no deletion charge\.",
            plan,
        )
        self.assertIsNotNone(zero_charge, "Expected the zero-deletion-charge rule")
        # One staged ROOT survives detach. Only its in-memory claim changes.
        root_price = (1908, 477)
        floors = [
            root_price if zero_charge[1] == "durable" or eligible else (0, 0)
            for eligible in (False, True)
        ]
        # One 159-unit reap from 554 units can pay its own allocations,
        # but its successor cannot fund the route when the root detaches.
        successor = (4 * (554 - 159), 554 - 159)
        accepted = [
            all(stock >= demand for stock, demand in zip(successor, floor))
            for floor in floors
        ]
        self.assertEqual(accepted, [False, False], f"route floors {floors}")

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
