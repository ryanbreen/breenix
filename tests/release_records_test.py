import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
COMMIT = "1" * 40


class RecordsTest(unittest.TestCase):
    def test_every_core_command_needs_a_row(self):
        from scripts.release_records import OPTIONS, check_rows, workspace_commands

        core, built = workspace_commands()
        self.assertIn("cat", core)
        check_rows(OPTIONS, core, built)
        with self.assertRaisesRegex(ValueError, r"no row for \['cat'\]"):
            check_rows(OPTIONS.keys() - {"cat"}, core, built)

    def test_a_row_may_name_a_built_command_outside_core(self):
        from scripts.release_records import OPTIONS, check_rows, workspace_commands

        core, built = workspace_commands()
        # Two are packages. The last is a name that only the dispatcher spells with a dot.
        outside = {"crond", "telinit", "mkfs.vfat"}
        self.assertFalse(outside & core)
        self.assertLessEqual(outside, OPTIONS.keys())
        check_rows(core | outside, core, built)

    def test_a_row_must_name_a_built_command(self):
        from scripts.release_records import OPTIONS, check_rows, workspace_commands

        core, built = workspace_commands()
        # bu-sys is a workspace member, but a library.
        for name in ("no-such-command", "bu-sys"):
            with self.assertRaisesRegex(ValueError, rf"no command for \['{name}'\]"):
                check_rows(OPTIONS.keys() | {name}, core, built)

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.base = Path(temp.name)

    def script(self, script, *args, data=None):
        return subprocess.run([sys.executable, ROOT / "scripts" / script, *args],
                              env={**os.environ, "HOME": str(self.base)}, input=data,
                              capture_output=True, text=True)

    def test_cache_and_coverage_require_passed_cases(self):
        run = {"host": "macos", "arch": "aarch64", "form": "individual",
               "commit": COMMIT, "runner": COMMIT, "toolchain": "1.90.0"}
        manifest = self.base / "release.json"
        manifest.write_text(json.dumps({"format": 1, "commit": COMMIT, "runs": [run]}))
        cases = [{"id": "plain", "status": "pass", "detail": None},
                 {"id": "escape", "status": "unsupported", "detail": "host lacks the facility"}]
        options = {"daily": ["-n"], "full": ["-n"], "by_case": {"plain": ["-n"], "escape": ["-e"]}}
        record = dict(program="echo", passed=1, failed=0, unsupported=1, cases=cases, options=options,
                      host="macos", arch="aarch64", form="individual")
        saved = self.script("release_records.py", "--commit", COMMIT, data=json.dumps(record))
        self.assertEqual(saved.returncode, 0, saved.stderr)
        path = (self.base / "Library/Caches/breenix-wonderland/records" / COMMIT
                / "macos-aarch64-individual/echo.json")
        self.assertTrue(path.is_file())
        args = ("release-page.py", manifest, "--out", self.base / "out",
                "--userland", ROOT / "tests/fixtures/release-page/userland")
        result = self.script(*args)
        self.assertEqual(result.returncode, 0, result.stderr)
        page = (self.base / "out/index.html").read_text()
        self.assertIn("<td>echo</td><td>1/3</td><td>1/3</td>", page)
        self.assertIn("-e (host lacks the facility)", page)
        self.assertIn("-E (no matching case)", page)
        original = path.read_text()
        for bad in ("-e", "--private-machine"):
            forged = json.loads(original)
            forged["options"]["daily"].append(bad)
            path.write_text(json.dumps(forged))
            self.assertNotEqual(self.script(*args).returncode, 0)

    def test_older_default_is_shown_but_not_credited(self):
        # vdir's default was once named @default-l, with the empty case as its witness.
        records = self.base / "records"
        records.mkdir()
        options = {"daily": ["@default-l"], "full": ["-g", "@default-l"],
                   "by_case": {"empty": ["@default-l"], "long": ["-g"]}}
        record = dict(program="vdir", passed=2, failed=0, unsupported=0, options=options,
                      cases=[dict(id=case, status="pass", detail=None) for case in options["by_case"]],
                      host="macos", arch="aarch64", form="individual")
        run = dict(host="macos", arch="aarch64", form="individual", commit=COMMIT,
                   runner=COMMIT, toolchain="1.90.0", records="records")
        manifest = self.base / "release.json"
        manifest.write_text(json.dumps(dict(format=1, commit=COMMIT, runs=[run])))

        def generate():
            (records / "vdir.json").write_text(json.dumps(record))
            return self.script("release-page.py", manifest, "--out", self.base / "out")
        result = generate()
        self.assertEqual(result.returncode, 0, result.stderr)
        summary = (self.base / "out/summary.md").read_text()
        self.assertRegex(summary, r"vdir \| — \| 4 cases missing, 0 undeclared")
        page = (self.base / "out/index.html").read_text()
        self.assertRegex(page, r"<td>vdir \(ls, @default-lb\)</td><td>0/1</td><td>0/1</td>")
        self.assertIn("@default-lb (no matching case)", page)
        # A total that its cases do not support is still refused.
        options["full"].append("@default-lb")
        self.assertNotEqual(generate().returncode, 0)

    def test_verified_refusals_are_named(self):
        records = self.base / "records"
        records.mkdir()
        for command, case, flags in [("tar", "acls", ["--acls", "-t"]), ("stty", "input", [])]:
            options = {"daily": flags[1:], "full": flags, "by_case": {case: flags}}
            record = dict(program=command, passed=1, failed=0, unsupported=0, options=options,
                          cases=[dict(id=case, status="pass", detail=None)],
                          host="macos", arch="aarch64", form="individual")
            (records / f"{command}.json").write_text(json.dumps(record))
        flags = {"all": "-a", "keyword": "-k", "exact": "-f", "refuse-t": "-t",
                 "refuse-h": "-H", "refuse-x": "-X", "refuse-z": "-Z"}
        man = dict(record, program="man", passed=len(flags),
                   cases=[dict(id=c, status="pass", detail=None) for c in flags],
                   options=dict(daily=["-a", "-f", "-k"], full=sorted(flags.values()),
                                by_case={c: [name] for c, name in flags.items()}))
        (records / "man.json").write_text(json.dumps(man))
        run = dict(host="macos", arch="aarch64", form="individual", commit=COMMIT,
                   runner=COMMIT, toolchain="1.90.0", records="records")
        manifest = self.base / "release.json"
        manifest.write_text(json.dumps(dict(format=1, commit=COMMIT, runs=[run])))
        result = self.script("release-page.py", manifest, "--out", self.base / "out")
        self.assertEqual(result.returncode, 0, result.stderr)
        page = (self.base / "out/index.html").read_text()
        self.assertIn("--acls (tested refusal)", page)
        self.assertIn("iuclc (host terminal rejects this mode)", page)
        self.assertIn("<td>man</td><td>3/3</td><td>3/7</td>", page)
        for flag in ("-t", "-H", "-X", "-Z"):
            self.assertIn(f"{flag} (tested refusal)", page)

    def test_cache_drops_private_diagnostics(self):
        cases = [dict(id="physical", status="fail", detail="private diff"),
                 dict(id="other", status="unsupported", detail="private reason"),
                 dict(id="clock", status="unsupported", detail="clock")]
        record = dict(program="pwd", host="macos", arch="aarch64", form="individual",
                      passed=0, failed=1, unsupported=2, cases=cases)
        saved = self.script("release_records.py", "--commit", COMMIT, data=json.dumps(record))
        self.assertEqual(saved.returncode, 0, saved.stderr)
        raw = next(self.base.rglob("pwd.json")).read_text()
        self.assertNotIn("private", raw)
        self.assertEqual([row["detail"] for row in json.loads(raw)["cases"]], [None, None, "clock"])

    def test_command_specific_options(self):
        from scripts.release_records import OPTIONS

        for command in ("base32", "base64"):
            self.assertEqual(OPTIONS[command].full, {"-d", "-i", "-w"})
        for command in ("b2sum", "md5sum", "sha1sum", "sha224sum", "sha256sum",
                        "sha384sum", "sha512sum"):
            self.assertEqual(OPTIONS[command].daily, {"-c", "--tag"})
            self.assertEqual("-l" in OPTIONS[command].full, command == "b2sum")
        self.assertIn("-f", OPTIONS["readlink"].daily)
        for command, rejected in {
            "groups": "-u", "arch": "-m", "uudecode": "-m", "uuencode": "-o",
            "gunzip": "-z", "gzip": "-H", "rev": "-0", "unzip": "-x", "install": "-s",
        }.items():
            self.assertNotIn(rejected, OPTIONS[command].full)

    def test_daily_behavior_requires_more_than_an_operand(self):
        from scripts.release_records import OPTIONS

        for editor in ("vi", "view", "ex"):
            self.assertTrue({"@editing", "@substitution", "@write-quit", "@visual"}
                            <= OPTIONS[editor].daily)
        self.assertIn("@nohup.out", OPTIONS["nohup"].daily)
        self.assertTrue({"@addresses", "@script-commands"} <= OPTIONS["sed"].daily)
