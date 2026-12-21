import hashlib
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
FIXTURE = ROOT / "tests/fixtures/release-page"
COMMIT = "1" * 40
# speedbench's row table. Breenix's speedbench and Wonderland's page read the same copy.
SPEED_ROWS = ROOT / "scripts/speedbench-rows.tsv"


def run_page():
    import runpy
    sys.path.insert(0, str(ROOT / "scripts"))
    try:
        return runpy.run_path(str(ROOT / "scripts/release-page.py"))
    finally:
        sys.path.pop(0)


def acid_record():
    """A shell acid record as Breenix's scripts/shell-acid.py writes one."""
    def suites(first):
        cases = {"a": {"result": "pass", "unasserted": ["stderr"]} if first else {"result": "fail", "differs": ["stdout"]},
                 "b": {"result": "fail", "differs": ["stderr"]},
                 "c": {"result": "unspecified", "differs": ["status"], "section": "XCU 2.15 set",
                       "section_2017": "XCU 2.14 set"}}
        results = [row["result"] for row in cases.values()]
        return {"smoosh": {"upstream": "3" * 40, "passed": results.count("pass"), "failed": results.count("fail"),
                           "unspecified": results.count("unspecified"), "cases": cases}}
    return {"format": 2, "commit": COMMIT, "host": "linux", "arch": "aarch64", "shell": "psh",
            "binary": "2" * 64, "suites": suites(True),
            "references": {"dash": suites(False), "bash --posix": suites(True)}}


class SpeedRowsTest(unittest.TestCase):
    def test_the_page_scores_the_rows_of_the_copied_table(self):
        # The rows speedbench can record, in its order, and the default-thread rows the
        # release bar scores; a -T1 or --parallel=1 twin is recorded but not scored.
        names, scored = [], []
        for line in SPEED_ROWS.read_text(encoding="utf-8").splitlines():
            if line and not line.startswith("#"):
                name, _, _, options = line.split("\t")[:4]
                names.append(name)
                if "threads=single" not in options.split():
                    scored.append(name)
        page = run_page()
        self.assertEqual(list(page["ALL_ROWS"]), names)
        self.assertEqual(list(page["ROWS"]), scored)
        self.assertIn("xz-6-T1.kernel", set(names) - set(scored))
        self.assertIn("sort-words.single", set(names) - set(scored))
        self.assertIn("rm-tree", scored)

    def test_release_evidence(self):
        load = run_page()["load_speed"]
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            row = {"status": "verified", "ratio": 1.0, "ci": [1.0, 1.0], "ours_bytes": 10, "ref_bytes": 10}
            report = {"head": "a" * 40, "rows": [dict(row, host="linux", name=name)
                                                  for name in ("rm-tree", "xz-6-T1.kernel")]}
            spec = {"arch": "aarch64", "results": "results.json"}
            (root / "results.json").write_text(json.dumps(report))
            self.assertEqual([(r["name"], r["state"]) for r in load(spec, root, set())], [("rm-tree", "pass")])
            report["smoke"] = True
            (root / "results.json").write_text(json.dumps(report))
            self.assertEqual(load(spec, root, set()), [])
            report = {"head": "a" * 40, "rows": [dict(row, host="linux", name="no-such-row")]}
            (root / "results.json").write_text(json.dumps(report))
            with self.assertRaises(ValueError):
                load(spec, root, set())


