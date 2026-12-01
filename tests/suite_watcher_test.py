#!/usr/bin/env python3
"""Exercise watcher lifecycle and scoring with synthetic serial, without a VM.

Run directly or with unittest discovery; guest behavior is checked by real boots.
"""

import json
import re
import runpy
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import Mock, patch

ROOT = Path(__file__).resolve().parents[1]
MANIFEST = json.loads((ROOT / "docs/suites/directories.json").read_text())
CASES = [f"{category['id']}/{case['id']}" for category in MANIFEST["categories"]
         for case in category["cases"]]
OWNERS = "user_stacks=17 user_pages=300 page_tables=13 page_cache=0 kernel_stacks=40 buffers=8 other=2 receipts=0 settle_ms=100"
MEMORY_BEFORE = f"SUITE directories MEMORY before free=1000 heap_free_kb=500 {OWNERS}\n"
MEMORY_AFTER = (f"SUITE directories MEMORY after free=990 heap_free_kb=496 {OWNERS}\n"
                "SUITE directories MEMORY reclaimed=PASS free_before=1000 free_after=990 allowance=48\n")
RECORDING = (f"SUITE directories START cases={len(CASES)}\n" + MEMORY_BEFORE +
             "".join(f"SUITE directories CASE {case} PASS ms=0\n" for case in CASES) +
             f"SUITE directories DONE passed={len(CASES)} failed=0 skipped=0 total={len(CASES)}\n" +
             MEMORY_AFTER).encode()

CANONICAL_COUNT = len(re.findall(r'^    "([^"]+)",',
    (ROOT / "kernel/src/boot/test_list.rs").read_text(), re.MULTILINE))
LOADER = f"[test] Loaded {CANONICAL_COUNT}/{CANONICAL_COUNT} test binaries (0 failed, 0 not found)\n".encode()

# The stand-in writes serial in pieces and can append a separate late record.
# Its TERM handler writes a sentinel so each test checks that it was reaped.

REPLAY = """
from pathlib import Path
import signal, sys, time
source, serial, stopped = map(Path, sys.argv[1:4])
delay = float(sys.argv[4])
late = Path(sys.argv[5]).read_bytes()
def finish(signum, frame):
    stopped.write_text('stopped')
    raise SystemExit(0)
signal.signal(signal.SIGTERM, finish)
data = ('[clock] UTC epoch=%d source=PL031\\n' % (int(time.time()) + (int(sys.argv[6]) if len(sys.argv) > 6 else 0))).encode() + source.read_bytes()
with serial.open('wb') as output:
    cut = len(data) - 3 if delay else len(data)
    output.write(data[:cut]); output.flush()
    time.sleep(delay)
    output.write(data[cut:]); output.flush()
    if late:
        time.sleep(0.6)
        output.write(late); output.flush()
while True:
    time.sleep(1)
"""


