"""Positive command checks against a recorded proc(5) tree.

Shipped builds read proc(5) from / only. The tree here reaches the reporters
through BREENIX_SYSROOT, which only a test build with the `fixture-root`
feature reads, so the module builds them that way into its own target
directory. Set BU_BIN to a directory of such builds to skip the build."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

LAND = Path(__file__).resolve().parents[1] / "userland"
PACKAGES = ("iostat", "pidstat", "prtstat", "irqtop", "lsirq", "pslog", "sa1", "sa2", "sadc", "sadf", "sar")
FEATURES = "bu-activity/fixture-root,lsirq/fixture-root,prtstat/fixture-root,pslog/fixture-root"
BIN = None


def setUpModule():
    global BIN
    if "BU_BIN" in os.environ:
        BIN = Path(os.environ["BU_BIN"]).resolve()
        return
    target = LAND / "target/fixture-root"
    # By the manifest's path, which leads to this tree's libbreenix and its libraries. Cargo adds
    # those to the lock file, so that it is not held to it.
    argv = ["cargo", "build", "--manifest-path", str(LAND / "Cargo.toml"), "--features", FEATURES,
            "--target-dir", str(target)]
    for package in PACKAGES:
        argv += ["-p", package]
    subprocess.run(argv, cwd=LAND.parent, check=True, capture_output=True)
    BIN = target / "debug"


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
        # sa2 reports the day before, unless YESTERDAY says no.
        env = dict(os.environ, BREENIX_SYSROOT=".", SA_DIR=".", TZ="UTC", YESTERDAY="no")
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
            # The recorded tree tells neither the time that the task waited nor its processor.
            "10.00 0.00 0.00 - 10.00 -".split(),
            "0.70 0.30 12 8 0.20".split(),
            "0.20 0.05 0.00 0".split(),
        ])

    def test_process_and_interrupts(self):
        self.assertIn("Process: init", self.output("prtstat", "1"))
        self.assertIn("utime: 100", self.output("prtstat", "-r", "1"))
        batch = self.output("irqtop", "-b", "-n", "1", "-c", "never",
                            "-s", "TOTAL", "-o", "IRQ,TOTAL,DELTA")
        # A line above the table tells the sums, the host, and the time.
        self.assertIn("total: 87 ", batch.splitlines()[0])
        self.assertEqual(" ".join(batch.splitlines()[1:]).split(), "IRQ TOTAL DELTA 7 45 0 4 42 0".split())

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
        for text in ("LINUX RESTART", "LINUX SLEEP MODE", "marker"):
            self.assertIn(text, report)
        # kB columns are whole numbers, as the reference prints them. The tree has no MemAvailable.
        for text in (" 200 - 800 80.00 ", " 900 - 100 10.00 "):
            self.assertIn(text, " ".join(report.split()))
        self.output("sa2", "-A")
        daily, = self.root.glob("sar*")
        for data in (report, daily.read_text()):
            words = " ".join(data.split())
            self.assertIn("Average: all 10.00", words)
            self.assertIn("Average: sda 1.00 2.00", words)

    def test_average(self):
        report = self.output("sar", "-r", "-f", self.archive())
        self.assertIn("Average: 550 - 450 45.00 ", " ".join(report.split()))

    def test_unavailable(self):
        (self.proc / "1/io").unlink()
        # As the reference does, it lists such a task only when it is asked for.
        self.assertNotIn("init", self.output("pidstat", "-d"))
        self.assertIn("-1.00 -1.00 -1.00 0 init",
                      " ".join(self.output("pidstat", "-d", "-p", "1").split()))

    def test_cpu_selection(self):
        for option in ("-x", "-p", "sda"):
            self.assertIn("avg-cpu:", self.output("iostat", option))
        self.assertNotIn("avg-cpu:", self.output("iostat", "-d"))

    def test_unused(self):
        with (self.proc / "diskstats").open("a") as disk:
            disk.write("8 1 sdb 0 0 0 0 0 0 0 0 0 0 0\n")
        self.assertNotIn("sdb", self.output("iostat", "-d"))
        self.assertIn("sdb", self.output("iostat", "-d", "ALL"))

    def test_export(self):
        path = self.archive()
        db = self.output("sadf", "-d", path, "--", "-u").splitlines()
        self.assertEqual(sum(line.startswith("#") for line in db), 1)
        self.assertIn(" UTC;-1;10.00;", db[-1])
        memory = self.output("sadf", "-d", path, "--", "-r")
        self.assertIn(" UTC;900;", memory)
        doc = json.loads(self.output("sadf", "-j", path, "--", "-ur"))
        stats = doc["sysstat"]["hosts"][0]["statistics"]
        self.assertEqual(len(stats), 2)
        self.assertEqual(stats[0]["timestamp"]["interval"], 1)
        self.assertEqual(stats[0]["cpu-load"][0]["user"], 10)
        self.assertEqual(stats[1]["memory"]["memfree"], 900)
        import xml.etree.ElementTree as ET
        xml = ET.fromstring(self.output("sadf", "-x", path, "--", "-ur"))
        ns = {"": "https://sysstat.github.io"}
        ts = xml.find("./host/statistics/timestamp", ns)
        self.assertEqual(ts.find("cpu-load/cpu", ns).get("user"), "10.00")
        self.assertEqual(ts.findtext("memory/memfree", namespaces=ns), "200")

    def test_logs(self):
        fd = self.proc / "1/fd"
        fd.mkdir()
        (fd / "1").symlink_to("/var/log/plain")
        (fd / "2").symlink_to("/tmp/app.log")
        self.assertEqual(self.output("pslog", "1"), "Pid no 1:\nLog path: /tmp/app.log\n")

    def test_order(self):
        (self.proc / "softirqs").write_text("CPU0\nHI: 0\nTIMER: 9\nBLOCK: 4\n")
        args = ("lsirq", "-S", "-n", "-o", "IRQ")
        self.assertEqual(self.output(*args).split(), ["TIMER", "BLOCK", "HI"])
        self.assertEqual(self.output(*args, "-s", "IRQ").split(), ["BLOCK", "HI", "TIMER"])

    def test_bound(self):
        table = self.proc / "interrupts"
        with table.open("ab") as file:
            file.truncate(16 * 1024 * 1024 + 1)
        result = self.command("lsirq", "-i", table, check=False)
        self.assertEqual(result.returncode, 1)
        self.assertIn("larger than 16 MiB", result.stderr)


if __name__ == "__main__":
    unittest.main()