class ShellAcidTest(unittest.TestCase):
    """The page reads the shell acid records it is given (DEV-601(2)(d))."""

    def write(self, folder, record):
        folder.mkdir(parents=True, exist_ok=True)
        (folder / f"{record['host']}-{record['arch']}.json").write_text(json.dumps(record))

    def test_the_page_shows_a_record(self):
        page = run_page()
        with tempfile.TemporaryDirectory() as directory:
            folder = Path(directory) / "shell-acid"
            self.write(folder, acid_record())
            rows = page["load_acid"](folder)
            self.assertEqual(page["load_acid"](Path(directory)), [])
        self.assertEqual(rows, [["Linux ARM64", shell, "Smoosh", f"{passed} of 3", str(2 - passed), "1", "1" * 12]
                                for shell, passed in (("psh", 1), ("dash", 0), ("bash --posix", 1))])
        data = {"commit": COMMIT, "mirror": None, "runs": [], "speed": [], "artifacts": [], "acid": rows}
        sections = list(page["tables"](data, page["Core"](ROOT / "userland")))
        text = page["render_markdown"](data, sections)
        self.assertIn("| Linux ARM64 | dash | Smoosh | 0 of 3 |", text)
        self.assertIn(f"]({page['SMOOSH_RUNNER']})", text)
        self.assertIn(f'<a href="{page["SMOOSH_RUNNER"]}">', page["render_html"](data, sections))

    def test_generated_seeds_and_shell_cases_share_a_release(self):
        page = run_page()
        run = acid_record()
        seeds = dict(run, format=1, binary="4" * 64, references={},
                     suites={"fuzz": {"cases": {"seed-0": {"result": "pass"}},
                                      "passed": 1, "failed": 0, "unspecified": 0}})
        with tempfile.TemporaryDirectory() as directory:
            folder = Path(directory) / "shell-acid"
            self.write(folder, run)
            self.write(folder / "seeds", seeds)
            rows = page["load_acid"](folder)
            self.assertEqual([row[2] for row in rows], ["Smoosh", "Smoosh", "Smoosh", "Fuzz seeds"])
            self.assertEqual(rows[-1][3:6], ["1 of 1", "0", "0"])
            # One record per host, and a seed record is a standalone fuzz score.
            self.write(folder / "seeds", run)
            with self.assertRaises(ValueError):
                page["load_acid"](folder)

    def test_the_page_refuses_a_score_by_the_withdrawn_rule(self):
        page = run_page()
        with self.assertRaisesRegex(ValueError, "withdrawn"):
            page["load_acid"](ROOT / "docs/portable/releases/654ca396/shell-acid")

    def test_every_published_record_is_valid(self):
        page = run_page()
        paths = sorted((ROOT / "docs/portable/releases").glob("*/shell-acid/*.json"))
        self.assertTrue(paths)
        for path in paths:
            record = page["check_acid"](json.loads(path.read_text()))
            self.assertTrue(re.fullmatch(rf"{record['host']}-{record['arch']}", path.stem))


