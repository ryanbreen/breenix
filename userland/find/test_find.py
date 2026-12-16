"""Run with python3 test_find.py /path/to/find on a byte-preserving filesystem."""
import os
from pathlib import Path
import resource
import subprocess
import sys
import tempfile
import unittest

FIND = Path(sys.argv.pop(1)).resolve()


class Find(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)

    def find(self, *args, **options):
        return subprocess.run([FIND, *args], cwd=self.root, check=True,
                              stdout=options.get("stdout", subprocess.PIPE)).stdout

    def test_guarded_delete(self):
        for root in ("q/.", "q//"):
            with self.subTest(root=root):
                (self.root / "q/keep").mkdir(parents=True, exist_ok=True)
                (self.root / "q/drop").touch()
                keep = self.root / "q/keep/f"
                keep.touch()
                prefix = root if root.endswith("/") else root + "/"
                self.assertEqual(self.find(root, "-type", "f", "!", "-path",
                                           prefix + "keep/*", "-delete"), b"")
                self.assertTrue(keep.exists())
                self.assertFalse((self.root / "q/drop").exists())

    def test_debug(self):
        p = subprocess.run([FIND, "-D", "tree,opt,rates,search,stat,exec",
                            "-O3", ".", "-name", "*", "-name", "rare",
                            "-o", "-exec", "echo", "{}", ";"], cwd=self.root,
                           capture_output=True)
        self.assertEqual((p.returncode, p.stdout), (0, b".\n"))
        for tag in [b"tree", b"opt", b"rates", b"search", b"stat", b"exec"]:
            self.assertIn(tag, p.stderr)
        self.assertLess(p.stderr.index(b"rare"), p.stderr.index(b"*"))

    def test_parent(self):
        (self.root / "real/sub").mkdir(parents=True)
        (self.root / "real/sub/x").touch()
        (self.root / "link").symlink_to("real")
        for flag in ("-P", "-L"):
            with self.subTest(flag=flag):
                self.assertEqual(self.find(flag, "link/sub"), b"link/sub\nlink/sub/x\n")

    def test_search_only(self):
        (self.root / "q").touch()
        self.root.chmod(0o111)
        try:
            self.assertEqual(self.find("q"), b"q\n")
            self.assertEqual(self.find(self.root / "q"), os.fsencode(self.root / "q") + b"\n")
        finally:
            self.root.chmod(0o700)

    def test_proc_self(self):
        self.assertEqual(self.find("/proc/self/status"), b"/proc/self/status\n")

    def test_absolute_from_inaccessible_cwd(self):
        with tempfile.TemporaryDirectory() as other:
            try:
                p = subprocess.run([FIND, other], cwd=self.root, capture_output=True,
                                   preexec_fn=lambda: os.chmod(".", 0))
                self.assertEqual(p.stdout, os.fsencode(other) + b"\n")
                self.assertEqual(p.returncode, 0, p.stderr)
            finally:
                self.root.chmod(0o700)

    def test_search_parent(self):
        (self.root / "sub").mkdir()
        (self.root / "sub/x").touch()
        self.root.chmod(0o111)
        try:
            self.assertEqual(self.find("sub"), b"sub\nsub/x\n")
        finally:
            self.root.chmod(0o700)

    def test_byte_arguments(self):
        name = b"\xc3\xa9\xff"
        (self.root / os.fsdecode(name)).touch()
        # GNU counts both bytes of é when the name also contains FF.
        self.assertEqual(self.find(name, "-name", b"?\xff"), b"")
        for op, pattern in [("-regex", name), ("-name", b"??\xff")]:
            with self.subTest(op=op):
                self.assertEqual(self.find(name, op, pattern), name + b"\n")
        self.assertEqual(self.find(name, "-execdir", "echo", b"\xfe{}", ";"),
                         b"\xfe./" + name + b"\n")

    def test_ancestor_rename(self):
        path = self.root / "tree"
        path.mkdir()
        for _ in range(100):
            path /= "d"
            path.mkdir()
            (path / "z").touch()
        (path / "leaf").touch()

        def limit():
            resource.setrlimit(resource.RLIMIT_NOFILE, (16, 16))

        p = subprocess.run([FIND, "tree", "-name", "leaf", "-exec", "mv",
                            "tree/d/d/d", "tree/d/d/e", ";", "-o", "-name",
                            "z", "-printf", "%f"], cwd=self.root,
                           capture_output=True, preexec_fn=limit)
        self.assertEqual((p.returncode, p.stdout), (0, b"z" * 100), p.stderr)

    def test_origin(self):
        (self.root / "a").mkdir()
        (self.root / "a/f").write_bytes(b"wrong")
        (self.root / "f").write_bytes(b"home")
        self.assertEqual(self.find("a", "/proc/self/cwd/f", "-path",
                                   "/proc/*", "-printf", "%s"), b"4")

    def test_deep(self):
        def limit():
            resource.setrlimit(resource.RLIMIT_NOFILE, (256, 256))

        path = self.root / "tree"
        path.mkdir()
        for _ in range(300):
            path /= "d"
            path.mkdir()
        (path / "leaf").touch()
        p = subprocess.run([FIND, "tree", "-depth", "-printf", "%f\\n", "-delete"],
                           cwd=self.root, capture_output=True, preexec_fn=limit)
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertEqual(p.stdout, b"leaf\n" + b"d\n" * 300 + b"tree\n")
        self.assertFalse((self.root / "tree").exists())

    def test_literal_bracket(self):
        for name in ("=eq", "[br", ".dot"):
            (self.root / name).touch()
        for pattern, expected in [("[[=]*", b"=eq[br"), ("[[=.]*", b".dot=eq[br")]:
            with self.subTest(pattern=pattern):
                self.assertEqual(self.find(".", "-type", "f", "-name", pattern,
                                           "-printf", "%f"), expected)

    def test_replace(self):
        replace = ("-execdir", "sh", "-c", 'echo new > tmp && mv tmp "$1"', "sh", "{}", ";")
        for action in [("-execdir", "cat", "{}", ";"), ("-execdir", "cat", "{}", "+"),
                       ("-delete",)]:
            with self.subTest(action=action):
                path = self.root / "a.txt"
                path.write_text("old")
                result = self.find(".", "-name", "a.txt", *replace, *action)
                self.assertEqual(result, b"new\n" if "cat" in action else b"")
                self.assertEqual(path.exists(), "cat" in action)

    def test_delete_link(self):
        folder = self.root / "real"
        folder.mkdir()
        link = self.root / "cache"
        for root in [("cache/",), ("-H", "cache"), ("-L", "cache")]:
            with self.subTest(root=root):
                link.symlink_to(folder)
                (folder / "file").touch()
                p = subprocess.run([FIND, *root, "-delete"], cwd=self.root, capture_output=True)
                self.assertTrue(link.is_symlink())
                self.assertEqual(list(folder.iterdir()), [])
                self.assertEqual(p.returncode, 1)
                self.assertIn(b"Not a directory", p.stderr)
                link.unlink()

    def test_delete_followed_children(self):
        target = self.root / "target"
        target.mkdir()
        (target / "file").touch()
        tree = self.root / "tree"
        tree.mkdir()
        (tree / "dirlink").symlink_to("../target")
        (tree / "filelink").symlink_to("../target/file")
        p = subprocess.run([FIND, "-L", "tree", "-name", "*link", "-delete"],
                           cwd=self.root, capture_output=True)
        self.assertTrue((tree / "dirlink").is_symlink())
        self.assertFalse((tree / "filelink").is_symlink())
        self.assertTrue((target / "file").is_file())
        self.assertEqual(p.returncode, 1, p.stderr)
        self.assertIn(b"Not a directory", p.stderr)

    def test_swap(self):
        swap = ("-exec", "sh", "-c", 'mv top/d moved && ln -s "$PWD/victim" top/d', ";")
        for action in [("-delete",), ("-execdir", "cat", "{}", ";"),
                       ("-execdir", "rm", "{}", "+"), ("-o", "-type", "f", "-print")]:
            with self.subTest(action=action), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                (root / "top/d").mkdir(parents=True)
                (root / "victim").mkdir()
                (root / "top/d/f").write_text("ours")
                (root / "victim/f").write_text("theirs")
                descent = action[0] == "-o"
                p = subprocess.run([FIND, "top", "-name", "d" if descent else "f",
                                    *swap, *action], cwd=root, capture_output=True)
                self.assertEqual((root / "victim/f").read_text(), "theirs")
                self.assertEqual(p.returncode, int(descent), p.stderr)
                self.assertEqual(p.stdout, b"ours" if "cat" in action else b"")
                self.assertEqual((root / "moved/f").exists(), descent or "cat" in action)
                if descent:
                    self.assertIn(b"Not a directory", p.stderr)

    def test_brackets(self):
        for name in ("Upper", "lower", "junk", "9"):
            (self.root / name).touch()
        for op, pattern, expected in [
            ("-iname", "[[:upper:]]*", b"Upper"),
            ("-ipath", "./[[:upper:]]*", b"Upper"),
            ("-iname", "[[:lower:]]*", b"junklower"),
            ("-ipath", "./[[:lower:]]*", b"junklower"),
            ("-name", "[[=j=]]*", b"junk"),
            ("-name", "[[.j.]]*", b"junk"),
        ]:
            with self.subTest(op=op, pattern=pattern):
                self.assertEqual(self.find(".", "-type", "f", op, pattern, "-printf", "%f"), expected)

    def test_ancestor(self):
        folder = self.root / os.fsdecode(b"caf\xe9")
        folder.mkdir()
        (folder / "notes.keep").touch()
        (folder / "junk.tmp").touch()
        self.find(".", "-type", "f", "!", "-name", "*.keep", "-delete")
        self.assertEqual([p.name for p in folder.iterdir()], ["notes.keep"])
        self.assertEqual(self.find(".", "-type", "f", "-printf", "%f"), b"notes.keep")

    def test_shared(self):
        (self.root / "list").write_text("old contents")
        self.find(".", "-maxdepth", "0", "-fprint", "list", "-fprintf", "list", "%f!")
        self.assertEqual((self.root / "list").read_bytes(), b".\n.!")
        with (self.root / "out").open("wb") as out:
            self.find(".", "-maxdepth", "0", "-fprint", "/dev/stdout", "-print", stdout=out)
        self.assertEqual((self.root / "out").read_bytes(), b".\n.\n")

    def test_bytes(self):
        root, leaf = b"caf\xe9", b"k\xff"
        path = root + b"/" + leaf
        directory = self.root / os.fsdecode(root)
        directory.mkdir()
        (directory / os.fsdecode(leaf)).symlink_to(os.fsdecode(b"t\xfe"))
        self.assertEqual(self.find(root, "-name", leaf + b"*", "-printf",
                                   r"%p\0%P\0%h\0%H\0%f\0%l"),
                         b"\0".join([path, leaf, root, root, leaf, b"t\xfe"]))
        self.assertIn(br"caf\351/k\377 -> t\376", self.find(path, "-ls"))


if __name__ == "__main__":
    unittest.main()
