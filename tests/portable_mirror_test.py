"""Run the mirror CLI against small, local Git histories and real Cargo."""

import importlib.util
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
import tomllib
from types import SimpleNamespace
import unittest
from unittest.mock import patch


SCRIPT = Path(__file__).resolve().parents[1] / "scripts/portable-mirror.py"
spec = importlib.util.spec_from_file_location("replay", SCRIPT.with_suffix("") / "replay.py")
replay = importlib.util.module_from_spec(spec)
spec.loader.exec_module(replay)


def git(repo, *args):
    return subprocess.check_output(["git", *args], cwd=repo).decode().strip()


class MirrorTest(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.source = Path(temp.name) / "source"
        self.dest = Path(temp.name) / "breenix-wonderland"
        self.root = self.source / "userland"
        self.root.mkdir(parents=True)
        self.enterContext(patch.dict(
            os.environ, GIT_AUTHOR_NAME="Fixture", GIT_AUTHOR_EMAIL="fixture@example.invalid",
            GIT_COMMITTER_NAME="Fixture", GIT_COMMITTER_EMAIL="fixture@example.invalid",
            GIT_AUTHOR_DATE="2001-01-01T00:00:00Z", GIT_CONFIG_GLOBAL=os.devnull,
        ))
        git(self.source, "init", "-q", "-b", "main")
        self.write("core.tsv", "# commands\ntool\ncrates/bu\n")
        self.write("Cargo.toml", """[workspace]
resolver = "2"
members = ["tool", "tool/private", "guest", "crates/bu"]
[workspace.package]
edition = "2021"
[workspace.dependencies]
libbreenix = { path = "../libs/libbreenix", features = ["std"] }
[profile.release]
panic = "abort"
""")
        for member in ("tool", "tool/private", "guest", "crates/bu"):
            self.write(f"{member}/Cargo.toml", f"""[package]
name = "{Path(member).name}"
version = "0.1.0"
edition.workspace = true
""")
            self.write(f"{member}/src/lib.rs", "")
        self.append("tool/Cargo.toml", """[target.'cfg(target_os = "breenix")'.dependencies]
libbreenix.workspace = true
""")
        self.append("crates/bu/Cargo.toml", """[dependencies]
tool = { path = "../../tool" }
[target.'cfg(target_os = "breenix")'.dependencies]
guest = { path = "../../guest" }
[lib]
doctest = false
""")
        self.write("data/unicode/LICENSE.txt", "data notice")
        self.write("layout.tsv", "guest")
        self.write("LICENSE-MIT", "MIT text")
        self.write("LICENSE-APACHE", "Apache text")
        self.write("NOTICE", "notices")
        # The tool writes mirror files from its own commit, so the fixture carries it.
        self.script = self.source / "scripts/portable-mirror.py"
        shutil.copytree(SCRIPT.with_suffix(""), self.script.with_suffix(""),
                        ignore=shutil.ignore_patterns("__pycache__"))
        shutil.copy(SCRIPT, self.script)
        self.commit("initial packages")

    def write(self, path, data):
        file = self.root / path
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(data)

    def append(self, path, data):
        with (self.root / path).open("a") as file:
            file.write(data)

    def commit(self, message):
        git(self.source, "add", ".")
        git(self.source, "commit", "-qm", message)
        return git(self.source, "rev-parse", "HEAD")

    def sync(self, *options, success=True):
        run = subprocess.run([sys.executable, self.script, *options, self.dest], cwd=self.source,
                             capture_output=True, text=True)
        self.assertEqual(run.returncode == 0, success, run.stderr)
        return git(self.dest, "rev-parse", "HEAD")

    def test_split_history_and_standalone_workspace(self):
        self.write("closed_stdio.py", "# upstream test helper\n")
        # Like time/wait, a path dependency can be an implicit workspace member.
        self.write("tool/helper/Cargo.toml", """[package]
name = "helper"
version = "0.1.0"
edition.workspace = true
""")
        self.write("tool/helper/src/lib.rs", "")
        self.append("tool/Cargo.toml", '[dependencies]\nhelper = { path = "helper" }\n')
        self.append("core.tsv", "tool/helper\n")
        self.commit("add implicit member")
        git(self.source, "checkout", "-qb", "side")
        self.write("tool/src/side.rs", "pub fn side() {}")
        with patch.dict(os.environ, GIT_AUTHOR_NAME="Contributor",
                        GIT_AUTHOR_DATE="2002-02-02T00:00:00Z"):
            self.commit("side work")
        git(self.source, "checkout", "-q", "main")
        (self.source / "unrelated").touch()
        self.commit("outside userland")
        self.write("tool/src/lib.rs", "pub fn core() {}")
        self.commit("update tool")
        git(self.source, "merge", "-q", "-m", "merge side", "side")
        source = git(self.source, "rev-parse", "HEAD")
        self.write("tool/src/lib.rs", "uncommitted")
        self.sync()
        history = git(self.dest, "log", "--topo-order", "--format=%an %at %s", "HEAD^")
        self.assertEqual(history.splitlines(), [
            "Fixture 978307200 merge side",
            "Contributor 1012608000 side work",
            "Fixture 978307200 update tool",
            "Fixture 978307200 add implicit member",
            "Fixture 978307200 initial packages",
        ])
        self.assertEqual(git(self.dest, "log", "-1", "--format=%s", "HEAD^^2"), "side work")
        self.assertIn(source, git(self.dest, "log", "-1", "--format=%B"))
        self.assertEqual(git(self.dest, "rev-parse", "HEAD^1^{tree}"),
                         git(self.source, "rev-parse", "HEAD:userland"))
        self.assertEqual((self.dest / "tool/src/lib.rs").read_text(), "pub fn core() {}")
        for path in ("guest", "tool/private", "layout.tsv", "closed_stdio.py", "unrelated"):
            self.assertFalse((self.dest / path).exists(), path)
        for path in ("data/unicode/LICENSE.txt", "LICENSE-MIT", "LICENSE-APACHE", "NOTICE"):
            self.assertEqual((self.dest / path).read_bytes(), (self.root / path).read_bytes())
        readme = (self.dest / "README.md").read_text()
        for text in ("# Breenix Wonderland", "-p bu", "-p sort", "git am --directory=userland",
                     "MIT OR Apache-2.0"):
            self.assertIn(text, readme)
        self.assertTrue(os.access(self.dest / "support/replay.py", os.X_OK))
        self.assertEqual((self.dest / "support/BREENIX-COMMIT").read_text().strip(), source)
        manifest = tomllib.loads((self.dest / "Cargo.toml").read_text())
        self.assertEqual(set(manifest["workspace"]["members"]), {"tool", "tool/helper", "crates/bu"})
        self.assertEqual(manifest["profile"]["release"]["panic"], "abort")
        bu = tomllib.loads((self.dest / "crates/bu/Cargo.toml").read_text())
        self.assertNotIn("target", bu)
        self.assertFalse(bu["lib"]["doctest"])
        self.assertIn("compile_error!", (self.dest / "support/no-breenix/src/lib.rs").read_text())
        graph = subprocess.check_output(["cargo", "tree", "--offline", "--locked", "--workspace",
                                         "--prefix", "none", "--format", "{p}"], cwd=self.dest)
        # Cargo separates the workspace roots with blank lines.
        names = {line.split()[0] for line in graph.splitlines() if line.strip()}
        self.assertEqual(names, {b"tool", b"helper", b"bu"})
        for repo in (self.dest, self.source):
            self.assertEqual(git(repo, "remote"), "")

    def test_workflows_pin_actions_and_hold_no_secrets(self):
        self.sync()
        workflows = list((self.dest / ".github/workflows").iterdir())
        self.assertEqual([file.name for file in workflows], ["ci.yml"])
        text = workflows[0].read_text()
        uses = [line for line in text.splitlines() if "uses:" in line]
        self.assertTrue(uses)
        for line in uses:
            self.assertRegex(line, r"uses: [\w.-]+/[\w./-]+@[0-9a-f]{40} # v\d+\.\d+\.\d+$")
        self.assertNotRegex(text, r"(?i)secrets|pull_request_target|\w+: write")
        self.assertEqual(re.findall(r"runner: (\S+)", text),
                         ["macos-26", "ubuntu-24.04", "ubuntu-24.04-arm"])
        self.assertIn("cargo build --workspace", text)
        self.assertIn("support/replay.py", text)
        # Breenix has no hosted CI. The workflow exists only in the mirror.
        tracked = git(SCRIPT.parent, "ls-files", "portable-mirror").splitlines()
        self.assertEqual([path for path in tracked if path.endswith((".yml", ".yaml"))], [])

    def test_uncommitted_mirror_files_are_refused(self):
        old = self.sync()
        files = self.script.with_suffix("")
        for file in (self.script, files / "README.md", files / "replay.py"):
            committed = file.read_bytes()
            file.write_bytes(committed + b"\n# LOCAL-ONLY\n")
            with self.subTest(file=file.name):
                self.assertEqual(self.sync("--tag", success=False), old)
            file.write_bytes(committed)
        self.assertEqual(self.sync(), old)

    def test_release_tag_comes_from_core_release(self):
        self.sync("--tag", success=False)
        self.write("CORE-RELEASE", "# the release\n0.1.0\n")
        commit = self.commit("name the release")
        head = self.sync("--tag")
        self.assertEqual(git(self.dest, "rev-parse", "v0.1.0^{commit}"), head)
        self.assertEqual(git(self.dest, "cat-file", "-t", "v0.1.0"), "tag")
        self.assertIn(commit, git(self.dest, "tag", "-l", "--format=%(contents)", "v0.1.0"))
        self.assertEqual(self.sync("--tag"), head)
        # A release keeps its tag. The next one needs a new version.
        self.write("tool/src/lib.rs", "pub fn later() {}")
        self.commit("change after the release")
        later = self.sync("--tag", success=False)
        self.assertNotEqual(later, head)
        self.assertEqual(git(self.dest, "rev-parse", "v0.1.0^{commit}"), head)

    def test_replay_counts_an_incomplete_suite_as_failed(self):
        self.write("tool/suite/manifest.json", '{"cases": [{"id": "a"}, {"id": "b", "fuzz": {"count": 2}}]}')
        self.enterContext(patch.object(replay, "ROOT", self.root))
        cases = [{"id": "a", "status": "pass", "detail": None},
                 {"id": "b-0", "status": "pass", "detail": None},
                 {"id": "b-1", "status": "unsupported", "detail": "console"}]
        whole = {"passed": 2, "failed": 0, "unsupported": 1, "cases": cases}
        passed = whole | {"passed": 3, "unsupported": 0, "cases": [case | {"status": "pass"} for case in cases]}
        # breplay exits 1 for an unsupported case, and 2 when it could not run the suite.
        for record, code, complete in (
                (whole, 1, True), (passed, 0, True), (passed, 1, False), (whole, 2, False),
                (whole | {"cases": cases[:2]}, 1, False),
                (whole | {"cases": cases[:2], "unsupported": 0}, 0, False),
                (whole | {"cases": cases + cases[:1], "passed": 3}, 1, False),
                (whole | {"cases": [*cases[:2], cases[2] | {"status": "skip"}], "unsupported": 0}, 1, False),
                (dict.fromkeys(whole, 0) | {"cases": []}, 1, False), (None, 1, False)):
            with self.subTest(record=record, code=code):
                stdout = json.dumps(record).encode() if record else b""
                result = replay.check("tool", SimpleNamespace(stdout=stdout, returncode=code))
                self.assertEqual(result is not None, complete)

    def test_replay_finds_its_builds_with_a_custom_target_directory(self):
        self.write("one/Cargo.toml", '[package]\nname = "one"\nversion = "0.1.0"\n[workspace]\n')
        self.write("one/src/main.rs", "fn main() {}\n")
        subprocess.run(["cargo", "generate-lockfile", "--offline"], cwd=self.root / "one", check=True)
        self.enterContext(patch.dict(os.environ, CARGO_TARGET_DIR=str(self.source / "elsewhere")))
        self.enterContext(patch.object(replay, "ROOT", self.root))
        self.assertTrue(replay.build(self.root / "one/Cargo.toml", "one", None).is_file())
        # A marker alone does not stand for a runner that is missing.
        self.write("support/BREENIX-COMMIT", "commit\n")
        self.write("target/breenix/ready-native", "commit")
        with (patch.object(replay, "BREENIX", self.root / "target/breenix"),
              patch.object(replay, "run", side_effect=InterruptedError), self.assertRaises(InterruptedError)):
            replay.runner(None)

    def test_sync_merges_split_and_recomputes_membership(self):
        old = self.sync()
        self.write("guest/src/lib.rs", "pub fn promoted() {}")
        self.write("core.tsv", "guest\n")
        self.append("Cargo.toml", "opt-level = 2\n")
        self.commit("promote guest and retire tool")
        new = self.sync()
        self.assertEqual(git(self.dest, "rev-parse", "HEAD^1"), old)
        self.assertEqual(git(self.dest, "rev-parse", "HEAD^2^{tree}"),
                         git(self.source, "rev-parse", "HEAD:userland"))
        self.assertFalse((self.dest / "tool").exists())
        self.assertNotIn("tool", (self.dest / "Cargo.lock").read_text())
        self.assertEqual((self.dest / "guest/src/lib.rs").read_text(), "pub fn promoted() {}")
        self.assertEqual(self.sync(), new)
        # The runner pin ignores a commit that changes neither it nor userland.
        (self.source / "unrelated").touch()
        self.commit("outside userland")
        self.assertEqual(self.sync(), new)
        git(self.source, "reset", "-q", "--soft", "HEAD^")
        self.assertEqual(git(self.dest, "status", "--porcelain"), "")
        git(self.source, "commit", "--amend", "-qm", "rewrite promotion")
        self.assertEqual(self.sync(success=False), new)

    def test_failed_projection_and_dirty_checkout_leave_main_intact(self):
        old = self.sync()
        self.append("tool/Cargo.toml", '[dependencies]\nguest = { path = "../guest" }\n')
        self.commit("broken core edge")
        self.assertEqual(self.sync(success=False), old)
        self.assertEqual(git(self.dest, "status", "--porcelain"), "")
        self.write("core.tsv", "guest\n")
        self.commit("retire tool")
        local = self.dest / "tool/src/lib.rs"
        local.write_bytes(b"local edits")
        self.assertEqual(self.sync(success=False), old)
        self.assertEqual(local.read_bytes(), b"local edits")


if __name__ == "__main__":
    unittest.main()
