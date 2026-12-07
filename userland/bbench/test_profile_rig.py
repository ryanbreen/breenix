#!/usr/bin/env python3
"""Host test of the profile rig's ELF map, guest names and reanalysis (review of #3397).

The rig uploads the -Oz and -O3 bbench builds as bbench-oz and bbench-o3, so a
report that looks ELFs up by file name finds neither. guest_elves names each
uploaded bbench by the guest path it runs from.
"""
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest import mock

import profile_rig
import rig
import test_bprof_report  # scripts/profile, on the path profile_rig sets


class GuestElvesTest(unittest.TestCase):
    def test_each_uploaded_bbench_is_named_by_its_guest_path(self):
        elves = profile_rig.guest_elves("/h")
        self.assertEqual(elves["/h/bbench/bin/bbench"], rig.BREENIX_RELEASE / "bbench")
        self.assertEqual(elves["/h/bbench/bin/bbench-exit"], rig.BREENIX_RELEASE / "bbench-exit")
        self.assertEqual(elves["/h/bbench/bin/bbench-oz"], rig.BREENIX_OZ / "bbench")
        self.assertEqual(elves["/h/bbench/bin/bbench-o3"], rig.BREENIX_O3 / "bbench")

    def test_the_runs_verified_clones_are_preferred(self):
        clone = Path("/run/inputs/bbench-oz")
        elves = profile_rig.guest_elves("/h", {rig.BREENIX_OZ / "bbench": clone})
        self.assertEqual(elves["/h/bbench/bin/bbench-oz"], clone)
        self.assertEqual(elves["/h/bbench/bin/bbench-o3"], rig.BREENIX_O3 / "bbench")


class FakeGuest:
    """A guest whose ssh records its argv and answers with `stdout`."""

    def __init__(self, stdout):
        self.stdout = stdout
        self.argv = None

    def ssh(self, words, timeout=600, check=True):
        self.argv = list(words)
        return subprocess.CompletedProcess(words, 0, self.stdout, b"")


class GuestPathsTest(unittest.TestCase):
    """Review of #3397: a worker exec'd before `bprof run` started the capture has
    image records (mount, inode, offset) but no path, because the kernel names only
    files opened or exec'd while started, and the report finds ELFs by guest path.
    The rig asks the guest's bprof for the paths of the images the dump left
    unnamed."""

    def dump(self):
        image = {"ts": 2, "begin": 2, "pid": 7, "prot": 5, "start": 0x10000, "end": 0x12000,
                 "pgoff": 0}
        return {"images": [{**image, "mount": 0, "ino": 42}, {**image, "mount": 0, "ino": 50},
                           {**image, "mount": 2, "ino": 42}],
                "names": {(0, 50): "/bin/named"}}

    def test_unnamed_images_are_named_by_the_guest(self):
        guest = FakeGuest(b"0 42 /usr/sbin/bsshd\n9 9 /not/asked/for\nnoise\n")
        names = profile_rig.guest_paths(guest, "/h/bbench/bin/bprof", self.dump())
        self.assertEqual(guest.argv, ["/h/bbench/bin/bprof", "paths", "0:42", "2:42"])
        self.assertEqual(names, {(0, 42): "/usr/sbin/bsshd"})

    def test_named_images_need_no_lookup(self):
        dump = self.dump()
        dump["names"].update({(0, 42): "/a", (2, 42): "/b"})
        guest = FakeGuest(b"")
        self.assertEqual(profile_rig.guest_paths(guest, "/h/bbench/bin/bprof", dump), {})
        self.assertIsNone(guest.argv)


