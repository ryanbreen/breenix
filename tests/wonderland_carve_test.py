"""The carve's rows on this tree's rules, until the cut (scripts/wonderland-import.py).

These hold only while the carve rows exist: the cut deletes the moves and retires paths
and drops the carve rows, and this file is a retires row, so the cut deletes it too.
Deleting one of the rows named here fails a test (DEV-600(3)(a) and (e)).
"""

from pathlib import Path
import re
import subprocess
import sys
import tomllib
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
        # DEV-601(2)(b) and (c): the records module and speedbench's row table are copies,
        # which Breenix's shell-acid.py and speedbench and Wonderland's release page read.
        for path in ["scripts/host_safety.py", "scripts/host_safety.sh", "scripts/bump-versions.py",
                     "tests/bump_versions_test.py", "docs/userland-versions.md",
                     "scripts/release_records.py", "scripts/speedbench-rows.tsv", *freebsd]:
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
            # DEV-601(2)(a): the whole acid battery stays with it, and (e) the bump test
            # that reads Breenix's btest. DEV-602(2)(c): the guest conversion and its tests.
            for path in ("tools/speedbench/", "scripts/shell-acid.py", "tests/shell-acid/", "docs/shell-acid/",
                         "tests/shell_acid_test.py", "tests/bump_versions_btest_test.py",
                         "scripts/release_records_guest.py", "tests/release_records_guest_test.py"):
                with self.subTest(option=option, path=path):
                    self.assertIn(path, stays)
                    self.assertNotIn(path, paths)

    def test_option_inventory_leaves_out_breenix_programs(self):
        # DEV-602(2)(b) and DEV-605(2)(b): breplay's option inventory moves to Wonderland,
        # whose workspace lacks the programs Breenix owns (scripts/wonderland.tsv's owned
        # packages), so no row, alias, family, or witness of it names one. Their rows are
        # Breenix's overlay's (tests/release_records_guest_test.py).
        rows = [line.split("\t")[:2] for line in
                (ROOT / "scripts/wonderland.tsv").read_text(encoding="utf-8").splitlines()
                if not line.startswith("#") and "\t" in line]
        owned = {path.removeprefix("userland/").rstrip("/") for kind, path in rows
                 if kind == "owned" and path.endswith("/") and path.count("/") == 2}
        self.assertTrue({"init", "setconsole", "setlogcons"} <= owned, owned)
        named = set()
        for line in (ROOT / "tools/breplay/options.tsv").read_text(encoding="utf-8").splitlines():
            fields = line.split("\t")
            if line.startswith(("#alias\t", "#family\t", "#witness\t")):
                # An alias or family line names a command and its family; a witness, one.
                named.update(fields[1:2] if fields[0] == "#witness" else fields[1:3])
            elif line and not line.startswith("#"):
                named.update(fields[0].split(","))
        self.assertEqual(sorted(owned & named), [])
        overlay = tomllib.loads((ROOT / "userland/Cargo.breenix.toml").read_text())
        self.assertTrue({"init", "setconsole", "setlogcons"} <= set(overlay["workspace"]["members"]))

    def test_wonderland_reads_nothing_that_stays_in_breenix(self):
        # DEV-601(2), the other direction: what Wonderland needs is Wonderland's or a copy.
        # Each of the 8 pairs left names a Breenix path, and Wonderland does not read it.
        # bu-diff's history test reads fixtures inside its crate (DEV-602(2)(d)), so it
        # has no pair here.
        names = {
            # bump-versions.py's btest rule: the key matches no Wonderland package.
            ("scripts/bump-versions.py", "userland/btest"),
            # host_safety.py stages gfx-refgen only when the selection names that manifest.
            ("scripts/host_safety.py", "tools/ui-host-tests/Cargo.toml"),
            ("scripts/host_safety.py", "tools/gfx-refgen"),
            # Fixture paths, written into a scratch repository.
            ("tests/bump_versions_test.py", "libs/libbreenix"),
            ("tests/bump_versions_test.py", "libs/libbreenix/src/lib.rs"),
            # Read only where the rules file exists, which is Breenix until the cut.
            ("tests/standalone_tools_test.py", "scripts/wonderland.tsv"),
            # Changed-path strings handed to the battery selector, which reads no file
            # by them: a change outside Wonderland selects no battery.
            ("userland/batteries/selector_test.py", "kernel/src/main.rs"),
            ("userland/batteries/selector_test.py", "docs/boot-path.md"),
        }
        result = subprocess.run([*TOOL, "--carve-check"], cwd=ROOT, capture_output=True, text=True)
        self.assertIn("carve check:", result.stderr)
        found = set()
        for line in result.stdout.splitlines():
            match = re.fullmatch(r"(.+?):\d+: (?:names|includes) (.+), which (?:stays in Breenix|Wonderland lacks)",
                                 line)
            if match:
                found.add(match.groups())
        self.assertEqual(sorted(found - names), [])


if __name__ == "__main__":
    unittest.main()
