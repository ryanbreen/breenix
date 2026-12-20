"""Positive command checks. Set BU_BIN to the directory of host binaries."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

LAND = Path(__file__).resolve().parents[1] / "userland"
BIN = Path(os.environ.get("BU_BIN", LAND / "target/release")).resolve()


class Activity(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.proc = self.root / "proc"
        for tool in ("iostat", "pidstat", "irqtop"):
            fixture = LAND / tool / "suite/fixtures/snapshot.json"
            for item in json.loads(fixture.read_text())["entries"]:
                path = self.root / item["path"]
                if item["kind"] == "directory":
                    path.mkdir(exist_ok=True)
                else:
                    path.write_text(item["text"])

    def command(self, tool, *args, check=True):
        env = dict(os.environ, BREENIX_SYSROOT=".", SA_DIR=".", TZ="UTC")
        env.pop("POSIXLY_CORRECT", None)
        return subprocess.run([BIN / tool, *args], cwd=self.root, env=env,
                              check=check, capture_output=True, text=True, timeout=5)

    def output(self, *args):
        return self.command(*args).stdout

    def test_rates(self):
        cpu = self.output("iostat", "-c").splitlines()
        self.assertIn("10.00 0.00 10.00 0.00 0.00 80.00", [" ".join(x.split()) for x in cpu])
        disk = self.output("iostat", "-dxk").split()
        i = disk.index("sda")
        self.assertEqual(disk[i+1:i+3], ["10.00", "100.00"])
        rows = self.output("pidstat", "-urd", "-p", "1").splitlines()
        self.assertEqual([x.split()[3:-1] for x in rows if x.endswith(" init")], [
            "10.00 0.00 0.00 0.00 10.00 0".split(),
            "0.70 0.30 12 8 0.20".split(),
            "0.20 0.05 0.00 0".split(),
        ])

    def test_process_and_interrupts(self):
        self.assertIn("Process: init", self.output("prtstat", "1"))
        self.assertIn("utime: 100", self.output("prtstat", "-r", "1"))
        batch = self.output("irqtop", "-b", "-n", "1", "-c", "never",
                            "-s", "TOTAL", "-o", "IRQ,TOTAL,DELTA")
        self.assertEqual(batch.split(), "IRQ TOTAL DELTA 7 45 0 4 42 0".split())

    def archive(self):
        self.output("sa1", "--boot")
        self.output("sa1", "--sleep")
        path, = self.root.glob("sa[0-9]*")
        self.output("sadc", "-C", "marker", path)
        for i, free in enumerate([100, 200, 900]):
            (self.proc / "uptime").write_text(f"{10+i} 0\n")
            (self.proc / "stat").write_text(f"cpu {10+i} 0 0 {90+9*i}\n")
            (self.proc / "meminfo").write_text(f"MemTotal: 1000\nMemFree: {free}\n")
            (self.proc / "diskstats").write_text(f"8 0 sda {10+i} 0 {100+4*i} 0 0 0 0 0 0 0 0\n")
            self.output("sadc", "-L", "-S", "DISK", "1", "1", path)
        return path

    def test_daily(self):
        report = self.output("sar", "-C", "-urd", "-f", self.archive())
        for text in ("LINUX RESTART", "Sleep mode", "marker", "200.00", "900.00"):
            self.assertIn(text, report)
        self.output("sa2", "-A")
        daily, = self.root.glob("sar*")
        for data in (report, daily.read_text()):
            words = " ".join(data.split())
            self.assertIn("Average: all 10.00", words)
            self.assertIn("Average: sda 1.00 2.00", words)

    def test_average(self):
        report = self.output("sar", "-r", "-f", self.archive())
        self.assertIn("Average: 550.00", " ".join(report.split()))

    def test_unavailable(self):
        (self.proc / "1/io").unlink()
        for args in ([], ["-p", "1"]):
            self.assertIn("-1.00 -1.00 -1.00 0 init",
                          " ".join(self.output("pidstat", "-d", *args).split()))

    def test_cpu_selection(self):
        for option in ("-x", "-p", "sda"):
            self.assertIn("avg-cpu:", self.output("iostat", option))
        self.assertNotIn("avg-cpu:", self.output("iostat", "-d"))

    def test_unused(self):
        with (self.proc / "diskstats").open("a") as disk:
            disk.write("8 1 sdb 0 0 0 0 0 0 0 0 0 0 0\n")
        self.assertNotIn("sdb", self.output("iostat", "-d"))
        self.assertIn("sdb", self.output("iostat", "-d", "ALL"))


if __name__ == "__main__":
    unittest.main()
