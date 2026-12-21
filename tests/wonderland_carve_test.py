"""The carve's rows on this tree's rules, until the cut (scripts/wonderland-import.py).

These hold only while the carve rows exist: the cut deletes the moves and retires paths
and drops the carve rows, and this file is a retires row, so the cut deletes it too.
Deleting one of the rows named here fails a test (DEV-600(3)(a) and (e)).
"""

from pathlib import Path
import subprocess
import sys
import unittest

ROOT = Path(__file__).resolve().parents[1]
TOOL = [sys.executable, ROOT / "scripts/wonderland-import.py"]


def listed(option):
    return subprocess.run([*TOOL, option], cwd=ROOT, capture_output=True, text=True,
                          check=True).stdout.splitlines()


class WonderlandCarveTest(unittest.TestCase):
    def test_carve_paths_hold_the_copies_and_the_freebsd_replay(self):
        # DEV-600(3)(e), the dry run's D2 and D4: 2.3's copies cross with Wonderland's
        # first commit and stay in Breenix; the FreeBSD replay scripts and their tests move.
        carve, cut = listed("--carve-paths"), listed("--cut-paths")
        freebsd = ["scripts/freebsd-chroot-jail.sh", "scripts/freebsd-seed.py", "scripts/freebsd-vm.sh",
                   "tests/freebsd-chroot-jail.sh", "tests/freebsd-jail-access.sh"]
        for path in ["scripts/host_safety.py", "scripts/host_safety.sh", "scripts/bump-versions.py",
                     "tests/bump_versions_test.py", "docs/userland-versions.md", *freebsd]:
            with self.subTest(path=path):
                self.assertIn(path, carve)
                self.assertEqual(path in cut, path in freebsd)

    def test_speedbench_and_shell_acid_stay_in_breenix(self):
        # DEV-600(3)(a), the dry run's D5: both drive Breenix's kernel, bdev, and guest, so
        # they stay in Breenix (plan section 2.4): stays rows, in neither the carve nor the cut.
        rows = [line.split("\t")[:2] for line in
                (ROOT / "scripts/wonderland.tsv").read_text(encoding="utf-8").splitlines()]
        stays = [path for kind, *rest in rows if kind == "stays" for path in rest]
        for option in ("--carve-paths", "--cut-paths"):
            paths = listed(option)
            for path in ("tools/speedbench/", "scripts/shell-acid.py"):
                with self.subTest(option=option, path=path):
                    self.assertIn(path, stays)
                    self.assertNotIn(path, paths)


if __name__ == "__main__":
    unittest.main()
