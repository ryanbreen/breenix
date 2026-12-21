"""Fixture tests of scripts/wonderland-import.py against local scratch repositories."""

import importlib.util
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
TOOL = ROOT / "scripts/wonderland-import.py"
ENV = {**os.environ, "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": os.devnull,
       "GIT_AUTHOR_NAME": "Fixture", "GIT_AUTHOR_EMAIL": "fixture@example.invalid",
       "GIT_COMMITTER_NAME": "Fixture", "GIT_COMMITTER_EMAIL": "fixture@example.invalid",
       "CARGO_NET_OFFLINE": "true"}

RULES = "\n".join([
    "# kind\tpath\tnote",
    "repository\thttps://example.invalid/wonderland\tfixture",
    "root\tuserland/\tfixture",
    "root\tlibs/libvt/\tfixture",
    "owned\tuserland/btest/\tfixture",
    "owned\tuserland/Cargo.breenix.toml\tfixture",
    "owned\tuserland/WONDERLAND\tfixture",
    "generated\tuserland/Cargo.toml\tfixture",
    "generated\tuserland/Cargo.lock\tfixture",
]) + "\n"

OVERLAY = """# The fixture's overlay.
[workspace]
members = ["btest"]

# Breenix's overlay starts here.
[profile.release.package.btest]
opt-level = 3
"""

WONDERLAND_HEAD = """[workspace]
resolver = "2"
members = [{members}]

[workspace.dependencies]
libbreenix = {{ path = "../libs/libbreenix", features = ["std"] }}

[profile.release]
panic = "abort"
"""

LAYOUT = """# kind path mode uid gid
bin cat bin 0755 0
links usr/libexec/breenix/bu bu yes
bin suite-* sbin 0755 0
bin * usr/bin 0755 0
"""


def package(name, main=True):
    files = {f"userland/{name}/Cargo.toml":
             f'[package]\nname = "{name.rsplit("/", 1)[-1]}"\nversion = "0.1.0"\nedition = "2021"\n'}
    files[f"userland/{name}/src/{'main' if main else 'lib'}.rs"] = (
        "fn main() {}\n" if main else "pub fn f() {}\n")
    return files


def write(root, files):
    for name, data in files.items():
        path = Path(root) / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data if isinstance(data, bytes) else data.encode())


def manifest(members):
    return WONDERLAND_HEAD.format(members=", ".join(f'"{m}"' for m in sorted(members)))


def run(*argv, cwd=None, check=True, input_bytes=None):
    result = subprocess.run([*map(str, argv)], cwd=cwd, env=ENV, capture_output=True,
                            input=input_bytes)
    if check and result.returncode != 0:
        raise AssertionError(f"{argv} failed: {result.stderr.decode(errors='replace')}")
    return result


def git(repo, *args, input_bytes=None):
    return run("git", "-C", repo, *args, input_bytes=input_bytes).stdout


def commit_all(repo, message="fixture"):
    git(repo, "add", "-A")
    git(repo, "commit", "-q", "-m", message)
    return git(repo, "rev-parse", "HEAD").decode().strip()


def tool(breenix, *args):
    return run(sys.executable, TOOL, "--breenix", breenix, *args, check=False)


