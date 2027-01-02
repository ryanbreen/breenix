"""Progress deadlines with a fake clock and synthetic serial streams."""
import json
from pathlib import Path
import runpy
import re
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
Progress = runpy.run_path(str(ROOT / 'scripts/boot_progress.py'))['BootProgress']


def has_case_override(source, source_path=None):
    source = re.sub(r"//[^\n]*|/\*.*?\*/", "", source, flags=re.S)
    # These hosted runners declare their own suite deadline.
    # Keep scanning those files for any other call or direct field override.
    if source_path is not None and source_path.parent == ROOT / 'userspace/programs/src':
        suite = {
            'suite_rustc.rs': 'rustc',
            'suite_rust_link.rs': 'rust-link',
            'suite_cargo.rs': 'cargo',
            'suite_d1.rs': 'd1',
            'suite_self_host.rs': 'self-host',
        }.get(source_path.name)
        if source_path.name == 'suite_runner_fixture.rs':
            # The fixture deliberately exercises custom deadlines without setting one on a real suite.
            source = re.sub(r'(\.defer_display\(\))\.case_limit_ms\(6000\)(?=\.run\(\))', r'\1', source, count=1)
            source = re.sub(r'\.case_limit_ms\(if selected == "app-death" \{ 6000 \} else \{ 3000 \}\)(?=\.run\(\))',
                            '', source, count=1)
        if suite is not None:
            constructor = rf'(\bstatic\s+SUITE\s*:\s*Suite\s*=\s*suite\s*\(\s*"{suite}"[^;]*?\))'
            # Rulings 126 and 136: D1 and self-host leave 10 s beyond the longest Cargo window.
            limit = {'d1': '610_000', 'self-host': '670_000'}.get(suite, '60_000')
            deadline = rf'\s*\.\s*case_limit_ms\s*\(\s*{limit}\s*\)(?=\s*(?:\.with_case_observer\(\s*\w+\s*\))?\s*;)'
            source = re.sub(constructor + deadline, r'\1', source, count=1)
    return bool(re.search(r"\bcase_limit_ms\s*(?:[:=(])", source))


class ProgressTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.serial = Path(self.tmp.name) / 'serial.log'
        self.progress = Progress(self.serial, now=0, epoch=0)

    def tearDown(self):
        self.tmp.cleanup()

    def feed(self, text, at, source='user', userspace=False):
        self.progress.observe(text, source, now=at, epoch=at, userspace=userspace)

    def test_fail_then_census_stalls_and_records_last_line(self):
        self.feed('SIGKILL_TEARDOWN_TEST: FAIL\n', 4)
        for at in range(5, 125):
            self.feed(f'[DISPATCH_STRAND_CENSUS:seq={at}:tick={at}]\n', at, str(at))
            self.assertEqual(self.progress.stalled(now=at), at >= 124)
        result = self.progress.record(now=124, epoch=124)
        self.assertEqual(result['status'], 'stalled')
        self.assertEqual(result['last_progress_line'], 'SIGKILL_TEARDOWN_TEST: FAIL')
        self.assertEqual(result['stopped_at'], '1970-01-01T00:02:04+00:00')
        self.assertEqual(json.loads(Path(str(self.serial)+'.stall.json').read_text()), result)

    def test_slow_but_progressing_boot_outlives_hard_default(self):
        text = ''
        for case in range(40):
            at = case * 110
            text += f'SUITE memory CASE pages/case-{case} PASS ms=0\n'
            self.feed(text, at)
            self.assertFalse(self.progress.stalled(now=at + 119))
        self.assertTrue(self.progress.stalled(now=at + 120))

    def test_active_self_host_cargo_progress_keeps_boot_alive(self):
        heartbeat = 'SELF_HOST Cargo elapsed_ms=75013\r\n'
        text = 'SUITE processes START cases=154\n'
        self.feed(text + heartbeat, 0)
        self.assertEqual(self.progress.last_line, text.strip())
        text += heartbeat

        text += ('SUITE self-host START cases=10\n'
                 'SUITE self-host CASE self-host/build-bmake PASS ms=36468\n')
        self.feed(text, 1)
        text += '[TTBR0_ASID_CENSUS:untagged=0:tagged=886058]\n' + heartbeat
        self.feed(text, 76)
        self.assertFalse(self.progress.stalled(now=121))
        self.assertEqual(self.progress.last_line, heartbeat.strip())

        text += heartbeat + 'SELF_HOST Cargo elapsed_ms=75012\n'
        self.feed(text, 150)
        self.assertTrue(self.progress.stalled(now=196))
        text += 'SELF_HOST Cargo elapsed_ms=150026\n'
        self.feed(text, 151)
        self.assertFalse(self.progress.stalled(now=270))

        text += 'SUITE self-host DONE passed=10 failed=0 skipped=0 total=10\n'
        self.feed(text, 200)
        text += 'SELF_HOST Cargo elapsed_ms=225039\n'
        self.feed(text, 275)
        self.assertTrue(self.progress.stalled(now=320))

    def test_partial_bytes_never_reset_progress(self):
        self.feed('SIGKILL_TEARDOWN_TEST: FAIL\n', 1)
        for at in range(2, 122):
            self.feed('SIGKILL_TEARDOWN_TEST: FAIL\nPROBE unfinished' + '.' * at, at)
        self.assertTrue(self.progress.stalled(now=121))

    def test_stage_counts_once_and_announcements_never_count(self):
        stage = 'Kernel initialization complete'
        self.feed(f'[ INFO] kernel: {stage}\n', 10, 'kernel')
        self.feed(f'[ INFO] kernel: {stage}\n', 129, 'repeat')
        self.feed('kernel::test_exec: -> Userspace will emit FILE_READ_TEST_PASSED marker if successful\n', 129, 'loader')
        self.assertTrue(self.progress.stalled(now=130))
        self.assertEqual(self.progress.last_line, f'[ INFO] kernel: {stage}')

    def test_stage_alternatives_and_longer_names(self):
        self.assertIn('Kernel initialization complete!', self.progress.markers)
        self.feed('kernel::test_exec: -> Userspace will emit EXEC_ARGV_TEST_PASSED marker\n', 1, 'announcement')
        self.assertFalse(self.progress.stages)
        self.feed('EXEC_ARGV_TEST_PASSED\n', 2, 'user')
        self.assertNotIn('ARGV_TEST_PASSED', self.progress.stages)
        self.feed('[ INFO] kernel: Kernel initialization complete!\n', 3, 'kernel')
        self.assertIn('Kernel initialization complete!', self.progress.stages)

    def test_userspace_suite_probe_stage_and_plain_output_count(self):
        for line in ('SUITE threads CASE lifecycle/create-join PASS ms=1',
                     'PROBE memory OK', 'FILE_READ_TEST_PASSED',
                     '[init] Starting boot script'):
            self.feed(line + '\n', 110, line, userspace=True)
            self.assertFalse(self.progress.stalled(now=229))

    def test_case_repeat_progress_counts_and_its_snapshot_does_not(self):
        # A build-time case repeat (libbreenix suite.rs) reports once per 10 runs.
        self.feed('SUITE_REPEAT utilities process-utils/timeout-forward progress run=10 passed=10 failed=0 skipped=0\n',
                  110, userspace=True)
        self.assertFalse(self.progress.stalled(now=229))
        self.feed('SUITE_DIAG utilities pid=12 comm=sh state=R\n', 200, userspace=True)
        self.assertTrue(self.progress.stalled(now=230))

    def test_kernel_diagnostics_do_not_count_on_either_serial(self):
        for source in ('mixed', 'user', 'kernel'):
            self.feed('[ INFO] kernel::task: thread count=100\n[CPU_CENSUS:seq=23]\n'
                      'T0[RESUME_PC_CENSUS:cpu=0:seq=24]\n'
                      '[smp] user-thread dispatches per CPU: cpu0=4\n'
                      '[diagnostic] still running\n[clock] UTC epoch=123 source=UEFI\n', 119, source, userspace=source=='user')
        self.assertTrue(self.progress.stalled(now=120))

    def test_census_records_are_not_userspace_output(self):
        self.feed('SIGKILL_TEARDOWN_TEST: FAIL\n', 1, 'serial_user.log', userspace=True)
        self.feed('[TOMBSTONE_CENSUS:resident=0:removed=165]\n[PT_ROOT_CUSTODY:no_proof=0:retired=306]\r\n',
                  121, 'census', userspace=True)
        self.assertTrue(self.progress.stalled(now=121))
        self.feed('[CHILD] x\n', 121, 'child', userspace=True)
        self.assertFalse(self.progress.stalled(now=240))
        self.feed('[PARENT] child reaped\n', 240, 'parent')
        self.assertFalse(self.progress.stalled(now=359))

    def test_plain_kernel_serial_line_is_not_userspace_progress(self):
        self.feed('SIGKILL_TEARDOWN_TEST: FAIL\n', 1, 'serial_user.log', userspace=True)
        self.feed('scheduler still waiting\n', 119, 'serial_kernel.log')
        self.assertTrue(self.progress.stalled(now=121))
        self.assertEqual(self.progress.last_line, 'SIGKILL_TEARDOWN_TEST: FAIL')

    def test_x86_com1_kernel_debug_after_fail_is_not_progress(self):
        self.feed('SIGKILL_TEARDOWN_TEST: FAIL\n', 1, 'serial_user.log', userspace=True)
        for line in ('BP handler: About to call preempt_enable',
                     'BP handler: Called preempt_enable, exiting handler',
                     '[TIMER_SCALE_ORACLE:x86:PASS]', 'breenix> '):
            self.feed(line + '\n', 119, line, userspace=True)
        self.assertTrue(self.progress.stalled(now=121))
        self.assertEqual(self.progress.last_line, 'SIGKILL_TEARDOWN_TEST: FAIL')

    def test_file_poll_keeps_incomplete_line_until_newline(self):
        self.serial.write_bytes(b'SIGKILL_TEARDOWN_TEST: FAIL\nSUITE threads CASE partial')
        self.progress.poll([(self.serial, True)], now=2, epoch=2)
        self.assertEqual(self.progress.last_line, 'SIGKILL_TEARDOWN_TEST: FAIL')
        with self.serial.open('ab') as stream:
            stream.write(b' PASS ms=1\n')
        self.progress.poll([(self.serial, True)], now=3, epoch=3)
        self.assertEqual(self.progress.last_line, 'SUITE threads CASE partial PASS ms=1')

    def test_long_silent_case_requires_explicit_named_allowance(self):
        # Blanket overrides remain forbidden. Each named allowance must fit
        # the stall deadline and identify a case in its suite manifest.
        self.feed('SUITE threads START cases=141\n', 0)
        self.assertTrue(self.progress.stalled(now=121))
        # Inspect both builder calls and public-field overrides in the program
        # tree, including helpers imported by suite entry points.
        overrides = sorted(
            str(source.relative_to(ROOT))
            for source in (ROOT / 'userspace/programs/src').rglob('*.rs')
            if has_case_override(source.read_text(), source)
        )
        self.assertFalse(overrides, '\n'.join(overrides))

    def test_named_case_allowances_match_suite_manifests(self):
        runner = (ROOT / 'libs/libbreenix/src/suite.rs').read_text()
        self.assertIn('pub const DEFAULT_CASE_LIMIT_MS: u64 = 10_000;', runner)
        table = runner.split('pub const NAMED_CASE_ALLOWANCES:', 1)[1].split(';', 1)[0]
        table = re.sub(r'//[^\n]*|/\*.*?\*/', '', table.split('= &[', 1)[1], flags=re.S)
        table = re.sub(r'#\[cfg\(feature = "[\w-]+"\)\]', '', table).strip().removesuffix(']')
        pattern = r'\(\s*"([^"]+)"\s*,\s*"([^"]+)"\s*,\s*([\d_]+)\s*,?\s*\)\s*,'
        entries = re.findall(pattern, table)
        self.assertEqual(re.sub(pattern, '', table).strip(), '', 'every allowance must be parsed')
        allowances = {(suite, case): int(limit.replace('_', '')) for suite, case, limit
                      in entries}
        self.assertEqual(len(entries), len(allowances), 'allowance names must be unique')
        monitor = runpy.run_path(str(ROOT / 'scripts/boot_progress.py'))
        expected = {
            ('gui-apps', 'bcheck/production-catalog'): 60_000,
            ('gui-apps', 'desktop/launch-each'): 80_000,
            # It waits for the server about 370 times.
            ('gui-apps', 'guskit/smb-save-open'): 30_000,
            ('time', 'clocks/rate-counter'): 25_000,
            ('breengel', 'font-parser/corpus'): 20_000,
            ('breengel', 'inflate/byte-split'): 20_000,
            ('breengel', 'png-decode/independent-fixtures'): 20_000,
            ('breengel', 'windows/churn'): 20_000,
            ('breengel', 'composition/present-rate'): 20_000,
            ('console', 'getty/logout-reacquires'): 30_000,
            ('console', 'getty/independent-sessions'): 30_000,
            ('users', 'ssh/openssh-operator'): 30_000,
            ('users', 'ssh/openssh-root-refused'): 30_000,
            # It fills the machine's memory, 32 GiB on the R240.
            ('users', 'proc-dev/swap-pressure'): 60_000,
            # It fills the memory three times, at 2.8 s a time with 8 GiB.
            ('users', 'proc-dev/out-of-memory'): 60_000,
            ('users', 'proc-dev/calls-in-full-memory'): 60_000,
            # Network shares runs at the default except for its large SMB save (#3109).
            ('network-shares', 'smb/atomic-save'): 20_000,
        }
        # DriverTest pins the entire table. Keep exact expectations for these
        # suites alongside the manifest and stall-budget checks.
        checked_suites = {suite for suite, _ in expected}
        self.assertEqual({case: limit for case, limit in allowances.items() if case[0] in checked_suites},
                         expected)
        for (suite, case), limit in allowances.items():
            manifest = json.loads((ROOT / f'docs/suites/{suite}.json').read_text())
            names = {f"{category['id']}/{item['id']}" for category in manifest['categories']
                     for item in category['cases']}
            self.assertIn(case, names)
            self.assertGreaterEqual(limit, 10_000)
            self.assertLess(limit, monitor['STALL_SECONDS'] * 1000)

    def test_toolchain_reference_links_and_libc_have_named_allowances(self):
        runner = (ROOT / 'libs/libbreenix/src/suite.rs').read_text()
        self.assertIn('pub const DEFAULT_CASE_LIMIT_MS: u64 = 10_000;', runner)
        table = runner.split('pub const NAMED_CASE_ALLOWANCES:', 1)[1].split(';', 1)[0]
        table = re.sub(r'//[^\n]*|/\*.*?\*/', '', table.split('= &[', 1)[1], flags=re.S)
        entries = re.findall(r'\(\s*"([^"]+)"\s*,\s*"([^"]+)"\s*,\s*([\d_]+)\s*\)', table)
        manifest = json.loads((ROOT / 'docs/suites/toolchain.json').read_text())
        names = {f"{category['id']}/{item['id']}" for category in manifest['categories']
                 for item in category['cases']}
        monitor = runpy.run_path(str(ROOT / 'scripts/boot_progress.py'))
        for case in ('linker/links-reference-objects', 'libc-suite/dirent-glob',
                     'libc-suite/getopt-env', 'libc-suite/locale-wchar', 'libc-suite/math',
                     'libc-suite/posix-sys', 'libc-suite/pthread', 'libc-suite/stdio',
                     'libc-suite/string-stdlib'):
            with self.subTest(case=case):
                limits = [int(limit.replace('_', '')) for suite, name, limit in entries
                          if (suite, name) == ('toolchain', case)]
                self.assertEqual(limits, [30_000])
                self.assertIn(case, names)
                self.assertGreater(limits[0], 10_000)
                self.assertLess(limits[0], monitor['STALL_SECONDS'] * 1000)

    def test_llvm_case_allowances(self):
        runner = (ROOT / 'libs/libbreenix/src/suite.rs').read_text()
        table = runner.split('pub const NAMED_CASE_ALLOWANCES:', 1)[1].split(';', 1)[0]
        entries = re.findall(r'\(\s*"llvm"\s*,\s*"([^"]+)"\s*,\s*([\d_]+)\s*,?\s*\)', table)
        # CASE durations from R240 boot 20261125T061143Z-metal, in milliseconds (ruling 81).
        measured_ms = {
            'llvm/llc-arithmetic-equals-mac': 8_530,
            'llvm/llc-hello-equals-mac': 8_286,
            'llvm/llc-libc-call-equals-mac': 8_237,
            'llvm/llc-loop-equals-mac': 8_348,
            'llvm/llc-struct-equals-mac': 8_176,
            'llvm/llc-object-runs': 8_663,
        }
        expected = [(case, min(60_000, ((2 * ms + 9_999) // 10_000) * 10_000))
                    for case, ms in measured_ms.items()]
        self.assertEqual([(case, int(limit.replace('_', ''))) for case, limit in entries], expected)
        driver = (ROOT / 'scripts/metal/metal-boot').read_text()
        deadline = int(re.search(r"MODE_DEADLINE_SECONDS = \{[^\n]*'suite': (\d+)", driver)[1])
        self.assertGreaterEqual(deadline * 1000 * 4, sum(limit for _, limit in expected) * 5)

    def test_cxx_runtime_case_allowances(self):
        runner = (ROOT / 'libs/libbreenix/src/suite.rs').read_text()
        manifest = json.loads((ROOT / 'docs/suites/cxx-runtime.json').read_text())
        default = int(re.search(r'pub const DEFAULT_CASE_LIMIT_MS: u64 = ([\d_]+);', runner)[1])
        table = runner.split('pub const NAMED_CASE_ALLOWANCES:', 1)[1].split(';', 1)[0]
        entries = re.findall(r'\(\s*"cxx-runtime"\s*,\s*"([^"]+)"\s*,\s*([\d_]+)\s*,?\s*\)', table)
        named = {case: int(limit) for case, limit in entries}
        cases = {f"{category['id']}/{case['id']}" for category in manifest['categories']
                 for case in category['cases']}
        # CASE durations from R240 boot 20261124T191342Z-metal, in milliseconds.
        x86_ms = {
            'cxx-runtime/static-init-order': 12,
            'cxx-runtime/guarded-static-8-threads': 20,
            'cxx-runtime/containers-and-threads': 20,
        }
        # CASE durations from ARM64 QEMU boot 20261127T032459Z-qemu-29851.
        arm_ms = {
            'cxx-runtime/static-init-order': 4,
            'cxx-runtime/guarded-static-8-threads': 5,
            'cxx-runtime/containers-and-threads': 4,
        }
        self.assertEqual(cases, x86_ms.keys())
        self.assertEqual(cases, arm_ms.keys())
        self.assertEqual(len(named), len(entries))
        self.assertLessEqual(named.keys(), cases)
        longest_ms = {case: max(x86_ms[case], arm_ms[case]) for case in cases}
        expected = {case: min(60_000, ((2 * ms + 9_999) // 10_000) * 10_000)
                    for case, ms in longest_ms.items()}
        self.assertEqual({case: named.get(case, default) for case in cases}, expected)
        driver = (ROOT / 'scripts/metal/metal-boot').read_text()
        deadline = int(re.search(r"MODE_DEADLINE_SECONDS = \{[^\n]*'suite': (\d+)", driver)[1])
        self.assertGreaterEqual(deadline * 1000 * 4, sum(expected.values()) * 5)

    def test_rust_host_case_allowances(self):
        runner = (ROOT / 'libs/libbreenix/src/suite.rs').read_text()
        manifest = json.loads((ROOT / 'docs/suites/rust-host.json').read_text())
        default = int(re.search(r'pub const DEFAULT_CASE_LIMIT_MS: u64 = ([\d_]+);', runner)[1])
        table = runner.split('pub const NAMED_CASE_ALLOWANCES:', 1)[1].split(';', 1)[0]
        entries = re.findall(r'\(\s*"rust-host"\s*,\s*"([^"]+)"\s*,\s*([\d_]+)\s*,?\s*\)', table)
        named = {case: int(limit) for case, limit in entries}
        cases = {f"{category['id']}/{item['id']}" for category in manifest['categories']
                 for item in category['cases']}
        self.assertEqual(len(named), len(entries))
        self.assertLessEqual(named.keys(), cases)
        # CASE durations from R240 boot 20261124T103128Z-metal, in milliseconds.
        x86_ms = {
            'libc-surface/startup-order': 34,
            'libc-surface/memory-limits': 5,
            'libc-surface/file-mmap': 27_279,
            'libc-surface/process-pipes-locks': 92,
            # CASE durations from R240 boot 20261124T160035Z-metal.
            'unwind/catch-unwind-nested': 50,
            'unwind/unwind-through-c-frame': 1,
            'unwind/float-ffi-psabi': 1,
        }
        # CASE durations from ARM64 QEMU boot 20261127T010334Z-qemu-77493.
        arm_ms = {
            'libc-surface/startup-order': 4,
            'libc-surface/memory-limits': 6,
            'libc-surface/file-mmap': 4_113,
            'libc-surface/process-pipes-locks': 18,
            'unwind/catch-unwind-nested': 5,
            'unwind/unwind-through-c-frame': 2,
            'unwind/float-ffi-psabi': 2,
        }
        self.assertEqual(cases, x86_ms.keys())
        self.assertEqual(cases, arm_ms.keys())
        longest_ms = {case: max(x86_ms[case], arm_ms[case]) for case in cases}
        expected = {case: min(60_000, ((2 * ms + 9_999) // 10_000) * 10_000)
                    for case, ms in longest_ms.items()}
        self.assertEqual({case: named.get(case, default) for case in cases}, expected)
        # The R240 suite-mode DONE deadline covers the seven allowances plus 25%.
        driver = (ROOT / 'scripts/metal/metal-boot').read_text()
        deadline = int(re.search(r"MODE_DEADLINE_SECONDS = \{[^\n]*'suite': (\d+)", driver)[1])
        self.assertGreaterEqual(deadline * 1000 * 4, sum(expected.values()) * 5)
        stall = runpy.run_path(str(ROOT / 'scripts/boot_progress.py'))['STALL_SECONDS']
        for limit in named.values():
            self.assertLessEqual(limit, 60_000)
            self.assertLess(limit, stall * 1000)

    def test_unknown_unlabelled_kernel_print_is_not_progress(self):
        self.feed('SUITE smoke START cases=5\n', 0)
        self.feed('new periodic scheduler status\n', 119, 'mixed')
        self.feed('[new_kernel_component] periodic status\n[timer] periodic timer status\n', 119, 'kernel-tags')
        self.feed('new periodic kernel message\n', 119, 'serial_user.log', userspace=True)
        self.assertTrue(self.progress.stalled(now=120))

    def test_userspace_tags_and_last_userspace_survive_kernel_stage(self):
        for tag in ('ntp', 'http_fetch_test', 'net_test', 'bwm', 'bterm'):
            self.feed(f'[{tag}] completed request\n', 10, tag)
            self.assertFalse(self.progress.stalled(now=129))
        self.feed('[ INFO] kernel: Kernel initialization complete!\n', 20, 'kernel')
        result = self.progress.record(now=140, epoch=140)
        self.assertEqual(result['last_userspace_progress_line'], '[bterm] completed request')
        self.assertEqual(result['last_userspace_progress_at'], '1970-01-01T00:00:10+00:00')
        self.assertNotIn('timer', self.progress.user_tags)

    def test_case_override_detection_covers_public_field_and_builder(self):
        for source in ('Suite { case_limit_ms: 121_000, ..suite }',
                       'suite.case_limit_ms = 121000;', 'suite.case_limit_ms (121000)'):
            self.assertTrue(has_case_override(source), source)

    def test_hosted_suite_deadline_constructors(self):
        for suite in ('rustc', 'rust_link', 'cargo', 'd1', 'self_host'):
            path = ROOT / f'userspace/programs/src/suite_{suite}.rs'
            with self.subTest(suite=suite):
                self.assertFalse(has_case_override(path.read_text(), path))

    def test_ordinary_suite_deadline_override_is_rejected(self):
        path = ROOT / 'userspace/programs/src/suite_time.rs'
        source = 'static SUITE: Suite = suite("time", "Time", &[]).case_limit_ms(60_000);'
        self.assertTrue(has_case_override(source, path))

    def test_network_shares_suite_deadline_override_is_rejected(self):
        path = ROOT / 'userspace/programs/src/suite_network_shares.rs'
        source = 'static SUITE: Suite = suite("network-shares", "Network shares", &[]).case_limit_ms(30_000);'
        self.assertTrue(has_case_override(source, path))

    def test_one_case_done_disarms_completion_monitor(self):
        self.progress = Progress(self.serial, now=0, epoch=0, track_completion=True)
        start = 'SUITE smoke START cases=1 only=memory/mmap\n'
        self.feed(start, 0)
        self.assertTrue(self.progress.stalled(now=120))
        self.feed(start + 'SUITE smoke DONE passed=1 failed=0 skipped=0 total=1 only=memory/mmap\n', 1)
        self.assertFalse(self.progress.stalled(now=1000))

    def test_done_only_disarms_when_monitor_explicitly_tracks_completion(self):
        self.feed('PROBE DONE passed=16 failed=0\n', 0)
        self.assertTrue(self.progress.stalled(now=120))
        self.progress.track_completion = True
        self.feed('PROBE DONE passed=16 failed=0\n', 0, 'other')
        # A duplicate does not change state; a genuine first DONE does.
        self.progress = Progress(self.serial, now=0, epoch=0, track_completion=True)
        self.feed('SUITE threads DONE passed=141 failed=0 skipped=0 total=141\n', 0)
        self.assertFalse(self.progress.stalled(now=1000))
        self.feed('SUITE_SEQUENCE READY threads\n', 2)
        self.assertFalse(self.progress.stalled(now=122))
        self.feed('SUITE time START cases=89\n', 123)
        self.assertTrue(self.progress.stalled(now=243))


if __name__ == '__main__':
    unittest.main()
