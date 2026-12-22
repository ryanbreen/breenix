"""Tests of selector.py: the four cases of ruling DEV-585 on the committed
batteries' headers, with a small workspace graph and with the real one, and
the reason printed for each battery (DEV-591(2)(e)). The last test checks
that the batteries' files are tracked."""
import contextlib
import io
import pathlib
import subprocess
import unittest

import selector

# A cut-down workspace in the shape `cargo metadata` gives: a package's
# directory and the path dependencies of its binaries.
WORKSPACE = {
    "fmt": ("userland/fmt", {"bu-diag", "bu-io"}),
    "lzop": ("userland/lzop", {"bu-diag", "bu-lzo"}),
    "curl": ("userland/curl", {"bu-diag", "bu-http"}),
    "psh": ("userland/psh", {"bu-diag"}),
    "fixtured": ("userland/fixtured", {"bu-fixture", "bu-diag"}),
    "battery": ("userland/battery", {"bu-diag"}),
    "bu-diag": ("userland/crates/bu-diag", set()),
    "bu-io": ("userland/crates/bu-io", set()),
    "bu-lzo": ("userland/crates/bu-lzo", set()),
    "bu-http": ("userland/crates/bu-http", set()),
    "bu-fixture": ("userland/crates/bu-fixture", set()),
}


class SelectTest(unittest.TestCase):
    def setUp(self):
        self.batteries = selector.headers()
        self.assertEqual(set(self.batteries), {
            "archive-roundtrip", "bytes-tar", "compare-merge", "file-trees", "net-edit", "numbers-dates",
            "report-generator", "text-pipeline"})

    def pick(self, *paths, workspace=WORKSPACE):
        return selector.select(list(paths), workspace, self.batteries)

    def test_command_change_selects_the_batteries_that_run_it(self):
        self.assertEqual(self.pick("userland/fmt/src/lib.rs"), ["report-generator", "text-pipeline"])
        self.assertEqual(self.pick("userland/curl/src/main.rs"), ["net-edit"])

    def test_shared_crate_change_follows_the_dependency_closure(self):
        self.assertEqual(self.pick("userland/crates/bu-lzo/src/lib.rs"), ["archive-roundtrip"])
        self.assertEqual(self.pick("userland/crates/bu-io/src/lib.rs"), ["report-generator", "text-pipeline"])
        # psh runs each step, so a crate psh depends on selects each battery.
        self.assertEqual(self.pick("userland/crates/bu-diag/src/lib.rs"), sorted(self.batteries))
        # The same answer from the real workspace graph.
        real = selector.packages(selector.metadata())
        self.assertIn("archive-roundtrip", self.pick("userland/crates/bu-lzo/src/lib.rs", workspace=real))
        self.assertNotIn("net-edit", self.pick("userland/crates/bu-lzo/src/lib.rs", workspace=real))

    def test_fixture_server_runner_and_battery_files(self):
        self.assertEqual(self.pick("userland/crates/bu-fixture/src/ftp.rs"), ["net-edit"])
        self.assertEqual(self.pick("userland/fixtured/src/lib.rs"), ["net-edit"])
        self.assertEqual(self.pick("userland/battery/src/run.rs"), sorted(self.batteries))
        self.assertEqual(self.pick("userland/batteries/archive-roundtrip/battery.sh"), ["archive-roundtrip"])

    def test_each_pick_says_why(self):
        why = selector.reasons(
            ["userland/fmt/src/lib.rs", "userland/crates/bu-lzo/src/lib.rs", "userland/crates/bu-fixture/src/ftp.rs",
             "userland/batteries/net-edit/battery.sh", "kernel/src/main.rs"],
            WORKSPACE, self.batteries)
        self.assertEqual(why, {
            "report-generator": ["userland/fmt/src/lib.rs changes fmt, which the header names"],
            "text-pipeline": ["userland/fmt/src/lib.rs changes fmt, which the header names"],
            "archive-roundtrip": ["userland/crates/bu-lzo/src/lib.rs changes bu-lzo, which lzop uses"],
            "net-edit": ["userland/crates/bu-fixture/src/ftp.rs changes bu-fixture, which the fixture server uses",
                         "userland/batteries/net-edit/battery.sh is the battery's own file"],
        })
        runner = selector.reasons(["userland/battery/src/run.rs"], WORKSPACE, self.batteries)
        self.assertEqual(runner["net-edit"], ["userland/battery/src/run.rs changes the runner"])
        diag = "userland/crates/bu-diag/src/lib.rs changes bu-diag, which "
        shell = selector.reasons(["userland/crates/bu-diag/src/lib.rs"], WORKSPACE, self.batteries)
        only_shell = [diag + "psh, the step shell, uses"]
        self.assertEqual(shell, {
            "text-pipeline": [diag + "psh, the step shell, uses", diag + "fmt uses"],
            "report-generator": [diag + "psh, the step shell, uses", diag + "fmt uses"],
            "archive-roundtrip": [diag + "psh, the step shell, uses", diag + "lzop uses"],
            "net-edit": [diag + "the fixture server uses", diag + "psh, the step shell, uses", diag + "curl uses"],
            "file-trees": only_shell,
            "numbers-dates": only_shell,
            "compare-merge": only_shell,
            "bytes-tar": only_shell,
        })
        two = {"t": ({"fmt", "lzop", "curl"}, False)}
        self.assertEqual(selector.reasons(["userland/crates/bu-diag/x.rs"], WORKSPACE, two)["t"][1],
                         "userland/crates/bu-diag/x.rs changes bu-diag, which curl, fmt, and lzop use")

    def test_the_command_prints_each_battery_and_why(self):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            self.assertEqual(selector.main(["selector.py", "userland/fmt/src/lib.rs"]), 0)
        self.assertEqual(out.getvalue(),
                         "report-generator\tuserland/fmt/src/lib.rs changes fmt, which the header names\n"
                         "text-pipeline\tuserland/fmt/src/lib.rs changes fmt, which the header names\n")

    def test_change_outside_wonderland_selects_nothing(self):
        self.assertEqual(self.pick("kernel/src/main.rs", "docs/boot-path.md", "tools/breplay/src/main.rs"), [])
        self.assertEqual(self.pick("userland/batteries/README.md"), [])


class CommittedTest(unittest.TestCase):
    def test_battery_files_are_tracked(self):
        """A battery's inputs, fixture, and goldens must reach the repository and
        bdev's sync, which carry tracked files alone. An ignored file (the root
        .gitignore has *.log) stays behind without a word from git add."""
        here = pathlib.Path(__file__).resolve().parent
        out = subprocess.run(
            ["git", "ls-files", "--others", "--", "."],
            cwd=here, capture_output=True, text=True, check=True).stdout
        untracked = [p for p in out.splitlines() if "__pycache__" not in p]
        self.assertEqual(untracked, [])


if __name__ == "__main__":
    unittest.main()
