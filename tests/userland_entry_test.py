import importlib.util
import json
from pathlib import Path
import re
import subprocess
import sys
import tomllib
import unittest


WORKSPACE = Path(__file__).resolve().parents[1] / "userland"
TABLE_ROW = r'^(?:    #\[cfg\((.+)\)\]\n)?    \("([^"]+)", '
_SPEC = importlib.util.spec_from_file_location(
    "userland_workspace_test", Path(__file__).with_name("userland_workspace_test.py"))
_WORKSPACE_TEST = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(_WORKSPACE_TEST)
# Breenix's own programs, which bu's table leaves out.
BREENIX_OWNED = _WORKSPACE_TEST.BREENIX_OWNED


class UserlandEntryTest(unittest.TestCase):
    def test_dispatch_table_is_current(self):
        subprocess.run([sys.executable, WORKSPACE / "crates/bu/generate.py", "--check"], check=True)

    def test_layout_links_every_command(self):
        rows = [line.split() for line in
                (WORKSPACE.parent / "libs/libbreenix/src/layout.tsv").read_text().splitlines()]
        links = [row[1:] for row in rows if row and row[0] == "links"]
        self.assertEqual({(d, t) for d, t, *_ in links}, {("usr/libexec/breenix/bu", "bu")})
        names = [name for _, _, *row in links for name in row]
        self.assertEqual(sorted(names), sorted(name for _, name in self.table()))

    def test_guest_suite_runs_every_breenix_command(self):
        # Cargo tests cannot build in the guest, so the commands that only
        # Breenix links run through `btest run --links` instead.
        suite = WORKSPACE / "btest/bu"
        manifest = json.loads((suite / "manifest.json").read_text())
        cases = {case["id"]: case["argv"] for case in manifest["cases"]}
        guest = {name for cfg, name in self.table() if cfg == 'target_os = "breenix"'}
        self.assertIn("mount", guest)
        for name in sorted(guest):
            self.assertEqual(cases.pop(name.replace("_", "-"), [None])[0], name)
        # These act on processes and segments the suite does not own, so their
        # arguments must be refused before either command looks for a target.
        # ipcrm is a core command now, so its own suite carries that case.
        argv = {case["id"]: case["argv"] for case in manifest["cases"]}
        self.assertEqual(argv["killall"], ["killall", "-s", "0"])
        ipcrm = json.loads((WORKSPACE / "ipcrm/suite/manifest.json").read_text())
        argv = {case["id"]: case["argv"] for case in ipcrm["cases"]}
        self.assertEqual(argv["bad"], ["-m", "invalid"])
        # Breenix's own programs run as their own binaries, not through bu.
        self.assertEqual(cases, {})
        golden = {f"{case['id']}.{kind}" for case in manifest["cases"]
                  for kind in ("out", "err", "status")}
        self.assertEqual({path.name for path in (suite / "golden").iterdir()}, golden)

    def table(self):
        text = (WORKSPACE / "crates/bu/src/table.rs").read_text()
        return re.findall(TABLE_ROW, text, re.M)

    def test_libraries_take_the_version_from_their_command(self):
        # CARGO_PKG_VERSION names the crate being compiled. A support crate,
        # or a command that also serves aliases, would print its own.
        families = set(re.findall(r'^    \("[^"]+", "([^"]+)"', (WORKSPACE / "crates/bu/src/table.rs").read_text(), re.M))
        for source in sorted(WORKSPACE.glob("crates/bu-*/src/**/*.rs")):
            self.assertNotIn("CARGO_PKG_VERSION", source.read_text(), source)
        checked = 0
        for family in sorted(families):
            text = (WORKSPACE / family / "src/lib.rs").read_text()
            if "fn run_with_args(" not in text:
                continue
            checked += 1
            entry = re.search(r"pub fn main\(.*?\n\}", text, re.S)[0]
            self.assertIn('env!("CARGO_PKG_VERSION")', entry, family)
            for source in (WORKSPACE / family / "src").rglob("*.rs"):
                rest = source.read_text().replace(entry, "")
                self.assertNotIn("CARGO_PKG_VERSION", rest, source)
        self.assertGreater(checked, 20)

    def test_entry_libraries_leave_process_arguments_to_main(self):
        # Help and version can return before a second argv read for operands.
        bu = WORKSPACE / "crates/bu"
        manifest = tomllib.loads((bu / "Cargo.toml").read_text())
        # Include the guest commands as well as the portable entries.
        dependencies = dict(manifest["dependencies"])
        del dependencies["bu-sys"]
        for target in manifest["target"].values():
            dependencies.update(target["dependencies"])
        for source in WORKSPACE.glob("*/src/lib.rs"):
            package = source.parents[1].name
            if "pub fn main(" in source.read_text():
                self.assertNotEqual(package in dependencies, package in BREENIX_OWNED, package)
        for command, dependency in dependencies.items():
            src = (bu / dependency["path"] / "src").resolve()
            self.assertTrue((src / "lib.rs").is_file(), command)
            for source in src.rglob("*.rs"):
                if source == src / "main.rs":
                    continue
                with self.subTest(command=command, file=source.relative_to(src)):
                    text = source.read_text()
                    self.assertIsNone(re.search(r"\benv\s*::\s*args(?:_os)?\b", text))
