import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import bench
from test_bench import pair
from workloads import Row


class CommandTest(unittest.TestCase):
    def test_touch_restore_has_identical_parent_timestamps(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "data").mkdir()
            (root / "data/tiny").write_bytes(b"same file")
            command = ["bash", bench.WORKER, root / "data", "/usr/bin/touch", "/usr/bin/touch",
                       "tree", "O", "-t", "202001010000", "tiny"]
            env = dict(os.environ, SB_DATA="tiny", SB_VERIFY="tree-digest")
            result = subprocess.run(command, env=env, cwd=root, capture_output=True)
            self.assertEqual(result.returncode, 0, result.stderr)

    def test_date_window_uses_the_precise_clock(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "data").mkdir()
            (root / "data/tiny").write_bytes(b"x")
            # Hold the whole-second variable one second behind, as the coarse
            # clock is just after each boundary. The tools read the precise one.
            (root / "clock").write_text(
                "unset EPOCHSECONDS\nEPOCHSECONDS=$(( ${EPOCHREALTIME%.*} - 1 ))\n"
                "gawk() { awk \"$@\"; }\n"
                "now() { echo \"${EPOCHREALTIME%.*}\"; }\n"
                "late() { echo \"$(( ${EPOCHREALTIME%.*} + 60 ))\"; }\n")
            env = dict(os.environ, BASH_ENV=str(root / "clock"), SB_DATA="tiny",
                       SB_VERIFY="structural", SB_SETUP="date")
            for tool, accepted in [("now", True), ("late", False)]:
                command = ["bash", bench.WORKER, root / "data", tool, tool, "startup", "O"]
                result = subprocess.run(command, env=env, cwd=root, capture_output=True)
                self.assertEqual(result.returncode == 0, accepted, result.stderr)

    def test_manifest_must_cover_argument_lists_and_archives(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "tree.tar").write_bytes(b"fixture")
            (root / "paths").write_bytes(b"name\0")
            hashes = {"tree.tar": bench.digest(root / "tree.tar")}
            with self.assertRaisesRegex(ValueError, "paths"):
                bench.check_inputs(root, hashes, ["sha256sum-many"])
            hashes["paths"] = bench.digest(root / "paths")
            (root / "tree.tar").write_bytes(b"changed")
            with self.assertRaisesRegex(ValueError, "tree.tar"):
                bench.check_inputs(root, hashes, ["sha256sum-many"])

    def test_restores_destructive_rows_and_detects_a_leftover(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "data").mkdir()
            (root / "data/tiny").write_bytes(b"original")
            command = ["bash", bench.WORKER, root / "data", "/bin/mv", "/bin/mv",
                       "tree", "OR", "tiny", "dst"]
            env = dict(os.environ, SB_DATA="tiny", SB_VERIFY="tree-digest")
            result = subprocess.run(command, env=env, cwd=root, capture_output=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual((root / "work/dst").read_bytes(), b"original")
            command[3] = "/bin/cp"
            result = subprocess.run(command, env=env, cwd=root, capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(b"mismatch", result.stderr)

    def test_two_levels_and_extension(self):
        narrow = bench.summary([pair(115, 100)] * 15, 0, 0)
        self.assertEqual((narrow["bar"], narrow["gap"], narrow["cpu_ratio"]),
                         ("pass", True, 1.15))
        wide = bench.summary([pair(100, 100)] * 7 + [pair(130, 100)] * 8, 0, 0)
        self.assertEqual((wide["bar"], wide["gap"]), ("miss", False))
        self.assertTrue(bench.extend(wide))
        self.assertFalse(bench.extend(narrow))
        self.assertFalse(bench.extend(bench.summary([pair(1, 1), pair(2, 1)] * 15
                                                    + [pair(1, 1)], 0, 0)))
        self.assertFalse(bench.summary([pair(11, 10)] * 15, 0, 0)["gap"])

    def test_owners_are_linked_into_their_commands(self):
        meta = json.loads(subprocess.check_output(
            ["cargo", "metadata", "--offline", "--format-version", "1",
             "--manifest-path", bench.ROOT / "userland/Cargo.toml"]))
        names = {p["id"]: p["name"] for p in meta["packages"]}
        edges = {names[n["id"]]: {names[d] for d in n["dependencies"]} for n in meta["resolve"]["nodes"]}

        def closure(name, seen):
            if name not in seen:
                seen.add(name)
                for child in edges[name]:
                    closure(child, seen)
            return seen

        for name, spec in bench.ALL_ROWS.items():
            self.assertIn(spec.owner, closure(spec.tool, set()), name)
        owners = {name: spec.owner for name, spec in bench.ALL_ROWS.items()}
        self.assertEqual([owners[n] for n in ("sort-words", "sort-numeric", "ls-wide", "cat-big")],
                         ["sort", "sort", "ls", "cat"])
        self.assertEqual([owners[n] for n in ("sha256sum-big", "grep-literal", "grep-patterns")],
                         ["bu-hash", "bu-regex", "grep"])

    def test_rows_come_from_the_shared_table(self):
        # The release page (Wonderland's) reads the same file (DEV-601(2)(c)); its own
        # test checks that the rows it scores are this table's.
        self.assertEqual(bench.ROW_TABLE, bench.ROOT / "scripts/speedbench-rows.tsv")
        rows = bench.ALL_ROWS
        self.assertEqual(rows["xz-6-T1.kernel"], Row("xz", "kernel", ("-6", "-T1", "-c"), "codec", "roundtrip",
                                                     threads="single"))
        self.assertEqual(rows["gzip-d.hex"], Row("gzip", "hex", ("-6", "-c"), "codec", "roundtrip", decode=True))
        self.assertEqual(rows["grep-fold.utf8"], Row("grep", "source", ("-i", "-e", "unsafe"), "filter",
                                                     locale="C.UTF-8"))
        self.assertEqual(rows["sort-words.single"], Row("sort", "words", ("--parallel=1", "words"),
                                                        threads="single"))
        self.assertEqual(rows["awk-report"].args, (r'{printf "%s %06d\n", $1, $10}', "log"))
        self.assertEqual((rows["diff-pair"].status, rows["sed-replace"].owner), (1, "bu-regex"))
        self.assertEqual((rows["true-startup"].args, rows["mkdir-many"].data), ((), ""))
        self.assertEqual(list(bench.ROWS), [name for name, row in rows.items() if row.threads == "default"])

    def test_sorted_preserves_duplicates_and_raw_names(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "data").mkdir()
            (root / "data/names").write_bytes(b"a \xff\0b\0")
            (root / "data/tiny").write_bytes(b"x")
            command = ["bash", bench.WORKER, root / "data", root / "first", root / "second",
                       "args", "R"]
            for name, output in [("first", "a\\na\\nb\\n"), ("second", "b\\na\\na\\n")]:
                tool = root / name
                tool.write_text('#!/bin/sh\ntest "$#" = 2 || exit 1\nprintf "%s\\n" "$1"\n'
                                f"printf '{output}'\n")
                tool.chmod(0o755)
            env = dict(os.environ, SB_LIST="names", SB_VERIFY="sorted")
            result = subprocess.run(command, env=env, cwd=root, capture_output=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn(b"a \xff", (root / "candidate").read_bytes())
            tool.write_text("#!/bin/sh\nprintf '%s\\n' \"$1\"\nprintf 'b\\na\\nb\\n'\n")
            result = subprocess.run(command, env=env, cwd=root, capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(b"mismatch", result.stderr)
