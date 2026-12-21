import csv
import json
from pathlib import Path
import re
import runpy
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
BATTERY = ROOT / "tests/shell-acid"
sys.path.insert(0, str(ROOT / "scripts"))
import release_records  # noqa: E402

acid = runpy.run_path(str(ROOT / "scripts/shell-acid.py"))
oils = runpy.run_path(str(BATTERY / "import_oils.py"))

SPEC = b"""## compare_shells: dash bash ash

#### agreed
echo $((1 +
  1))
## stdout: 2

#### one shell differs
echo x
## stdout: x
## OK ash stdout: y

#### neither shell has it
echo x
## N-I dash/ash status: 2
## N-I dash/ash stdout-json: ""

#### agreed override
false
## status: 0
## BUG dash/ash status: 1
## STDERR:
# not output
oops
## END

#### needs a tracer
strace -- $SH -c pwd 2> err.txt
wc -l err.txt
## stdout: 1 err.txt
"""


class VendoredTest(unittest.TestCase):
    def test_the_suites_are_whole(self):
        smoosh, spec = (acid["load"](name) for name in ("smoosh", "oils"))
        self.assertEqual((len(smoosh.cases), len(spec.cases)), (186, 389))
        for suite, license in ((smoosh, "LICENSE"), (spec, "LICENSE.txt")):
            self.assertRegex(suite.upstream, r"^[0-9a-f]{40}$")
            self.assertTrue((BATTERY / suite.name / license).is_file())
            # A license's own template is not a copyright notice.
            notices = [line for file in (license, "COPYRIGHT") if (BATTERY / suite.name / file).is_file()
                       for line in (BATTERY / suite.name / file).read_text().splitlines()
                       if re.match(r"\s*Copyright \(c\) \d{4}", line)]
            self.assertEqual(len(notices), 1, suite.name)
        extra = {path.name for suite in (smoosh, spec) for path in (BATTERY / suite.name).iterdir()
                 if path.suffix in (".out", ".err", ".ec") and path.stem not in suite.cases}
        # Upstream has no case for this one.
        self.assertEqual(extra, {"semantics.command.path.ec"})
        # The rules account for the dropped cases.
        with (BATTERY / "oils/selection.tsv").open() as stream:
            rows = list(csv.DictReader(stream, delimiter="\t"))
        for row in rows:
            dropped = sum(int(row[rule]) for rule in oils["RULES"])
            self.assertEqual(int(row["cases"]), int(row["selected"]) + dropped, row["#file"])
        self.assertEqual(sum(int(row["selected"]) for row in rows), len(spec.cases))

    def test_smoosh_is_scored_by_its_own_runner(self):
        cases = acid["load"]("smoosh").cases
        case = cases["builtin.cd.pwd"]
        self.assertEqual((case.unasserted, case.expected["status"], case.limit), (("stdout", "stderr"), "exit 0", 5))
        # An empty file is a file, and so it is compared.
        self.assertEqual(cases["builtin.source.nonexistent"].unasserted, ())
        upstream = (BATTERY / "smoosh/COMMIT").read_text().strip()
        self.assertEqual(release_records.SMOOSH_RUNNER,
                         f"https://github.com/mgree/smoosh/blob/{upstream}/tests/shell_tests.sh")

    def test_the_plan_gives_each_suite_its_limit(self):
        cases = [acid["Case"](suite, name, {}, limit=limit) for suite, name, limit in
                 (("smoosh", "builtin.cd.pwd", 5), ("oils", "builtin-cd-10", 60))]
        with tempfile.TemporaryDirectory() as directory:
            acid["stage"](Path(directory), cases)
            rows = [line.split("\t") for line in (Path(directory) / "plan").read_text().splitlines()]
        self.assertEqual([(row[1], row[-1]) for row in rows], [("file", "5"), ("stdin", "60")])

    def test_a_mark_must_cover_compared_streams(self):
        with tempfile.TemporaryDirectory() as directory:
            shutil.copytree(BATTERY / "smoosh", Path(directory) / "smoosh")
            with (Path(directory) / "smoosh/unspecified.tsv").open("a") as stream:
                stream.write("builtin.cd.pwd\tstderr\tXCU 1.4 STDERR\t-\twording\n")
            with self.assertRaisesRegex(ValueError, "not compared: builtin.cd.pwd"):
                acid["load"]("smoosh", Path(directory))

    def test_a_missing_file_is_named(self):
        for suite, file in (("smoosh", "benchmark.while.test"), ("smoosh", "benchmark.while.out"),
                            ("oils", "builtin-cd-10.test")):
            with tempfile.TemporaryDirectory() as directory:
                shutil.copytree(BATTERY / suite, Path(directory) / suite)
                (Path(directory) / suite / file).unlink()
                with self.assertRaisesRegex(ValueError, re.escape(file)):
                    acid["load"](suite, Path(directory))
        with tempfile.TemporaryDirectory() as directory, self.assertRaises(ValueError):
            acid["load"]("smoosh", Path(directory))

    def test_the_importer_selects_agreed_cases(self):
        with tempfile.TemporaryDirectory() as directory:
            (Path(directory) / "spec").mkdir()
            (Path(directory) / "spec/some.test.sh").write_bytes(SPEC)
            [(name, total, chosen, dropped)] = oils["convert"](Path(directory))
        self.assertEqual((name, total), ("some.test.sh", 5))
        self.assertEqual(dropped, {"disagree": 1, "not-implemented": 1, "strace": 1})
        self.assertEqual([stem for stem, _ in chosen], ["some-01", "some-04"])
        results = [{key: value for key, (_, value) in case.result("dash").items()} for _, case in chosen]
        self.assertEqual(results, [{"stdout": b"2\n"}, {"status": 1, "stderr": b"oops\n"}])


