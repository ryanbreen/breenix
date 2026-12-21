#!/usr/bin/env python3
"""Exercise suite acceptance and its caller boundaries using serial fixtures."""
import contextlib
import importlib.util
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
FIXTURES = ROOT / "tests/fixtures/suite-verdict"
MANIFEST = json.loads((FIXTURES / "manifest.json").read_text())
GUEST_UTC_EPOCH = 1797179695
# Match the production waiter's explicit launch time and simulate delayed receipt.
HOST_LAUNCH_EPOCH = GUEST_UTC_EPOCH - 0.25
HOST_RECEIPT_EPOCH = 1797179696.009


def load(name, script):
    spec = importlib.util.spec_from_file_location(name, ROOT / "scripts" / script)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


SCORER = load("suite_verdict", "suite-verdict.py")
WAIT = load("wait_boot_done", "wait-boot-done.py")
SEQUENCE = load("x86_suite_boot", "x86-suite-boot.py")

EXPECTATIONS = {
    "all-pass": (True, "SUITE fixture DONE passed=3 failed=0 skipped=0 total=3"),
    "one-skip": (False, "suite acceptance requires skipped=0 and passed=total=3"),
    "all-skip": (False, "suite acceptance requires skipped=0 and passed=total=3"),
    "missing-case": (False, "no CASE line for second/three"),
    "out-of-order": (False, "CASE line 1 is first/two; the manifest's case 1 is first/one"),
    "wrong-total": (False, "disagrees with its CASE lines (3 passed, 0 failed, 0 skipped of 3)"),
    "failed-case": (False, "CASE first/two FAIL ms=1 msg=case failed"),
    "memory-leaked": (False, "memory not reclaimed: 100 pages short after the reap, allowance 48"),
}


class PasswordSelectionTests(unittest.TestCase):
    def test_requires_greeter_and_each_account_category(self):
        cases = ["layout/greeter", "accounts/add", "su/env", "sudo/cache", "login/tty"]
        manifest = dict(id="users", categories=[
            dict(id="layout", cases=[dict(id="paths"), dict(id="greeter")]),
            *(dict(id=group, cases=[dict(id=name)])
              for group, name in (case.split("/") for case in cases[1:])),
            dict(id="ssh", cases=[dict(id="session")]),
        ])
        restored = ("[etc-reconcile] restored factory account rows: "
                    "shadow greeter, group greeter, passwd greeter")
        with tempfile.TemporaryDirectory() as directory:
            serial = Path(directory) / "serial.txt"
            for recorded in (cases, cases[1:], cases[:-1], cases + ["ssh/session"]):
                count = len(recorded)
                serial.write_text("\n".join([
                    restored,
                    f"SUITE users START cases={count} only=password-groundwork",
                    *(f"SUITE users CASE {case} PASS ms=1" for case in recorded),
                    f"SUITE users DONE passed={count} failed=0 skipped=0 total={count} only=password-groundwork",
                ]) + "\n")
                ok, reason = SCORER.verdict(manifest, serial, [serial], only="password-groundwork")
                self.assertEqual(ok, recorded == cases, reason)

    def test_requires_init_to_restore_the_greeter_rows(self):
        # An unstaged image passes layout/greeter without the reconciler adding
        # anything, so the selection also needs init's restore line on serial.
        cases = ["layout/greeter", "accounts/add", "su/env", "sudo/cache", "login/tty"]
        manifest = dict(id="users", categories=[
            dict(id="layout", cases=[dict(id="greeter")]),
            *(dict(id=group, cases=[dict(id=name)])
              for group, name in (case.split("/") for case in cases[1:])),
        ])
        prefix = "[etc-reconcile] restored factory account rows: "
        with tempfile.TemporaryDirectory() as directory:
            serial = Path(directory) / "serial.txt"
            for line, expected in (
                (None, False),
                (prefix + "shadow greeter, group greeter", False),
                (prefix + "shadow greeter, group greeter, passwd greeter", True),
                ("[init] " + prefix + "passwd greeter, group greeter, shadow greeter, passwd tester", True),
            ):
                serial.write_text("\n".join([
                    *([line] if line else []),
                    "SUITE users START cases=5 only=password-groundwork",
                    *(f"SUITE users CASE {case} PASS ms=1" for case in cases),
                    "SUITE users DONE passed=5 failed=0 skipped=0 total=5 only=password-groundwork",
                ]) + "\n")
                ok, reason = SCORER.verdict(manifest, serial, [serial], only="password-groundwork")
                self.assertEqual(ok, expected, (line, reason))