class ReanalyseTest(unittest.TestCase):
    """Review of #3397: --reanalyse symbolized a saved profile against the current
    build's bbench-oz, bbench-o3 and userland ELFs instead of the run's verified
    clones, so a crypto row re-reported after a rebuild named the later build's
    functions. A run keeps the ELFs it uploaded under OUT/elves, and reanalysis
    refuses an ELF whose SHA-256 differs from the one the run's report used."""

    GUEST_OZ = f"{rig.BREENIX_HOME}/bbench/bin/bbench-oz"

    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.out = Path(self.temp.name)
        (self.out / "elves").mkdir()
        self.clone = self.out / "elves/bbench-oz"
        test_bprof_report.make_elf(self.clone, 0x400000, 0x1000, [(0x400100, 0x200, "run_loop")])
        (self.out / "elves.json").write_text(json.dumps({self.GUEST_OZ: "elves/bbench-oz"}))
        test_bprof_report.make_elf(self.out / "kernel-aarch64-profile", 0xffff000000001000, 0x1000,
                                   [(0xffff000000001000, 0x100, "sys_read")])
        # A later build's bbench-oz, where the build's own paths point.
        self.later = self.out / "later"
        self.later.mkdir()
        test_bprof_report.make_elf(self.later / "bbench", 0x400000, 0x1000,
                                   [(0x400100, 0x200, "later_loop")])
        row = self.out / "crypto-row"
        row.mkdir()
        images = [test_bprof_report.live(2_900_000, 7, 0x10000, 0x12000, 1, 1, 60)]
        names = [(1, 60, self.GUEST_OZ.encode())]
        samples = [(0, 0x10150, 1_500_000, 7, 9, 0, 0)]
        cpus = [(0, 0, 0, 1, 0, 0, 0, 0), (0, 0, 0, 0, 0, 0, 0, 0)]
        (row / "profile.bin").write_bytes(test_bprof_report.make_dump(
            samples, images, names, {}, {}, {}, cpus, 1_000_000, 3_000_000))
        (row / "row.json").write_text(json.dumps({"row": "crypto-row", "case": "crypto"}))
        self.report = row / "report.json"
        self.report.write_text(json.dumps({"elves": {self.GUEST_OZ: rig.sha256(self.clone)}}))
        self.patches = [mock.patch.object(rig, "BREENIX_OZ", self.later),
                        mock.patch.object(profile_rig, "userland_elves", lambda: [])]
        for patch in self.patches:
            patch.start()

    def tearDown(self):
        for patch in self.patches:
            patch.stop()
        self.temp.cleanup()

    def test_a_saved_profile_is_symbolized_against_the_runs_elves(self):
        profile_rig.reanalyse(self.out, ["crypto-row"])
        functions = json.loads(self.report.read_text())["user_functions"]
        self.assertEqual([(Path(image).name, name) for image, name, _ in functions],
                         [("bbench-oz", "run_loop")])

    def test_an_elf_the_run_did_not_use_is_refused(self):
        self.report.write_text(json.dumps({"elves": {self.GUEST_OZ: "0" * 64}}))
        with self.assertRaisesRegex(ValueError, "bbench-oz"):
            profile_rig.reanalyse(self.out, ["crypto-row"])


class FsSamplesTest(unittest.TestCase):
    """--samples attributes each sample's commits from the counters read around it."""

    BEFORE = ("path_cache hits=1 misses=2\n"
              "mutation_cost mount=1 root=1 op=commit phase=publication started=3 completed=3 "
              "total_ns=9000000 last_start_ns=1 last_end_ns=2 max_ns=5\n")
    AFTER = ("mutation_cost mount=1 root=1 op=commit phase=publication started=5 completed=5 "
             "total_ns=21000000 last_start_ns=1 last_end_ns=2 max_ns=5\n"
             "mutation_cost mount=1 root=1 op=create phase=wait started=7 completed=7 "
             "total_ns=4000000 last_start_ns=1 last_end_ns=2 max_ns=5\n")

    def test_deltas_count_from_the_counters_before_the_sample(self):
        deltas = profile_rig.fs_counter_deltas(self.BEFORE, self.AFTER)
        self.assertEqual(deltas[("commit", "publication")], (2, 12_000_000))
        self.assertEqual(deltas[("create", "wait")], (7, 4_000_000))

    def test_the_table_has_one_line_per_sample(self):
        with tempfile.TemporaryDirectory() as directory:
            out = Path(directory)
            for number in (1, 2):
                (out / f"small-files-{number}.fs-before.txt").write_text(self.BEFORE)
                (out / f"small-files-{number}.fs-after.txt").write_text(self.AFTER)
            profile_rig.write_fs_samples(out, ["small-files"], [1, 2])
            lines = (out / "fs-samples.tsv").read_text().splitlines()
        self.assertEqual(len(lines), 3)
        cells = dict(zip(lines[0].split("\t"), lines[2].split("\t")))
        self.assertEqual((cells["sample"], cells["commits"], cells["create_wait_ms"]), ("2", "2", "4.00"))


if __name__ == "__main__":
    unittest.main()
