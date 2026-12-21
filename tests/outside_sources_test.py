"""The advisory table, the suite files it writes, and the lists that name its cases."""
import contextlib
import io
import os
from pathlib import Path
import re
import sys
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tests/outside"))
import cve


def table(path):
    head, *rows = [line.split("\t") for line in path.read_text(encoding="utf-8").splitlines()]
    return [dict(zip(head, row, strict=True)) for row in rows]


class OutsideSourcesTest(unittest.TestCase):
    def test_suites_match_the_table(self):
        shown = io.StringIO()
        with contextlib.redirect_stdout(shown):
            self.assertEqual(cve.main([]), 0, shown.getvalue())

    def test_lists_name_real_cases(self):
        rows = table(cve.SOURCES)
        for row in rows:
            self.assertRegex(row["expected-failure"], r"^(-|(breenix )?https://github\.com/ryanbreen/breenix/issues/\d+)$")
        known = {row["id"]: row for row in rows}
        self.assertEqual(len(known), len(rows))
        for row in table(ROOT / "docs/portable/safer-than-gnu.tsv"):
            self.assertIn(row["case"], known)
            self.assertEqual((row["command"], row["advisory"]),
                             (known[row["case"]]["command"], known[row["case"]]["source"]))
            # The list compares the commands on the reference's system, so the case must pass there.
            self.assertRegex(known[row["case"]]["expected-failure"], "^(-$|breenix )")

    def test_redirect_ports_are_assigned(self):
        """Without its port a wget case reaches no peer."""
        ports = (ROOT / "userland/crates/bu-fixture/src/peer.rs").read_text()
        for item in cve.CASES:
            if "LOOPBACK_PEER" in (item["env"] or {}):
                port = re.search(rb":(49\d{3})/", os.fsencode(item["argv"][-1])).group(1).decode()
                self.assertIn(f'("wget", "{item["id"]}") => {port}', ports)


if __name__ == "__main__":
    unittest.main()