class ToolchainTargetVerdictTests(unittest.TestCase):
    def test_single_and_sequence_scorers_require_the_target_registry(self):
        manifest = json.loads((ROOT / "docs/suites/toolchain.json").read_text())
        template = (FIXTURES / "all-pass.txt").read_text().replace("SUITE fixture", "SUITE toolchain")
        before = next(line for line in template.splitlines() if " MEMORY before " in line)
        after = [line for line in template.splitlines() if " MEMORY after " in line or " MEMORY reclaimed=" in line]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            # The live manifest registers the kernel assembler cases on both
            # architectures. Keep an asymmetric case in this fixture so the
            # two scorers must actually use the selected target's registry.
            kernel_asm = next(category for category in manifest["categories"] if category["id"] == "kernel-asm")
            kernel_asm["cases"][0]["targets"] = ["x86_64"]
            path = root / "docs/suites/toolchain.json"
            path.parent.mkdir(parents=True)
            path.write_text(json.dumps(manifest))
            (root / "docs/efforts").symlink_to(ROOT / "docs/efforts", target_is_directory=True)
            scripts = root / "scripts"
            scripts.mkdir()
            (scripts / "suite-verdict.py").symlink_to(ROOT / "scripts/suite-verdict.py")
            shutil.copyfile(ROOT / "scripts/suite-sequence.py", scripts / "suite-sequence.py")
            serial = root / "serial.txt"
            for recorded_arch in ("aarch64", "x86_64"):
                cases = [f'{category["id"]}/{case["id"]}' for category in manifest["categories"]
                         for case in category["cases"]
                         if recorded_arch in case.get("targets", ("x86_64", "aarch64"))]
                count = len(cases)
                serial.write_text("\n".join([
                    f"SUITE toolchain START cases={count}", before,
                    *(f"SUITE toolchain CASE {case} PASS ms=1" for case in cases),
                    f"SUITE toolchain DONE passed={count} failed=0 skipped=0 total={count}",
                    *after,
                ]) + "\n")
                # self-host is still planned. A milestone scores the complete guest
                # case order and counts while requiring its own categories to pass.
                for scorer, args, milestone in (
                    ("suite-verdict.py", [str(path)], "toolchain/c-workload-on-box"),
                    ("suite-sequence.py", ["score", "toolchain"], "toolchain=toolchain/c-workload-on-box"),
                ):
                    for arch in ("aarch64", "x86_64"):
                        with self.subTest(recorded_arch=recorded_arch, scorer=scorer, arch=arch):
                            result = subprocess.run([sys.executable, str(scripts / scorer),
                                                     *args, str(serial), "--arch", arch, "--milestone", milestone],
                                                    capture_output=True, text=True)
                            self.assertEqual(result.returncode, int(arch != recorded_arch), result.stdout + result.stderr)
                            if arch != recorded_arch:
                                self.assertIn("but the manifest lists", result.stdout)


class FilesystemRootVerdictTests(unittest.TestCase):
    def score(self, root_records, include_case):
        manifest = dict(MANIFEST, id="filesystem", categories=[
            dict(id="first", cases=[dict(id="one")]),
            dict(id="test-root", root="breenfs", cases=[dict(id="root-is-breenfs")])])
        text = (FIXTURES / "all-pass.txt").read_text().replace("SUITE fixture", "SUITE filesystem")
        text = text.replace("SUITE filesystem CASE first/two PASS ms=1\n", "").replace("SUITE filesystem CASE second/three PASS ms=1\n", "")
        if include_case:
            text = text.replace("SUITE filesystem DONE", "SUITE filesystem CASE test-root/root-is-breenfs PASS ms=1\nSUITE filesystem DONE")
        count = 2 if include_case else 1
        text = text.replace("cases=3", f"cases={count}").replace("passed=3 failed=0 skipped=0 total=3", f"passed={count} failed=0 skipped=0 total={count}")
        text = text.replace("SUITE filesystem START", root_records + "SUITE filesystem START")
        with tempfile.TemporaryDirectory() as directory:
            serial = Path(directory) / "serial.txt"
            serial.write_text(text)
            return SCORER.verdict(manifest, serial, [serial])

    def test_root_condition_and_required_record(self):
        for records, case, expected in [
            ("SUITE filesystem ROOT ext2\n", False, True),
            ("SUITE filesystem ROOT breenfs\n", True, True),
            ("SUITE filesystem ROOT breenfs\n", False, False),
            ("", False, False),
            ("SUITE filesystem ROOT ext2\nSUITE filesystem ROOT breenfs\n", False, False),
        ]:
            with self.subTest(records=records, case=case):
                ok, reason = self.score(records, case)
                self.assertEqual(ok, expected, reason)


