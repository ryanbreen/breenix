import argparse
import contextlib
import hashlib
import importlib.machinery
import importlib.util
import io
import json
import os
from pathlib import Path
import runpy
import shlex
import subprocess
import sys
import threading
import tempfile
import unittest
from types import SimpleNamespace
from unittest.mock import Mock, patch


class PairedFlashTest(unittest.TestCase):
    def setUp(self):
        tools = Path(__file__).resolve().parents[1] / 'scripts/metal'
        sys.path.insert(0, str(tools))
        self.addCleanup(sys.path.remove, str(tools))
        self.flash = runpy.run_path(str(tools / 'metal_live_flash.py'))
        self.current = '20261127T230258Z-metal'
        self.previous = '20261127T224742Z-metal'
        self.trial = '20261127T235000Z-metal'
        self.staged = '20261127T235900Z-metal'
        self.token = '1' * 32
        self.commit = '2' * 40

    def test_reclaim_through_each_host_publication_cut(self):
        slots = {'current': {'userland': self.current},
                 'previous': {'userland': self.previous}}
        trial = dict(userland=self.trial)
        staged = dict(userland=self.staged)
        names = lambda *ids: {'gen-' + value for value in ids}
        # An acknowledged trial can be left unpromoted, for example
        # when NEXT differs from the trial. Its receipt keeps three roots.
        for attempts, booted, expected in (
            ([], self.current, names(self.current, self.previous)),
            ([staged], self.current, names(self.current, self.previous, self.staged)),
            ([trial], self.trial, names(self.current, self.previous, self.trial)),
            ([trial, staged], self.trial, names(self.current, self.previous, self.trial, self.staged)),
        ):
            with self.subTest(booted=booted, attempts=attempts):
                self.assertEqual(self.flash['retained_roots'](slots, attempts, 'gen-' + booted),
                                 expected)
        promoted = {'current': trial, 'previous': slots['current']}
        self.assertEqual(self.flash['retained_roots'](promoted, [], 'gen-' + self.trial),
                         names(self.current, self.trial))

    def test_manifest_capacity_and_capability(self):
        entry = dict(commit=self.commit, sha256='3' * 64, baseNoteSha256='4' * 64,
                     userland=self.trial)
        for size, length in [(99_999_999, 256), (536_870_912, 257)]:
            with self.subTest(size=size):
                entry['size'] = size
                legacy = self.flash['manifest'](self.token, entry, 1)
                paired = self.flash['manifest'](self.token, entry, 2)
                self.assertEqual(len(legacy.splitlines()), 6)
                self.assertLessEqual(len(legacy), 255)
                self.assertEqual(paired.splitlines()[0], b'BREENIX-FLASH 2')
                self.assertEqual(paired.splitlines()[-1], ('gen-' + self.trial).encode())
                self.assertEqual(len(paired), length)

    def test_paired_inputs_checked_before_flash_or_upgrade_setup(self):
        tools = Path(__file__).resolve().parents[1] / 'scripts/metal'
        runner = runpy.run_path(str(tools / 'metal-run'))
        suite = runpy.run_path(str(tools / 'upgrade_suite.py'))['UpgradeSuite']
        args = runner['argument_parser']().parse_args(['install-persistent', '--paired'])
        unexpected = Mock(side_effect=AssertionError('started without paired inputs'))
        runner['install_persistent'].__globals__['live_flash'] = unexpected
        runner['host_env'] = unexpected
        with patch.dict(os.environ, BREENIX_DEV_BASE=''), patch.object(runpy, 'run_path', return_value=runner):
            with self.subTest(entry='install'), self.assertRaisesRegex(SystemExit, 'BREENIX_DEV_BASE'):
                runner['install_persistent'](args)
            with self.subTest(entry='suite'), self.assertRaisesRegex(SystemExit, 'BREENIX_DEV_BASE'):
                suite(args, {'__file__': str(tools / 'server-suite')})

    def test_paired_install_uses_live_build_and_rejects_network_recovery(self):
        runner = runpy.run_path(str(Path(__file__).resolve().parents[1] / 'scripts/metal/metal-run'))
        scope = runner['install_persistent'].__globals__
        live = Mock(return_value=0)
        network = Mock(side_effect=AssertionError('paired deploy used the network installer'))
        scope.update(live_flash=live, boot=network)
        parser = runner['argument_parser']()
        base = tempfile.TemporaryDirectory()
        self.addCleanup(base.cleanup)
        for name in ('btest', 'btest.sha256'):
            (Path(base.name) / name).write_bytes(b'fixture')
        self.enterContext(patch.dict(os.environ, BREENIX_DEV_BASE=base.name))
        args = parser.parse_args(['install-persistent', '--paired'])
        self.assertEqual(runner['install_persistent'](args), 0)
        live.assert_called_once_with(args)
        args.recovery = True
        with self.assertRaises(SystemExit):
            runner['install_persistent'](args)

    def test_stage_before_begin_and_verify_only_the_selected_pair(self):
        calls = []
        path = '/root/.breenix-flash/tools/' + 'a' * 64 + '/persistent-install'
        inventory = b'inventory'

        def put(name, payload, mode):
            calls.append(('put', name, payload, mode))

        def paired(*words):
            calls.append(('paired', *words))
            return {'protocol': 'BREENIX-PAIRED 1', 'have': '', 'apply': '{"carried": [], "deletedOnBox": [], "onBox": []}',
                    'reclaim': 'reclaimed gen-' + self.staged,
                    'verify': 'paired verify ' + self.trial + ' rows=1 sha256=' + 'b' * 64}.get(words[0], '')

        roots = ['gen-' + self.current, 'gen-' + self.previous]
        changes = self.flash['stage_pair'](self.trial, path, b'tool', inventory, roots, put, paired,
                                           lambda have: calls.append(('upload', have)), 'b' * 64)
        # The deploy's receipt names what reclaim deleted (remote-upgrade reclamation).
        self.assertEqual(changes['reclaimed'], ['gen-' + self.staged])
        self.assertEqual(calls[:5], [
            ('put', path, b'tool', '0700'),
            ('put', '/root/.breenix-flash/' + self.trial + '/inventory.tsv', inventory, '0600'),
            ('paired', 'protocol'),
            ('paired', 'reclaim', *roots),
            ('paired', 'begin', self.trial, *roots),
        ])
        self.assertEqual([call[1] for call in calls if call[0] == 'paired'],
                         ['protocol', 'reclaim', 'begin', 'have', 'apply', 'verify', 'publish'])
        for root, mode, digest, accepted in (
            ('gen-' + self.trial, 'rw', 'b' * 64, True),
            ('gen-' + self.current, 'rw', 'b' * 64, False),
            ('gen-' + self.trial, 'ro', 'b' * 64, False),
            ('gen-' + self.trial, 'rw', 'c' * 64, False),
        ):
            with self.subTest(root=root, mode=mode, digest=digest):
                cold = Mock(return_value='paired verify ' + self.trial + ' rows=1 sha256=' + digest)
                self.assertEqual(self.flash['confirmed_pair'](('7-8-9', root, mode), '7-8-9',
                    self.trial, 'b' * 64, self.trial, cold), accepted)
                if root == 'gen-' + self.trial and mode == 'rw':
                    cold.assert_called_once_with('verify', self.trial, '--booted')

    def test_reboot_checks_pending_keys_as_well_as_boot_id(self):
        guard = self.flash['paired_reboot_guard']('7-8-9')
        self.assertIn('/run/breenix/boot-id', guard)
        self.assertIn('/var/lib/accounts/pending', guard)
        self.assertTrue(guard.endswith(' && '))

    def test_an_e6_pair_carries_its_toolchain_selection_and_runtime(self):
        # An E6 root (create_ext2_disk.sh's generation record) without the selection and the
        # runtime would boot E6 programs beside the old toolchain and /lib (DEV-55, 4.5).
        import metal_root
        mke2fs, = metal_root.require_e2fsprogs('mke2fs')
        e6 = {'usr/lib/breenix/userspace-generation.json': b'{"arch": "x86_64", "generation": {"name": "e6"}}\n'}
        selection = {'usr/lib/breenix/rust-current': b'x86_64-a763a7dd-911c2af6\n',
                     'lib/ld-breenix.so': b'\x7fELF loader', 'lib/libc.so': b'\x7fELF libc'}
        cases = [('legacy', {}, None), ('e6 complete', {**e6, **selection}, None),
                 ('e6 without selection', {**e6, **{k: v for k, v in selection.items() if 'rust' not in k}},
                  'usr/lib/breenix/rust-current'),
                 ('e6 without runtime', {**e6, 'usr/lib/breenix/rust-current': selection[
                     'usr/lib/breenix/rust-current']}, 'lib/libc.so')]
        for name, files, missing in cases:
            with self.subTest(name), tempfile.TemporaryDirectory() as root:
                tree, inputs, stage = (Path(root) / part for part in ('tree', 'inputs', 'stage'))
                for part in (inputs, stage):
                    part.mkdir()
                (tree / 'sbin').mkdir(parents=True)
                (tree / 'sbin/init').write_bytes(b'\x7fELF init')
                for path, data in files.items():
                    (tree / path).parent.mkdir(parents=True, exist_ok=True)
                    (tree / path).write_bytes(data)
                subprocess.run([mke2fs, '-q', '-t', 'ext2', '-d', str(tree), str(inputs / 'ext2.img'), '4M'],
                               check=True)
                if missing is None:
                    self.flash['prepare_inventory'](stage, inputs)
                    self.assertTrue((stage / 'inventory.tsv').is_file())
                else:
                    with self.assertRaisesRegex(ValueError, 'toolchain selection and runtime.*' + missing):
                        self.flash['prepare_inventory'](stage, inputs)
                    self.assertFalse((stage / 'inventory.tsv').exists())

    def test_the_kernel_format_source_declares_a_mask_the_manager_reads(self):
        import metal_root
        source = (Path(__file__).resolve().parents[1] / 'kernel/src/fs/breenfs/format.rs').read_text()
        self.assertEqual(metal_root.breenfs_incompat(source), 15)
        self.assertIsNone(metal_root.breenfs_incompat(source.replace('s.incompat & !INCOMPAT_KNOWN != 0', '')))

    def test_prepare_seals_the_new_root_for_both_manager_versions(self):
        for mask in (1, 3, 7, 15, 17, None):
            with self.subTest(mask=mask):
                if mask in (1, 3, 7, 15):
                    self.prepare_paired(mask)
                else:
                    with self.assertRaisesRegex(ValueError, 'supported BreenFS incompatibility mask'):
                        self.prepare_paired(mask)

    def test_the_kernel_that_ran_stays_previous_on_the_host_too(self):
        import metal_persist
        good = dict(commit='a' * 40, installedBy='0' * 32, userland=self.current)
        state = {'disk': {'slots': {'current': good, 'previous': dict(commit='f' * 40, installedBy='9' * 32)}}}
        m = SimpleNamespace(STATE=Path('/state'), locked=lambda _: contextlib.nullcontext(),
                            read_json=lambda path: state.get(path.stem),
                            write_json=lambda path, value: state.update({path.stem: value}))
        def flashed(digit, commit, running, version=3, entry='current', answers=True):
            # prepare's own part, with the slots of disk.json as they are.
            token, slots = digit * 32, state['disk']['slots']
            state['run'] = dict(entry=entry, bootedCommit=running)
            context = dict(lease=self.current, manifestVersion=version, **slots)
            build = self.prepared(context, state['run'], token, commit, running if answers else '')
            state[token] = {key: value for key, value in build.items() if key not in ('image', 'baseNoteSha256')}
            lines = self.flash['manifest'](token, build, 1).splitlines()
            self.flash['promoted'](m, token, commit)
            self.assertEqual(state['disk']['slots']['current']['installedBy'], token)
            return lines[6:], state['disk']['slots']['previous']
        named = [b'running ' + hashlib.sha256(metal_persist.slot_note('a' * 40, '0' * 32).encode()).hexdigest().encode()]
        with patch.object(metal_persist, 'read_disk', lambda: state['disk']):
            # N runs and each flash after it is bad: N stays, at the second and the third time too.
            self.assertEqual(flashed('1', 'b' * 40, 'a' * 40), ([], good))
            self.assertEqual(flashed('2', 'c' * 40, 'a' * 40, entry='previous'), (named, good))
            self.assertEqual(flashed('3', 'd' * 40, 'a' * 40, entry='previous'), (named, good))
            # N flashed once more: both slots have its commit, and the serial console says which of them runs.
            self.assertEqual(flashed('4', 'a' * 40, 'a' * 40, entry='previous'), (named, good))
            self.assertEqual(flashed('5', 'e' * 40, 'a' * 40, entry='previous'), (named, good))
            # SSH does not say which kernel runs: the record of the session does.
            self.assertEqual(flashed('8', '8' * 40, 'a' * 40, entry='previous', answers=False), (named, good))
            # Neither says it: no flash, and nothing is written.
            before = json.dumps(state['disk'])
            with self.assertRaisesRegex(ValueError, 'which kernel runs.*Nothing was written'):
                flashed('9', '9' * 40, '', answers=False)
            self.assertEqual((json.dumps(state['disk']), '9' * 32 in state), (before, False))
            # CURRENT runs, a kernel of neither slot runs, or the manager is an older one.
            for digit, running, version in [('6', '8' * 40, 3), ('7', '7' * 40, 3), ('a', None, 2)]:
                slots = dict(state['disk']['slots'])
                running = slots['previous']['commit'] if running is None else running
                self.assertEqual(flashed(digit, digit * 40, running, version), ([], slots['current']))

    def test_a_lost_answer_about_the_running_kernel_is_asked_for_again(self):
        answers = [b'', b'1-2-3\n', b'1-2-3\nBreenix version 1 commit=' + b'a' * 40 + b'\n']
        for given, expected in [(answers, 'a' * 40), ([b''] * 3, '')]:
            guest = Mock(side_effect=[subprocess.CompletedProcess([], 0, answer, b'') for answer in given])
            with self.subTest(expected=expected), patch('time.sleep'):
                self.assertEqual(self.flash['running_commit'](guest), expected)
            self.assertEqual(guest.call_count, 3)

    def prepared(self, context, session, token, commit, running):
        import metal_image
        import metal_persist
        build = dict(profile='production', commit=commit, writablePersistentRoot=True)
        with tempfile.TemporaryDirectory() as root, contextlib.ExitStack() as mocks:
            m = SimpleNamespace(STATE=Path(root), boot_dir=lambda id: Path(root) / 'boots' / id,
                                read_json=lambda path: build if path.name == 'build.json' else session,
                                write_json=lambda path, value: None)
            mocks.enter_context(patch.dict(self.flash['prepare'].__globals__, site=lambda m: context))
            mocks.enter_context(patch.object(metal_image, 'extract_esp', Mock(return_value={})))
            mocks.enter_context(patch.multiple(metal_persist, layout=Mock(), slot_image=Mock(), store_definition=Mock(),
                                               file_facts=Mock(return_value={'size': 99, 'sha256': '3' * 64})))
            return self.flash['prepare'](m, self.trial, token, commit, context['lease'], '', running)

    def prepare_paired(self, mask):
        globals_ = self.flash['prepare'].__globals__
        import metal_image
        import metal_persist

        class Service:
            def __init__(self, root):
                self.STATE = root

            def read_json(self, path):
                return dict(profile='production', commit='2' * 40, writablePersistentRoot=True,
                            **({} if mask is None else {'breenfsIncompat': mask})) if path.name == 'build.json' else {}

            def write_json(self, path, value):
                path.write_text(json.dumps(value))

            def boot_dir(self, id):
                return self.STATE / 'boots' / id

        current = dict(userland=self.current, commit='c' * 40, installedBy='0' * 32)
        with tempfile.TemporaryDirectory() as root, contextlib.ExitStack() as mocks:
            mocks.enter_context(patch.dict(globals_, {
                'site': lambda m: dict(lease=self.current, current=current),
                'prepare_inventory': Mock(),
            }))
            for module, bindings in [
                (metal_image, {'extract_esp': Mock(return_value={})}),
                (metal_persist, {'layout': Mock(return_value={}), 'slot_image': Mock(),
                                 'store_definition': Mock(),
                                 'file_facts': Mock(return_value={'size': 536870912, 'sha256': '3' * 64})})
            ]:
                for name, value in bindings.items():
                    mocks.enter_context(patch.object(module, name, value))
            build = self.flash['prepare'](Service(Path(root)), self.trial, self.token,
                                          self.commit, self.current, '', 'c' * 40, paired=True)
            self.assertEqual(metal_persist.slot_image.call_args.args[4], self.trial)
            self.assertTrue(metal_persist.slot_image.call_args.kwargs['writable_root'])
            self.assertEqual(build['previousRoot'], 'gen-' + self.current)
            for version, rows in [(1, 6), (2, 7)]:
                self.assertEqual(len(self.flash['manifest'](self.token, build, version).splitlines()), rows)

    def test_atomic_host_publication_and_retention_across_cuts(self):
        # A cut before the bput rename preserves the prior committed bytes.
        # Arm and acknowledgement have their own publication points.
        fields = {'size': 99, 'sha256': 'a' * 64, 'baseNoteSha256': 'b' * 64,
                  'commit': self.commit, 'userland': self.trial}
        manifest = self.flash['manifest'](self.token, fields, 2)
        for cut in range(7):
            durable = {'committed': b'old-token\n'}
            writes = 0
            def guest(script, input, timeout):
                nonlocal writes
                self.assertIn('/bin/bput /root/.breenix-flash/', script)
                path = script.split('/root/.breenix-flash/', 1)[1].split()[0]
                if cut == writes:
                    return subprocess.CompletedProcess([], 124, b'', b'cut before rename')
                writes += 1
                durable[path] = input
                if cut == writes:
                    return subprocess.CompletedProcess([], 124, b'', b'cut after rename')
                writes += 1
                return subprocess.CompletedProcess([], 0, b'published\n', b'')

            for name, payload in [('kernel.img', b'trial image'), ('manifest', manifest),
                                  ('committed', (self.token + '\n').encode())]:
                try:
                    self.flash['publish'](guest, name, payload)
                except ValueError:
                    break
            self.assertEqual('kernel.img' in durable, cut >= 1)
            self.assertEqual('manifest' in durable, cut >= 3)
            if 'manifest' in durable:
                self.assertEqual(durable['manifest'], manifest)
            self.assertEqual(durable['committed'], (self.token + '\n').encode() if cut >= 5 else b'old-token\n')

    def test_it_says_which_kernel_came_up_or_that_none_answers(self):
        flash = self.flash['what_came_up'].__globals__
        base, token = 'c' * 40, self.token
        start = 'breenix-manager: started: test\n'
        silent = 'breenix-manager: lab answered: nothing (DHCP gave no address)\n'
        new = f'breenix-manager: live flash: trial {token} {self.commit}\n' \
              f'breenix-manager: live flash: promoted {token} {self.commit}\n'
        again = f'breenix-manager: live flash: promoted {token} {self.commit}\n' \
                f'breenix-manager: booting current {self.commit}\n'
        old = f'breenix-manager: booting current {base}\n'
        refused = 'breenix-manager: live flash refused (0x800000000000000a); booting CURRENT\n'
        init = '[init] log boot-id=4-5-6\n'
        version = lambda commit: f'Breenix version 1 (kernel) (rustc) #1 commit={commit}\n'
        up = lambda commit: '4-5-6\n' + version(commit)
        for name, serial, ssh, outcome, said in [
                ('new', start + new + init, up(self.commit), ('new', self.commit, '4-5-6'), 'new kernel up'),
                ('new without the lab', start + silent + new + init, up(self.commit), ('new', self.commit, '4-5-6'), 'nothing'),
                ('its second start', start + new + start + again + init, up(self.commit), ('new', self.commit, '4-5-6'), ''),
                ('old, an older manager', start + silent + old + init, up(base), ('old', base, '4-5-6'), 'DHCP gave no address'),
                ('old, refused', start + refused + old + init, up(base), ('old', base, '4-5-6'), 'refused (0x8'),
                ('a stale new line', start + new + start + old + init, up(base), ('old', base, '4-5-6'), ''),
                ('new, no serial', '', up(self.commit), ('new', self.commit, '4-5-6'), ''),
                ('old, no serial', '', up(base), ('old', base, '4-5-6'), ''),
                ('another kernel than the serial says', start + new + init, up(base), None,
                 f'started {self.commit}, and the running kernel says that it is {base}'),
                ('another, and no start of init on the serial', start + new, up(base), None,
                 f'started {self.commit}, and the running kernel says that it is {base}'),
                ('new, and no start of init on the serial', start + new, up(self.commit),
                 ('new', self.commit, '4-5-6'), 'new kernel up'),
                ('not restarted', '', '1-2-3\n' + version(base), None, 'shows no choice'),
                ('new and silent', start + new + init, '', None, 'chose the new kernel'),
                ('old and silent', start + refused + old, '', None, 'chose the old kernel, ' + base + ' (live flash refused'),
                ('off', '', '', None, 'shows no choice')]:
            clock = iter(range(0, 10_000, 2))
            guest = lambda script, **_: subprocess.CompletedProcess([], 0, ssh.encode(), b'')
            output = io.StringIO()
            with self.subTest(name), contextlib.redirect_stdout(output), \
                    patch('time.monotonic', lambda: next(clock)), patch('time.sleep'):
                wait = lambda: self.flash['what_came_up'](guest, lambda: serial, token, self.commit, '1-2-3')
                if outcome:
                    self.assertEqual(wait(), outcome)
                    self.assertIn(said, output.getvalue())
                else:
                    with self.assertRaisesRegex(ValueError, 'no answer by SSH|the serial console says') as error:
                        wait()
                    self.assertNotIn('kernel up', output.getvalue())
                    self.assertIn(said, str(error.exception))
                    self.assertLessEqual(next(clock), (flash['UP'] if serial else flash['CHOICE']) + 10)

    def test_a_pair_that_fails_its_check_or_is_silent_stays_as_it_is(self):
        flash = self.flash['run_paired'].__globals__
        current = 'gen-' + self.current
        prior_commit = 'c' * 40
        build = dict(size=16, sha256='a' * 64, baseNoteSha256='b' * 64, commit=self.commit,
                     userland=self.trial, baseCommit=prior_commit, previousRoot=current, image='/file')
        context = dict(lease=self.current, retainedRoots=[current], manifestVersion=2)
        trial_serial = (f'breenix-manager: started: test\n'
                        f'breenix-manager: live flash: trial {self.token} {self.commit}\n'
                        f'breenix-manager: live flash: promoted {self.token} {self.commit}\n'
                        '[init] log boot-id=4-5-6\n')
        rollback_serial = (f'breenix-manager: started: test\n'
                           f'breenix-manager: live flash: rollback {self.token}\n'
                           f'breenix-manager: booting current {prior_commit}\n'
                           '[init] log boot-id=7-8-9\n')
        # answers: SSH answers from a wrong root. silent: SSH never answers. Neither restarts the machine.
        # unaided: an older manager went back to the kernel before the flash by itself.
        for mode, receipted in [('answers', False), ('silent', False), ('unaided', True)]:
            events = []
            phase = 'current'
            serial = ''
            observed_ssh = False
            receipts = []
            def guest(script, **kwargs):
                nonlocal phase, serial
                if script.endswith('/sbin/reboot'):
                    if phase == 'current' and mode == 'unaided':
                        phase = 'post'
                        serial = rollback_serial
                        events.append('initial-reboot')
                    elif phase == 'current':
                        self.assertIn('/var/lib/accounts/pending', script)
                        phase = 'trial'
                        serial = trial_serial
                        events.append('initial-reboot')
                    else:
                        self.fail('a second restart')
                answer = b''
                if script.endswith('/proc/version') and not (phase == 'trial' and mode == 'silent'):
                    answer = {'current': b'1-2-3\n', 'trial': b'4-5-6\n'}.get(phase, b'7-8-9\n')
                return subprocess.CompletedProcess([], 0, answer, b'')

            guest.install_uploader = lambda data: None

            def facts(_):
                nonlocal observed_ssh, phase, serial
                if phase == 'post':
                    observed_ssh = True
                    return '7-8-9', current, 'rw'
                if phase == 'trial':
                    return ('4-5-6', 'gen-wrong', 'rw') if mode == 'answers' else None
                return '1-2-3', current, 'rw'

            def service(_, *words, **kwargs):
                nonlocal phase, serial
                value = b''
                status = 0
                if words[0] == 'python3':
                    command = words[2]
                    if command in ('site', 'prepare', 'record'):
                        value = json.dumps(context if command == 'site' else build).encode()
                    elif command == 'installer':
                        value = b'tool'
                elif words[0] == 'stat':
                    value = b'0'
                elif words[0] == 'test':
                    status = 1
                elif words[0] == 'tail':
                    value = serial
                elif words[0] == 'cat':
                    value = b'inventory'
                elif words[0] == 'tee':
                    self.assertTrue(observed_ssh)
                    receipts.append(json.loads(kwargs['input']))
                    self.assertEqual(receipts[-1]['result'], 'rolled-back')
                    events.append('receipt')
                return subprocess.CompletedProcess([], status, value, b'')

            runner = dict(host_env=lambda: {}, in_metal=service, STATE='/state', TOOLS='/tools',
                          resolve=lambda env, branch: self.commit, build=Mock(return_value=0),
                          paired_tools_commit=lambda: self.commit)
            args = argparse.Namespace(branch=None, sha=None)
            with self.subTest(mode=mode), \
                    tempfile.TemporaryDirectory() as root, contextlib.ExitStack() as mocks:
                writer = Mock()
                patched = {
                    'guest_access': lambda _: contextlib.nullcontext(guest),
                    'guest_facts': facts, 'publish': writer,
                    'stage_pair': lambda *args: dict(carried=[], deletedOnBox=[], onBox=[],
                                                     reclaimed=['gen-' + self.previous]),
                    'tempfile_image': lambda *args: contextlib.nullcontext(None),
                    # The toolchain carry has its own test below.
                    'box_toolchain': lambda *args: None,
                }
                mocks.enter_context(patch.dict(flash, patched))
                for key, value in [('monotonic', Mock(side_effect=range(1000))),
                                   ('time', Mock(side_effect=range(1000, 1100))),
                                   ('strftime', Mock(return_value=self.trial.removesuffix('-metal'))),
                                   ('sleep', Mock())]:
                    mocks.enter_context(patch('time.' + key, value))
                mocks.enter_context(patch('secrets.token_hex', return_value=self.token))
                mocks.enter_context(patch('pathlib.Path.home', return_value=Path(root)))
                self.assertEqual(self.flash['run_paired'](runner, args), 1)
                self.assertEqual(events, ['initial-reboot', *(['receipt'] if receipted else [])])
                self.assertNotIn('committed', [call.args[1] for call in writer.call_args_list])
                for receipt in receipts:
                    self.assertEqual(receipt['tool'], hashlib.sha256(b'tool').hexdigest())
                    self.assertEqual(receipt['toolsCommit'], self.commit)
                    self.assertEqual(receipt['reclaimed'], ['gen-' + self.previous])
                    # remote-upgrade reclamation compares what each deploy kept.
                    self.assertEqual(receipt['retainedRoots'], [current])