class ReleasePageTest(unittest.TestCase):
    def test_family_evidence_and_local_default(self):
        import runpy
        sys.path.insert(0, str(ROOT / "scripts"))
        self.addCleanup(sys.path.pop, 0)
        page = runpy.run_path(str(ROOT / "scripts/release-page.py"))
        run = page["Run"](("linux", "aarch64"), "individual", COMMIT, "", "", None, None, False, True)
        row = page["option_row"]

        def measured(command, names):
            cases = {"mode": ("pass", None)}
            options = page["coverage"](command, cases, {"mode": sorted(names)})
            run.suites[command] = page["Suite"]((1, 0, 0), cases, options=options)
            return row(run, command, run.suites[command])

        measured("egrep", ["-n"])
        flags = page["OPTIONS"]["grep"].daily
        cells, met = measured("grep", flags - {"-n"})
        self.assertTrue(met)
        self.assertEqual(cells[2], f"{len(flags)}/{len(flags)}")
        self.assertIn(" (no matching case)", str(cells[4]))
        self.assertFalse(row(run, "egrep", run.suites["egrep"])[1])
        self.assertTrue(measured("egrep", ["@default-E"])[1])
        measured("zcmp", ["-i"])
        self.assertIn("-i (no matching case)", measured("zdiff", [])[0][4])
        cells, met = measured("ex", ["-s", "-v"])
        self.assertFalse(met)
        self.assertEqual(cells[2:4], ["0/1", "2/3"])
        self.assertEqual(measured("vi", [])[0][3], "0/10")
        measured("chown", ["--from"])
        self.assertEqual(measured("chgrp", ["@group"])[0][2], "1/2")
        measured("readlink", ["-e", "-m"])
        self.assertEqual(measured("realpath", [])[0][2], "0/5")
        self.assertEqual(measured("readlink", [])[0][2], "0/4")
        self.assertEqual(measured("chown", [])[0][2], "0/5")

    def test_privileged_option_needs_every_other_host(self):
        import runpy
        sys.path.insert(0, str(ROOT / "scripts"))
        self.addCleanup(sys.path.pop, 0)
        page = runpy.run_path(str(ROOT / "scripts/release-page.py"))

        def measured(host, status, reason=None, commit=COMMIT, command="renice", name="-u",
                     rest=("-g", "-n", "-p")):
            run = page["Run"]((host, "aarch64"), "individual", commit, "", "", None, None, False, True)
            cases = {"user": (status, reason), "rest": ("pass", None)}
            options = page["coverage"](command, cases, {"user": [name], "rest": list(rest)})
            run.suites[command] = page["Suite"](page["tally"](cases), cases, options=options)
            return run

        def row(run, *others, command="renice"):
            return page["option_row"](run, command, run.suites[command], [run, *others])

        mac = measured("macos", "unsupported", "privileged")
        linux, guest = measured("linux", "pass"), measured("breenix", "pass")
        cells, met = row(mac, linux, guest)
        self.assertTrue(met)
        self.assertEqual(cells[2], "3/4 + 1 privileged")
        self.assertIn("-u (privileged)", cells[4])
        # Passing on Linux does not stand in for a host that did not pass it.
        for other in (measured("freebsd", "unsupported", "privileged"), measured("breenix", "fail")):
            self.assertFalse(row(mac, linux, other)[1])
        self.assertTrue(row(mac, linux, guest, measured("freebsd", "pass"))[1])
        self.assertFalse(row(mac)[1])
        self.assertFalse(row(mac, measured("linux", "pass", commit="2" * 40))[1])
        # Only the privileged reason counts, and only on macOS.
        self.assertFalse(row(measured("macos", "unsupported", "host lacks the facility"), linux)[1])
        self.assertFalse(row(measured("macos", "fail"), linux)[1])
        self.assertFalse(row(measured("freebsd", "unsupported", "privileged"), linux)[1])
        # Reading the short host name needs no privilege, whatever its case says.
        host = dict(command="hostname", name="-s", rest=("-I", "-d", "-f"))
        cells, met = row(measured("macos", "unsupported", "privileged", **host),
                         measured("linux", "pass", **host), command="hostname")
        self.assertEqual((cells[2], met), ("3/4", False))

        class Core:
            commands, cases, root = ["renice"], {"renice": ["user", "rest"]}, self.base / "userland"
            host_data, unsafe = staticmethod(dict), {}
        data = {"commit": COMMIT, "mirror": None, "runs": [mac, linux, guest], "speed": [], "artifacts": []}
        table, = [t for t in page["tables"](data, Core()) if t.title == "Privileged options on macOS"]
        self.assertTrue(table.summary)
        self.assertEqual(table.rows, [[mac.name, "renice", "-u", [linux.name, guest.name]]])
        gaps = page["option_criteria"](data, Core())[2]
        self.assertFalse([g for g in gaps if g.startswith("macOS")], gaps)
        data["runs"] = [mac]
        gaps = page["option_criteria"](data, Core())[2]
        self.assertIn("macOS ARM64: 1 command without sufficient coverage", gaps)

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.base = Path(temp.name) / "release"
        shutil.copytree(FIXTURE, self.base)
        # The repository ignores lock files, so this one is written here.
        (self.base / "userland/Cargo.lock").write_text('version = 4\n\n[[package]]\nname = "echo"\n')

    def edit(self, name, change):
        path = self.base / name
        value = json.loads(path.read_text())
        change(value)
        path.write_text(json.dumps(value))

    def generate(self):
        out = self.base / "out"
        run = subprocess.run([sys.executable, ROOT / "scripts/release-page.py", self.base / "release.json",
                              "--userland", self.base / "userland", "--out", out], capture_output=True, text=True)
        if run.returncode:
            self.assertFalse(out.exists(), "a refused page was written")
            return run, None, None
        return run, (out / "index.html").read_text(), (out / "summary.md").read_text()

    def state(self, summary, criterion):
        return re.search(rf"^\| {re.escape(criterion)} \| (\w+) \| (.*)$", summary, re.M).groups()

    def test_sample_records(self):
        directory = self.base / "bin"
        directory.mkdir()
        for name, size in (("bu", 300), ("echo", 400), ("gzip", 600)):
            (directory / name).write_bytes(b"x" * size)
        self.edit("release.json", lambda m: m.update(artifacts=[
            {"host": "macos", "arch": "aarch64", "commit": COMMIT, "directory": "bin"}]))
        run, page, summary = self.generate()
        self.assertEqual(run.returncode, 0, run.stderr)

        # Full, with unsupported, only unsupported, failed, no record, then the case counts.
        self.assertIn("| macOS ARM64, bu links | 1 | 1 | 0 | 1 | 0 | 5 | 1 | 2 |", summary)
        self.assertIn("| Linux ARM64, bu links | 1 | 1 | 0 | 0 | 1 | 5 | 0 | 1 |", summary)
        self.assertIn("| FreeBSD x86-64, bu links | 3 | 0 | 0 | 0 | 0 | 8 | 0 | 0 |", summary)
        self.assertIn("| macOS ARM64, bu links | gzip | damaged-1 | failed |", summary)
        # Reasons in their fixed order. Totals alone carry no reason.
        self.assertIn("| macOS ARM64, bu links | 1 | 0 | 0 | 0 | 1 | 0 | 25.0% |", summary)
        self.assertIn("| Linux ARM64, bu links | 0 | 0 | 0 | 0 | 0 | 1 | 16.7% |", summary)

        # The upper end 1.20 and size 101% pass. The stored 1.00 verdict is ignored.
        self.assertIn("| gzip-1.kernel | 1.150 [1.100, 1.200] | 101.00% | pass |", summary)
        self.assertRegex(summary, r"\| gzip-6\.kernel \| .* \| miss \|")
        self.assertRegex(summary, r"\| gzip-9\.kernel \| .* \| miss \|")
        self.assertIn("| macOS ARM64 | gzip-1.kernel | — | — | not measured |", summary)

        self.assertIn("## Deliberately safer than GNU", summary)
        self.assertIn("| tar | CVE-2025-45582 | Refuses", summary)

        self.assertIn("| macOS ARM64 | 300 | 2 | 1,000 | 30.0% |", summary)
        self.assertIn(hashlib.sha256(b"x" * 300).hexdigest(), page)
        self.assertIn('<a href="records/macos-aarch64-bu/gzip.json">gzip</a>', page)
        self.assertIn("<tr><td>uname</td><td>macOS</td><td>system</td></tr>", page)

        state, rest = self.state(summary, "4. Suites")
        self.assertEqual(state, "open")
        self.assertIn("1 of 6 required hosts", rest)
        self.assertIn("1 suite without a record", rest)
        self.assertIn("Breenix ARM64: no run", rest)

    def complete(self):
        (self.base / "bin").mkdir()
        for name in ("bu", "echo", "gzip", "uname"):
            (self.base / "bin" / name).write_bytes(name.encode())
        for name in ("LICENSE-MIT", "LICENSE-APACHE", "NOTICE"):
            (self.base / "userland" / name).write_text(name)
        rows_scored = run_page()["ROWS"]

        hosts = [("macos", "aarch64"), ("linux", "aarch64"), ("linux", "x86_64"), ("freebsd", "x86_64"),
                 ("breenix", "aarch64"), ("breenix", "x86_64")]

        def complete(manifest):
            run = manifest["runs"][2]
            manifest["mirror"] = "4" * 40
            manifest["runs"] = [
                {**run, "host": host, "arch": arch, "form": form, "published": True, "image": "sha256:" + "3" * 64}
                for host, arch in hosts for form in ("bu", "individual")]
            manifest["artifacts"] = [{"host": host, "arch": arch, "commit": COMMIT, "directory": "bin"}
                                     for host, arch in hosts]
            manifest["speed"] = [{"arch": "aarch64", "results": "speed.json"},
                                 {"arch": "x86_64", "results": "x86.json"}]
        self.edit("release.json", complete)

        def rows(report, systems):
            row = report["rows"][0]
            report["rows"] = [{**row, "host": host, "name": name} for host in systems for name in rows_scored]
        shutil.copy(self.base / "speed.json", self.base / "x86.json")
        self.edit("speed.json", lambda r: rows(r, ["macos", "linux"]))
        self.edit("x86.json", lambda r: rows(r, ["linux"]))

    def test_complete_evidence_leaves_options_open(self):
        self.complete()
        run, _, summary = self.generate()
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertEqual(run.stdout, "6 of 7 criteria met, 1 open.\n")
        self.assertEqual(self.state(summary, "3. Options")[0], "open")

    def test_unsafe_outside_bu_sys_opens_binaries(self):
        self.complete()
        _, page, summary = self.generate()
        state, rest = self.state(summary, "5. Binaries")
        self.assertEqual(state, "met")
        self.assertIn("Uses of unsafe: 3 in crates/bu-sys and 0 in the other 4 packages.", rest)
        self.assertIn("<tr><td>crates/bu-sys</td><td>3</td></tr>", page)
        self.assertIn("<tr><td>echo</td><td>0</td></tr>", page)
        # Tests count too. A nested package answers for itself.
        userland = self.base / "userland"
        (userland / "echo/tests").mkdir()
        (userland / "echo/tests/raw.rs").write_text("fn f() { unsafe { g() } }\n")
        (userland / "gzip/nested").mkdir()
        (userland / "gzip/nested/Cargo.toml").write_text("[package]\n")
        (userland / "gzip/nested/lib.rs").write_text("unsafe extern \"C\" {}\n")
        (userland / "uname/src/lib.rs").unlink()
        _, page, summary = self.generate()
        state, rest = self.state(summary, "5. Binaries")
        self.assertEqual(state, "open")
        self.assertIn("echo: 1 use of unsafe", rest)
        self.assertIn("No source for uname", rest)
        self.assertNotIn("gzip: ", rest)
        self.assertIn("<tr><td>echo</td><td>1</td></tr>", page)

    def test_core_crates_forbid_unsafe_code(self):
        import runpy
        import tomllib
        sys.path.insert(0, str(ROOT / "scripts"))
        self.addCleanup(sys.path.pop, 0)
        page = runpy.run_path(str(ROOT / "scripts/release-page.py"))
        userland = ROOT / "userland"
        uses = page["Core"](userland).unsafe
        allowed = page["UNSAFE_PACKAGE"]
        self.assertGreater(uses[allowed], 0)
        self.assertEqual({p: n for p, n in uses.items() if n != 0}, {allowed: uses[allowed]})

        def lints(path):
            return tomllib.loads(path.read_text())
        shared = lints(userland / "Cargo.toml")["workspace"]["lints"]
        self.assertEqual(shared["rust"].pop("unsafe_code"), "forbid")
        self.assertEqual(shared["rust"]["unsafe_op_in_unsafe_fn"], "deny")
        self.assertEqual(shared["clippy"], {"undocumented_unsafe_blocks": "deny", "missing_safety_doc": "deny"})
        # Cargo cannot override one inherited lint, so bu-sys repeats the rest.
        self.assertEqual(lints(userland / allowed / "Cargo.toml")["lints"], shared)
        for package in set(uses) - {allowed}:
            manifest = lints(userland / package / "Cargo.toml")
            self.assertEqual(manifest.get("lints"), {"workspace": True}, package)
            roots = {userland / package / "src" / name for name in ("lib.rs", "main.rs")}
            roots |= set((userland / package / "src/bin").glob("*.rs"))
            roots |= {userland / package / row["path"]
                      for row in [manifest.get("lib", {}), *manifest.get("bin", [])] if "path" in row}
            roots = [r for r in roots if r.is_file()]
            self.assertTrue(roots, package)
            for root in roots:
                self.assertIn("\n#![forbid(unsafe_code)]\n", "\n" + root.read_text(), root.relative_to(ROOT))

    def test_unsafe_code_states_its_safety(self):
        # Clippy sees one target at a time, and no check runs it. This reads the source, Breenix code included.
        import runpy
        sys.path.insert(0, str(ROOT / "scripts"))
        self.addCleanup(sys.path.pop, 0)
        page = runpy.run_path(str(ROOT / "scripts/release-page.py"))

        def undocumented(source):
            """Lines whose unsafe keyword has no SAFETY comment, or no Safety section for a function."""
            lines, uses = source.splitlines(), []
            page["unsafe_uses"](source, uses)
            found = []
            for at in uses:
                number = source.count("\n", 0, at)
                marker = "# Safety" if re.match(r"unsafe\s+(extern\s+\"C\"\s+)?fn\b", source[at:]) else "SAFETY:"
                above = number - 1
                # Climb to the start of the statement, but not into the one before it.
                while above >= 0 and re.search(r"[^;{}\s]\s*$", lines[above]) \
                        and not lines[above].lstrip().startswith("//") and "unsafe" not in lines[above]:
                    above -= 1
                comment = []
                while above >= 0 and lines[above].lstrip().startswith("//"):
                    comment.append(lines[above])
                    above -= 1
                if marker not in "\n".join(comment):
                    found.append(number + 1)
            return found

        bare = "pub fn f(p: &u8) -> u8 {\n    unsafe { *(p as *const u8) }\n}\n"
        self.assertEqual(undocumented(bare), [2])
        self.assertEqual(undocumented(bare.replace("    unsafe", "    // SAFETY: p is live.\n    unsafe")), [])
        self.assertEqual(undocumented("/// Read it.\npub unsafe fn f() {}\n"), [2])
        self.assertEqual(undocumented("/// # Safety\n/// Call it once.\npub unsafe fn f() {}\n"), [])
        for source in sorted((ROOT / "userland" / page["UNSAFE_PACKAGE"]).rglob("*.rs")):
            self.assertEqual(undocumented(source.read_text()), [], source.relative_to(ROOT))

    def test_known_issue_explains_both_forms(self):
        issues = {"commit": COMMIT, "issues": [
            {"case": "echo/new-case", "host": "macos", "arch": "aarch64",
             "forms": ["individual", "bu"], "reason": "The release refuses -x.", "fix": "abcdef12"}
        ]}
        (self.base / "known-issues.json").write_text(json.dumps(issues))
        run, page, summary = self.generate()
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertIn("| echo/new-case | macOS ARM64 | individual binaries and bu links | "
                      "The release refuses -x. | abcdef12 |", summary)
        self.assertIn("<h2>Known issues</h2>", page)
        self.assertIn("<td>The release refuses -x.</td><td>abcdef12</td>", page)

    def test_extra_case_is_not_a_gap_or_a_substitute(self):
        def extend(record):
            record["cases"].append({"id": "new-case", "status": "fail", "detail": None})
            record["failed"] += 1
        self.edit("macos/echo.json", extend)
        self.edit("macos/gzip.json", lambda r: r["cases"][0].update(id="replacement"))
        run, page, summary = self.generate()
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertNotIn("0 cases missing", summary)
        self.assertIn("1 case missing, 1 undeclared", summary)
        self.assertIn("2/1/0 failed", page)
        self.assertIn("| macOS ARM64, bu links | echo | 1 undeclared | failed |", summary)
        self.assertNotIn("new-case", summary)

    def test_extra_unsupported_case_without_reason_names_suite(self):
        def extend(record):
            record["cases"].append({"id": "private-id", "status": "unsupported", "detail": None})
            record["unsupported"] += 1
        self.edit("macos/echo.json", extend)
        run, page, summary = self.generate()
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertIn("| macOS ARM64, bu links | echo | 1 undeclared | unsupported (no recorded reason) |", summary)
        self.assertNotIn("private-id", page)

    def test_truncated_record_fails_its_suite(self):
        # The totals agree with the remaining cases, so only the manifest shows the gap.
        def truncate(record):
            record["cases"].pop()
            record["passed"] -= 1
        self.edit("macos/echo.json", truncate)
        # These totals claim a pass that no case result supports.
        self.edit("macos/uname.json", lambda r: r.update(passed=2))
        _, page, summary = self.generate()
        self.assertIn("| macOS ARM64, bu links | 0 | 0 | 0 | 3 | 0 |", summary)
        self.assertIn("| macOS ARM64, bu links | echo | — | 1 case missing, 0 undeclared |", summary)
        self.assertIn("counts disagree with the cases", page)

    def test_output_names_no_person_or_machine(self):
        secrets = ["/" + "Users/sample/private", "/home/sample", "192.0.2.7", "2001:db8::7", "sample-host.local"]
        text = " ".join(secrets)

        def poison(record):
            record["host"] = record["path"] = text
            for case in record["cases"]:
                if case["detail"]:
                    case["detail"] = text
            record["cases"].append({"id": text, "status": "fail", "detail": text})
            record["failed"] += 1
        for command in ("gzip", "uname"):
            self.edit(f"macos/{command}.json", poison)
        self.edit("speed.json", lambda r: [row.update(reference=text) for row in r["rows"]])
        self.edit("release.json", lambda m: m["runs"][0].update(account=text))
        (self.base / "macos/gzip.json").rename(self.base / "macos/sample-host.local.json")
        run, page, summary = self.generate()
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertIn("| macOS ARM64, bu links | gzip |", summary)
        for output in (page, summary):
            for secret in [*secrets, "sample"]:
                self.assertNotIn(secret, output)
            self.assertNotIn(str(self.base), output)

        for key, value in (("version", "192.0.2.7"), ("published", "/home/sample"), ("toolchain", text), ("host", text)):
            with self.subTest(key):
                shutil.copy(FIXTURE / "release.json", self.base)
                shutil.rmtree(self.base / "out", ignore_errors=True)
                self.edit("release.json", lambda m: m["runs"][0].update({key: value}))
                run, page, _ = self.generate()
                self.assertNotEqual(run.returncode, 0)
                self.assertIn(key, run.stderr)

    def test_unsupported_only_suite_is_not_a_pass(self):
        path = self.base / "freebsd.tsv"
        path.write_text(re.sub(r"(uname\t\w+)\tpass\t-", r"\1\tunsupported\tprivileged", path.read_text()))
        _, page, summary = self.generate()
        self.assertIn("| FreeBSD x86-64, bu links | 2 | 0 | 1 | 0 | 0 | 6 | 0 | 2 |", summary)
        self.assertIn("<td>0/0/2 unsupported only</td>", page)

    def test_contradictory_totals_do_not_replace_the_cases(self):
        self.edit("macos/gzip.json", lambda r: r.update(passed=4, failed=0, unsupported=0))
        _, page, summary = self.generate()
        self.assertIn("<td class=\"bad\">2/1/1 incomplete (counts disagree with the cases)</td>", page)
        self.assertIn("| macOS ARM64, bu links | 1 | 1 | 0 | 1 | 0 | 5 | 1 | 2 |", summary)

    def test_private_link_is_not_copied(self):
        self.edit("release.json", lambda m: m["runs"][0].update(link="records/sample-user/sample-host"))
        _, page, _ = self.generate()
        self.assertNotIn("sample", page)

    def test_freebsd_differences_are_listed(self):
        path = self.base / "userland/uname/suite/hosts.tsv"
        path.write_text(path.read_text() + "system\tstderr\tfreebsd\nlist\tstdout\tfreebsd\n")
        table = self.base / "freebsd.tsv"
        table.write_text(table.read_text().replace("gzip\towner\tpass\t-", "gzip\towner\tunsupported\tprivileged"))
        _, page, _ = self.generate()
        self.assertIn("<tr><td>uname</td><td>FreeBSD</td><td>system, list</td></tr>", page)
        self.assertIn("<tr><td>FreeBSD x86-64, bu links</td><td>gzip</td><td>privileged</td><td>owner</td></tr>", page)

    def test_unexplained_case_is_named(self):
        self.edit("macos/uname.json", lambda r: r["cases"][1].update(detail="reason missing"))
        _, page, _ = self.generate()
        self.assertIn("<td>uname</td><td>no recorded reason</td><td>list</td>", page)
        self.assertNotIn("reason missing", page)

    def test_negative_count_is_refused(self):
        (self.base / "linux.tsv").write_text(
            "command\tpassed\tfailed\tunsupported\necho\t1\t1\t0\ngzip\t5\t-1\t0\nuname\t2\t0\t0\n")
        run, _, _ = self.generate()
        self.assertNotEqual(run.returncode, 0)
        self.assertIn("expected a count", run.stderr)

    def test_failed_breenix_bu_run_opens_binaries(self):
        self.complete()
        table = (self.base / "freebsd.tsv").read_text()
        (self.base / "failed.tsv").write_text(table.replace("echo\tplain\tpass", "echo\tplain\tfail"))
        self.edit("release.json", lambda m: [r.update(records="failed.tsv") for r in m["runs"]
                                             if (r["host"], r["form"]) == ("breenix", "bu")])
        _, _, summary = self.generate()
        state, rest = self.state(summary, "5. Binaries")
        self.assertEqual(state, "open")
        self.assertIn("Breenix ARM64: no clean run of the bu links", rest)
        self.assertIn("Breenix x86-64: no clean run of the bu links", rest)

    def test_freebsd_architectures_do_not_combine(self):
        self.complete()

        def split(manifest):
            for run in manifest["runs"]:
                if (run["host"], run["form"]) == ("freebsd", "bu"):
                    run["arch"] = "aarch64"
        self.edit("release.json", split)
        _, _, summary = self.generate()
        state, rest = self.state(summary, "5. Binaries")
        self.assertEqual(state, "open")
        self.assertIn("FreeBSD x86-64: no clean run of the bu links", rest)

    def test_evidence_from_another_commit_meets_nothing(self):
        self.complete()
        rows = len(run_page()["ROWS"])
        other = "5" * 40
        (self.base / "old.tsv").write_text((self.base / "freebsd.tsv").read_text().replace(COMMIT, other))

        def age(manifest):
            for run in manifest["runs"]:
                if (run["host"], run["arch"], run["form"]) == ("linux", "aarch64", "bu") or run["host"] == "macos":
                    run.update(commit=other, records="old.tsv")
            manifest["artifacts"][2]["commit"] = other
        self.edit("release.json", age)
        self.edit("x86.json", lambda r: r.update(head=other))
        _, _, summary = self.generate()
        for criterion, gap in (("2. Hosts", "macOS ARM64: no full run at the release commit"),
                               ("4. Suites", "Linux ARM64, bu links: recorded at 555555555555"),
                               ("5. Binaries", "Linux ARM64: no clean run of the bu links"),
                               ("5. Binaries", "Linux x86-64: sizes from another commit"),
                               ("Speed", f"Linux x86-64: {rows} of {rows} rows from another commit")):
            state, rest = self.state(summary, criterion)
            self.assertEqual(state, "open")
            self.assertIn(gap, rest)
        self.assertIn("4 of 6 required hosts meet the bar", summary)
        # The older results stay on the page.
        self.assertIn("| Linux ARM64, bu links | 3 | 0 | 0 | 0 | 0 | 8 | 0 | 0 |", summary)

    def test_missing_version_and_checksums_open_evidence(self):
        self.complete()

        def strip(manifest):
            for run in manifest["runs"]:
                if run["host"] == "breenix":
                    del run["version"]
            manifest["artifacts"] = [a for a in manifest["artifacts"] if a["host"] != "breenix"]
        self.edit("release.json", strip)
        _, _, summary = self.generate()
        state, rest = self.state(summary, "6. Evidence")
        self.assertEqual(state, "open")
        self.assertIn("Breenix ARM64, bu links: no host version, no artifact checksums", rest)
        self.assertNotIn("Linux", rest)


if __name__ == "__main__":
    unittest.main()
