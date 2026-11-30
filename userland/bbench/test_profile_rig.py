#!/usr/bin/env python3
"""Host test of the profile rig's ELF map (review of #3397).

The rig uploads the -Oz and -O3 bbench builds as bbench-oz and bbench-o3, so a
report that looks ELFs up by file name finds neither. guest_elves names each
uploaded bbench by the guest path it runs from.
"""
from pathlib import Path
import subprocess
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


class FakeGuest:
    """A guest whose ssh records its argv and answers with `stdout`."""

    def __init__(self, stdout):
        self.stdout = stdout
        self.argv = None

    def ssh(self, words, timeout=600, check=True):
        self.argv = list(words)
        return subprocess.CompletedProcess(words, 0, self.stdout, b"")


class GuestPathsTest(unittest.TestCase):
    """Review of #3397: a worker exec'd before `bprof run` started the capture has
    image records (mount, inode, offset) but no path, because the kernel names only
    files opened or exec'd while started, and the report finds ELFs by guest path.
    The rig asks the guest's bprof for the paths of the images the dump left
    unnamed."""

    def dump(self):
        image = {"ts": 2, "begin": 2, "pid": 7, "prot": 5, "start": 0x10000, "end": 0x12000,
                 "pgoff": 0}
        return {"images": [{**image, "mount": 0, "ino": 42}, {**image, "mount": 0, "ino": 50},
                           {**image, "mount": 2, "ino": 42}],
                "names": {(0, 50): "/bin/named"}}

    def test_unnamed_images_are_named_by_the_guest(self):
        guest = FakeGuest(b"0 42 /usr/sbin/bsshd\n9 9 /not/asked/for\nnoise\n")
        names = profile_rig.guest_paths(guest, "/h/bbench/bin/bprof", self.dump())
        self.assertEqual(guest.argv, ["/h/bbench/bin/bprof", "paths", "0:42", "2:42"])
        self.assertEqual(names, {(0, 42): "/usr/sbin/bsshd"})

    def test_named_images_need_no_lookup(self):
        dump = self.dump()
        dump["names"].update({(0, 42): "/a", (2, 42): "/b"})
        guest = FakeGuest(b"")
        self.assertEqual(profile_rig.guest_paths(guest, "/h/bbench/bin/bprof", dump), {})
        self.assertIsNone(guest.argv)


if __name__ == "__main__":
    unittest.main()