class WonderlandImportTest(unittest.TestCase):
    def setUp(self):
        self.scratch = Path(tempfile.mkdtemp(prefix="wonderland-import-"))
        self.addCleanup(shutil.rmtree, self.scratch)
        self.breenix = self.scratch / "breenix"
        self.wonderland = self.scratch / "wonderland"
        shared = {
            "libs/libbreenix/Cargo.toml": '[package]\nname = "libbreenix"\nversion = "0.1.0"\n'
                                          'edition = "2021"\n\n[features]\nstd = []\n',
            "libs/libbreenix/src/lib.rs": "",
            "libs/libvt/Cargo.toml": '[package]\nname = "libvt"\nversion = "0.1.0"\n'
                                     'edition = "2021"\n\n[workspace]\n',
            "libs/libvt/src/lib.rs": "pub fn vt() {}\n",
            "userland/cat/suite/plain.in": "a\n",
            "userland/yes/suite/a.in": "a\n",
            "userland/NOTICE": "notice\n",
            **package("cat"), **package("yes"), **package("crates/bu-x", main=False),
        }
        write(self.breenix, {
            **shared, **package("btest"),
            # Breenix's own ignore rules, so the fixture sees what they hide.
            ".gitignore": (ROOT / ".gitignore").read_bytes(),
            "scripts/wonderland.tsv": RULES,
            "libs/libbreenix/src/layout.tsv": LAYOUT,
            "userland/Cargo.breenix.toml": OVERLAY,
            "userland/Cargo.toml": manifest(["btest", "cat", "crates/bu-x", "yes"]) + "\n"
                                   + OVERLAY.split("\n\n", 1)[1],
        })
        run("cargo", "generate-lockfile", "--offline", cwd=self.breenix / "userland")
        git(self.scratch, "init", "-q", "-b", "main", "breenix")
        commit_all(self.breenix)
        # Wonderland at its first commit: the imported paths, its own manifest and placeholder.
        write(self.wonderland, {**shared,
                                "userland/Cargo.toml": manifest(["cat", "crates/bu-x", "yes"])})
        git(self.scratch, "init", "-q", "-b", "main", "wonderland")
        self.first = commit_all(self.wonderland)

    def status(self):
        return git(self.breenix, "status", "--porcelain", "--untracked-files=all").decode()

    def pin_by_hand(self, commit):
        """Point Breenix's committed pin at commit, keeping its digest and repository, and
        run the guard with --repo. The import refuses a commit whose shared copy differs
        (D10), so this is how a test reaches the guard's own rejection of such a pin; the
        commit must import the same pinned paths as the current pin."""
        path = self.breenix / "userland/WONDERLAND"
        lines = path.read_text().splitlines()
        self.assertTrue(lines[0].startswith("commit "), lines)
        path.write_text("\n".join([f"commit {commit}", *lines[1:]]) + "\n")
        commit_all(self.breenix)
        return tool(self.breenix, "--check", "--repo", self.wonderland)

    def test_first_import_is_byte_identical_and_guarded(self):
        split = tool(self.breenix, "--split")
        self.assertEqual(split.stdout.decode(),
                         (self.wonderland / "userland/Cargo.toml").read_text())
        result = tool(self.breenix, "--commit", self.first, "--repo", self.wonderland)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(b"0 files written, 0 removed", result.stdout)
        self.assertEqual(self.status(), "?? userland/WONDERLAND\n")
        pin = (self.breenix / "userland/WONDERLAND").read_text().splitlines()
        self.assertEqual(pin[0], f"commit {self.first}")
        self.assertEqual(pin[2], "repository https://example.invalid/wonderland")
        # The guard reads HEAD, so an uncommitted pin is not yet a pin.
        result = tool(self.breenix, "--check")
        self.assertEqual(result.returncode, 1)
        self.assertIn(b"userland/WONDERLAND is not committed", result.stderr)
        commit_all(self.breenix)
        self.assertEqual(tool(self.breenix, "--check", "--repo", self.wonderland).returncode, 0)

        # An edit to an imported path in Breenix fails the guard, uncommitted or
        # committed, with or without the clone.
        (self.breenix / "userland/cat/src/main.rs").write_text("fn main() { }\n")
        result = tool(self.breenix, "--check")
        self.assertEqual(result.returncode, 1)
        self.assertIn(b"differs from HEAD under the import roots: userland/cat/src/main.rs",
                      result.stderr)
        commit_all(self.breenix)
        result = tool(self.breenix, "--check")
        self.assertEqual(result.returncode, 1)
        self.assertIn(b"differ from the pin", result.stderr)
        result = tool(self.breenix, "--check", "--repo", self.wonderland)
        self.assertIn(b": userland/cat/src/main.rs", result.stderr)

        # Once Breenix has pinned Wonderland, removing the pin does not turn the guard off.
        (self.breenix / "userland/cat/src/main.rs").write_text("fn main() {}\n")
        (self.breenix / "userland/WONDERLAND").unlink()
        commit_all(self.breenix)
        result = tool(self.breenix, "--check")
        self.assertEqual(result.returncode, 1)
        self.assertIn(b"history has pinned Wonderland", result.stderr)

    def test_import_carries_every_kind_of_change(self):
        # In Wonderland: new bytes (not UTF-8), a deletion, an executable, a symlink, a
        # new command with a placement row, a directory replaced by a file, and a change
        # and a new file in libvt.
        tac = package("tac")
        shutil.rmtree(self.wonderland / "userland/yes/suite")
        write(self.wonderland, {
            **tac,
            "userland/cat/src/main.rs": b"fn main() {}\n// \xff\xfe\x80\n",
            "userland/cat/suite/run.sh": "#!/bin/sh\n",
            "userland/yes/suite": "now a file\n",
            "userland/Cargo.toml": manifest(["cat", "crates/bu-x", "tac", "yes"]),
            "libs/libvt/src/lib.rs": "pub fn vt2() {}\n",
            "libs/libvt/src/parser.rs": "pub fn parse() {}\n",
        })
        (self.wonderland / "userland/cat/suite/run.sh").chmod(0o755)
        (self.wonderland / "userland/cat/suite/plain.in").unlink()
        os.symlink("../cat/src/main.rs", self.wonderland / "userland/yes/link.rs")
        second = commit_all(self.wonderland)
        write(self.breenix, {"libs/libbreenix/src/layout.tsv": "bin tac bin 0755 0\n" + LAYOUT})
        commit_all(self.breenix)

        result = tool(self.breenix, "--commit", second, "--repo", self.wonderland)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(b"8 files written, 2 removed", result.stdout)
        self.assertEqual((self.breenix / "userland/cat/src/main.rs").read_bytes(),
                         b"fn main() {}\n// \xff\xfe\x80\n")
        self.assertEqual((self.breenix / "userland/yes/suite").read_text(), "now a file\n")
        self.assertEqual((self.breenix / "libs/libvt/src/parser.rs").read_text(), "pub fn parse() {}\n")
        self.assertFalse((self.breenix / "userland/cat/suite/plain.in").exists())
        self.assertTrue(os.access(self.breenix / "userland/cat/suite/run.sh", os.X_OK))
        self.assertEqual(os.readlink(self.breenix / "userland/yes/link.rs"), "../cat/src/main.rs")
        self.assertEqual((self.breenix / "libs/libvt/src/lib.rs").read_text(), "pub fn vt2() {}\n")
        self.assertTrue((self.breenix / "userland/btest/src/main.rs").exists())
        text = (self.breenix / "userland/Cargo.toml").read_text()
        self.assertIn('members = ["btest", "cat", "crates/bu-x", "tac", "yes"]', text)
        self.assertTrue(text.endswith("[profile.release.package.btest]\nopt-level = 3\n"))
        self.assertIn('name = "tac"', (self.breenix / "userland/Cargo.lock").read_text())
        commit_all(self.breenix)
        self.assertEqual(tool(self.breenix, "--check", "--repo", self.wonderland).returncode, 0)

    def test_refusals_write_nothing(self):
        cases = {
            "tac": ({**package("tac"),
                     "userland/Cargo.toml": manifest(["cat", "crates/bu-x", "tac", "yes"])},
                    b"new programs with no placement"),
            "owned": ({"userland/btest/extra.txt": "x\n"}, b"contains Breenix's paths"),
            # With a deletion, so a refusal that came after the deletions would show.
            "an owned directory's name": ({"userland/btest": "x\n"}, b"contains Breenix's paths"),
            "a case alias": ({"userland/BTest/x.txt": "x\n", "userland/cargo.breenix.toml": "x\n"},
                             b"contains Breenix's paths"),
            "member": ({"userland/Cargo.toml": manifest(["btest", "cat", "crates/bu-x", "yes"])},
                       b"lists Breenix's packages"),
        }
        for name, (files, message) in cases.items():
            with self.subTest(name):
                git(self.wonderland, "switch", "-q", "-c", name.replace(" ", "-").replace("'", ""),
                    self.first)
                write(self.wonderland, files)
                (self.wonderland / "userland/NOTICE").unlink()
                head = commit_all(self.wonderland)
                result = tool(self.breenix, "--commit", head, "--repo", self.wonderland)
                self.assertEqual(result.returncode, 1)
                self.assertIn(message, result.stderr)
                self.assertEqual(self.status(), "")
        git(self.wonderland, "switch", "-q", "-c", "no-libvt", self.first)
        shutil.rmtree(self.wonderland / "libs/libvt")
        result = tool(self.breenix, "--commit", commit_all(self.wonderland), "--repo", self.wonderland)
        self.assertIn(b"has no libs/libvt/", result.stderr)
        self.assertEqual(self.status(), "")

        # A symlinked directory in Breenix's tree would take a write outside it.
        outside = self.scratch / "outside-libvt"
        shutil.move(self.breenix / "libs/libvt", outside)
        os.symlink(outside, self.breenix / "libs/libvt")
        git(self.wonderland, "switch", "-q", "-c", "libvt-change", self.first)
        write(self.wonderland, {"libs/libvt/src/lib.rs": "pub fn changed() {}\n"})
        result = tool(self.breenix, "--commit", commit_all(self.wonderland), "--repo", self.wonderland)
        self.assertEqual(result.returncode, 1)
        self.assertIn(b"libs/libvt is a symlink", result.stderr)
        self.assertEqual((outside / "src/lib.rs").read_text(), "pub fn vt() {}\n")

    def test_import_refuses_unsafe_destinations_before_writing(self):
        # Wonderland changes its manifest and drops a file, so a write or a deletion made
        # before a refusal shows in Breenix's status.
        outside = self.scratch / "outside"
        outside.mkdir()
        path = self.wonderland / "userland/Cargo.toml"
        path.write_text(path.read_text().replace('panic = "abort"', 'panic = "unwind"'))
        (self.wonderland / "userland/NOTICE").unlink()
        change = commit_all(self.wonderland)
        for name in ("userland/Cargo.toml", "userland/Cargo.lock", "userland/WONDERLAND"):
            with self.subTest(name):
                inside = self.breenix / name
                saved = inside.read_bytes() if inside.exists() else None
                target = outside / Path(name).name
                target.write_bytes(b"outside\n" if saved is None else saved)
                if saved is not None:
                    inside.unlink()
                os.symlink(target, inside)
                before = self.status()
                result = tool(self.breenix, "--commit", change, "--repo", self.wonderland)
                self.assertEqual(result.returncode, 1, result.stdout)
                self.assertIn(f"{name} is a symlink".encode(), result.stderr)
                self.assertEqual(self.status(), before)
                self.assertEqual(target.read_bytes(), b"outside\n" if saved is None else saved)
                inside.unlink()
                if saved is not None:
                    inside.write_bytes(saved)

        # git mktree takes a ".." entry, so a Wonderland commit can name a path that
        # leaves the roots.
        blob = git(self.wonderland, "hash-object", "-w", "--stdin", input_bytes=b"escaped\n").strip()
        up = git(self.wonderland, "mktree", input_bytes=b"100644 blob " + blob + b"\tescaped.txt\n").strip()
        userland = git(self.wonderland, "ls-tree", f"{self.first}:userland")
        userland = git(self.wonderland, "mktree",
                       input_bytes=userland + b"040000 tree " + up + b"\t..\n").strip()
        top = b"".join(line for line in git(self.wonderland, "ls-tree", self.first).splitlines(True)
                       if not line.endswith(b"\tuserland\n"))
        tree = git(self.wonderland, "mktree",
                   input_bytes=top + b"040000 tree " + userland + b"\tuserland\n").strip()
        escape = git(self.wonderland, "commit-tree", tree.decode(), "-p", self.first,
                     "-m", "escape").decode().strip()
        before = self.status()
        result = tool(self.breenix, "--commit", escape, "--repo", self.wonderland)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn(b"userland/../escaped.txt", result.stderr)
        self.assertFalse((self.breenix / "escaped.txt").exists())
        self.assertEqual(self.status(), before)

    def pin_first(self):
        result = tool(self.breenix, "--commit", self.first, "--repo", self.wonderland)
        self.assertEqual(result.returncode, 0, result.stderr)
        commit_all(self.breenix)
        self.assertEqual(tool(self.breenix, "--check").returncode, 0)

    def test_guard_pins_wonderlands_manifest(self):
        # The review's panic change fails the guard offline, uncommitted and committed.
        self.pin_first()
        manifest = self.breenix / "userland/Cargo.toml"
        saved = manifest.read_bytes()
        manifest.write_bytes(saved.replace(b'panic = "abort"', b'panic = "unwind"'))
        result = tool(self.breenix, "--check")
        self.assertEqual(result.returncode, 1)
        self.assertIn(b"differs from HEAD", result.stderr)
        commit_all(self.breenix)
        result = tool(self.breenix, "--check")
        self.assertEqual(result.returncode, 1)
        self.assertIn(b"differ from the pin", result.stderr)
        result = tool(self.breenix, "--check", "--repo", self.wonderland)
        self.assertEqual(result.returncode, 1)
        self.assertIn(b"differ from " + self.first[:12].encode() + b": userland/Cargo.toml",
                      result.stderr)
        manifest.write_bytes(saved)
        commit_all(self.breenix)
        self.assertEqual(tool(self.breenix, "--check", "--repo", self.wonderland).returncode, 0)

    def test_guard_checks_the_committed_tree(self):
        # The review's masked commit: HEAD changes userland/NOTICE, and the working tree
        # keeps the pinned bytes with git status quiet (skip-worktree).
        self.pin_first()
        notice = self.breenix / "userland/NOTICE"
        notice.write_text("different\n")
        commit_all(self.breenix)
        git(self.breenix, "update-index", "--skip-worktree", "userland/NOTICE")
        notice.write_text("notice\n")
        self.assertEqual(self.status(), "")
        for extra in ((), ("--repo", self.wonderland)):
            result = tool(self.breenix, "--check", *extra)
            self.assertEqual(result.returncode, 1, result.stdout)
            self.assertIn(b"differ from the pin", result.stderr)
        self.assertIn(b"differ from " + self.first[:12].encode() + b": userland/NOTICE", result.stderr)

    def test_guard_reads_the_working_tree_past_index_flags(self):
        # The review's reproduction: HEAD matches the pin, and the working tree edits
        # userland/NOTICE and the manifest's panic strategy under an index flag that
        # keeps git status quiet. Each flag must still fail the guard.
        self.pin_first()
        notice = self.breenix / "userland/NOTICE"
        manifest = self.breenix / "userland/Cargo.toml"
        saved = manifest.read_bytes()
        paths = ("userland/NOTICE", "userland/Cargo.toml")
        for flag in ("--skip-worktree", "--assume-unchanged"):
            with self.subTest(flag):
                git(self.breenix, "update-index", flag, *paths)
                notice.write_text("different\n")
                manifest.write_bytes(saved.replace(b'panic = "abort"', b'panic = "unwind"'))
                self.assertEqual(self.status(), "")
                result = tool(self.breenix, "--check")
                self.assertEqual(result.returncode, 1, result.stdout)
                self.assertIn(b"differs from HEAD under the import roots: userland/Cargo.toml, "
                              b"userland/NOTICE", result.stderr)
                notice.write_text("notice\n")
                manifest.write_bytes(saved)
                git(self.breenix, "update-index", flag.replace("--", "--no-", 1), *paths)
        self.assertEqual(tool(self.breenix, "--check").returncode, 0)
        # A mode change git status hides (core.fileMode=false) fails it too.
        git(self.breenix, "config", "core.fileMode", "false")
        notice.chmod(0o755)
        self.assertEqual(self.status(), "")
        result = tool(self.breenix, "--check")
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn(b"differs from HEAD under the import roots: userland/NOTICE", result.stderr)

    def test_guard_rejects_manifest_drift(self):
        path = self.breenix / "userland/Cargo.toml"
        good = path.read_text()
        cases = {
            "a Wonderland table after the overlay": (good + "\n[profile.release.package.cat]\nopt-level = 3\n",
                                                     b"must end with a blank line and the tables"),
            "unsorted members": (good.replace('"cat", "crates/bu-x"', '"crates/bu-x", "cat"'),
                                 b"must be sorted"),
            "an owned member dropped": (good.replace('"btest", ', ""), b"lacks the overlay's members"),
        }
        # The guard reads HEAD, so each drift is committed.
        for name, (text, message) in cases.items():
            with self.subTest(name):
                path.write_text(text)
                commit_all(self.breenix, name)
                result = tool(self.breenix, "--check")
                self.assertEqual(result.returncode, 1)
                self.assertIn(message, result.stderr)
        path.write_text(good)
        commit_all(self.breenix)
        self.assertEqual(tool(self.breenix, "--check").returncode, 0)

    def test_worktree_import_is_marked_and_refused_by_the_guard(self):
        (self.wonderland / "userland/yes/src/main.rs").write_text("fn main() { loop {} }\n")
        result = tool(self.breenix, "--from", self.wonderland)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((self.breenix / "userland/yes/src/main.rs").read_text(),
                         "fn main() { loop {} }\n")
        self.assertIn("worktree", (self.breenix / "userland/WONDERLAND").read_text())
        commit_all(self.breenix)
        result = tool(self.breenix, "--check")
        self.assertEqual(result.returncode, 1)
        self.assertIn(b"pins a worktree with uncommitted edits", result.stderr)

        # A mode change git status hides (core.fileMode=false) still marks the pin.
        git(self.wonderland, "checkout", "--", "userland/yes/src/main.rs")
        git(self.wonderland, "config", "core.fileMode", "false")
        (self.wonderland / "userland/NOTICE").chmod(0o755)
        self.assertEqual(git(self.wonderland, "status", "--porcelain"), b"")
        result = tool(self.breenix, "--from", self.wonderland)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("worktree", (self.breenix / "userland/WONDERLAND").read_text())

    def lock(self):
        run("cargo", "generate-lockfile", "--offline", cwd=self.breenix / "userland")

    def test_guard_refuses_a_wonderland_edge_to_a_breenix_package(self):
        # The dry run's D1: a Wonderland member dev-depended on Breenix's packages. Breenix's
        # tree resolves the edge, so the lock passed, but Wonderland's tree cannot. A
        # target-specific dev-dependency counts as much as a normal one.
        cat = self.breenix / "userland/cat/Cargo.toml"
        saved = cat.read_text()
        cat.write_text(saved + "\n[target.'cfg(target_os = \"linux\")'.dev-dependencies]\n"
                       'btest = { path = "../btest" }\n')
        self.lock()
        commit_all(self.breenix)
        result = tool(self.breenix, "--check")
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn(b"userland/cat depends on Breenix's package userland/btest", result.stderr)
        cat.write_text(saved)
        self.lock()
        commit_all(self.breenix)
        self.assertEqual(tool(self.breenix, "--check").returncode, 0)

    def carve(self, rows, files=None):
        """Add carve rows (kind, path) or (kind, path, source) to the fixture's rules, and
        files to its tree."""
        write(self.breenix, {**(files or {}), "scripts/wonderland.tsv": RULES + "".join(
            "\t".join([*row, "fixture"]) + "\n" for row in rows)})

    def carve_findings(self):
        result = tool(self.breenix, "--carve-check")
        return result.returncode, set(result.stdout.decode().splitlines()), result.stderr

    def test_carve_and_cut_paths_come_from_the_rules(self):
        # The dry run's D2 and D4: the snapshot's path set was a list copied out of the
        # plan, and it lost 2.3's copies and the FreeBSD scripts. The rules hold it now.
        self.carve([("moves", "tools/tool/"), ("copies", "scripts/safety.py"),
                    ("moves", "scripts/report.py"), ("retires", "scripts/mirror.py")])
        result = tool(self.breenix, "--carve-paths")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.decode().splitlines(), [
            "userland/", "libs/libvt/", "tools/tool/", "scripts/report.py", "scripts/safety.py"])
        result = tool(self.breenix, "--cut-paths")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.decode().splitlines(),
                         ["tools/tool/", "scripts/report.py", "scripts/mirror.py"])
        # A stays row (section 2.4) is in neither list, and a path cannot both move and stay.
        self.carve([("moves", "tools/tool/"), ("stays", "tools/bench/")])
        self.assertEqual(tool(self.breenix, "--carve-paths").stdout.decode().splitlines(),
                         ["userland/", "libs/libvt/", "tools/tool/"])
        self.assertEqual(tool(self.breenix, "--cut-paths").stdout.decode().splitlines(),
                         ["tools/tool/"])
        for rows, message in [([("moves", "userland/cat/")], b"userland/cat/ is under an import root"),
                              ([("moves", "tools/bench/"), ("stays", "tools/bench/")],
                               b"a path appears twice"),
                              ([("moves", "tools/tool/"), ("copies", "tools/tool/run.py")],
                               b"tools/tool/run.py is inside tools/tool/")]:
            with self.subTest(rows):
                self.carve(rows)
                result = tool(self.breenix, "--carve-paths")
                self.assertEqual(result.returncode, 1, result.stdout)
                self.assertIn(message, result.stderr)

    def test_carve_check_finds_what_wonderland_would_read_from_breenix(self):
        # D2, D4, and D5: a moving tool names a script that stays in Breenix, from Python,
        # from Rust through CARGO_MANIFEST_DIR (breplay's form), and from shell. D6: a
        # Wonderland test includes a file Wonderland lacks. A comment, a path under another
        # base, an include gated to Breenix, and an include inside the carve are not reads.
        self.carve([("moves", "tools/tool/")], {
            "scripts/safety.py": "print('safe')\n",
            "scripts/jail.sh": "true\n",
            "libs/libbreenix/src/anchors.der": "der\n",
            "userspace/programs/src/screens.rs": "pub fn script() {}\n",
            "tools/tool/run.py": (
                "from pathlib import Path\nimport subprocess\n"
                "ROOT = Path(__file__).resolve().parents[2]\n"
                "# scripts/safety.py guards the run.\n"
                "subprocess.run(['python3', ROOT / 'scripts/safety.py', 'check'])\n"
                "scratch = Path('scratch') / 'scripts/safety.py'\n"),
            "tools/tool/src/main.rs": (
                'const SAFETY: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/safety.py");\n'
                "fn main() {}\n"),
            "tools/tool/check.sh": "#!/bin/sh\nsed -n 1p scripts/jail.sh\n",
            "userland/cat/tests/anchors.rs": (
                "#[cfg(target_os = \"breenix\")]\n"
                'const GATED: &[u8] = include_bytes!("../../../libs/libbreenix/src/anchors.der");\n'
                "#[test]\nfn anchors() {\n"
                '    assert!(!include_bytes!("../../../libs/libbreenix/src/anchors.der").is_empty());\n'
                '    assert!(!include_str!("../suite/plain.in").is_empty());\n'
                "}\n"),
            "libs/libvt/tests/screens.rs": (
                '#[path = "../../../userspace/programs/src/screens.rs"]\nmod screens;\n'),
        })
        code, findings, stderr = self.carve_findings()
        self.assertEqual(code, 1, stderr)
        stays, lacks = "which stays in Breenix", "which Wonderland lacks"
        self.assertEqual(findings, {
            f"tools/tool/run.py:5: names scripts/safety.py, {stays}",
            f"tools/tool/src/main.rs:1: names scripts/safety.py, {stays}",
            f"tools/tool/check.sh:2: names scripts/jail.sh, {stays}",
            f"userland/cat/tests/anchors.rs:5: includes libs/libbreenix/src/anchors.der, {lacks}",
            f"libs/libvt/tests/screens.rs:1: includes userspace/programs/src/screens.rs, {lacks}",
        })
        # The fixes: copy the script (2.3), move the jail script with its test (2.2), and
        # (DEV-600(3)(c)) give each test a copy of its data inside its own crate, from a
        # copies row that names the Breenix source. The copies are data, not scanned.
        self.carve([("moves", "tools/tool/"), ("copies", "scripts/safety.py"),
                    ("moves", "scripts/jail.sh"),
                    ("copies", "userland/cat/tests/data/anchors.der", "libs/libbreenix/src/anchors.der"),
                    ("copies", "libs/libvt/tests/data/screens.rs", "userspace/programs/src/screens.rs")], {
            "userland/cat/tests/data/anchors.der": "der\n",
            "libs/libvt/tests/data/screens.rs": "const S: &str = include_str!(\"../../../x/y.txt\");\n",
            "userland/cat/tests/anchors.rs": (
                "#[cfg(target_os = \"breenix\")]\n"
                'const GATED: &[u8] = include_bytes!("../../../libs/libbreenix/src/anchors.der");\n'
                "#[test]\nfn anchors() {\n"
                '    assert!(!include_bytes!("data/anchors.der").is_empty());\n'
                "}\n"),
            "libs/libvt/tests/screens.rs": '#[path = "data/screens.rs"]\nmod screens;\n',
        })
        code, findings, stderr = self.carve_findings()
        self.assertEqual((code, findings), (0, set()), stderr)

    def test_guard_holds_each_copy_to_its_breenix_source(self):
        # DEV-600(3)(c): a Wonderland test reads a copy of Breenix data inside its crate,
        # and the guard fails when the copy differs from its Breenix source.
        source, copy = "libs/libbreenix/src/anchors.der", "userland/cat/tests/data/anchors.der"
        self.carve([("copies", copy, source)], {source: b"der\x00\xff\n", copy: b"der\x00\xff\n"})
        commit_all(self.breenix)
        result = tool(self.breenix, "--check")
        self.assertEqual(result.returncode, 0, result.stderr)
        result = tool(self.breenix, "--carve-paths")
        self.assertNotIn(copy.encode(), result.stdout)
        write(self.breenix, {copy: b"der\n"})
        commit_all(self.breenix)
        result = tool(self.breenix, "--check")
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn(f"{copy} differs from its Breenix source {source}".encode(), result.stderr)
        (self.breenix / copy).unlink()
        commit_all(self.breenix)
        result = tool(self.breenix, "--check")
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn(f"{copy} is not in HEAD".encode(), result.stderr)
        # A copy lands in Wonderland under a root, from a Breenix source outside the carve.
        for rows, message in [([("copies", "scripts/x.der", source)], b"scripts/x.der is not under"),
                              ([("copies", copy, "userland/cat/x.der")], b"userland/cat/x.der is under"),
                              ([("moves", "libs/libbreenix/"), ("copies", copy, source)],
                               b"libs/libbreenix/src/anchors.der is in the carve")]:
            with self.subTest(rows):
                self.carve(rows)
                result = tool(self.breenix, "--carve-paths")
                self.assertEqual(result.returncode, 1, result.stdout)
                self.assertIn(message, result.stderr)

    def test_guard_holds_every_copy_to_wonderlands_at_the_pin(self):
        # DEV-602(2)(a): a copies row's file at the pinned Wonderland commit and Breenix's
        # file must agree, whichever side changes. Breenix's copy may lack only the lines
        # marked as Wonderland's (the cut's trim).
        shared = ("def probe():\n    return 'tools/tool'  # wonderland: cut\n\n"
                  "def check():\n    return 1\n")
        source, copy = "libs/libbreenix/src/anchors.der", "userland/cat/tests/data/anchors.der"
        self.carve([("copies", "scripts/safety.py"), ("copies", copy, source)],
                   {"scripts/safety.py": shared, source: b"der\n", copy: b"der\n"})
        commit_all(self.breenix)
        write(self.wonderland, {"scripts/safety.py": shared, copy: b"der\n"})
        first = commit_all(self.wonderland)

        def pin(commit):
            result = tool(self.breenix, "--commit", commit, "--repo", self.wonderland)
            self.assertEqual(result.returncode, 0, result.stderr)
            commit_all(self.breenix)
            return tool(self.breenix, "--check", "--repo", self.wonderland)

        result = pin(first)
        self.assertEqual(result.returncode, 0, result.stderr)
        # Wonderland renames a function in its copy: the import refuses that pin (D10), so
        # Breenix stays at the first.
        write(self.wonderland, {"scripts/safety.py": shared.replace("def check", "def verify")})
        renamed = commit_all(self.wonderland)
        result = tool(self.breenix, "--commit", renamed, "--repo", self.wonderland)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn(f"scripts/safety.py differs from Wonderland's copy at {renamed[:12]}".encode(),
                      result.stderr)
        # A pin made by hand at that commit leaves Breenix's copy behind, and the guard says so.
        result = self.pin_by_hand(renamed)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn(f"scripts/safety.py differs from Wonderland's copy at {renamed[:12]}".encode(),
                      result.stderr)
        # The other direction: Breenix renames it in its copy, at the first pin.
        self.assertEqual(self.pin_by_hand(first).returncode, 0)
        write(self.breenix, {"scripts/safety.py": shared.replace("def check", "def verify")})
        commit_all(self.breenix)
        result = tool(self.breenix, "--check", "--repo", self.wonderland)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn(b"scripts/safety.py differs from Wonderland's copy", result.stderr)
        # After the cut, Breenix's copy lacks Wonderland's marked lines and still agrees.
        write(self.breenix, {"scripts/safety.py": "def probe():\n\ndef check():\n    return 1\n"})
        commit_all(self.breenix)
        self.assertEqual(tool(self.breenix, "--check", "--repo", self.wonderland).returncode, 0)
        # A copies row whose file the commit lacks fails too.
        git(self.wonderland, "rm", "-q", "scripts/safety.py")
        gone = commit_all(self.wonderland)
        result = tool(self.breenix, "--commit", gone, "--repo", self.wonderland)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn(f"scripts/safety.py is not in Wonderland's {gone[:12]}".encode(), result.stderr)
        result = self.pin_by_hand(gone)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn(f"scripts/safety.py is not in Wonderland's {gone[:12]}".encode(), result.stderr)

    def test_commit_refuses_a_wonderland_commit_whose_copy_differs(self):
        # D10: --commit checked no shared copy, so a copy changed on one side passed the
        # pin step and the guard without --repo. The import compares each copies row's file
        # at the commit it pins with Breenix's HEAD and refuses before writing anything.
        shared = "PROBES = {}\nPROBES['probe'] = 'tools/tool'  # wonderland: cut\nprint(PROBES)\n"
        source, copy = "libs/libbreenix/src/anchors.der", "userland/cat/tests/data/anchors.der"
        self.carve([("copies", "scripts/safety.py"), ("copies", copy, source)],
                   {"scripts/safety.py": shared, source: b"der\n", copy: b"der\n"})
        commit_all(self.breenix)
        write(self.wonderland, {"scripts/safety.py": shared, copy: b"der\n"})
        agreed = commit_all(self.wonderland)
        result = tool(self.breenix, "--commit", agreed, "--repo", self.wonderland)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(b"scripts/safety.py has 1 line marked `wonderland: cut`", result.stdout)
        pinned = commit_all(self.breenix)

        def refused(commit, message):
            result = tool(self.breenix, "--commit", commit, "--repo", self.wonderland)
            self.assertEqual(result.returncode, 1, result.stdout)
            self.assertIn(message, result.stderr)
            self.assertEqual(self.status(), "")
            self.assertEqual(git(self.breenix, "rev-parse", "HEAD").decode().strip(), pinned)

        # Wonderland edits its copy outside the roots, with a change to an imported file
        # beside it, so a refusal that came after the writes would show.
        git(self.wonderland, "switch", "-q", "-c", "edit-copy", agreed)
        write(self.wonderland, {"scripts/safety.py": shared + "print(2)\n",
                                "userland/NOTICE": "changed\n"})
        edited = commit_all(self.wonderland)
        refused(edited, f"scripts/safety.py differs from Wonderland's copy at {edited[:12]}".encode())
        # Wonderland edits its copy under a root, which must equal its Breenix source.
        git(self.wonderland, "switch", "-q", "-c", "edit-source-copy", agreed)
        write(self.wonderland, {copy: b"new\n"})
        edited = commit_all(self.wonderland)
        refused(edited, f"{source} differs from Wonderland's copy at {edited[:12]} ({copy})".encode())
        # Breenix edits its copy alone: the pin it already has no longer imports.
        write(self.breenix, {"scripts/safety.py": shared + "print(3)\n"})
        pinned = commit_all(self.breenix)
        refused(agreed, f"scripts/safety.py differs from Wonderland's copy at {agreed[:12]}".encode())

    def test_guard_lets_breenix_delete_marked_lines_only_whole_and_counts_them(self):
        # DEV-605(2)(a): a marked line is Wonderland's, and Breenix's copy may delete it
        # whole but may not keep part of it. The guard reports each copy's count of marked
        # lines, so a reviewer sees a marked line added in Wonderland.
        shared = ("def probe():\n    return 'tools/tool'  # wonderland: cut\n\n"
                  "def check():\n    return 1\n")
        self.carve([("copies", "scripts/safety.py")], {"scripts/safety.py": shared})
        commit_all(self.breenix)

        def pin(text):
            write(self.wonderland, {"scripts/safety.py": text})
            commit = commit_all(self.wonderland)
            result = tool(self.breenix, "--commit", commit, "--repo", self.wonderland)
            self.assertEqual(result.returncode, 0, result.stderr)
            commit_all(self.breenix)
            return commit, tool(self.breenix, "--check", "--repo", self.wonderland)

        commit, result = pin(shared)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f"scripts/safety.py has 1 line marked `wonderland: cut` at Wonderland's "
                      f"{commit[:12]}; Breenix's copy keeps it".encode(), result.stdout)
        # After the cut, Wonderland adds a second marked line: the guard passes, and says so.
        write(self.breenix, {"scripts/safety.py": "def probe():\n\ndef check():\n    return 1\n"})
        commit_all(self.breenix)
        commit, result = pin(shared + "def verify(): return 2  # wonderland: cut\n")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f"scripts/safety.py has 2 lines marked `wonderland: cut` at Wonderland's "
                      f"{commit[:12]}; Breenix's copy deletes them".encode(), result.stdout)
        # A marked line whose first part Breenix's copy keeps, split at a form feed, differs,
        # the import refuses that pin (D10), and the guard refuses one made by hand.
        marked = shared.replace("    return 'tools/tool'", "    return 2\f'tools/tool'")
        write(self.breenix, {"scripts/safety.py": "def probe():\n    return 2\f\ndef check():\n"
                                                  "    return 1\n"})
        commit_all(self.breenix)
        write(self.wonderland, {"scripts/safety.py": marked})
        commit = commit_all(self.wonderland)
        result = tool(self.breenix, "--commit", commit, "--repo", self.wonderland)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn(f"scripts/safety.py differs from Wonderland's copy at {commit[:12]}".encode(),
                      result.stderr)
        result = self.pin_by_hand(commit)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn(f"scripts/safety.py differs from Wonderland's copy at {commit[:12]}".encode(),
                      result.stderr)

    def test_carve_check_finds_what_breenix_would_read_after_the_cut(self):
        # D3: the cut deletes tools/breplay, and a Breenix test and Breenix's copy of
        # host_safety.py still named it. A retired file and Wonderland's imported files may
        # name what the cut deletes; a file Breenix keeps, its own or a copy, may not.
        self.carve([("moves", "tools/tool/"), ("copies", "scripts/safety.py"),
                    ("retires", "scripts/mirror.py")], {
            "tools/tool/Cargo.toml": '[package]\nname = "tool"\nversion = "0.1.0"\n',
            "tests/boundary_test.py": (
                "from pathlib import Path\nROOT = Path(__file__).resolve().parents[1]\n"
                "# tools/tool moves to Wonderland.\n"
                "MANIFEST = ROOT / 'tools/tool/Cargo.toml'\n"),
            "scripts/safety.py": "PROBE = 'tools/tool/Cargo.toml'\n",
            "scripts/mirror.py": "TOOL = 'tools/tool'\n",
            "userland/btest/run.py": "TOOL = 'tools/tool/Cargo.toml'\n",
            "userland/cat/notes.py": "TOOL = 'tools/tool/Cargo.toml'\n",
            # D3: the dry run's test joined the path to `repository`, which the scan did
            # not count as the repository's top. Each spelling the tree uses for it.
            "tests/spelling_test.py": (
                "from pathlib import Path\n"
                "repository = Path(__file__).resolve().parents[1]\n"
                "REPO = root = BREENIX_ROOT = repository\n"
                "A = repository / 'tools/tool/Cargo.toml'\n"
                "B = REPO / 'tools/tool'\n"
                "C = self.root / 'tools/tool'\n"
                "D = BREENIX_ROOT / 'tools/tool/Cargo.toml'\n"
                "E = crate / 'tools/tool/Cargo.toml'\n"),
        })
        deleted = "which the cut deletes"
        code, findings, stderr = self.carve_findings()
        self.assertEqual(code, 1, stderr)
        self.assertEqual(findings, {
            f"tests/boundary_test.py:4: names tools/tool/Cargo.toml, {deleted}",
            f"scripts/safety.py:1: names tools/tool/Cargo.toml, {deleted}",
            f"userland/btest/run.py:1: names tools/tool/Cargo.toml, {deleted}",
            f"tests/spelling_test.py:4: names tools/tool/Cargo.toml, {deleted}",
            f"tests/spelling_test.py:5: names tools/tool, {deleted}",
            f"tests/spelling_test.py:6: names tools/tool, {deleted}",
            f"tests/spelling_test.py:7: names tools/tool/Cargo.toml, {deleted}",
        })
        # DEV-600(3)(b): the test moves with the tool, and the copy marks its line for the
        # cut, which deletes the line from Breenix's copy (test_cut_*).
        self.carve([("moves", "tools/tool/"), ("copies", "scripts/safety.py"),
                    ("retires", "scripts/mirror.py"), ("moves", "tests/boundary_test.py")], {
            "scripts/safety.py": "PROBE = 'tools/tool/Cargo.toml'  # wonderland: cut\n"})
        code, findings, stderr = self.carve_findings()
        self.assertEqual(findings, {
            f"userland/btest/run.py:1: names tools/tool/Cargo.toml, {deleted}",
            f"tests/spelling_test.py:4: names tools/tool/Cargo.toml, {deleted}",
            f"tests/spelling_test.py:5: names tools/tool, {deleted}",
            f"tests/spelling_test.py:6: names tools/tool, {deleted}",
            f"tests/spelling_test.py:7: names tools/tool/Cargo.toml, {deleted}",
        })

    def test_cut_deletes_the_cut_paths_and_wonderland_lines_of_the_copies(self):
        # DEV-600(3)(b): Breenix's copy of host_safety.py stops selecting tools/breplay at
        # the cut through the tool, not a hand edit. The cut deletes the moves and retires
        # paths, deletes the lines a copy marks as Wonderland's, and drops the carve rows.
        # A markdown copy marks its lines with an HTML comment, which a renderer hides
        # (DEV-609(2)(a): docs/userland-versions.md's trim).
        self.carve([("moves", "tools/tool/"), ("copies", "scripts/safety.py"),
                    ("copies", "docs/notes.md"), ("retires", "scripts/mirror.py"),
                    ("stays", "tools/bench/")], {
            "tools/tool/Cargo.toml": '[package]\nname = "tool"\nversion = "0.1.0"\n',
            "tools/bench/run.py": "BENCH = 1\n",
            "scripts/safety.py": ("PROBES = {}\n"
                                  "PROBES['probe'] = 'tools/tool/Cargo.toml'  # wonderland: cut\n"
                                  "print(PROBES)\n"),
            "docs/notes.md": ("# Notes\n\nBoth keep this.\n<!-- wonderland: cut -->\n"
                              "## Raise <!-- wonderland: cut -->\n"
                              "Only Wonderland keeps this. <!-- wonderland: cut -->\n"),
            "scripts/mirror.py": "TOOL = 'tools/tool'\n",
        })
        commit_all(self.breenix)
        result = tool(self.breenix, "--cut")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(git(self.breenix, "ls-files", "tools/tool", "scripts/mirror.py"), b"")
        self.assertEqual(git(self.breenix, "ls-files", "tools/bench"), b"tools/bench/run.py\n")
        self.assertEqual((self.breenix / "scripts/safety.py").read_text(),
                         "PROBES = {}\nprint(PROBES)\n")
        self.assertEqual((self.breenix / "docs/notes.md").read_text(),
                         "# Notes\n\nBoth keep this.\n")
        # D7: the copies rows outlive the cut, so the guard still holds each copy; the
        # moves, retires, and stays rows go.
        self.assertEqual((self.breenix / "scripts/wonderland.tsv").read_text(),
                         RULES + "copies\tscripts/safety.py\tfixture\n"
                         "copies\tdocs/notes.md\tfixture\n")
        self.assertEqual(tool(self.breenix, "--cut-paths").stdout, b"")
        commit_all(self.breenix)
        self.assertEqual(self.carve_findings()[:2], (0, set()))
        # The cut refuses a tree with uncommitted changes.
        write(self.breenix, {"scripts/safety.py": "edited\n"})
        result = tool(self.breenix, "--cut")
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn(b"uncommitted", result.stderr)

    def test_guard_holds_every_copy_after_the_cut(self):
        # D7: the cut dropped the copies rows with the moves, so after the cutover commit
        # the guard checked no shared copy and passed on a drifted one.
        source, copy = "libs/libbreenix/src/anchors.der", "userland/cat/tests/data/anchors.der"
        shared = "PROBES = {}\nPROBES['probe'] = 'tools/tool'  # wonderland: cut\nprint(PROBES)\n"
        self.carve([("moves", "tools/tool/"), ("copies", "scripts/safety.py"),
                    ("copies", copy, source)], {
            "tools/tool/Cargo.toml": '[package]\nname = "tool"\nversion = "0.1.0"\n',
            "scripts/safety.py": shared, source: b"der\n", copy: b"der\n"})
        commit_all(self.breenix)
        write(self.wonderland, {"scripts/safety.py": shared, copy: b"der\n"})
        commit = commit_all(self.wonderland)
        result = tool(self.breenix, "--commit", commit, "--repo", self.wonderland)
        self.assertEqual(result.returncode, 0, result.stderr)
        commit_all(self.breenix)
        result = tool(self.breenix, "--cut")
        self.assertEqual(result.returncode, 0, result.stderr)
        cutover = commit_all(self.breenix)
        # Breenix's copy changes alone after the cut: the guard fails.
        write(self.breenix, {"scripts/safety.py": "PROBES = {}\nprint(PROBES)\nprint(1)\n"})
        commit_all(self.breenix)
        result = tool(self.breenix, "--check", "--repo", self.wonderland)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn(f"scripts/safety.py differs from Wonderland's copy at {commit[:12]}".encode(),
                      result.stderr)
        # At the cutover commit, Breenix's copy is Wonderland's less the marked line.
        git(self.breenix, "revert", "--no-edit", "HEAD")
        self.assertEqual(git(self.breenix, "diff", cutover, "HEAD"), b"")
        result = tool(self.breenix, "--check", "--repo", self.wonderland)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(b"scripts/safety.py has 1 line marked `wonderland: cut`", result.stdout)
        self.assertIn(b"Breenix's copy deletes it", result.stdout)
        # A copy under a root still answers to its Breenix source.
        write(self.breenix, {source: b"new\n"})
        commit_all(self.breenix)
        result = tool(self.breenix, "--check")
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn(f"{copy} differs from its Breenix source {source}".encode(), result.stderr)

    def test_listing_and_digest_keep_path_bytes(self):
        spec = importlib.util.spec_from_file_location("wonderland_import", TOOL)
        module = importlib.util.module_from_spec(spec)
        sys.modules[spec.name] = module
        self.addCleanup(sys.modules.pop, spec.name, None)
        spec.loader.exec_module(module)
        blob = git(self.wonderland, "hash-object", "-w", "--stdin", input_bytes=b"x\n")
        name = b"name-\xff\xfe.in"
        tree = git(self.wonderland, "mktree", "-z", input_bytes=b"100644 blob "
                   + blob.strip() + b"\t" + name + b"\0").strip()
        top = git(self.wonderland, "mktree", "-z", input_bytes=b"040000 tree " + tree + b"\tuserland\0").strip()
        rules = module.load_rules(self.breenix)
        listing = module.commit_listing(self.wonderland, top.decode(), rules)
        self.assertEqual(list(listing), [b"userland/" + name])
        digest = module.digest(listing, rules)
        lossy = b"userland/name-\xef\xbf\xbd\xef\xbf\xbd.in"
        self.assertNotEqual(digest, module.digest({lossy: listing[b"userland/" + name]}, rules))


if __name__ == "__main__":
    unittest.main()