class GuiResultVerdictTests(unittest.TestCase):
    records = json.loads((FIXTURES / "gui-records.json").read_text())

    def score(self, records, *, checks=("label",), collect=True):
        manifest = dict(MANIFEST, frameChecks=[dict(case="first/one", check=name) for name in checks])
        manifest = json.loads(json.dumps(manifest))
        manifest["categories"][0]["cases"][0]["collects"] = collect
        text = (FIXTURES / "all-pass.txt").read_text()
        text = text.replace("SUITE fixture CASE first/one", "\n".join(records) + "\nSUITE fixture CASE first/one", 1)
        with tempfile.TemporaryDirectory() as directory:
            serial = Path(directory) / "serial.txt"
            serial.write_text(text)
            return SCORER.verdict(manifest, serial, [serial])

    def test_four_record_forms_and_no_pixel_comparison(self):
        ok, reason = self.score([self.records[k] for k in ("frame", "tree", "input", "collect")])
        self.assertTrue(ok, reason)
        ok, reason = self.score([self.records["frame"].replace("a" * 64, "c" * 64)])
        self.assertTrue(ok, reason)

    def test_missing_mismatch_duplicate_and_binding_failures(self):
        frame = self.records["frame"]
        for records in ([], [self.records["mismatch"]], [frame, frame],
                        [frame.replace(" label ", " unknown ")],
                        [frame.replace("first/one", "second/three")],
                        [frame, self.records["collect"], self.records["collect"]]):
            with self.subTest(records=records):
                self.assertFalse(self.score(records)[0])
        self.assertFalse(self.score([frame, self.records["collect"]], collect=False)[0])

    def test_grammar_negatives_and_capacity(self):
        frame, mismatch = self.records["frame"], self.records["mismatch"]
        for bad in (frame.replace("0123abcd", "0123abcZ"), frame.replace("ref=formula", "ref=unknown"),
                    frame.replace("w=3", "w=0"), frame.replace("epoch=2", "epoch=-2"),
                    frame.replace("commit=1", "commit=18446744073709551616"),
                    frame.replace("result=match", "result=maybe"), frame + " extra=1",
                    mismatch.replace("differing=1", "differing=13"),
                    mismatch.replace("first=2,3", "first=3,3"),
                    mismatch.replace("artifacts=none:io", "artifacts=partial:"),
                    frame.replace(" FRAME ", "  FRAME "),
                    self.records["input"].replace("lost=0", "lost=-1"),
                    self.records["collect"].replace("trigger=fail", "trigger=pass")):
            with self.subTest(bad=bad):
                self.assertFalse(self.score([bad])[0])
        names = [f"check-{i}" for i in range(257)]
        records = [frame.replace(" label ", f" {name} ") for name in names]
        ok, reason = self.score(records[:256], checks=names[:256])
        self.assertTrue(ok, reason)
        self.assertFalse(self.score(records, checks=names)[0])

    def test_records_must_precede_their_case_line(self):
        text = (FIXTURES / "all-pass.txt").read_text()
        frame = self.records["frame"]
        manifest = dict(MANIFEST, frameChecks=[dict(case="first/one", check="label")])
        for wire in (frame + "\n" + text, text + frame + "\n",
                     text.replace("SUITE fixture CASE first/two", frame + "\nSUITE fixture CASE first/two")):
            with tempfile.TemporaryDirectory() as directory:
                serial = Path(directory) / "serial.txt"
                serial.write_text(wire)
                self.assertFalse(SCORER.verdict(manifest, serial, [serial])[0])


