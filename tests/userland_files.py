"""Run on Linux as an ordinary user with the built userland binaries in USERLAND_BIN."""
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

BIN = Path(os.environ["USERLAND_BIN"]).resolve()


class Files(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)

    def command(self, name, *args, status=0, **kwargs):
        result = subprocess.run([BIN / name, *args], cwd=self.root,
                                capture_output=True, timeout=10, **kwargs)
        self.assertEqual(result.returncode, status, result.stderr)
        return result

    def test_chmod_separator(self):
        path = self.root / "f"
        path.touch()
        for args in [("600", "--"), ("--", "600"), ("--", "-x")]:
            with self.subTest(args=args):
                path.chmod(0o711)
                self.command("chmod", *args, "f", umask=0o022)
                self.assertEqual(path.stat().st_mode & 0o777, 0o600)

    def test_dd_redirected_seek(self):
        path = self.root / "out"
        with path.open("wb", buffering=0) as out:
            out.write(b"HEADERHEADER")
            subprocess.run([BIN / "dd", "bs=4", "seek=1", "status=none"],
                           input=b"q\n", stdout=out, check=True, timeout=10)
        self.assertEqual(path.read_bytes(), b"HEADERHEADER\0\0\0\0q\n")

    def test_mv_symlink_referent(self):
        target = self.root / "d/x"
        target.parent.mkdir()
        target.write_bytes(b"payload")
        os.link(target, self.root / "other")
        link = self.root / "x"
        link.symlink_to("d/x")
        self.command("mv", "-f", "x", "d", status=1)
        self.assertTrue(link.is_symlink())
        self.assertFalse(target.is_symlink())
        self.assertEqual(target.read_bytes(), b"payload")
        self.command("mv", "-f", "x", "other")
        self.assertEqual((self.root / "other").read_bytes(), b"payload")
        self.assertTrue((self.root / "other").is_symlink())

    def test_mkdir_symbolic_umask(self):
        for mode, bits in [("g+w", 0o777), ("o-rwx", 0o770), ("u=g", 0o777),
                           ("g+s", 0o2777), ("+t", 0o1700)]:
            with self.subTest(mode=mode):
                self.command("mkdir", "-m", mode, mode, umask=0o077)
                self.assertEqual((self.root / mode).stat().st_mode & 0o7777, bits)

    def test_rm_force_missing_directory(self):
        for flag, path in [("-rf", "build/"), ("-f", "build//")]:
            with self.subTest(flag=flag):
                self.assertEqual(self.command("rm", flag, path).stderr, b"")

    def test_ln_symbolic_alias(self):
        src = self.root / "conf"
        src.write_bytes(b"precious")
        (self.root / "d").mkdir()
        (self.root / "alias").symlink_to("conf")
        for args in [(src, "."), ("./conf", "conf"), ("d/../conf", "conf"), ("alias", "conf")]:
            with self.subTest(args=args):
                self.command("ln", "-sf", *args, status=1)
                self.assertFalse(src.is_symlink())
                self.assertEqual(src.read_bytes(), b"precious")
        # A backup must not replace the source either.
        saved = self.root / "conf~"
        saved.write_bytes(b"saved")
        self.command("ln", "-sb", "./conf~", "conf", status=1)
        self.assertEqual(saved.read_bytes(), b"saved")
        # Another link to the same inode is a different entry.
        os.link(src, self.root / "other")
        self.command("ln", "-sf", "conf", "other")
        self.assertTrue((self.root / "other").is_symlink())
        self.assertEqual(src.read_bytes(), b"precious")

    def test_ln_existing_hard_link(self):
        src = self.root / "a"
        src.write_bytes(b"a")
        for _ in range(2):
            self.command("ln", "-f", "a", "b")
            self.assertTrue(src.samefile(self.root / "b"))
        self.assertEqual(sorted(os.listdir(self.root)), ["a", "b"])
        self.command("ln", "-f", "a", "./a", status=1)
        self.assertEqual(src.read_bytes(), b"a")

    def swap_during_rm(self, swap):
        """Run rm -ri evil, answer yes to each prompt, and swap at a/x's."""
        prompts = []
        with subprocess.Popen([BIN / "rm", "-ri", "evil"], cwd=self.root,
                              stdin=subprocess.PIPE, stderr=subprocess.PIPE) as rm:
            text = b""
            while byte := rm.stderr.read(1):
                text += byte
                if text.endswith(b"? "):
                    prompts.append(text)
                    if swap and b"evil/a/x" in text:
                        swap()
                        swap = None
                    text = b""
                    rm.stdin.write(b"y\n")
                    rm.stdin.flush()
            self.assertEqual(rm.wait(10), 1, prompts)
        self.assertTrue(any(b"evil/a/x" in p for p in prompts), prompts)

    def test_rm_swapped_directory(self):
        evil, victim = self.root / "evil", self.root / "victim"
        for parent in (evil / "a", victim):
            parent.mkdir(parents=True)
            (parent / "x").write_bytes(b"x")

        def swap():
            (evil / "a").rename(evil / "b")
            (evil / "a").symlink_to(victim)

        self.swap_during_rm(swap)
        self.assertTrue((victim / "x").exists())
        self.assertFalse((evil / "b/x").exists())

    def test_rm_moved_directory(self):
        # Its new parent holds a name that the old parent still has to lose.
        evil, other = self.root / "evil", self.root / "other"
        (evil / "a").mkdir(parents=True)
        (evil / "a/x").write_bytes(b"x")
        other.mkdir()
        for parent in (evil, other):
            (parent / "z").write_bytes(b"z")
        self.swap_during_rm(lambda: (evil / "a").rename(other / "a"))
        self.assertTrue((other / "z").exists())
        self.assertTrue((other / "a").exists())

    def test_rm_deep_tree(self):
        # More levels than descriptors, so the walk cannot hold one per level.
        self.command("mkdir", "-p", "/".join(["deep", *"d" * 300]))
        self.command("rm", "-r", "deep", preexec_fn=lambda: limit_files(32))
        self.assertFalse((self.root / "deep").exists())

    def test_directory_operand(self):
        (self.root / "d").mkdir()
        (self.root / "f").write_bytes(b"one\n")
        for name in ("head", "tail"):
            for count in ("-n1", "-c4", "-n-1" if name == "head" else "-n+1"):
                with self.subTest(name=name, count=count):
                    result = self.command(name, count, "d", "f", status=1)
                    body = b"" if count == "-n-1" else b"one\n"
                    self.assertEqual(result.stdout, b"==> d <==\n\n==> f <==\n" + body)
                    self.assertEqual(
                        result.stderr,
                        f"{name}: error reading 'd': Is a directory\n".encode())

    def test_head_leaves_the_rest(self):
        nums = "".join(f"{n}\n" for n in range(1, 2001)).encode()
        (self.root / "nums").write_bytes(nums)
        for args, used in [(("-n", "1"), 2), (("-c", "4"), 4), (("-n", "-1990"), 21)]:
            with self.subTest(args=args), open(self.root / "nums", "rb", 0) as file:
                self.assertEqual(self.command("head", *args, stdin=file).stdout, nums[:used])
                self.assertEqual(file.read(), nums[used:])
        read, write = os.pipe()
        with os.fdopen(read, "rb") as reader:
            with os.fdopen(write, "wb") as writer:
                writer.write(nums[:100])
            self.assertEqual(self.command("head", "-c", "4", stdin=reader).stdout, nums[:4])
            self.assertEqual(reader.read(), nums[4:100])

    def test_mkdir_set_id(self):
        parent = self.root / "shared"
        parent.mkdir()
        for base in (0o755, 0o2755):
            parent.chmod(base)
            inherited = base & 0o2000
            for mode, bits in [("2775", 0o2775), ("g+s", 0o2777), ("4711", 0o4711),
                               ("2311", 0o2311), ("755", 0o755)]:
                with self.subTest(base=oct(base), mode=mode):
                    path = parent / f"{base:o}-{mode}"
                    self.command("mkdir", "-m", mode, path)
                    self.assertEqual(oct(path.stat().st_mode & 0o7777), oct(bits | inherited))


def limit_files(count):
    import resource
    resource.setrlimit(resource.RLIMIT_NOFILE, (count, count))


if __name__ == "__main__":
    unittest.main()
