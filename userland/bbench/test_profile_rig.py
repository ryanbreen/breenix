#!/usr/bin/env python3
"""Host test of the profile rig's ELF map (review of #3397).

The rig uploads the -Oz and -O3 bbench builds as bbench-oz and bbench-o3, so a
report that looks ELFs up by file name finds neither. guest_elves names each
uploaded bbench by the guest path it runs from.
"""
from pathlib import Path
import unittest

import profile_rig
import rig


class GuestElvesTest(unittest.TestCase):
    def test_each_uploaded_bbench_is_named_by_its_guest_path(self):
        elves = profile_rig.guest_elves("/h")
        self.assertEqual(elves["/h/bbench/bin/bbench"], rig.BREENIX_RELEASE / "bbench")
        self.assertEqual(elves["/h/bbench/bin/bbench-exit"], rig.BREENIX_RELEASE / "bbench-exit")
        self.assertEqual(elves["/h/bbench/bin/bbench-oz"], rig.BREENIX_OZ / "bbench")
        self.assertEqual(elves["/h/bbench/bin/bbench-o3"], rig.BREENIX_O3 / "bbench")

    def test_the_runs_verified_clones_are_preferred(self):
        clone = Path("/run/inputs/bbench-oz")
        elves = profile_rig.guest_elves("/h", {rig.BREENIX_OZ / "bbench": clone})
        self.assertEqual(elves["/h/bbench/bin/bbench-oz"], clone)
        self.assertEqual(elves["/h/bbench/bin/bbench-o3"], rig.BREENIX_O3 / "bbench")


if __name__ == "__main__":
    unittest.main()
