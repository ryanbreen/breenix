"""Breenix's guest conversion, scripts/release_records_guest.py (DEV-602(2)(c)), and the
shared release_records.py it imports, which Wonderland keeps a copy of."""

import ast
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
COMMIT = "1" * 40


class GuestRecordsTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.base = Path(temp.name)

    def script(self, script, *args, data=None):
        return subprocess.run([sys.executable, ROOT / "scripts" / script, *args],
                              env={**os.environ, "HOME": str(self.base)}, input=data,
                              capture_output=True, text=True)

    def test_shared_copy_reads_no_breenix_path(self):
        # The shared copy is host-neutral: no guest conversion, no --breenix, and no string
        # that names a path Wonderland's tree lacks (one outside the roots, the moves, and
        # the copies), whatever argument it is given.
        spec = importlib.util.spec_from_file_location("wonderland_import", ROOT / "scripts/wonderland-import.py")
        tool = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(tool)
        rules = tool.load_rules(ROOT)
        wonderland = rules.roots + rules.moves + rules.copies
        source = (ROOT / "scripts/release_records.py").read_text(encoding="utf-8")
        breenix_only = []
        for node in ast.walk(ast.parse(source)):
            if isinstance(node, ast.Constant) and isinstance(node.value, str):
                for word in node.value.split():
                    stem = word.strip("'\"`.,:;()").rstrip("/")
                    if (stem and "/" in stem and (ROOT / stem).exists()
                            and not tool.under(os.fsencode(stem), wonderland)
                            and not any(entry.startswith(os.fsencode(stem) + b"/") for entry in wonderland)):
                        breenix_only.append(stem)
        self.assertEqual(breenix_only, [])
        for option in ("--btest", "--breenix"):
            with self.subTest(option=option):
                self.assertNotIn(option, source)
                result = self.script("release_records.py", "--commit", COMMIT, option, "x")
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertIn("unrecognized arguments", result.stderr)

    def test_guest_table_keeps_errors_and_rejects_cache_hits(self):
        path = self.base / "guest.json"
        suite = {"pkg": "echo", "build": {"status": "ok"}, "passed": 1, "failed": 1,
                 "cases": [{"id": "literal", "status": "pass"},
                           {"id": "group", "status": "error", "error": "private"}]}
        summary = {"kind": "summary", "selection": ["echo"], "unknown": [],
                   "tree": {"commit": COMMIT, "dirty": False}, "suites": [suite]}
        path.write_text(json.dumps(summary))
        result = self.script("release_records_guest.py", "--btest", path)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, "command\tcase\tstatus\treason\torigin\n"
                         f"echo\tliteral\tpass\t-\t{COMMIT}\necho\tgroup\tfail\t-\t{COMMIT}\n")
        for change in ({"failed": 0}, {"status": "already-passed"}, {"cases": []}):
            summary["suites"] = [{**suite, **change}]
            path.write_text(json.dumps(summary))
            result = self.script("release_records_guest.py", "--btest", path)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(result.stdout, "")

    def test_links_run_is_recorded_only_as_bu(self):
        path = self.base / "guest.json"
        suite = {"pkg": "echo", "binary": {"path": "/links/bu", "sha256": "2" * 64},
                 "passed": 1, "failed": 0, "cases": [{"id": "literal", "status": "pass"}]}
        summary = {"kind": "summary", "links": "/links", "selection": ["echo"], "unknown": [],
                   "tree": {"commit": COMMIT, "dirty": False}, "suites": [suite]}
        path.write_text(json.dumps(summary))
        result = self.script("release_records_guest.py", "--btest", path, "--arch", "aarch64")
        self.assertIn("a run through links has the bu form", result.stderr)
        built = {key: value for key, value in suite.items() if key != "binary"} | {"build": {"status": "ok"}}
        # A build under "links", or an installed binary without it, is neither form.
        for change in ({"suites": [built]}, {"links": None}):
            path.write_text(json.dumps({**summary, **change}))
            self.assertNotEqual(self.script("release_records_guest.py", "--btest", path).returncode, 0)
        del summary["links"]
        path.write_text(json.dumps({**summary, "suites": [built]}))
        result = self.script("release_records_guest.py", "--btest", path, "--arch", "aarch64", "--form", "bu")
        self.assertIn("a run through links has the bu form", result.stderr)

    def test_links_run_needs_the_built_bu(self):
        # The Breenix checkout that built the guest, given with --breenix (DEV-601(2)(d)):
        # a build record for one architecture, as build.sh leaves it. The converter runs
        # from this checkout and reads Breenix's files from the one it is given.
        checkout = self.base / "guest-checkout"
        for name in ("scripts", "userspace/programs/aarch64"):
            (checkout / name).mkdir(parents=True)
        checker = checkout / "scripts/userspace-manifest.py"
        checker.write_text("import sys\nsys.exit(sys.argv[1:] != ['check', '--arch', 'aarch64'])\n")
        (checkout / "userspace/programs/aarch64/.userspace-manifest.json").write_text(
            json.dumps({"elfs": {"bu.elf": "2" * 64, "head.elf": "3" * 64}}))
        git = ["git", "-C", checkout, "-c", "user.name=t", "-c", "user.email=t@example.invalid"]
        for args in (["init", "-q"], ["add", "-A"], ["commit", "-qm", "built"]):
            subprocess.run([*git, *args], check=True)
        commit = subprocess.check_output([*git, "rev-parse", "HEAD"], text=True).strip()
        path = self.base / "guest.json"

        def convert(digest="2" * 64, commit=commit, arch=("--arch", "aarch64"), given=("--breenix", checkout)):
            # The dispatcher's own suite is not a core command, so it needs no option matcher.
            suite = {"pkg": "bu", "binary": {"path": "/links/bu", "sha256": digest},
                     "passed": 1, "failed": 0, "cases": [{"id": "ps", "status": "pass"}]}
            path.write_text(json.dumps(
                {"kind": "summary", "links": "/links", "selection": ["bu"], "unknown": [],
                 "tree": {"commit": commit, "dirty": False}, "suites": [suite]}))
            return self.script("release_records_guest.py", "--btest", path, "--form", "bu", *arch, *given)

        def refused(reason, **change):
            result = convert(**change)
            self.assertNotEqual(result.returncode, 0, reason)
            self.assertEqual(result.stdout, "")
            self.assertIn(reason, result.stderr)

        refused("needs --arch", arch=())
        refused("needs --breenix", given=())
        refused("is not the bu built", digest="3" * 64)
        refused("differs from checkout", commit=COMMIT)
        result = convert()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f"bu\tps\tpass\t-\t{commit}\n", result.stdout)
        # Sources edited since the commit, then a build record that no longer matches them.
        (checkout / "edited.rs").write_text("")
        refused("differs from checkout")
        (checkout / "edited.rs").unlink()
        checker.write_text("import sys\nsys.exit('sources changed')\n")
        subprocess.run([*git, "commit", "-qam", "changed"], check=True)
        commit = subprocess.check_output([*git, "rev-parse", "HEAD"], text=True).strip()
        refused("sources changed", commit=commit)


if __name__ == "__main__":
    unittest.main()
