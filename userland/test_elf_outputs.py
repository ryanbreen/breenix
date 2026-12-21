"""Exercise dynamic ELF commands with a freestanding AArch64 library pair."""
from pathlib import Path
import subprocess
import tempfile
import unittest

BIN = Path(__file__).resolve().parent / "target/debug"


class DynamicTools(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        temp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(temp.cleanup)
        cls.root = Path(temp.name)
        sysroot = subprocess.check_output(["rustc", "--print", "target-libdir"], text=True)
        linker = Path(sysroot.strip()).parent / "bin/rust-lld"

        cls.linker = linker

        def shared(name, source, *args):
            subprocess.run(["clang", "-target", "aarch64-linux-gnu", "-fPIC",
                            "-c", "-x", "c", "-", "-o", "input.o"],
                           cwd=cls.root, input=source, check=True)
            subprocess.run([linker, "-flavor", "gnu", "--threads=2", "-shared",
                            "--build-id=sha1", "-o", name, "input.o", *args],
                           cwd=cls.root, check=True)

        cls.shared = staticmethod(shared)
        shared("libused.so", b"int value = 42;")
        shared("libunused.so", b"int extra;")
        shared("demo.so", b"extern int value, missing, call(void);"
               b"int demo(void) { return value + missing + call(); }",
               "-rpath", "$ORIGIN", "-L.", "-lused", "-lunused")

    def command(self, tool, option, status=0):
        result = subprocess.run([BIN / tool, option, "demo.so"], cwd=self.root,
                                capture_output=True, text=True)
        self.assertEqual(result.returncode, status, result.stderr)
        return result.stdout

    def test_relr_symbols(self):
        self.shared("packed.so", b"static int value; int *tab[] = {&value, &value};",
                    "-z", "pack-relative-relocs")
        report = subprocess.check_output([BIN / "readelf", "-r", "packed.so"],
                                         cwd=self.root, text=True)
        self.assertIn("  tab\n", report)
        self.assertIn("  tab + 0x8\n", report)

    def test_dependencies(self):
        verbose = self.command("ldd", "-v")
        for lib in ("libused.so", "libunused.so"):
            self.assertIn(f"{lib} => {self.root.resolve() / lib}", verbose)
            self.assertIn(f"{lib}:\n", verbose)
        unused = self.command("ldd", "-u", 1)
        self.assertIn("libunused.so", unused)
        self.assertNotIn("libused.so", unused)
        data = self.command("ldd", "-d")
        self.assertIn("undefined symbol: missing", data)
        self.assertNotIn("undefined symbol: call", data)
        self.assertIn("undefined symbol: call", self.command("ldd", "-r"))

    def test_dynamic_reports(self):
        self.assertIn("DYNAMIC", self.command("readelf", "-l"))
        dynamic = self.command("readelf", "-d")
        self.assertIn("NEEDED", dynamic)
        self.assertIn("libused.so", dynamic)
        self.assertRegex(self.command("readelf", "-n"), r"Build ID: [0-9a-f]{40}")
        self.assertRegex(self.command("nm", "-D"), r" T demo\n")
        self.assertRegex(self.command("objdump", "-T"), r"g    DF .text\s+[0-9a-f]+ demo\n")

    def test_interpreter_once(self):
        subprocess.run([self.linker, "-flavor", "gnu", "--threads=2", "-pie",
                        "-e", "demo", "--dynamic-linker=/lib/libused.so",
                        "-o", "app", "input.o", "-L.", "-lused", "-rpath", "$ORIGIN",
                        "--unresolved-symbols=ignore-all"], cwd=self.root, check=True)
        result = subprocess.run([BIN / "ldd", "app"], cwd=self.root,
                                capture_output=True, check=True)
        self.assertEqual(result.stdout, b"\t/lib/libused.so\n")