class FlashPathTest(unittest.TestCase):
    def test_kernel_flash_uses_ssh_unless_explicitly_in_recovery(self):
        runner = runpy.run_path(str(Path(__file__).resolve().parents[1] / 'scripts/metal/metal-run'))
        scope = runner['install_persistent'].__globals__
        for recovery, live_result, expected in [
                (False, 0, 'live'), (False, 1, 'live'), (True, 1, 'network')]:
            with self.subTest(recovery=recovery, live_result=live_result):
                live = Mock(return_value=live_result)
                network = Mock(return_value=17)
                scope.update(live_flash=live, boot=network)
                args = argparse.Namespace(sha=None, branch=None, rollback=False, inject=None,
                                          kernel_only=True, recovery=recovery, replace_manager=False)
                result = runner['install_persistent'](args)
                self.assertEqual(result, live_result if expected == 'live' else 17)
                self.assertEqual(live.call_count, int(expected == 'live'))
                self.assertEqual(network.call_count, int(expected == 'network'))


    def test_a_prebuilt_kernel_is_flashed_without_a_build(self):
        flash = runpy.run_path(str(Path(__file__).resolve().parents[1] / 'scripts/metal/metal_live_flash.py'))
        calls = []

        def service(env, *words, **options):
            if 'prepare' in words:
                calls.append(words[words.index('prepare') + 1:][0:3:2])
                raise ValueError('prepared')
            return subprocess.CompletedProcess([], 0, '{"lease": "20261103T000000Z-metal"}', '')

        @contextlib.contextmanager
        def access(context):
            yield lambda script, **options: subprocess.CompletedProcess([], 0, b'1-2-3\n', b'')

        def unexpected(*words, **options):
            self.fail('the machine waited for a build or a branch')
        # The build container's git: this kernel's commit needs no programs.
        git = lambda env, *words, **options: subprocess.CompletedProcess([], 0, '[package]\nname = "kernel"\n', '')
        runner = dict(host_env=lambda: dict(BUILD_REPO='/repo'), in_metal=service, in_build=git, STATE='/state',
                      TOOLS='/tools', build=unexpected, resolve=unexpected, verify_target=unexpected,
                      kernel_prebuilt=lambda name, sha: (Path('/payload') / name, 'a' * 40),
                      stage_prebuilt=lambda env, source, boot: calls.append((boot, source)))
        args = SimpleNamespace(sha=None, branch=None, inject=None, prebuilt='ID')
        with tempfile.TemporaryDirectory() as home, patch.dict(flash['run'].__globals__, guest_access=access), \
                patch.object(Path, 'home', return_value=Path(home)), contextlib.redirect_stderr(io.StringIO()) as error:
            self.assertEqual(flash['run'](runner, args), 1)
        self.assertIn('prepared', error.getvalue())
        (boot, source), prepared = calls
        self.assertEqual((source, prepared), (Path('/payload/ID'), (boot, 'a' * 40)))

    def test_ssh_health_uses_privileged_pid1_inspection(self):
        module = runpy.run_path(str(Path(__file__).resolve().parents[1] / 'scripts/metal/metal_live_flash.py'))
        shell = r"""
            readlink() { return 1; }
            sudo() {
                test "$*" = '-n /bin/readlink /proc/1/exe' || return 1
                printf '%s\n' "$PID1"
            }
            cat() { printf '%s\n' '12-34-56'; }
        """
        for executable in ('/sbin/init', '/sbin/init (deleted)', '/bin/sh'):
            with self.subTest(executable=executable):
                result = subprocess.run(['sh', '-c', shell + module['HEALTH']],
                                        env={'PID1': executable}, capture_output=True, text=True)
                self.assertEqual(result.returncode, int(executable == '/bin/sh'))
                self.assertEqual(result.stdout, '' if executable == '/bin/sh' else '12-34-56\n')


    def test_firmware_cold_reset_keeps_the_persistent_lease_through_off(self):
        path = Path(__file__).resolve().parents[1] / 'scripts/metal/metal-boot'
        boot = runpy.run_path(str(path))
        driver = boot['Driver'].__new__(boot['Driver'])
        driver.args = argparse.Namespace(payload='persistent')
        driver.kernel_started = None
        driver.migration_phase = None
        driver.requested_reset_at = None
        driver.seen = {'live-flash-trial', 'manager-slot'}
        driver.event = Mock()
        driver.on_slot_line = Mock()
        driver.on_slot_boot = Mock()
        driver.t0 = 1
        driver.power_seen_on = True
        driver.bmc_lock = threading.Lock()
        driver.on_manager_line(
            'breenix-manager: live flash: candidate returned (0x8000000000000003); restarting',
            observed_at=100, seconds=99)
        driver.bmc_events = [{'t': 105, 'power': 'Off'}]
        driver.pump_bmc()
        self.assertEqual(driver.requested_reset_at, 100)
        self.assertNotIn('manager-slot', driver.seen)
        driver.seen.discard('live-flash-reset')
        driver.bmc_events = [{'t': 200, 'power': 'Off'}]
        with self.assertRaises(boot['Finish']):
            driver.pump_bmc()

    def test_service_commands_accept_input_without_inheriting_stdin(self):
        # The paired deploy sends the `have` list to `metal_live_flash.py objects`
        # and the receipt to `tee` with input=. Only the incus command is swapped
        # for cat, so the real subprocess.run checks the keyword arguments.
        runner = runpy.run_path(str(Path(__file__).resolve().parents[1] / 'scripts/metal/metal-run'))
        real = subprocess.run
        seen = []

        def run(command, **options):
            self.assertEqual(command[:5], ['sudo', '-n', 'incus', 'exec', 'metal'])
            seen.append(options.get('stdin', 'absent'))
            return real(['cat'], **options)

        with patch.object(subprocess, 'run', run):
            result = runner['in_metal']({'METAL_INSTANCE': 'metal'}, 'cat', input=b'ab\n',
                                        capture_output=True, check=True)
            self.assertEqual(result.stdout, b'ab\n')
            quiet = runner['in_metal']({'METAL_INSTANCE': 'metal'}, 'cat', capture_output=True, check=True)
            self.assertEqual(quiet.stdout, b'')
        self.assertEqual(seen, ['absent', subprocess.DEVNULL])

    def test_paired_tools_build_pushes_only_stub_sources_that_resolve(self):
        # metal-deploy packs the stub with tar -h, which keeps a dangling link
        # as a link, and `incus file push` of that link fails. That stopped the
        # paired deploy of 3a903a57 before it reached the box: #3291 moved the
        # SipHash source that efi-stub/src/breenfs_siphash.rs links to.
        path = Path(__file__).resolve().parents[1] / 'scripts/metal/metal-run'
        loader = importlib.machinery.SourceFileLoader('metal_run', str(path))
        runner = importlib.util.module_from_spec(importlib.util.spec_from_loader(loader.name, loader))
        loader.exec_module(runner)
        env = dict(BUILD_ROOT='/fixture', BUILD_INSTANCE='builder', METAL_INSTANCE='service',
                   BUILD_REPO='/repo', BUILD_RUST_FORK='/rust', BUILD_CACHE='/cache')
        pushed = []

        def incus(*words, **options):
            if words[:2] == ('file', 'push'):
                pushed.append(Path(words[2]))
            return subprocess.CompletedProcess(words, 0)

        done = lambda *words, **options: subprocess.CompletedProcess(words, 0)
        sender = Mock(stdout=Mock(), wait=Mock(return_value=0))
        with patch.object(runner, 'host_env', return_value=env), \
             patch.object(runner, 'in_build', done), patch.object(runner, 'in_metal', done), \
             patch.object(runner, 'incus', incus), \
             patch.object(runner.subprocess, 'Popen', return_value=sender), \
             patch.object(runner.subprocess, 'run', return_value=subprocess.CompletedProcess([], 0)):
            self.assertEqual(runner.build('20261128T000000Z-metal', 'a' * 40, live=True, paired_tools=True), 0)
        stub = [path for path in pushed if 'efi-stub' in path.parts]
        self.assertLessEqual({'breenfs_siphash.rs', 'ascii-20-regular.bin'}, {path.name for path in stub})
        self.assertEqual([str(path) for path in pushed if not path.is_file()], [])

    def test_stub_manifest_resolves_outside_a_checkout(self):
        # metal-build compiles the stub from the copy metal-run pushes (stub_sources),
        # outside a checkout, and cargo loads the manifest of each path dependency,
        # dev-dependencies included. A path that leaves the stub directory stopped
        # 6ad166f8's paired build at the stub: "failed to read /libs/libbreenix/Cargo.toml".
        import tomllib
        stub = Path(__file__).resolve().parents[1] / 'scripts/metal/efi-stub'
        manifest = tomllib.loads((stub / 'Cargo.toml').read_text())
        tables = [manifest] + list(manifest.get('target', {}).values())
        outside = []
        for table in tables:
            for section in ('dependencies', 'dev-dependencies', 'build-dependencies'):
                for name, spec in table.get(section, {}).items():
                    if isinstance(spec, dict) and 'path' in spec:
                        resolved = (stub / spec['path']).resolve()
                        if not resolved.is_relative_to(stub.resolve()):
                            outside.append(f'{section}.{name} = {spec["path"]}')
        self.assertEqual(outside, [])

    def staged_devbox(self, root, toolchain_id='x86_64-a763a7dd-911c2af6'):
        # scripts/devbox/toolchain.py's layout: <out>/<id>/MANIFEST.json and the
        # version's runtime copy in <out>/../runtime/<id>.
        version = Path(root) / 'toolchain' / toolchain_id
        runtime = Path(root) / 'runtime' / toolchain_id
        (version / 'bin').mkdir(parents=True)
        runtime.mkdir(parents=True)
        files = {'bin/rustc': b'\x7fELF rustc', 'bin/cargo': b'\x7fELF cargo'}
        rows = {}
        for name, data in files.items():
            (version / name).write_bytes(data)
            rows[name] = dict(mode='0755', sha256=hashlib.sha256(data).hexdigest(), size=len(data))
        runtime_rows = {}
        for name, data in (('ld-breenix.so', b'\x7fELF loader'), ('libc.so', b'\x7fELF libc')):
            (runtime / name).write_bytes(data)
            (runtime / name).chmod(0o755)
            runtime_rows['/lib/' + name] = dict(mode='0755', sha256=hashlib.sha256(data).hexdigest(), size=len(data))
        manifest = dict(id=toolchain_id, fork_commit='a763a7dd' + '0' * 32, files=rows, runtime=runtime_rows)
        (version / 'MANIFEST.json').write_text(json.dumps(manifest, indent=2, sort_keys=True) + '\n')
        return version

    def test_paired_root_build_carries_the_staged_devbox_version(self):
        # metal-build writes an E6 root's toolchain selection and runtime only when
        # BREENIX_E6_DEVBOX names a staged version it can read. It runs in the build
        # container through incus exec, which passes no environment, so the paired
        # deploy built a root without them and metal_live_flash refused it.
        path = Path(__file__).resolve().parents[1] / 'scripts/metal/metal-run'
        loader = importlib.machinery.SourceFileLoader('metal_run', str(path))
        runner = importlib.util.module_from_spec(importlib.util.spec_from_loader(loader.name, loader))
        loader.exec_module(runner)
        env = dict(BUILD_ROOT='/fixture', BUILD_INSTANCE='builder', METAL_INSTANCE='service',
                   BUILD_REPO='/repo', BUILD_RUST_FORK='/rust', BUILD_CACHE='/cache')
        with tempfile.TemporaryDirectory() as root:
            version = self.staged_devbox(root)
            (Path(root) / 'clear.sha256').write_text('receipt')
            (Path(root) / 'clear').write_bytes(b'program')
            for paired_tools, replace_usr in ((False, False), (True, False), (False, True)):
                with self.subTest(paired_tools=paired_tools, replace_usr=replace_usr):
                    pushed, commands = [], []

                    def incus(*words, **options):
                        if words[:2] == ('file', 'push'):
                            pushed.append(words[2:])
                        return subprocess.CompletedProcess(words, 0)

                    def in_build(env, *words, **options):
                        commands.append(words)
                        return subprocess.CompletedProcess(words, 0)

                    done = lambda *words, **options: subprocess.CompletedProcess(words, 0)
                    sender = Mock(stdout=Mock(), wait=Mock(return_value=0))
                    with patch.dict(os.environ, BREENIX_E6_DEVBOX=str(version), BREENIX_DEV_BASE=root), \
                         patch.object(runner.runpy, 'run_path', return_value={'preempt': Mock()}), \
                         patch.object(runner, 'host_env', return_value=env), \
                         patch.object(runner, 'in_build', in_build), patch.object(runner, 'in_metal', done), \
                         patch.object(runner, 'incus', incus), \
                         patch.object(runner.subprocess, 'Popen', return_value=sender), \
                         patch.object(runner.subprocess, 'run', return_value=subprocess.CompletedProcess([], 0)):
                        self.assertEqual(runner.build('20261128T000000Z-metal', 'a' * 40, live=not replace_usr,
                                                      paired_tools=paired_tools, replace_usr=replace_usr), 0)
                    tools = '/fixture/breenix-metal-20261128t000000z-metal-tools'
                    remote = f'{tools}/devbox/toolchain/{version.name}'
                    build = next(words for words in commands if f'{tools}/metal-build' in words)
                    carried = [words[-1] for words in pushed if '/devbox/' in words[-1]]
                    # When the deploy commit is the tools commit, run_paired makes one build,
                    # with paired_tools set, and that build's root is the pair's root: f07c74d9's
                    # deploy skipped the version there and prepare refused the root.
                    self.assertEqual(sorted(carried), sorted([
                        f'builder{remote}/MANIFEST.json',
                        f'builder{tools}/devbox/runtime/{version.name}/ld-breenix.so',
                        f'builder{tools}/devbox/runtime/{version.name}/libc.so']))
                    # verify_retained_runtime checks each runtime file's mode as well as its digest.
                    runtime = [words for words in pushed if '/devbox/runtime/' in words[-1]]
                    self.assertTrue(all(words[:2] == ('--mode', '0755') for words in runtime), runtime)
                    self.assertEqual(build[:2], ('env', f'BREENIX_E6_DEVBOX={remote}'))
                    self.assertIn(f'BREENIX_DEV_BASE={tools}', build)
                    self.assertEqual('BREENIX_REPLACE_USR=1' in build, replace_usr)
                    for name in ('btest', 'btest.sha256', 'clear', 'clear.sha256'):
                        self.assertIn((str(Path(root) / name), f'builder{tools}/{name}'), pushed)

    def test_paired_deploy_installs_the_selected_toolchain_version_once(self):
        # paired verify reads /opt/breenix/rust/<id>/MANIFEST.json for the version the
        # draft selects, so the version must be in shared /opt before staging. A version
        # already there is checked and not overwritten.
        tools = Path(__file__).resolve().parents[1] / 'scripts/metal'
        sys.path.insert(0, str(tools))
        self.addCleanup(sys.path.remove, str(tools))
        install = runpy.run_path(str(tools / 'metal_live_flash.py')).get('install_toolchain')
        self.assertIsNotNone(install, 'metal_live_flash has no install_toolchain')
        with tempfile.TemporaryDirectory() as root:
            version = self.staged_devbox(root)
            place = f'/opt/breenix/rust/{version.name}'
            local = {f'{place}/{path.relative_to(version)}': path.read_bytes()
                     for path in version.rglob('*') if path.is_file()}
            guard = 'test "$(cat /run/breenix/boot-id)" = 1-2-3 && '
            changed = dict(local, **{f'{place}/bin/cargo': b'other'})
            for name, box, uploads in (('absent', {}, 1), ('present', dict(local), 0),
                                       ('differs', changed, None), ('interrupted', {}, 'cut')):
                with self.subTest(name):
                    sent = []

                    def under(prefix):
                        return [path for path in box if path.startswith(prefix + '/')]

                    def guest(script, timeout=12, **kwargs):
                        self.assertTrue(script.startswith(guard), script)
                        words = shlex.split(script[len(guard):])
                        done = subprocess.CompletedProcess(words, 0, b'', b'')
                        if words[:2] == ['test', '-e']:
                            return subprocess.CompletedProcess(words, 0 if under(words[2]) else 1, b'', b'')
                        if words[:3] == ['sudo', '-n', '/bin/sha256sum']:
                            missing = [path for path in words[3:] if path not in box]
                            out = ''.join(f'{hashlib.sha256(box[path]).hexdigest()}  {path}\n'
                                          for path in words[3:] if path in box)
                            return subprocess.CompletedProcess(words, 1 if missing else 0, out.encode(), b'')
                        if words[:4] == ['sudo', '-n', '/bin/rm', '-rf'] and len(words) == 5:
                            for path in under(words[4]):
                                del box[path]
                            return done
                        if words[:3] == ['sudo', '-n', '/bin/mv'] and len(words) == 5:
                            source, destination = words[3:]
                            if under(destination) or not under(source):
                                return subprocess.CompletedProcess(words, 1, b'', b'mv refused')
                            for path in under(source):
                                box[destination + path[len(source):]] = box.pop(path)
                            return done
                        raise AssertionError(f'unexpected guest command {script!r}')

                    def upload(source, remote, cut=False):
                        sent.append((Path(source), remote))
                        files = sorted(path for path in Path(source).rglob('*') if path.is_file())
                        for path in files[:1] if cut else files:
                            box[f'{remote}/{path.relative_to(source)}'] = path.read_bytes()
                        if cut:
                            raise subprocess.CalledProcessError(255, 'bsync')

                    guest.upload = upload
                    if uploads is None:
                        with self.assertRaisesRegex(ValueError, 'differs'):
                            install(guest, guard, version)
                        self.assertEqual(sent, [])
                        continue
                    if uploads == 'cut':
                        # An upload that stops part way leaves the version's place empty,
                        # and the next deploy replaces the partial copy.
                        guest.upload = lambda source, remote: upload(source, remote, cut=True)
                        with self.assertRaises(subprocess.CalledProcessError):
                            install(guest, guard, version)
                        self.assertTrue(box)
                        self.assertEqual(under(place), [])
                        guest.upload = upload
                        uploads = 2
                    self.assertEqual(install(guest, guard, version), version.name)
                    self.assertEqual([source for source, _ in sent], [version] * uploads)
                    # Each upload goes to a private name beside the version, not to its place.
                    self.assertTrue(all(remote != place and remote.startswith('/opt/breenix/rust/.')
                                        for _, remote in sent), sent)
                    self.assertEqual(box, local)

    def test_paired_deploy_without_a_named_version_keeps_the_box_toolchain(self):
        # DEV-385(3)(i): with no BREENIX_E6_DEVBOX the deploy reads the version the running
        # root selects, and the runtime its manifest lists, into the staged layout, so the
        # build's toolchain.py release checks them against the commit's E6 pins.
        tools = Path(__file__).resolve().parents[1] / 'scripts/metal'
        sys.path.insert(0, str(tools))
        self.addCleanup(sys.path.remove, str(tools))
        carry = runpy.run_path(str(tools / 'metal_live_flash.py')).get('box_toolchain')
        self.assertIsNotNone(carry, 'metal_live_flash has no box_toolchain')
        with tempfile.TemporaryDirectory() as root:
            staged = self.staged_devbox(Path(root) / 'staged')
            runtime = staged.parent.parent / 'runtime' / staged.name
            box = {'/usr/lib/breenix/rust-current': (staged.name + '\n').encode(),
                   f'/opt/breenix/rust/{staged.name}/MANIFEST.json': (staged / 'MANIFEST.json').read_bytes(),
                   '/lib/ld-breenix.so': (runtime / 'ld-breenix.so').read_bytes(),
                   '/lib/libc.so': (runtime / 'libc.so').read_bytes()}
            guard = 'test "$(cat /run/breenix/boot-id)" = 1-2-3 && '
            # Only a confirmed absence means "no selection"; a selection that cannot be
            # read (SSH failure, the boot ID guard) stops the deploy.
            for name, files, expected in (('selected', box, 'carried'),
                                          ('no selection', {}, None),
                                          ('unreadable selection', box, 'could not read'),
                                          ('changed runtime', dict(box, **{'/lib/libc.so': b'other'}), 'differs')):
                with self.subTest(name):
                    read = []

                    def guest(script, **kwargs):
                        self.assertTrue(script.startswith(guard), script)
                        command = script[len(guard):]
                        if 'rust-current' in command:
                            read.append('/usr/lib/breenix/rust-current')
                            if name == 'unreadable selection':
                                return subprocess.CompletedProcess([], 255, b'', b'Connection refused')
                            selection = files.get('/usr/lib/breenix/rust-current')
                            return subprocess.CompletedProcess(
                                [], 0, b'BREENIX-NO-SELECTION\n' if selection is None else selection, b'')
                        path = shlex.split(command)[-1]
                        read.append(path)
                        if path not in files:
                            return subprocess.CompletedProcess([], 1, b'', b'No such file')
                        return subprocess.CompletedProcess([], 0, files[path], b'')

                    directory = Path(root) / name.replace(' ', '-')
                    directory.mkdir()
                    if expected in ('differs', 'could not read'):
                        with self.assertRaisesRegex(ValueError, expected):
                            carry(guest, guard, directory)
                        continue
                    version = carry(guest, guard, directory)
                    if expected is None:
                        self.assertIsNone(version)
                        self.assertEqual(read, ['/usr/lib/breenix/rust-current'])
                        continue
                    self.assertEqual(version, directory / 'toolchain' / staged.name)
                    self.assertEqual((version / 'MANIFEST.json').read_bytes(), (staged / 'MANIFEST.json').read_bytes())
                    for library in ('ld-breenix.so', 'libc.so'):
                        copied = directory / 'runtime' / staged.name / library
                        self.assertEqual(copied.read_bytes(), (runtime / library).read_bytes())
                        self.assertEqual(copied.stat().st_mode & 0o7777, 0o755)


if __name__ == '__main__':
    unittest.main()
