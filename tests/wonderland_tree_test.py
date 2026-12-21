"""scripts/wonderland-tree.py: the pinned Wonderland tree is fetched outside the checkout,
refused when missing or changed (a failure, never a skip), and a run that did not execute its
test fails."""
import importlib.util
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts/wonderland-tree.py"
spec = importlib.util.spec_from_file_location("wonderland_tree", SCRIPT)
wt = importlib.util.module_from_spec(spec)
spec.loader.exec_module(wt)


def git(*args, cwd):
    subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@example.invalid", *args],
                   cwd=cwd, check=True, stdout=subprocess.DEVNULL)


class WonderlandTreeTest(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.scratch = Path(scratch.name)

    def test_a_missing_tree_fails_and_names_fetch(self):
        env = dict(os.environ, BREENIX_WONDERLAND_CACHE=str(self.scratch))
        result = subprocess.run([sys.executable, str(SCRIPT), "run", "battery-coverage"], env=env,
                                cwd=ROOT, text=True, capture_output=True)
        self.assertEqual(result.returncode, 1)  # 77 would be a skip to scripts/host-checks.py
        self.assertIn("python3 scripts/wonderland-tree.py fetch", result.stderr)

    def test_a_cache_inside_the_checkout_is_refused(self):
        with self.assertRaisesRegex(wt.Refused, "inside this checkout"):
            wt.cache_dir({"BREENIX_WONDERLAND_CACHE": str(ROOT / "target/wonderland")})

    def test_fetch_checks_out_the_pin_and_a_changed_tree_is_refused(self):
        upstream = self.scratch / "upstream"
        upstream.mkdir()
        git("init", "-q", "-b", "main", cwd=upstream)
        (upstream / "a").write_text("pinned\n")
        git("add", "a", cwd=upstream)
        git("commit", "-q", "-m", "pinned", cwd=upstream)
        commit = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=upstream, text=True).strip()
        (upstream / "a").write_text("later\n")
        git("commit", "-q", "-am", "later", cwd=upstream)
        cache = self.scratch / "cache"
        tree = wt.fetch(cache, commit, str(upstream))
        self.assertEqual((tree / "a").read_text(), "pinned\n")
        self.assertEqual(wt.verified_tree(cache, commit), tree)
        (tree / "a").write_text("edited\n")
        with self.assertRaisesRegex(wt.Refused, "has changes"):
            wt.verified_tree(cache, commit)
        git("checkout", "-q", "--", "a", cwd=tree)
        git("fetch", "-q", str(upstream), "main", cwd=tree)
        git("checkout", "-q", "--detach", "FETCH_HEAD", cwd=tree)
        with self.assertRaisesRegex(wt.Refused, f"not {commit}"):
            wt.verified_tree(cache, commit)

    def test_a_run_that_did_not_execute_its_test_fails(self):
        filtered = subprocess.CompletedProcess([], 0, "running 0 tests\ntest result: ok. 0 passed\n")
        ran = subprocess.CompletedProcess([], 0, "test coverage_table_is_current ... ok\n")
        with patch.object(wt.subprocess, "run", return_value=filtered), patch("sys.stdout"):
            self.assertEqual(wt.run_cargo_test(self.scratch, "battery", "batteries",
                                               "coverage_table_is_current"), 1)
        with patch.object(wt.subprocess, "run", return_value=ran), patch("sys.stdout"):
            self.assertEqual(wt.run_cargo_test(self.scratch, "battery", "batteries",
                                               "coverage_table_is_current"), 0)


if __name__ == "__main__":
    unittest.main()