class ScoreTest(unittest.TestCase):
    def score(self, *got, **options):
        case = acid["Case"]("smoosh", "x", {"stdout": b"a\n", "stderr": b"", "status": "exit 0"}, **options)
        return acid["score"](case, *got)

    def test_only_an_exact_match_passes(self):
        self.assertEqual(self.score("exit 0", b"a\n", b""), {"result": "pass"})
        for got, stream in ((("exit 0", b"a", b""), "stdout"), (("exit 0", b"a\n", b"\xff"), "stderr"),
                            (("exit 1", b"a\n", b""), "status"), (("signal 11", b"a\n", b""), "status"),
                            (("timeout", b"a\n", b""), "status")):
            self.assertEqual(self.score(*got), {"result": "fail", "differs": [stream]})

    def test_an_unasserted_stream_is_not_compared_but_is_flagged(self):
        row = self.score("exit 0", b"a\n", b"x", unasserted=("stderr",))
        self.assertEqual(row, {"result": "pass", "unasserted": ["stderr"]})

    def test_a_mark_covers_only_its_streams(self):
        mark = {"section": "XCU 1.4 STDERR", "open": ("stderr", "status")}
        self.assertEqual(self.score("exit 0", b"a\n", b"", **mark), {"result": "pass"})
        self.assertEqual(self.score("exit 2", b"a\n", b"x", **mark)["result"], "unspecified")
        self.assertEqual(self.score("exit 0", b"b\n", b"x", **mark)["result"], "fail")
        self.assertEqual(self.score("signal 11", b"a\n", b"x", **mark)["result"], "fail")
        self.assertEqual(self.score("timeout", b"a\n", b"x", **mark)["result"], "fail")
        self.assertNotIn("section_2017", self.score("exit 2", b"a\n", b"", **mark))
        changed = self.score("exit 2", b"a\n", b"", section_2017="XCU sh", **mark)
        self.assertEqual((changed["section"], changed["section_2017"]), ("XCU 1.4 STDERR", "XCU sh"))


