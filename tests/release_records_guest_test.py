"""Breenix's guest conversion, scripts/release_records_guest.py (DEV-602(2)(c))."""

import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
COMMIT = "1" * 40
OVERLAY = ROOT / "scripts/options-breenix.tsv"


def load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def owned_programs():
    """The commands Breenix owns that hold a suite."""
    return {path.parent.name for path in (ROOT / "userspace/commands").glob("*/suite")}


def git_checkout(checkout, files):
    """A Breenix checkout the guest was built from, committed; its commit."""
    for name, text in files.items():
        (checkout / name).parent.mkdir(parents=True, exist_ok=True)
        (checkout / name).write_text(text)
    git = ["git", "-C", checkout, "-c", "user.name=t", "-c", "user.email=t@example.invalid"]
    for args in (["init", "-q"], ["add", "-A"], ["commit", "-qm", "built"]):
        subprocess.run([*git, *args], check=True)
    return subprocess.check_output([*git, "rev-parse", "HEAD"], text=True).strip()


class GuestRecordsTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.base = Path(temp.name)

    def script(self, script, *args):
        return subprocess.run([sys.executable, ROOT / "scripts" / script, *args],
                              env={**os.environ, "HOME": str(self.base)},
                              capture_output=True, text=True)

    def test_overlay_holds_the_programs_breenix_owns(self):
        # DEV-605(2)(b): the rows of the commands Breenix owns live in its overlay, not the
        # shared inventory. The overlay's names are the owned commands with a suite: a row
        # for each, or a line marking one that has no option inventory.
        lines = OVERLAY.read_text().splitlines()
        rows = {name for line in lines if line and not line.startswith("#")
                for name in line.split("\t")[0].split(",")}
        none = {line.split("\t")[1] for line in lines if line.startswith("#none\t")}
        named = {line.split("\t")[1] for line in lines if line.startswith(("#witness\t", "#alias\t"))}
        self.assertEqual(sorted(rows | none), sorted(owned_programs()))
        self.assertEqual(rows & none, set())
        self.assertLessEqual(named, rows)
        # Breenix reads the overlay alongside the shared inventory, and the board's totals
        # for its programs (daily names, full groups) are those of the rows it had before.
        guest = load("release_records_guest", ROOT / "scripts/release_records_guest.py")
        tables = guest.release_records.OPTIONS
        self.assertEqual({command: (len(tables[command].daily), len(tables[command].full)) for command in rows},
                         {"init": (1, 1), "setconsole": (1, 2), "setlogcons": (1, 4)})

    def test_owned_programs_are_matched_with_the_overlay_rows(self):
        # DEV-605(2)(b): breplay's inventory lacks Breenix's commands, so the conversion
        # hands the matcher the overlay's rows with --extra-rows.
        commit = git_checkout(self.base / "checkout", {
            "userspace/commands/init/suite/manifest.json": "{}\n", "matcher/Cargo.toml": "[package]\n"})
        checkout = self.base / "checkout"
        seen = self.base / "matcher.txt"
        matcher = self.base / "matcher.py"
        matcher.write_text(f"#!{sys.executable}\nimport sys\n"
                           f"open({str(seen)!r}, 'w').write(repr(sys.argv[1:]) + sys.stdin.read())\n"
                           "print('{\"reload\": [\"@level\"]}')\n")
        matcher.chmod(0o755)
        guest = load("release_records_guest", ROOT / "scripts/release_records_guest.py")
        records = guest.release_records
        with mock.patch.object(records, "build_matcher", return_value=str(matcher)), \
                mock.patch.object(records, "CACHE", self.base / "cache"), \
                mock.patch.object(records, "ROOT", checkout), \
                mock.patch.dict(records.BREPLAY, manifest=checkout / "matcher/Cargo.toml"):
            guest.save_guest(commit, {"init": {"reload": ("pass", None)}}, "aarch64", None, checkout)
        argv = ["--option-map", "--extra-rows", str(checkout / "userspace/commands/init/suite")]
        self.assertEqual(seen.read_text(), repr(argv) + OVERLAY.read_text())
        saved = json.loads((self.base / f"cache/{commit}/breenix-aarch64-individual/init.json").read_text())
        self.assertEqual((saved["options"]["daily"], saved["options"]["full"]), (["@level"], ["@level"]))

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