class SuiteVerdictTests(unittest.TestCase):
    def test_setup_failure_from_the_suite_producer(self):
        record = r"SUITE console SETUP FAIL reason=device unavailable\nsetup stopped"
        guest = subprocess.run(
            [sys.executable, "scripts/host_safety.py", "run", "--quiet", "--manifest-path", "libs/libbreenix/suite/Cargo.toml",
             "--example", "setup_failure"],
            cwd=ROOT, capture_output=True, text=True,
        )
        self.assertEqual((guest.returncode, guest.stdout, guest.stderr), (1, record + "\n", ""))
        manifest = json.loads((ROOT / "docs/suites/console.json").read_text())
        with tempfile.TemporaryDirectory() as directory:
            serial = Path(directory) / "serial.txt"
            serial.write_text(guest.stdout)
            self.assertEqual(SCORER.verdict(manifest, serial, [serial]), (False, record))
            sequence = load("suite_sequence", "suite-sequence.py")
            self.assertEqual(sequence.score(["console"], serial, [serial]),
                             (False, [("console", "FAIL", record)]))

        for suites in ("console", "smoke,console"):
            with self.subTest(suites=suites):
                self.assertIsNone(WAIT.completion(guest.stdout.rstrip("\n"), "suite", suites))
                self.assertEqual(WAIT.completion(guest.stdout, "suite", suites), (False, record))
        self.assertIsNone(WAIT.completion(guest.stdout, "suite", "smoke"))

    def test_readback_reports_each_disk_verdict_after_guest_failure(self):
        with tempfile.TemporaryDirectory() as directory:
            disk = Path(directory) / "disk.img"
            with disk.open("wb") as image:
                image.truncate(24 * 4096)
                image.seek(16 * 4096)
                image.write(b"BREENFSS")
            checks = [dict(path=path, byte=65, length=4) for path in ("/wrong", "/written")]
            manifest = Path(directory) / "manifest.json"
            manifest.write_text(json.dumps(dict(MANIFEST, diskChecks=checks)))

            def run(args, **kwargs):
                if Path(args[0]).name == "breenfs-check":
                    self.assertEqual(args[1:], ["--full", str(disk)])
                    return subprocess.CompletedProcess(args, 4)
                self.assertEqual(args[-3:-1], [str(disk), "cat"])
                return subprocess.CompletedProcess(args, 0, stdout=b"AAAA" if args[-1] == "/written" else b"AAAB")

            report_output = io.StringIO()
            with patch.object(sys, "argv", ["suite-verdict", str(manifest),
                    str(FIXTURES / "failed-case.txt"), "--disk", str(disk), "--disk-report"]), \
                    patch.object(SCORER.subprocess, "run", side_effect=run), \
                    contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(report_output):
                self.assertEqual(SCORER.main(), 1)
            report = json.loads(report_output.getvalue().removeprefix("METAL_DISK_VERDICT "))
            self.assertFalse(report["passed"])
            self.assertEqual(report["breenfsCheckExit"], 4)
            self.assertEqual([(check["path"], check["status"]) for check in report["diskChecks"]],
                             [("/wrong", "fail"), ("/written", "pass")])

    def test_breenfs_disk_checks_read_through_extract(self):
        with tempfile.TemporaryDirectory() as directory:
            disk = Path(directory) / "disk.img"
            with disk.open("wb") as image:
                image.truncate(64 * 1024 * 1024)
                image.seek(16 * 4096)
                image.write(b"BREENFSS")
            checks = [dict(path="/result", byte=65, length=4)]
            def run(args, **kwargs):
                if Path(args[0]).name == "breenfs-check":
                    return subprocess.CompletedProcess(args, 0)
                self.assertEqual(args[-3:], [str(disk), "cat", "/result"])
                return subprocess.CompletedProcess(args, 0, stdout=content)
            with patch.object(SCORER.subprocess, "run", side_effect=run):
                content = b"AAAA"
                self.assertTrue(SCORER.disk_verdict(checks, disk)[0])
                content = b"AAAB"
                ok, reason = SCORER.disk_verdict(checks, disk)
                self.assertFalse(ok)
                self.assertIn("/result", reason)

    def test_breenfs_disk_checks_reject_corrupt_superblock(self):
        with tempfile.TemporaryDirectory() as directory:
            disk, checks, target = self.make_breenfs_disk(Path(directory))
            with disk.open("r+b") as image:
                image.seek(16 * 4096 + 8)
                byte = image.read(1)
                image.seek(-1, 1)
                image.write(bytes([byte[0] ^ 1]))
            readback = subprocess.run([str(target / "release/breenfs-extract"), str(disk),
                                       "cat", "/result"], capture_output=True, check=True)
            self.assertEqual(readback.stdout, b"AAAA")
            ok, reason = SCORER.disk_verdict(checks, disk)
            self.assertFalse(ok)
            self.assertIn("breenfs-check --full failed", reason)

    def test_breenfs_disk_checks_report_full_check_passed(self):
        with tempfile.TemporaryDirectory() as directory:
            disk, checks, _ = self.make_breenfs_disk(Path(directory))
            manifest = dict(MANIFEST, diskChecks=checks)
            manifest_path = Path(directory) / "manifest.json"
            manifest_path.write_text(json.dumps(manifest))
            output = io.StringIO()
            with patch.object(sys, "argv", ["suite-verdict", str(manifest_path),
                                             str(FIXTURES / "all-pass.txt"), "--disk", str(disk)]), \
                    contextlib.redirect_stdout(output):
                self.assertEqual(SCORER.main(), 0)
            self.assertIn("breenfs-check --full passed", output.getvalue())

    def make_breenfs_disk(self, directory):
        target = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "tools/breenfs/target")).resolve()
        subprocess.run(["cargo", "build", "--release", "--locked", "--target-dir", target,
                        "--bin", "breenfs-mkfs", "--bin", "breenfs-check", "--bin", "breenfs-extract"],
                       cwd=ROOT / "tools/breenfs", check=True)
        source = directory / "source"
        source.mkdir()
        (source / "result").write_bytes(b"AAAA")
        disk = directory / "disk.img"
        subprocess.run([str(target / "release/breenfs-mkfs"), "--populate", str(source),
                        "--size", str(64 * 1024 * 1024), str(disk)],
                       capture_output=True, check=True)
        return disk, [dict(path="/result", byte=65, length=4)], target

    def test_ext2_disk_checks_keep_debugfs(self):
        with tempfile.TemporaryDirectory() as directory:
            disk = Path(directory) / "disk.img"
            disk.write_bytes(bytes(4096))
            checks = [dict(path="/result", byte=65, length=4)]
            def run(args, **kwargs):
                self.assertIn("debugfs", args[0])
                self.assertEqual(args[-1], str(disk))
                Path(args[2].split()[-1]).write_bytes(b"AAAA")
                return subprocess.CompletedProcess(args, 0)
            with patch.object(SCORER.subprocess, "run", side_effect=run):
                self.assertTrue(SCORER.disk_verdict(checks, disk)[0])

    def test_smb_restart_request_preserves_case_and_memory_requirements(self):
        manifest = json.loads(json.dumps(MANIFEST))
        manifest['id'] = 'network-shares'
        manifest['categories'][0]['id'] = 'smb'
        manifest['categories'][0]['cases'][0]['id'] = 'server-restart'
        original = (FIXTURES / 'all-pass.txt').read_text().replace(
            'SUITE fixture ', 'SUITE network-shares ').replace(
            'first/one', 'smb/server-restart').replace('first/two', 'smb/two')
        request = 'SUITE network-shares SMBRESTART smb/server-restart seq=1\n'
        with tempfile.TemporaryDirectory() as directory:
            serial = Path(directory) / 'serial.txt'
            first, rest = original.split('\n', 1)
            serial.write_text(first + '\n' + request + rest)
            ok, detail = SCORER.verdict(manifest, serial, [serial])
            self.assertTrue(ok, detail)
            for bad in (request.replace('seq=1', 'seq=-1'),
                        request.replace('seq=1', 'seq=' + '1' * 21),
                        request.replace('smb/server-restart', 'smb/two'),
                        request.rstrip() + ' extra=1\n'):
                serial.write_text(first + '\n' + bad + rest)
                self.assertFalse(SCORER.verdict(manifest, serial, [serial])[0])
            for broken in (original + request, (first + '\n' + request + rest).replace(
                    'CASE smb/server-restart PASS ms=1\n', ''),
                    first + '\n' + request + rest.replace('reclaimed=PASS', 'reclaimed=FAIL')):
                serial.write_text(broken)
                self.assertFalse(SCORER.verdict(manifest, serial, [serial])[0])

    def test_screen_proof_start_only_for_pictured_suites(self):
        original = (FIXTURES / 'all-pass.txt').read_text()
        with tempfile.TemporaryDirectory() as directory:
            serial = Path(directory) / 'serial.txt'
            for suite in ('gpu', 'breengel', 'fixture'):
                manifest = dict(MANIFEST, id=suite)
                text = original.replace('SUITE fixture ', f'SUITE {suite} ')
                text = text.replace(f'SUITE {suite} START cases=3',
                                    f'SUITE {suite} START cases=3 screen_proof=on')
                serial.write_text(text)
                ok, detail = SCORER.verdict(manifest, serial, [serial])
                self.assertEqual(ok, suite in ('gpu', 'breengel'), detail)

    def test_elapsed_follows_done_without_replacing_case_or_memory_evidence(self):
        original=(FIXTURES/'all-pass.txt').read_text()
        with tempfile.TemporaryDirectory() as tmp:
            path=Path(tmp)/'serial.txt'
            path.write_text(original+'SUITE fixture ELAPSED ms=42\n')
            self.assertTrue(SCORER.verdict(MANIFEST,path,[path])[0])
            for text in ['SUITE fixture ELAPSED ms=42\n'+original,
                         original+'SUITE fixture ELAPSED ms=42\n'*2,
                         original.replace('CASE first/two PASS ms=1','CASE first/two FAIL ms=1 msg=bad')+'SUITE fixture ELAPSED ms=42\n']:
                path.write_text(text)
                self.assertFalse(SCORER.verdict(MANIFEST,path,[path])[0])

    def test_planned_categories_block_full_suite_acceptance(self):
        serial = FIXTURES / "all-pass.txt"
        for categories in (
            MANIFEST["categories"] + [dict(id="later", cases=[])],
            [dict(id="later", cases=[])],
        ):
            with self.subTest(categories=categories):
                manifest = dict(MANIFEST, categories=categories)
                ok, reason = SCORER.verdict(manifest, serial, [serial])
                self.assertFalse(ok)
                self.assertIn("planned categories have no cases: later", reason)
        with tempfile.TemporaryDirectory() as directory:
            selected = Path(directory) / "selected.txt"
            selected.write_text("SUITE fixture START cases=1 only=first/one\n"
                                "SUITE fixture CASE first/one PASS ms=1\n"
                                "SUITE fixture DONE passed=1 failed=0 skipped=0 total=1 only=first/one\n")
            mixed = dict(MANIFEST, categories=MANIFEST["categories"] + [dict(id="later", cases=[])])
            self.assertTrue(SCORER.verdict(mixed, selected, [selected], only="first/one")[0])
            self.assertFalse(SCORER.verdict(mixed, selected, [selected], only="later")[0])

    def test_milestone_requires_its_categories_without_waiting_for_later_categories(self):
        mixed = dict(MANIFEST, categories=MANIFEST["categories"] + [dict(id="later", cases=[])])
        serial = FIXTURES / "all-pass.txt"
        self.assertTrue(SCORER.verdict(mixed, serial, [serial], categories=["first", "second"])[0])
        for categories, reason in ((["first", "later"], "planned categories"),
                                   (["first", "missing"], "missing measured categories"),
                                   ([], "needs categories")):
            with self.subTest(categories=categories):
                ok, detail = SCORER.verdict(mixed, serial, [serial], categories=categories)
                self.assertFalse(ok)
                self.assertIn(reason, detail)
        self.assertFalse(SCORER.verdict(mixed, serial, [serial])[0])
        for fixture in ("missing-case", "memory-leaked"):
            serial = FIXTURES / (fixture + ".txt")
            self.assertFalse(SCORER.verdict(mixed, serial, [serial], categories=["first"])[0])
        serial = FIXTURES / "failed-case.txt"
        self.assertTrue(SCORER.verdict(mixed, serial, [serial], categories=["second"])[0])
        self.assertFalse(SCORER.verdict(mixed, serial, [serial], categories=["first"])[0])
        self.assertFalse(SCORER.verdict(mixed, serial, [serial], only="first/one", categories=["first"])[0])

    def test_host_run_category_is_left_to_its_persistent_boot(self):
        hosted = dict(id="host", hostRunner=True, cases=[dict(id="persistent", title="Runs from the boot host")])
        mixed = dict(MANIFEST, categories=MANIFEST["categories"] + [hosted])
        serial = FIXTURES / "all-pass.txt"
        ok, reason = SCORER.verdict(mixed, serial, [serial])
        self.assertTrue(ok)
        self.assertIn("host-run categories host are scored on their persistent boot", reason)
        self.assertTrue(SCORER.verdict(mixed, serial, [serial], categories=["first", "second"])[0])
        ok, reason = SCORER.verdict(mixed, serial, [serial], categories=["host"])
        self.assertFalse(ok)
        self.assertIn("scored on their persistent boot", reason)
        self.assertFalse(SCORER.verdict(mixed, serial, [serial], only="host/persistent")[0])

    def test_milestone_resolution_requires_the_named_suite_measure(self):
        path = json.loads((ROOT / "docs/efforts/path.json").read_text())
        self.assertEqual(SCORER.milestone_categories(path, "users/kernel-checks", "users"),
                         ["credentials", "files", "sticky", "setid-exec", "signals", "proc-dev", "umask"])
        for milestone, suite in (("users/missing", "users"), ("users/kernel-checks", "server"),
                                  ("kernel-bring-up/arch-bringup", "users")):
            with self.subTest(milestone=milestone, suite=suite), self.assertRaises(ValueError):
                SCORER.milestone_categories(path, milestone, suite)

    def test_memory_only_log_fails_without_start(self):
        with tempfile.TemporaryDirectory() as directory:
            serial = Path(directory) / "serial.txt"
            memory = [line for line in (FIXTURES / "all-pass.txt").read_text().splitlines()
                      if " MEMORY " in line]
            self.assertTrue(memory)
            serial.write_text("\n".join(memory) + "\n")
            ok, reason = SCORER.verdict(MANIFEST, serial, [serial])
            self.assertFalse(ok)
            self.assertIn("START", reason)

    def test_category_selection_requires_its_complete_case_list(self):
        with tempfile.TemporaryDirectory() as directory:
            serial = Path(directory) / "serial.txt"
            complete = ("SUITE fixture START cases=2 only=first\n"
                        "SUITE fixture CASE first/one PASS ms=1\n"
                        "SUITE fixture CASE first/two PASS ms=1\n"
                        "SUITE fixture DONE passed=2 failed=0 skipped=0 total=2 only=first\n")
            serial.write_text(complete)
            self.assertTrue(SCORER.verdict(MANIFEST, serial, [serial], only="first")[0])
            self.assertFalse(SCORER.verdict(MANIFEST, serial, [serial])[0])
            for broken in (complete.replace("SUITE fixture CASE first/two PASS ms=1\n", ""),
                           complete.replace("first/two PASS", "second/three PASS")):
                serial.write_text(broken)
                self.assertFalse(SCORER.verdict(MANIFEST, serial, [serial], only="first")[0])

    def test_fixture_verdicts_and_cli_status(self):
        for name, (expected, reason) in EXPECTATIONS.items():
            with self.subTest(fixture=name):
                serial = FIXTURES / (name + ".txt")
                ok, detail = SCORER.verdict(MANIFEST, serial, [serial])
                self.assertEqual(ok, expected, detail)
                self.assertIn(reason, detail)
                result = subprocess.run(
                    [sys.executable, str(ROOT / "scripts/suite-verdict.py"),
                     str(FIXTURES / "manifest.json"), str(serial)],
                    capture_output=True, text=True, check=False,
                )
                self.assertEqual(result.returncode, 0 if expected else 1, result.stdout + result.stderr)
                self.assertIn(("PASS: " if expected else "FAIL: ") + detail, result.stdout)

    def test_memory_record_is_required_and_must_agree_with_itself(self):
        original = (FIXTURES / "all-pass.txt").read_text()
        with tempfile.TemporaryDirectory() as directory:
            serial = Path(directory) / "serial.txt"
            for broken, reason in (
                ("".join(line for line in original.splitlines(keepends=True) if " MEMORY " not in line),
                 "found 0, 0 and 0"),
                (original.replace("free_after=990 allowance=48", "free_after=900 allowance=48"),
                 "does not repeat the free counts"),
                (original.replace("reclaimed=PASS", "reclaimed=FAIL"),
                 "contradicts its own figures"),
            ):
                with self.subTest(reason=reason):
                    serial.write_text(broken)
                    ok, detail = SCORER.verdict(MANIFEST, serial, [serial])
                    self.assertFalse(ok)
                    self.assertIn(reason, detail)

    def test_screen_live_record(self):
        with tempfile.TemporaryDirectory() as temporary:
            serial = Path(temporary) / "serial"
            original = (FIXTURES / "all-pass.txt").read_text()
            digest = "a" * 64
            records = (
                f"SUITE fixture SCREEN first/one end sha256={digest} mode=2560x1600 binding=2560x1600\n",
                f"SUITE fixture SCREEN first/one named-point sha256={digest} mode=1280x800 binding=2560x1600 crc=1234abcd crc2=5678abcd raster=1280x1024 out=sor0\n",
                "SUITE fixture SCREEN first/one intent error=readback-failed\n",
            )
            lines = original.splitlines(keepends=True)
            def score(record):
                serial.write_text(lines[0] + record + ''.join(lines[1:]))
                return SCORER.verdict(MANIFEST, serial, [serial])

            ok, detail = score(''.join(records))
            self.assertTrue(ok, detail)
            for record in (records[0].replace(digest, digest[:-1]),
                           records[1].replace('crc2=5678abcd ', ''),
                           records[2].replace('readback-failed', 'Bad_reason')):
                with self.subTest(record=record):
                    self.assertFalse(score(record)[0])
            ok, detail = score(records[0].replace('first/one', 'first/missing'))
            self.assertFalse(ok)
            self.assertIn('names no manifest case', detail)
            serial.write_text(original + records[0])
            self.assertIn('outside START..DONE', SCORER.verdict(MANIFEST, serial, [serial])[1])

    def test_screen_endpoint_detail_and_declared_end_shapes(self):
        original = (FIXTURES / 'all-pass.txt').read_text()
        records = [
            'SUITE fixture SCREEN first/one end error=readback-failed errno=5 eio_reason=5 failed_submission=0',
            'SUITE fixture SCREEN first/one end unobservable reason=target-invalidated errno=5 eio_reason=4 failed_submission=1234',
            'SUITE fixture SCREEN first/one end unobservable reason=device-reset errno=5 eio_reason=8 failed_submission=0',
        ]
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'serial.txt'
            first, rest = original.split('\n', 1)
            for record in records:
                path.write_text(first + '\n' + record + '\n' + rest)
                self.assertTrue(SCORER.verdict(MANIFEST, path, [path])[0])
                path.write_text((first + '\n' + record + '\n' + rest).replace(
                    'SUITE fixture CASE first/one PASS ms=1\n', ''))
                self.assertFalse(SCORER.verdict(MANIFEST, path, [path])[0])
            for record in [records[1].replace('target-invalidated', 'device-error'),
                           records[0].replace('errno=5', 'errno=unknown')]:
                path.write_text(first + '\n' + record + '\n' + rest)
                self.assertFalse(SCORER.verdict(MANIFEST, path, [path])[0])

    def test_hostkey_live_record(self):
        with tempfile.TemporaryDirectory() as temporary:
            serial = Path(temporary) / "serial"
            original = (FIXTURES / "all-pass.txt").read_text()
            request = "SUITE fixture HOSTKEY first/one seq=0 keys=alt-f2,alt-left\n"
            lines = original.splitlines(keepends=True)
            serial.write_text(lines[0] + request + ''.join(lines[1:]))
            ok, detail = SCORER.verdict(MANIFEST, serial, [serial])
            self.assertTrue(ok, detail)
            serial.write_text(original + request)
            ok, detail = SCORER.verdict(MANIFEST, serial, [serial])
            self.assertFalse(ok)
            self.assertIn("outside START..DONE", detail)

    def test_ticketed_host_requests_are_transport_records(self):
        original = (FIXTURES / "all-pass.txt").read_text()
        requests = [
            "SUITE fixture HOSTKEY first/one seq=0 keys=shift-h,e ticket=18446744073709551615\n",
            "SUITE fixture HOSTPOINTER first/one seq=1 x=2520 y=1500 width=2560 height=1600 buttons=0 wheel=0 ticket=55\n",
        ]
        with tempfile.TemporaryDirectory() as temporary:
            serial = Path(temporary) / "serial"
            first, rest = original.split('\n', 1)
            for request in requests:
                with self.subTest(request=request):
                    serial.write_text(first + '\n' + request + rest)
                    ok, detail = SCORER.verdict(MANIFEST, serial, [serial])
                    self.assertTrue(ok, detail)
                    for bad in [request.replace('ticket=', 'ticket=-'), request.rstrip() + ' junk\n']:
                        serial.write_text(first + '\n' + bad + rest)
                        self.assertFalse(SCORER.verdict(MANIFEST, serial, [serial])[0])
                    serial.write_text(original + request)
                    self.assertIn('outside START..DONE', SCORER.verdict(MANIFEST, serial, [serial])[1])
                    serial.write_text((first + '\n' + request + rest).replace(
                        'SUITE fixture CASE first/one PASS ms=1\n', ''))
                    self.assertFalse(SCORER.verdict(MANIFEST, serial, [serial])[0])

    def test_one_case_requires_explicit_selection_and_exact_records(self):
        with tempfile.TemporaryDirectory() as temporary:
            serial = Path(temporary) / "serial"
            partial = ("SUITE fixture START cases=1 only=first/two\n"
                       "SUITE fixture CASE first/two PASS ms=1\n"
                       "SUITE fixture DONE passed=1 failed=0 skipped=0 total=1 only=first/two\n")
            serial.write_text(partial)
            ok, reason = SCORER.verdict(MANIFEST, serial, [serial])
            self.assertFalse(ok)
            self.assertIn("not full-suite evidence", reason)
            self.assertFalse(WAIT.completion(partial, "suite", "fixture")[0])
            (Path(temporary) / "docs/suites").mkdir(parents=True)
            (Path(temporary) / "docs/suites/fixture.json").write_text(json.dumps(MANIFEST))
            with contextlib.redirect_stdout(io.StringIO()):
                result = SEQUENCE.record(Path(temporary), Path(temporary), "fixture", partial.encode(), b"", None, 0, 1)
            self.assertEqual(result["verdict"], "FAIL")
            self.assertIn("not full-suite evidence", result["reason"])
            self.assertTrue(WAIT.completion(partial, "suite", "fixture", "first/two")[0])
            self.assertTrue(SCORER.verdict(MANIFEST, serial, [serial], only="first/two")[0])
            self.assertFalse(SCORER.verdict(MANIFEST, serial, [serial], only="first/one")[0])
            # Even a manifest consisting of exactly one case cannot accept a watched run.
            one = dict(MANIFEST, categories=[dict(id="first", cases=[dict(id="two")])])
            self.assertFalse(SCORER.verdict(one, serial, [serial])[0])
            for extra in ("SUITE fixture CASE first/one PASS ms=1\n",
                          "SUITE fixture CASE first/two PASS ms=1\n"):
                serial.write_text(partial.replace("SUITE fixture DONE", extra + "SUITE fixture DONE"))
                self.assertFalse(SCORER.verdict(MANIFEST, serial, [serial], only="first/two")[0])
            serial.write_text(partial.replace("PASS ms=1", "SKIP msg=unavailable").replace("passed=1", "passed=0").replace("skipped=0", "skipped=1"))
            self.assertFalse(SCORER.verdict(MANIFEST, serial, [serial], only="first/two")[0])
            serial.write_text(partial + (FIXTURES / "all-pass.txt").read_text())
            self.assertFalse(SCORER.verdict(MANIFEST, serial, [serial])[0])
            unknown = "SUITE fixture DONE passed=0 failed=1 skipped=0 total=1 only=first/missing\n"
            self.assertEqual(WAIT.completion(unknown, "suite", "fixture", "first/missing"), (False, unknown.strip()))
            self.assertIn("unknown case first/missing", SCORER.verdict(MANIFEST, serial, [serial], only="first/missing")[1])

    def test_only_word_outside_start_and_done_is_not_a_one_case_run(self):
        with tempfile.TemporaryDirectory() as temporary:
            serial = Path(temporary) / "serial"
            text = (FIXTURES / "failed-case.txt").read_text().replace("msg=case failed", "msg=case failed only=first/two")
            serial.write_text(text)
            ok, reason = SCORER.verdict(MANIFEST, serial, [serial])
            self.assertFalse(ok)
            self.assertNotIn("not full-suite evidence", reason)
            self.assertIn("only=first/two", reason)

    def test_suite_hold_is_read_only_for_one_case_waits(self):
        with tempfile.TemporaryDirectory() as temporary:
            serial = Path(temporary) / "serial.txt"
            serial.write_text(f"[clock] UTC epoch={GUEST_UTC_EPOCH} source=PL031\nPROBE DONE passed=16 failed=0\n")
            output = io.StringIO()
            with patch.dict("os.environ", {"BREENIX_SUITE_HOLD": "soon"}), \
                 patch.object(time, "time", return_value=HOST_RECEIPT_EPOCH), \
                 patch.object(sys, "argv", ["wait", str(serial), "probe", "--started", str(HOST_LAUNCH_EPOCH)]), \
                 contextlib.redirect_stdout(output):
                self.assertEqual(WAIT.main(), 0, output.getvalue())
            with patch.dict("os.environ", {"BREENIX_SUITE_HOLD": "soon"}), \
                 patch.object(sys, "argv", ["wait", str(serial), "suite", "--suite", "fixture", "--case", "first/two"]), \
                 contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                WAIT.main()

    def test_native_vm_waiter_propagates_verdict(self):
        for name, (expected, reason) in EXPECTATIONS.items():
            with self.subTest(fixture=name), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                manifests = root / "docs/suites"
                manifests.mkdir(parents=True)
                (manifests / "fixture.json").write_text(json.dumps(MANIFEST))
                (root / "scripts").symlink_to(ROOT / "scripts", target_is_directory=True)
                serial = root / "serial.txt"
                serial.write_text(f"[clock] UTC epoch={GUEST_UTC_EPOCH} source=PL031\n" +
                                  (FIXTURES / (name + ".txt")).read_text())
                output = io.StringIO()
                with patch.object(WAIT, "ROOT", root), \
                     patch.object(time, "time", return_value=HOST_RECEIPT_EPOCH), \
                     patch.object(sys, "argv", ["wait", str(serial), "suite", "--suite", "fixture",
                                                "--started", str(HOST_LAUNCH_EPOCH)]), \
                     contextlib.redirect_stdout(output):
                    status = WAIT.main()
                self.assertEqual(status, 0 if expected else 1, output.getvalue())
                # Failed CASEs are rejected at the completion check before scoring.
                if name != "failed-case":
                    self.assertIn(reason, output.getvalue())

    def test_x86_boundary_persists_verdict(self):
        for name, (expected, reason) in EXPECTATIONS.items():
            with self.subTest(fixture=name), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                manifests = root / "docs/suites"
                manifests.mkdir(parents=True)
                (manifests / "fixture.json").write_text(json.dumps(MANIFEST))
                with contextlib.redirect_stdout(io.StringIO()):
                    result = SEQUENCE.record(root, root, "fixture",
                                             (FIXTURES / (name + ".txt")).read_bytes(),
                                             b"", None, 0, 1)
                saved = json.loads((root / "suite-fixture/result.json").read_text())
                self.assertEqual(saved, result)
                self.assertEqual(saved["verdict"], "PASS" if expected else "FAIL")
                self.assertIn(reason, saved["reason"])


if __name__ == "__main__":
    unittest.main()
