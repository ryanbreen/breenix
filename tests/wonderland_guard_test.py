"""The Wonderland import guard on this tree: scripts/wonderland-import.py --check.

userland/Cargo.toml must be Breenix Wonderland's part followed by Breenix's overlay,
userland/Cargo.lock must be current, and, once userland/WONDERLAND pins a commit, every
imported path must be that commit's.
"""

from pathlib import Path
import subprocess
import sys
import unittest

ROOT = Path(__file__).resolve().parents[1]


class WonderlandGuardTest(unittest.TestCase):
    def test_this_tree_passes_the_guard(self):
        result = subprocess.run([sys.executable, ROOT / "scripts/wonderland-import.py", "--check"],
                                cwd=ROOT, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_speedbench_and_shell_acid_stay_in_breenix(self):
        # DEV-600(3)(a), the dry run's D5: both drive Breenix's kernel, bdev, and guest, so
        # they stay in Breenix (plan section 2.4): stays rows, in neither the carve nor the cut.
        tool = [sys.executable, ROOT / "scripts/wonderland-import.py"]
        rows = [line.split("\t")[:2] for line in
                (ROOT / "scripts/wonderland.tsv").read_text(encoding="utf-8").splitlines()]
        stays = [path for kind, *rest in rows if kind == "stays" for path in rest]
        for option in ("--carve-paths", "--cut-paths"):
            listed = subprocess.run([*tool, option], cwd=ROOT, capture_output=True, text=True,
                                    check=True).stdout.splitlines()
            for path in ("tools/speedbench/", "scripts/shell-acid.py"):
                with self.subTest(option=option, path=path):
                    self.assertIn(path, stays)
                    self.assertNotIn(path, listed)

    def test_wonderland_tests_read_guarded_copies_of_breenix_data(self):
        # DEV-600(3)(c), the dry run's D6: each test reads a copy inside its own crate,
        # from a copies row that names the Breenix source, so the guard above holds the
        # copy to the source. vmstat's is the fourth include --carve-check found.
        rows = {tuple(line.split("\t")[1:3]) for line in
                (ROOT / "scripts/wonderland.tsv").read_text(encoding="utf-8").splitlines()
                if line.startswith("copies\t") and line.count("\t") == 3}
        for test, include, copy, source in [
            ("userland/crates/bu-tls/src/cert/store.rs", "../../tests/data/ca-certificates.der",
             "userland/crates/bu-tls/tests/data/ca-certificates.der",
             "libs/libbreenix/src/x509/ca-certificates.der"),
            ("userland/crates/bu-sudoers/tests/policy.rs", "data/install-layout.sh",
             "userland/crates/bu-sudoers/tests/data/install-layout.sh", "scripts/install-layout.sh"),
            ("libs/libvt/tests/vt_scripts.rs", "data/vt_scripts.rs", "libs/libvt/tests/data/vt_scripts.rs",
             "userspace/programs/src/vt_script_test/scripts.rs"),
            ("userland/vmstat/src/tests.rs", "../tests/data/reports.rs",
             "userland/vmstat/tests/data/reports.rs", "kernel/src/fs/procfs/reports.rs"),
        ]:
            with self.subTest(test=test):
                self.assertIn((copy, source), rows)
                text = (ROOT / test).read_text(encoding="utf-8")
                self.assertIn(f'"{include}"', text)

    def test_breenix_keeps_nothing_that_names_what_the_cut_deletes(self):
        # The dry run's D3: a Breenix test and Breenix's copy of host_safety.py named
        # tools/breplay, which the cut deletes. DEV-600(3)(b) moves such tests to
        # Wonderland and marks the copy's line for the cut (wonderland-import.py --cut).
        result = subprocess.run([sys.executable, ROOT / "scripts/wonderland-import.py", "--carve-check"],
                                cwd=ROOT, capture_output=True, text=True)
        self.assertIn("carve check:", result.stderr)
        self.assertEqual([line for line in result.stdout.splitlines()
                          if line.endswith("which the cut deletes")], [])


if __name__ == "__main__":
    unittest.main()
