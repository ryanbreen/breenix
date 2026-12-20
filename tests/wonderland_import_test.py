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
        self.assertEqual(tool(self.breenix, "--check", "--repo", self.wonderland).returncode, 0)

        # An edit to an imported path in Breenix fails the guard, with or without the clone.
        (self.breenix / "userland/cat/src/main.rs").write_text("fn main() { }\n")
        result = tool(self.breenix, "--check")
        self.assertEqual(result.returncode, 1)
        self.assertIn(b"imported paths differ from the pin", result.stderr)
        result = tool(self.breenix, "--check", "--repo", self.wonderland)
        self.assertIn(b"userland/cat/src/main.rs", result.stderr)

        # Once Breenix has pinned Wonderland, removing the pin does not turn the guard off.
        (self.breenix / "userland/cat/src/main.rs").write_text("fn main() {}\n")
        commit_all(self.breenix)
        (self.breenix / "userland/WONDERLAND").unlink()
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
        for name, (text, message) in cases.items():
            with self.subTest(name):
                path.write_text(text)
                result = tool(self.breenix, "--check")
                self.assertEqual(result.returncode, 1)
                self.assertIn(message, result.stderr)
        path.write_text(good)
        self.assertEqual(tool(self.breenix, "--check").returncode, 0)

    def test_worktree_import_is_marked_and_refused_by_the_guard(self):
        (self.wonderland / "userland/yes/src/main.rs").write_text("fn main() { loop {} }\n")
        result = tool(self.breenix, "--from", self.wonderland)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((self.breenix / "userland/yes/src/main.rs").read_text(),
                         "fn main() { loop {} }\n")
        self.assertIn("worktree", (self.breenix / "userland/WONDERLAND").read_text())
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
