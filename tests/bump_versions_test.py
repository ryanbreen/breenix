"""Run scripts/bump-versions.py on a small Git repository with real Cargo."""

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Thread
import tomllib
import unittest
from unittest.mock import patch


SCRIPT = Path(__file__).resolve().parents[1] / "scripts/bump-versions.py"
RECORD = "userland/VERSIONS-BASE"


class BumpVersionsTest(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve() / "tree"
        self.enterContext(patch.dict(
            os.environ, GIT_AUTHOR_NAME="Fixture", GIT_AUTHOR_EMAIL="fixture@example.invalid",
            GIT_COMMITTER_NAME="Fixture", GIT_COMMITTER_EMAIL="fixture@example.invalid",
            GIT_CONFIG_GLOBAL=os.devnull))
        (self.root / "scripts").mkdir(parents=True)
        shutil.copy(SCRIPT, self.root / "scripts")
        self.write("userland/Cargo.toml", """[workspace]
resolver = "2"
members = ["one", "alias", "two", "crates/bu", "crates/bu-shared"]
""")
        self.package("libs/libbreenix", "lib")
        # bu-shared carries a private probe, as several real crates do.
        self.package("userland/crates/bu-shared", "lib", "main", tail="""
[target.'cfg(target_os = "breenix")'.dependencies]
libbreenix = { path = "../../../libs/libbreenix" }
""")
        self.package("userland/one", "lib", "main", tail="""
[dependencies]
bu-shared = { path = "../crates/bu-shared" }
""")
        self.package("userland/alias", "lib", "main", tail="""
[dependencies]
one = { path = "../one" }
""")
        # A test helper does not reach the program two installs.
        self.package("userland/two", "lib", "main", tail="""
[dev-dependencies]
bu-shared = { path = "../crates/bu-shared" }
""")
        self.package("userland/crates/bu", "main", tail="""
[dependencies]
alias = { path = "../../alias" }
two = { path = "../../two" }
""")
        self.cargo("generate-lockfile", "--offline")
        self.git("init", "-q", "-b", "main")
        self.base = self.commit()

    def write(self, name, text):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)

    def package(self, directory, *sources, tail=""):
        self.write(f"{directory}/Cargo.toml", f"""[package]
name = "{Path(directory).name}"
version = "0.1.0"
edition = "2021"
{tail}""")
        for source in sources:
            self.write(f"{directory}/src/{source}.rs", "fn main() {}\n" if source == "main" else "")

    def git(self, *args):
        return subprocess.check_output(["git", *args], cwd=self.root).decode().strip()

    def cargo(self, *args):
        return subprocess.run(["cargo", *args], cwd=self.root / "userland", check=True,
                              capture_output=True)

    def commit(self):
        self.git("add", "-A")
        self.git("commit", "-q", "-m", "fixture")
        return self.git("rev-parse", "HEAD")

    def bump(self, *args):
        return subprocess.run([sys.executable, self.root / "scripts/bump-versions.py", *args],
                              capture_output=True, text=True)

    def rows(self, *args):
        result = self.bump(*args)
        self.assertEqual(result.returncode, 0, result.stderr)
        return [line.split("\t") for line in result.stdout.splitlines()[1:]]

    def versions(self):
        found = {}
        for path in self.root.glob("**/Cargo.toml"):
            manifest = tomllib.loads(path.read_text())
            if "package" in manifest:
                found[manifest["package"]["name"]] = manifest["package"]["version"]
        return found

    def test_a_shared_change_raises_only_the_commands_built_from_it(self):
        self.write("userland/crates/bu-shared/src/lib.rs", "pub const A: u8 = 1;\n")
        self.write("docs/notes.md", "No package holds this file.\n")
        target = self.commit()
        cause = "userland/crates/bu-shared/src/lib.rs"
        self.assertEqual(self.rows(self.base), [
            [name, "0.1.0", "0.1.1", cause] for name in ("alias", "bu", "one")])
        self.assertEqual(self.versions(), {
            "alias": "0.1.1", "bu": "0.1.1", "one": "0.1.1", "two": "0.1.0",
            "bu-shared": "0.1.0", "libbreenix": "0.1.0"})
        self.cargo("metadata", "--offline", "--locked", "--format-version=1")
        self.assertEqual((self.root / RECORD).read_text().splitlines()[1:],
                         [f"base {self.base}", f"target {target}"])

    def test_a_change_only_breenix_builds_from_still_counts(self):
        self.write("libs/libbreenix/src/lib.rs", "pub const A: u8 = 1;\n")
        self.commit()
        self.assertEqual([row[0] for row in self.rows(self.base)], ["alias", "bu", "one"])

    def test_a_new_inherited_dependency_raises_the_commands_that_inherit_it(self):
        root = self.root / "userland/Cargo.toml"
        shared = '\n[workspace.dependencies]\nshared = { package = "bu-shared", path = "crates/bu-shared" }\n'
        root.write_text(root.read_text().replace('"crates/bu"', '"crates/bu", "crates/bu-new"') + shared)
        self.package("userland/crates/bu-new", "lib")
        one = self.root / "userland/one/Cargo.toml"
        one.write_text(one.read_text().replace(
            'bu-shared = { path = "../crates/bu-shared" }', "shared.workspace = true"))
        self.cargo("update", "--workspace", "--offline")
        base = self.commit()
        # A profile is not part of a package.
        root.write_text(root.read_text() + "\n[profile.release]\nopt-level = 2\n")
        self.commit()
        self.assertEqual(self.rows(base), [])
        root.write_text(root.read_text().replace(
            'package = "bu-shared", path = "crates/bu-shared"', 'package = "bu-new", path = "crates/bu-new"'))
        self.cargo("update", "--workspace", "--offline")
        self.commit()
        self.assertEqual(self.rows(base), [
            [name, "0.1.0", "0.1.1", "userland/Cargo.toml"] for name in ("alias", "bu", "one")])

    def test_a_font_embedded_in_btest_raises_btest(self):
        source = (SCRIPT.parents[1] / "userland/btest/src/display.rs").read_text()
        fonts = re.findall(r'include_bytes!\("\.\./\.\./(setfont/[^"]+)"\)', source)
        self.assertEqual(len(fonts), 2)
        root = self.root / "userland/Cargo.toml"
        root.write_text(root.read_text().replace('"one"', '"one", "btest", "setfont"'))
        self.package("userland/btest", "main")
        self.package("userland/setfont", "main")
        self.cargo("update", "--workspace", "--offline")
        base = self.commit()
        for font in fonts:
            self.write(f"userland/{font}", "new glyphs")
        self.commit()
        paths = " ".join(sorted(f"userland/{font}" for font in fonts))
        self.assertEqual(self.rows(base), [
            [name, "0.1.0", "0.1.1", paths] for name in ("btest", "setfont")])

    def test_a_version_the_tool_did_not_raise_counts_as_a_change(self):
        for directory in ("crates/bu-shared", "two"):
            manifest = self.root / f"userland/{directory}/Cargo.toml"
            manifest.write_text(manifest.read_text().replace('"0.1.0"', '"0.2.0"', 1))
        self.cargo("update", "--workspace", "--offline")
        self.commit()
        self.assertEqual([row[:3] for row in self.rows(self.base)], [
            ["alias", "0.1.0", "0.1.1"], ["bu", "0.1.0", "0.1.1"],
            ["one", "0.1.0", "0.1.1"], ["two", "0.2.0", "0.2.1"]])

    def test_a_second_run_changes_nothing_and_the_next_starts_at_the_record(self):
        self.write("userland/one/src/lib.rs", "pub const A: u8 = 1;\n")
        target = self.commit()
        self.assertEqual(len(self.rows(self.base, target)), 3)
        first = self.git("diff")
        self.assertEqual(self.rows(self.base, target), [])
        self.assertEqual(self.git("diff"), first)

        # The commit that raises the versions is not itself a change.
        bumped = self.commit()
        for args in ((self.base, target), (self.base,), ()):
            self.assertEqual(self.rows(*args), [])
        self.assertEqual(self.git("status", "--porcelain"), "")

        self.write("userland/two/src/lib.rs", "pub const A: u8 = 1;\n")
        self.commit()
        # A second box can still be at the first base. one stays as it is.
        self.assertEqual([row[:3] for row in self.rows(self.base)],
                         [["bu", "0.1.1", "0.1.2"], ["two", "0.1.0", "0.1.1"]])
        self.assertIn(f"base {target}", (self.root / RECORD).read_text())
        self.assertNotEqual(bumped, target)

    def test_an_interrupted_run_can_repeat(self):
        self.write("userland/one/src/lib.rs", "pub const A: u8 = 1;\n")
        self.commit()
        self.rows(self.base)
        (self.root / RECORD).unlink()
        self.assertEqual(len(self.rows(self.base)), 3)
        self.assertEqual(self.versions()["one"], "0.1.1")

    def test_a_long_manifest_without_its_own_version_is_read_quickly(self):
        lines = "".join(f'key{n} = "value"\n' for n in range(60))
        for text in (lines, lines + "\n"):
            self.write("userland/two/Cargo.toml",
                       '[package]\nname = "two"\nedition = "2021"\n' + text)
            self.cargo("update", "--workspace", "--offline")
            self.commit()
        result = subprocess.run(
            [sys.executable, self.root / "scripts/bump-versions.py", "HEAD~1"],
            capture_output=True, text=True, timeout=20)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("userland/two/Cargo.toml: no package version", result.stderr)

    def test_a_run_without_a_starting_point_is_refused(self):
        result = self.bump()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("no BASE given", result.stderr)
        self.assertEqual(self.git("status", "--porcelain"), "")

    def recorder(self):
        """Serve 404 on loopback, and return the URL and the paths asked for."""
        asked = []

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                asked.append(self.path)
                self.send_error(404)

            def log_message(self, *args):
                pass

        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        Thread(target=server.serve_forever, daemon=True).start()
        return f"http://127.0.0.1:{server.server_port}", asked

    def test_a_missing_git_object_is_refused_without_a_fetch(self):
        self.write("userland/one/src/lib.rs", "pub const A: u8 = 1;\n")
        self.commit()
        self.rows(self.base)
        self.commit()
        self.git("config", "uploadpack.allowFilter", "true")
        clone = self.root.with_name("clone")
        self.git("clone", "-q", "--filter=blob:none", self.root.as_uri(), str(clone))
        self.root = clone
        url, asked = self.recorder()
        self.git("remote", "set-url", "origin", url)
        result = self.bump()
        self.assertEqual(asked, [])
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertEqual(self.git("status", "--porcelain"), "")

    @unittest.skipUnless(shutil.which("rustup"), "Cargo is not run by rustup")
    def test_a_missing_toolchain_is_refused_without_a_download(self):
        shutil.copy(SCRIPT.parents[1] / "rust-toolchain.toml", self.root)
        self.write("userland/one/src/lib.rs", "pub const A: u8 = 1;\n")
        self.commit()
        url, asked = self.recorder()
        empty = self.root.with_name("rustup")
        empty.mkdir()
        with patch.dict(os.environ, RUSTUP_HOME=str(empty), RUSTUP_DIST_SERVER=url):
            os.environ.pop("RUSTUP_TOOLCHAIN", None)
            result = self.bump(self.base)
        self.assertEqual(asked, [])
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertEqual(self.git("status", "--porcelain"), "")

    def test_a_graph_from_another_commit_is_refused(self):
        self.write("userland/one/src/lib.rs", "pub const A: u8 = 1;\n")
        target = self.commit()
        manifest = self.root / "userland/two/Cargo.toml"
        manifest.write_text(manifest.read_text() + '[dependencies]\none = { path = "../one" }\n')
        self.cargo("update", "--workspace", "--offline")
        self.commit()
        result = self.bump(self.base, target)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("userland/two/Cargo.toml differs", result.stderr)
        self.assertEqual(self.git("status", "--porcelain"), "")


if __name__ == "__main__":
    unittest.main()