class RecordTest(unittest.TestCase):
    def record(self):
        def suites(first):
            cases = {"a": {"result": "pass", "unasserted": ["stderr"]} if first else {"result": "fail", "differs": ["stdout"]},
                     "b": {"result": "fail", "differs": ["stderr"]},
                     "c": {"result": "unspecified", "differs": ["status"], "section": "XCU 2.15 set",
                           "section_2017": "XCU 2.14 set"}}
            return {"smoosh": {"upstream": "3" * 40, **release_records.tally_acid(cases), "cases": cases}}
        return {"format": 2, "commit": "1" * 40, "host": "linux", "arch": "aarch64", "shell": "psh",
                "binary": "2" * 64, "suites": suites(True),
                "references": {"dash": suites(False), "bash --posix": suites(True)}}

    def test_a_misleading_record_is_refused(self):
        def change(path, value):
            record = self.record()
            *parents, last = path
            row = record
            for key in parents:
                row = row[key]
            row[last] = value
            return record

        cases = "suites", "smoosh", "cases"
        release_records.check_acid(self.record())
        for record in (change(("suites", "smoosh", "passed"), 2),
                       change((*cases, "b", "result"), "pass"),
                       change((*cases, "a", "differs"), ["stdout"]),
                       change((*cases, "c", "section"), ""),
                       change((*cases, "c", "section_2017"), ""),
                       change((*cases, "b", "differs"), []),
                       change((*cases, "b", "unrecorded"), True),
                       change(("references", "dash", "smoosh", "passed"), 1),
                       change(("references", "dash"), {}),
                       change(("references",), {}),
                       change(("suites",), {})):
            with self.assertRaises(ValueError):
                release_records.check_acid(record)

    def test_a_record_is_saved_once_in_the_records_cache(self):
        # The release page is Wonderland's, and reads the records it is given (DEV-601(2)(d)),
        # so a run's record goes to the records cache, not into a Breenix path the cut deletes.
        run = self.record()
        seeds = dict(run, format=1, binary="4" * 64, references={},
                     suites={"fuzz": {"cases": {"seed-0": {"result": "pass"}},
                                      "passed": 1, "failed": 0, "unspecified": 0}})
        with tempfile.TemporaryDirectory() as directory, mock.patch.object(release_records, "CACHE", Path(directory)):
            folder = Path(directory) / ("1" * 40) / "shell-acid"
            self.assertEqual(release_records.save_acid(run), folder / "linux-aarch64.json")
            self.assertEqual(release_records.save_acid(seeds), folder / "seeds/linux-aarch64.json")
            for record in (run, seeds):
                with self.assertRaises(FileExistsError):
                    release_records.save_acid(record)
            self.assertEqual(json.loads((folder / "linux-aarch64.json").read_text()), run)
            with self.assertRaises(ValueError):
                release_records.save_acid(dict(run, shell="dash"))

    def test_breenix_copy_saves_without_breplay(self):
        # Breenix's copy of release_records.py loses its `# wonderland: cut` lines at the
        # cut, when tools/breplay leaves (DEV-601(2)(b)). What is left must still import and
        # save a record in a tree without breplay, and refuse option records.
        with tempfile.TemporaryDirectory() as directory:
            tree = Path(directory)
            (tree / "scripts").mkdir()
            source = (ROOT / "scripts/release_records.py").read_text()
            kept = "".join("\n" if line.rstrip().endswith("# wonderland: cut") else line
                           for line in source.splitlines(keepends=True))
            (tree / "scripts/release_records.py").write_text(kept)
            # Breenix's own guest conversion (DEV-602(2)(c)) imports the trimmed copy, with
            # Breenix's overlay inventory (DEV-605(2)(b)).
            for name in ("release_records_guest.py", "options-breenix.tsv"):
                shutil.copy(ROOT / "scripts" / name, tree / "scripts")
            copy = runpy.run_path(str(tree / "scripts/release_records.py"))
            self.assertEqual((copy["OPTIONS"], copy["BREPLAY"]), ({}, {}))
            with mock.patch.dict(copy["save_acid"].__globals__, CACHE=tree / "cache"):
                self.assertTrue(copy["save_acid"](self.record()).is_file())
            summary = {"kind": "summary", "selection": ["echo"], "unknown": [],
                       "tree": {"commit": "1" * 40, "dirty": False},
                       "suites": [{"pkg": "echo", "build": {"status": "ok"}, "passed": 1, "failed": 0,
                                   "cases": [{"id": "literal", "status": "pass"}]}]}
            (tree / "guest.json").write_text(json.dumps(summary))
            # It still converts a guest run; tests/release_records_guest_test.py shows it
            # refuses option records there once the checkout checks pass (DEV-605(2)(c)).
            result = subprocess.run([sys.executable, tree / "scripts/release_records_guest.py", "--btest",
                                     tree / "guest.json"], capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn(f"echo\tliteral\tpass\t-\t{'1' * 40}\n", result.stdout)


if __name__ == "__main__":
    unittest.main()
