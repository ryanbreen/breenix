import csv
import json
from pathlib import Path
import re
import runpy
import shutil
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

    def test_a_stream_without_a_smoosh_file_is_expected_empty(self):
        case = acid["load"]("smoosh").cases["builtin.cd.pwd"]
        self.assertEqual(case.expected, {"stdout": b"", "stderr": b"", "status": "exit 0"})
        self.assertEqual(case.absent, ("stdout", "stderr"))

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

    def test_a_stream_without_a_file_is_flagged_but_fails(self):
        row = self.score("exit 0", b"a\n", b"x", absent=("stderr",))
        self.assertEqual(row, {"result": "fail", "differs": ["stderr"], "unrecorded": True})
        self.assertNotIn("unrecorded", self.score("exit 1", b"a\n", b"x", absent=("stderr",)))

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


class RecordTest(unittest.TestCase):
    def record(self):
        cases = {"a": {"result": "pass"}, "b": {"result": "fail", "differs": ["stderr"], "unrecorded": True},
                 "c": {"result": "unspecified", "differs": ["status"], "section": "XCU sh EXIT STATUS"}}
        return {"format": 1, "commit": "1" * 40, "host": "linux", "arch": "aarch64", "shell": "psh",
                "binary": "2" * 64, "suites": {
                    "smoosh": {"upstream": "3" * 40, **release_records.tally_acid(cases), "cases": cases}}}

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
                       change((*cases, "b", "differs"), []),
                       change(("suites",), {})):
            with self.assertRaises(ValueError):
                release_records.check_acid(record)

    def test_the_page_shows_a_saved_record(self):
        page = runpy.run_path(str(ROOT / "scripts/release-page.py"))
        with tempfile.TemporaryDirectory() as directory, mock.patch.object(release_records, "ROOT", Path(directory)):
            saved = release_records.save_acid(self.record())
            self.assertTrue(saved.match("docs/portable/releases/11111111/shell-acid/linux-aarch64.json"))
            with self.assertRaises(FileExistsError):
                release_records.save_acid(self.record())
            rows = page["load_acid"](saved.parent)
            self.assertEqual(page["load_acid"](Path(directory)), [])
        self.assertEqual(rows, [["Linux ARM64", "Smoosh", "1 of 3", "1", "1", "1", "1" * 12]])
        data = {"commit": "1" * 40, "mirror": None, "runs": [], "speed": [], "artifacts": [], "acid": rows}
        sections = list(page["tables"](data, page["Core"](ROOT / "userland")))
        self.assertIn("| Linux ARM64 | Smoosh | 1 of 3 |", page["render_markdown"](data, sections))

    def test_every_saved_record_is_valid(self):
        for path in (ROOT / "docs/portable/releases").glob("*/shell-acid/*.json"):
            record = release_records.check_acid(json.loads(path.read_text()))
            self.assertTrue(re.fullmatch(rf"{record['host']}-{record['arch']}", path.stem))


if __name__ == "__main__":
    unittest.main()