class SuiteWatcherTest(unittest.TestCase):
    def test_setup_failure_stops_without_waiting_for_the_final_panel(self):
        record = "SUITE console SETUP FAIL reason=device unavailable"
        watch = runpy.run_path(str(ROOT / "scripts/watch-qemu.py"))["watch"]
        with tempfile.TemporaryDirectory() as directory:
            serial = Path(directory) / "serial"
            serial.write_text(record + "\n")
            fake_time = Mock(monotonic=iter((0, 0, 2)).__next__)
            output = Mock()
            with patch.dict(watch.__globals__, {"time": fake_time, "print": output}):
                self.assertEqual(watch(Mock(poll=lambda: None), serial, "suite", "smoke,console",
                                       0, 1, 0, Mock()), "setup-failed")
            output.assert_called_once_with(f"FAIL: {record}", flush=True)
            fake_time.sleep.assert_not_called()

    def test_runner_record_write_failure_stops_as_a_runner_failure(self):
        # #3420 review: the runner's SUITE_RECORD_WRITE_FAILED line ends the run, so the parser returns a
        # failing verdict naming it and the watcher stops on it, before or after START and in a sequence.
        marker = "SUITE_RECORD_WRITE_FAILED fd=1 errno=9: the suite runner stops"
        completion = runpy.run_path(str(ROOT / "scripts/wait-boot-done.py"))["completion"]
        watch = runpy.run_path(str(ROOT / "scripts/watch-qemu.py"))["watch"]
        serials = {
            "before START": ("console", f"{marker}\n"),
            "after START": ("console", f"SUITE console START cases=88\n{marker}\n"),
            "in a sequence": ("smoke,console", "SUITE_SEQUENCE BEGIN suites=smoke,console baseline=1 memfree=1 "
                              f"heapfree=1\nSUITE_SEQUENCE READY smoke\nSUITE smoke START cases=3\n{marker}\n"),
        }
        for where, (suite, text) in serials.items():
            with self.subTest(where=where):
                self.assertEqual(completion(text, "suite", suite), (False, f"suite runner failed: {marker}"))
                with tempfile.TemporaryDirectory() as directory:
                    serial = Path(directory) / "serial"
                    serial.write_text(text)
                    fake_time = Mock(monotonic=iter((0, 0, 2)).__next__)
                    output = Mock()
                    with patch.dict(watch.__globals__, {"time": fake_time, "print": output}):
                        self.assertEqual(watch(Mock(poll=lambda: None), serial, "suite", suite,
                                               0, 1, 0, Mock()), "runner-failed")
                    output.assert_called_once_with(f"FAIL: suite runner failed: {marker}", flush=True)
                    fake_time.sleep.assert_not_called()

    def test_arm_busybox_sequence_gate_covers_case_allowances(self):
        runner = (ROOT / "libs/libbreenix/src/suite.rs").read_text()
        default = int(re.search(r"DEFAULT_CASE_LIMIT_MS: u64 = ([\d_]+);", runner)[1].replace("_", ""))
        tables = []
        for name in ("NAMED_CASE_ALLOWANCES", "ARM_BUSYBOX_CASE_ALLOWANCES"):
            table = runner.split("pub const " + name, 1)[1].split("];", 1)[0]
            tables.append({(suite, case): int(ms.replace("_", "")) for suite, case, ms in
                           re.findall(r'\("([^"]+)", "([^"]+)", ([\d_]+)\)', table)})
        suites = ["toolchain", "libc", "utilities"]
        helper_path = ROOT / "scripts/suite-deadlines.py"
        launcher = (ROOT / "scripts/boot-interactive.sh").read_text()
        old_deadline = int(re.search(r"^GATE_TIMEOUT=(\d+)$", launcher, re.MULTILINE)[1])
        sequence_deadlines = runpy.run_path(str(helper_path))["suite_deadlines"]
        deadlines = sequence_deadlines(suites, "aarch64")
        for arch, by_suite, expected in (
            ("aarch64", deadlines, [1794, 3250, 2425]),
            ("x86_64", sequence_deadlines(suites, "x86_64"), [1769, 3250, 2425]),
        ):
            with self.subTest(arch=arch):
                allowances = tables[0] | tables[1] if arch == "aarch64" else tables[0]
                for suite in suites:
                    manifest = json.loads((ROOT / f"docs/suites/{suite}.json").read_text())
                    cases = [f'{category["id"]}/{case["id"]}' for category in manifest["categories"]
                             for case in category["cases"] if "targets" not in case or arch in case["targets"]]
                    total = sum(allowances.get((suite, case), default) for case in cases)
                    if arch == "aarch64" and suite == "toolchain":
                        self.assertEqual(total, 1_435_000)
                    self.assertGreaterEqual(by_suite[suite], (total * 5 + 3999) // 4000, suite)
                self.assertEqual([by_suite[suite] for suite in suites], expected)
        self.assertEqual(old_deadline, 1800)  # Previous per-suite gate.
        watcher = runpy.run_path(str(ROOT / "scripts/watch-qemu.py"))
        for index, suite in enumerate(suites):
            self.assertEqual(watcher["deadline_for_suite"](1800, deadlines, suites, index), deadlines[suite])
        self.assertEqual(watcher["deadline_for_suite"](123, {}, suites, 1), 123)
        with tempfile.TemporaryDirectory() as tmp:
            serial = Path(tmp) / "serial"
            serial.write_text("SUITE toolchain START cases=70\n")
            ticks = iter((0, 0, 2000, 4001, 5250))
            fake_time = Mock(monotonic=lambda: next(ticks))
            def advance(_):
                if serial.read_text().count(" START ") == 1:
                    with serial.open("a") as output:
                        output.write("SUITE libc START cases=260\n")
            fake_time.sleep.side_effect = advance
            watch = watcher["watch"]
            with patch.dict(watch.__globals__, {"time": fake_time, "BootProgress": Mock(return_value=Mock(stalled=lambda: False))}):
                self.assertEqual(watch(Mock(poll=lambda: None), serial, "suite", ",".join(suites),
                                       0, 1800, 0, Mock(), suite_deadlines=deadlines), "deadline")
            self.assertEqual(fake_time.sleep.call_count, 3)
        launcher = (ROOT / "scripts/boot-interactive.sh").read_text()
        self.assertIn('GATE_TIMEOUT_EXPLICIT=1', launcher)
        self.assertIn('scripts/suite-deadlines.py', launcher)
        self.assertIn('--suite-deadlines', launcher)
        selection = launcher.split('WATCH_READY_ARGS=()', 1)[1].split(
            '[ "$UNTIL_DESKTOP_READY"', 1)[0]
        for milestone, explicit, expected in (("toolchain/busybox-on-box", "0", True),
                                              ("toolchain/busybox-on-box", "1", False),
                                              ("toolchain/c17-libc-suite", "0", False)):
            result = subprocess.run(
                ["bash", "-c", 'ROOT="$1"; MILESTONE="$2"; GATE_TIMEOUT_EXPLICIT="$3"; '
                 'SUITE="toolchain,libc,utilities"; WATCH_READY_ARGS=(); ' + selection +
                 'printf "%s\\n" "${WATCH_READY_ARGS[@]}"', "test", str(ROOT), milestone, explicit],
                check=True, capture_output=True, text=True)
            lines = result.stdout.splitlines()
            if expected:
                self.assertEqual(lines[0], "--suite-deadlines")
                self.assertEqual(json.loads(lines[1]), deadlines)
            else:
                self.assertNotIn("--suite-deadlines", lines)

    def test_arm_kernel_assembly_uses_suite_deadlines(self):
        launcher = (ROOT / "scripts/boot-interactive.sh").read_text()
        selection = launcher.split("WATCH_READY_ARGS=()", 1)[1].split('[ "$UNTIL_DESKTOP_READY"', 1)[0]
        for explicit in ("0", "1"):
            result = subprocess.run(["bash", "-c", 'ROOT="$1"; MILESTONE=toolchain/kernel-assembly; '
                                     'GATE_TIMEOUT_EXPLICIT="$2"; SUITE="toolchain,processes"; '
                                     'WATCH_READY_ARGS=(); ' + selection +
                                     'printf "%s\n" "${WATCH_READY_ARGS[@]}"',
                                     "test", str(ROOT), explicit], capture_output=True, text=True, check=True)
            lines = result.stdout.splitlines()
            if explicit == "0":
                self.assertEqual(lines[0], "--suite-deadlines")
                deadlines = runpy.run_path(str(ROOT / "scripts/suite-deadlines.py"))["suite_deadlines"]
                self.assertEqual(json.loads(lines[1]), deadlines(["toolchain", "processes"], "aarch64"))
            else:
                self.assertNotIn("--suite-deadlines", lines)

    def test_arm_kernel_assembly_uses_busybox_scratch(self):
        script = ROOT / "scripts/lib/root-fs.sh"
        result = subprocess.run(["bash", "-c", 'source "$1"; MODE=suite; SUITE=toolchain; '
                                 'MILESTONE=toolchain/kernel-assembly; WRITABLE=/tmp/run/root.img; '
                                 'root_fs_scratch; printf "%s\n" "${BREENFS_SCRATCH_ARGS[@]}"',
                                 "test", str(script)], capture_output=True, text=True, check=True)
        self.assertIn("file=/tmp/run/toolchain-scratch.img", result.stdout)

    def test_stalled_suite_does_not_shift_the_next_suite_deadline(self):
        with tempfile.TemporaryDirectory() as tmp:
            serial = Path(tmp) / "serial"
            serial.write_text("SUITE toolchain START cases=70\n")
            ticks = iter((0, 0, 100, 3000, 3400))
            fake_time = Mock(monotonic=lambda: next(ticks))

            def advance(_):
                if fake_time.sleep.call_count == 1:
                    with serial.open("a") as output:
                        output.write("SUITE_SEQUENCE STALLED toolchain cases=1/70\n"
                                     "SUITE libc START cases=260\n")

            fake_time.sleep.side_effect = advance
            watch = runpy.run_path(str(ROOT / "scripts/watch-qemu.py"))["watch"]
            progress = Mock(return_value=Mock(stalled=lambda: False))
            with patch.dict(watch.__globals__, {"time": fake_time, "BootProgress": progress}):
                self.assertEqual(watch(Mock(poll=lambda: None), serial, "suite", "toolchain,libc,utilities",
                                       0, 1800, 0, Mock(), suite_deadlines={"toolchain": 2119, "libc": 3250,
                                                                          "utilities": 2425}), "deadline")
            self.assertEqual(fake_time.sleep.call_count, 3)

    def test_poweroff_scores_completed_recording_and_partial_exit_cancels(self):
        # Replay the standalone DONE -> MEMORY -> READY shutdown shape from
        # the gui-apps baseline, with directories records usable by the scorer.
        complete = RECORDING + b'SUITE_SEQUENCE READY directories\n'
        failed = complete.replace(b' PASS ms=0\n', b' FAIL ms=0\n', 1).replace(
            f'DONE passed={len(CASES)} failed=0'.encode(),
            f'DONE passed={len(CASES) - 1} failed=1'.encode())
        for data, status in ((complete, 0), (failed, 1), (b'boot still running\n', 130)):
            with self.subTest(status=status), tempfile.TemporaryDirectory() as tmp:
                source, serial = Path(tmp) / 'recording', Path(tmp) / 'serial'
                source.write_bytes(data)
                fake = ("from pathlib import Path\nimport sys, time\n"
                        "Path(sys.argv[2]).write_bytes(('[clock] UTC epoch=%d source=PL031\\n' "
                        "% int(time.time())).encode() + Path(sys.argv[1]).read_bytes())\n")
                result = subprocess.run(
                    [sys.executable, str(ROOT / 'scripts/watch-qemu.py'), '--serial', str(serial),
                     '--mode', 'suite', '--suite', 'directories', '--', sys.executable,
                     '-c', fake, str(source), str(serial)], capture_output=True, text=True, timeout=10)
                self.assertEqual(result.returncode, status, result.stdout + result.stderr)
                if status != 130:
                    self.assertIn('UTC clock PASS', result.stdout)
                    self.assertNotIn('operator cancellation', result.stdout)
                else:
                    self.assertIn('operator cancellation', result.stdout)

    def test_poweroff_scores_error_before_done(self):
        serial_text = (RECORDING.replace(b'SUITE directories DONE ',
            b'SUITE directories ERROR initial clock synchronization incomplete\nSUITE directories DONE ')
            + b'SUITE_SEQUENCE READY directories\n')
        # A startup ERROR may instead end in READY without starting the runner.
        for text in (serial_text, b'SUITE directories ERROR runner launch failed\n'
                                  b'SUITE_SEQUENCE READY directories\n'):
            with self.subTest(text=text[:80]), tempfile.TemporaryDirectory() as tmp:
                serial = Path(tmp) / 'serial'
                serial.write_bytes(text)
                module = runpy.run_path(str(ROOT / 'scripts/watch-qemu.py'))
                self.assertEqual(module['watch'](Mock(poll=lambda: 0, returncode=0), serial,
                                 'suite', 'directories', 0, 1, 0, Mock()), 'done')
                self.assertFalse(module['VERDICT']['verdict'](MANIFEST, serial, [serial])[0])

    def test_case_progress_cannot_extend_suite_done_deadlines(self):
        for monitor in ('watch-qemu.py', 'wait-boot-done.py'):
            with self.subTest(monitor=monitor), tempfile.TemporaryDirectory() as tmp:
                serial = Path(tmp) / 'serial'
                serial.write_text('SUITE directories START cases=117\n')
                elapsed = [0.0]
                def tick(seconds):
                    elapsed[0] += seconds
                    with serial.open('a') as stream:
                        stream.write('SUITE directories CASE progress PASS ms=1\n')
                module = runpy.run_path(str(ROOT / 'scripts' / monitor))
                entry = module['watch'] if monitor == 'watch-qemu.py' else module['main']
                with patch.object(time, 'monotonic', side_effect=lambda: elapsed[0]), \
                     patch.object(time, 'sleep', side_effect=tick):
                    if monitor == 'watch-qemu.py':
                        self.assertEqual(entry(Mock(poll=lambda: None), serial, 'suite',
                                               'directories,smoke', 0, 1, 0, Mock()), 'deadline')
                    else:
                        with patch.object(sys, 'argv', [monitor, str(serial), 'suite',
                                                       '--suite', 'directories,smoke', '--timeout', '1']):
                            self.assertEqual(entry(), 124)
                self.assertLess(elapsed[0], 2)

    def test_partial_sequence_timeout_has_the_retryable_timeout_status(self):
        result, _ = self.replay(b'SUITE directories DONE passed=1 failed=0 skipped=0 total=1\n'
                                b'SUITE smoke START cases=5\n', suite='directories,smoke',
                                split=False, idle=0.4)
        self.assertEqual(result.returncode, 124, result.stdout + result.stderr)

    def test_quitting_or_signalling_qemu_cancels_a_partial_sequence(self):
        for action, status in (("raise SystemExit(0)", 130),
                               ("os.kill(os.getpid(), signal.SIGTERM)", 143)):
            with self.subTest(action=action), tempfile.TemporaryDirectory() as tmp:
                serial = Path(tmp) / 'serial'
                replay = ("import os, signal, sys\nfrom pathlib import Path\n"
                          "Path(sys.argv[1]).write_text('SUITE directories DONE passed=1 failed=0 skipped=0 total=1\\n')\n"
                          + action)
                result = subprocess.run([sys.executable, str(ROOT / 'scripts/watch-qemu.py'),
                                         '--serial', str(serial), '--mode', 'suite',
                                         '--suite', 'directories,smoke', '--', sys.executable,
                                         '-c', replay, str(serial)],
                                        capture_output=True, text=True, timeout=10)
                self.assertEqual(result.returncode, status, result.stdout + result.stderr)
                self.assertIn('operator cancellation', result.stdout)

    def replay(self, data, idle=2, mode="suite", suite="directories", split=True, late=b"", deadline=30, clock_offset=0, only=""):
        with tempfile.TemporaryDirectory() as directory:
            directory = Path(directory)
            source, serial, stopped, late_source = (directory / name for name in ("source", "serial", "stopped", "late"))
            if mode == "tests" and b"[test] Loaded " not in data:
                data = LOADER + data
            source.write_bytes(data)
            late_source.write_bytes(late)
            started = time.monotonic()
            result = subprocess.run(
                [sys.executable, str(ROOT / "scripts/watch-qemu.py"),
                 "--serial", str(serial), "--mode", mode, "--suite", suite, "--case", only,
                 "--idle-exit", str(idle), "--gate-timeout", str(deadline),
                 "--suite-hold", "0", "--", sys.executable, "-c", REPLAY,
                 str(source), str(serial), str(stopped), "0.4" if split else "0", str(late_source), str(clock_offset)],
                capture_output=True, text=True, timeout=10,
            )
            elapsed = time.monotonic() - started
            self.assertTrue(stopped.exists(), result.stdout + result.stderr)
            recorded = serial.read_bytes()
            clock_line, body = recorded.split(b"\n", 1)
            self.assertRegex(clock_line, rb"^\[clock\] UTC epoch=\d+ source=PL031$")
            self.assertEqual(body, data + late)
            return result, elapsed

    def test_sequence_keeps_collecting_after_failed_check_and_suite(self):
        data = (b'[BOOT_TESTS:FAIL:1]\n[TEST:example:FAIL]\n'
                b'SUITE directories START cases=1\n'
                b'SUITE directories DONE passed=0 failed=1 skipped=0 total=1\n'
                b'SUITE_SEQUENCE RESET time removed=0 changed=0 tcp=0 tcpwait=0\n'
                b'SUITE time START cases=1\n')
        late = (b'SUITE_SEQUENCE STALLED time cases=0/1\n'
                b'SUITE_SEQUENCE DONE suites=2\n')
        result, _ = self.replay(data, suite="directories,time", late=late)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("completed; stopping", result.stdout)
        self.assertIn("FAIL directories", result.stdout)
        self.assertIn("STALLED time", result.stdout)

    def test_one_case_completion_is_scored_only_when_requested(self):
        name = CASES[0]
        partial = (f"SUITE directories START cases=1 only={name}\n"
                   f"SUITE directories CASE {name} PASS ms=0\n"
                   f"SUITE directories DONE passed=1 failed=0 skipped=0 total=1 only={name}\n").encode()
        result, _ = self.replay(partial, only=name)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        result, _ = self.replay(partial)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("not full-suite evidence", result.stdout)

    def test_done_stops_before_idle_and_keeps_complete_serial(self):
        result, elapsed = self.replay(RECORDING, idle=5)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("PASS: SUITE directories DONE", result.stdout)
        self.assertIn("completed; stopping", result.stdout)
        self.assertLess(elapsed, 4)
        self.assertGreaterEqual(elapsed, 2.4)

    def test_completed_suite_with_local_clock_fails(self):
        result, _ = self.replay(RECORDING, clock_offset=-3600)
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn("UTC clock FAIL", result.stdout)
        self.assertIn("PASS: SUITE directories DONE", result.stdout)

    def test_skipped_cases_fail_the_qemu_watcher(self):
        for count in (1, len(CASES)):
            with self.subTest(skipped=count):
                data = RECORDING
                for case in CASES[:count]:
                    data = data.replace(f"CASE {case} PASS ms=0".encode(),
                                        f"CASE {case} SKIP msg=unavailable".encode())
                data = data.replace(f"passed={len(CASES)} failed=0 skipped=0".encode(),
                                    f"passed={len(CASES) - count} failed=0 skipped={count}".encode())
                result, _ = self.replay(data)
                self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertIn("suite acceptance requires skipped=0", result.stdout)
                self.assertIn("completed; stopping", result.stdout)

    def test_missing_done_idles_and_fails(self):
        data = b"\n".join(line for line in RECORDING.split(b"\n")
                          if not line.startswith(b"SUITE directories DONE "))
        result, elapsed = self.replay(data, idle=1)
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn("No serial output", result.stdout)
        self.assertIn("FAIL:", result.stdout)
        self.assertNotIn("PASS:", result.stdout)
        self.assertGreaterEqual(elapsed, 1)

    def test_announcement_does_not_finish_a_suite(self):
        data = b"kernel::test_exec: Userspace will emit SUITE directories DONE passed=117 failed=0 skipped=0 total=117\n"
        result, _ = self.replay(data, idle=1)
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn("No serial output", result.stdout)

    def test_unterminated_done_idles_and_fails(self):
        result, _ = self.replay(RECORDING.rstrip(b"\r\n"), idle=1)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("No serial output", result.stdout)
        self.assertIn("no complete SUITE directories DONE", result.stdout)

    def test_failing_done_stops_and_fails(self):
        data = RECORDING.replace(b"DONE passed=117 failed=0", b"DONE passed=116 failed=1")
        result, elapsed = self.replay(data, idle=5)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("completed; stopping", result.stdout)
        self.assertNotIn("PASS:", result.stdout)
        self.assertLess(elapsed, 4)

    def test_fatal_overrides_done(self):
        result, elapsed = self.replay(RECORDING + b"KERNEL PANIC: replayed fault\n", idle=5, split=False)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("fatal kernel output", result.stdout)
        self.assertLess(elapsed, 4)

    def test_late_fatal_overrides_done(self):
        result, elapsed = self.replay(RECORDING, idle=5, split=False,
                                      late=b"KERNEL PANIC: late fault\n")
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("fatal kernel output", result.stdout)
        self.assertGreaterEqual(elapsed, 0.6)
        self.assertLess(elapsed, 2)

    def test_duplicate_done_in_later_write_fails(self):
        done = next(line for line in RECORDING.splitlines(keepends=True)
                    if line.startswith(b"SUITE directories DONE "))
        result, _ = self.replay(RECORDING, late=done)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("duplicate completion records", result.stdout)

    def test_malformed_done_fails(self):
        data = RECORDING.replace(b"failed=0 skipped=0", b"failed=no skipped=0")
        result, _ = self.replay(data)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("malformed completion record", result.stdout)

    def test_lone_cr_is_not_a_complete_done(self):
        result, _ = self.replay(RECORDING.rstrip(b"\n") + b"\r", idle=1)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("no complete SUITE directories DONE", result.stdout)

    def test_crlf_done_passes(self):
        result, _ = self.replay(RECORDING.replace(b"\n", b"\r\n"))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_deadline_with_idle_disabled_fails(self):
        result, elapsed = self.replay(b"SUITE directories START cases=117\n",
                                      idle=0, deadline=1)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("before deadline", result.stdout)
        self.assertGreaterEqual(elapsed, 1)
        self.assertLess(elapsed, 2)

    def test_interactive_modes_idle_without_a_clock_verdict(self):
        for mode in ("shell", "desktop"):
            result, _ = self.replay(b"interactive output\n", idle=0.2, mode=mode, split=False)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertNotIn("UTC clock", result.stdout)

    def test_program_requires_done_and_scores_actual_guest_path(self):
        missing, _ = self.replay(b"RUN /usr/bin/true START\n", idle=.2, mode="program", split=False)
        self.assertEqual(missing.returncode, 1, missing.stdout + missing.stderr)
        self.assertIn("no completion record", missing.stdout)
        for state, expected in (("PASS exit 0; no FAIL output", 0), ("FAIL exit 1", 1)):
            result, _ = self.replay(f"RUN /usr/bin/true DONE {state}\n".encode(), mode="program")
            self.assertEqual(result.returncode, expected, result.stdout + result.stderr)
            self.assertIn("completed; stopping", result.stdout)

    def test_bad_clock_preserves_probe_and_testing_verdicts(self):
        for mode, data, expected in (
            ("probe", b"PROBE DONE passed=16 failed=0\n", "PASS: PROBE DONE passed=16 failed=0"),
            ("tests", b"TEST_TALLY: exited=1 nonzero=0 failed=[] started=1\nUSERSPACE TEST REPORT DONE\n", "PASS: TEST_TALLY:"),
        ):
            result, _ = self.replay(data, mode=mode, clock_offset=-3600)
            self.assertEqual(result.returncode, 1, result.stdout)
            self.assertIn(expected, result.stdout)
            self.assertIn("UTC clock FAIL", result.stdout)

    def test_kernel_failures_override_testing_report(self):
        done = (LOADER.decode() +
                "TEST_TALLY: exited=1 nonzero=0 failed=[] started=1\n"
                "USERSPACE TEST REPORT DONE\n")
        completion = runpy.run_path(str(ROOT / "scripts/wait-boot-done.py"))["completion"]
        for marker in ("[BOOT_TESTS:FAIL:1]", "[BOOT_TESTS:FAIL:12]",
                       "[TEST:system:tty_foreground_pgrp:FAIL:foreground pgrp missing]",
                       "[TEST:system:example:FAIL]"):
            for serial in (marker + "\n" + done, done + marker + "\n"):
                with self.subTest(marker=marker, serial=serial):
                    result = completion(serial, "tests", "")
                    self.assertFalse(result[0], result)
                    self.assertIn(marker, result[1])
        passed = "[BOOT_TESTS:FAIL:0]\n[TEST:system:example:PASS]\n" + done
        self.assertTrue(completion(passed, "tests", "")[0])

    def test_kernel_failure_stops_testing_watcher(self):
        data = (b"[TEST:system:tty_foreground_pgrp:FAIL:foreground pgrp missing]\n"
                b"[BOOT_TESTS:FAIL:1]\n"
                b"TEST_TALLY: exited=1 nonzero=0 failed=[] started=1\n"
                b"USERSPACE TEST REPORT DONE\n")
        result, _ = self.replay(data, mode="tests", split=False)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("fatal kernel output", result.stdout)

    def test_testing_completion_rejects_a_failed_canonical_program(self):
        data = b"TEST_TALLY: exited=2 nonzero=1 failed=[clonevm_exec_test:1] started=2\nUSERSPACE TEST REPORT DONE\n"
        result, _ = self.replay(data, mode="tests")
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("canonical test failed: clonevm_exec_test:1", result.stdout)

    def test_testing_completion_rejects_unknown_child_exit(self):
        data = b"TEST_TALLY: exited=2 nonzero=1 failed=[dns_test_child_18:-9] started=2\nUSERSPACE TEST REPORT DONE\n"
        result, _ = self.replay(data, mode="tests")
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("unexpected process exit", result.stdout)

    def test_testing_completion_requires_exit_accounting(self):
        result, _ = self.replay(b"USERSPACE TEST REPORT DONE\n", mode="tests")
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("no completed exit accounting", result.stdout)

    def test_testing_completion_preserves_expected_child_deaths(self):
        data = b"TEST_TALLY: exited=2 nonzero=1 failed=[sigkill_teardown_test_child_18:-9] started=2\nUSERSPACE TEST REPORT DONE\n"
        result, _ = self.replay(data, mode="tests")
        self.assertEqual(result.returncode, 0, result.stdout)

    def test_testing_completion_rejects_skips_and_unloaded_programs(self):
        for line in (b"DNS_TEST: local_resolve SKIP\n",
                     b"[test] Loaded 73/78 test binaries (0 failed, 5 not found)\n"):
            result, _ = self.replay(line + b"USERSPACE TEST REPORT DONE\n", mode="tests")
            self.assertEqual(result.returncode, 1, result.stdout)

    def test_testing_loader_summary_is_mandatory_and_unique(self):
        completion = runpy.run_path(str(ROOT / "scripts/wait-boot-done.py"))["completion"]
        done = "TEST_TALLY: exited=1 nonzero=0 failed=[] started=1\nUSERSPACE TEST REPORT DONE\n"
        for loader in ("", LOADER.decode() * 2,
                       f"[test] Loaded {CANONICAL_COUNT-1}/{CANONICAL_COUNT-1} test binaries (0 failed, 0 not found)\n"):
            with self.subTest(loader=loader):
                result = completion(loader + done, "tests", "")
                self.assertIsNotNone(result)
                self.assertFalse(result[0], result)

    def test_shell_fatal_retains_idle_exit(self):
        result, elapsed = self.replay(b"!!! SOFT LOCKUP DETECTED !!! synthetic fault\n", idle=1, mode="shell")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("No serial output", result.stdout)
        self.assertNotIn("fatal kernel output", result.stdout)
        self.assertGreaterEqual(elapsed, 1)

    def test_done_with_missing_cases_is_failure(self):
        data = ("SUITE directories START cases=117\n" + MEMORY_BEFORE +
                "SUITE directories DONE passed=117 failed=0 skipped=0 total=117\n" + MEMORY_AFTER).encode()
        result, _ = self.replay(data)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("no CASE line", result.stdout)

    def test_other_suite_done_does_not_stop_selected_suite(self):
        result, _ = self.replay(RECORDING, idle=1, suite="processes")
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("No serial output", result.stdout)

    def test_term_reaps_child(self):
        with tempfile.TemporaryDirectory() as directory:
            directory = Path(directory)
            source, serial, stopped, late = (directory / name for name in ("source", "serial", "stopped", "late"))
            source.write_bytes(b"still running\n")
            late.write_bytes(b"")
            process = subprocess.Popen(
                [sys.executable, str(ROOT / "scripts/watch-qemu.py"),
                 "--serial", str(serial), "--mode", "shell", "--idle-exit", "0",
                 "--", sys.executable, "-c", REPLAY, str(source), str(serial),
                 str(stopped), "0", str(late)], stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            )
            try:
                deadline = time.monotonic() + 5
                while not serial.exists() and time.monotonic() < deadline:
                    time.sleep(0.05)
                self.assertTrue(serial.exists())
                process.send_signal(signal.SIGTERM)
                stdout, stderr = process.communicate(timeout=5)
                self.assertEqual(process.returncode, 143, (stdout, stderr))
                self.assertTrue(stopped.exists())
            finally:
                if process.poll() is None:
                    process.kill()
                process.wait()

    def test_probe_done_stops_before_idle(self):
        result, elapsed = self.replay(b"PROBE DONE passed=16 failed=0\n", idle=5, mode="probe")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("PASS: PROBE DONE passed=16 failed=0", result.stdout)
        self.assertIn("completed; stopping", result.stdout)
        self.assertNotIn("No serial output", result.stdout)
        self.assertGreaterEqual(elapsed, 2.4)
        self.assertLess(elapsed, 4)

    def test_probe_and_testing_missing_done_idle_and_fail(self):
        for mode in ("probe", "tests"):
            with self.subTest(mode=mode):
                result, _ = self.replay(b"unfinished boot\n", idle=1, mode=mode)
                self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                self.assertIn("No serial output", result.stdout)
                self.assertIn("FAIL: no completion record", result.stdout)
                self.assertNotIn("PASS:", result.stdout)


if __name__ == "__main__":
    unittest.main()
