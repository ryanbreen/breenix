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
        # remote-upgrade's broken and probe-failure faults run on the paired deploy.
        for inject in ('paired-no-commit', 'upgrade-no-ssh', 'upgrade-service-down'):
            with self.subTest(inject=inject):
                live.reset_mock()
                args = parser.parse_args(['install-persistent', '--paired', '--inject', inject])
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

    def test_the_service_down_fault_replaces_only_the_candidate_daemon(self):
        # remote-upgrade probe-failure: the candidate boots to init and its console, and
        # its SSH daemon cannot run. A changed digest makes apply replace the box's copy.
        import metal_root
        mke2fs, = metal_root.require_e2fsprogs('mke2fs')
        with tempfile.TemporaryDirectory() as root:
            tree, inputs, before, after = (Path(root) / part for part in ('tree', 'inputs', 'before', 'after'))
            for part in (inputs, before, after):
                part.mkdir()
            for path in ('sbin/init', 'usr/sbin/sshd'):
                (tree / path).parent.mkdir(parents=True, exist_ok=True)
                (tree / path).write_bytes(b'\x7fELF ' + path.encode())
                (tree / path).chmod(0o755)
            subprocess.run([mke2fs, '-q', '-t', 'ext2', '-d', str(tree), str(inputs / 'ext2.img'), '4M'],
                           check=True)
            self.flash['prepare_inventory'](before, inputs)
            self.flash['disable_daemon'](inputs / 'ext2.img', after)
            self.flash['prepare_inventory'](after, inputs)
            rows = [{line.split('\t')[0]: line.rstrip('\n').split('\t')
                     for line in (stage / 'inventory.tsv').read_text().splitlines()} for stage in (before, after)]
            daemon = b'/usr/sbin/sshd'.hex()
            self.assertEqual({k: v for k, v in rows[0].items() if k != daemon},
                             {k: v for k, v in rows[1].items() if k != daemon})
            old, new = rows[0][daemon], rows[1][daemon]
            fault = self.flash['SERVICE_DOWN']
            self.assertEqual((new[1], new[2], new[3], new[4]), ('reg', old[2], '0', '0'))
            self.assertEqual((int(new[6]), new[8]), (len(fault), hashlib.sha256(fault).hexdigest()))
            self.assertFalse(fault.startswith(b'\x7fELF') or fault.startswith(b'#!'))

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
                                          self.commit, self.current, False, '', paired=True)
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

    def test_reset_request_is_bound_to_an_unacknowledged_persistent_lease(self):
        class Service:
            def __init__(self, root, lease):
                self.STATE = root
                self.lease = lease

            def locked(self, name):
                return contextlib.nullcontext()

            def read_lease(self):
                return self.lease

            def read_json(self, path):
                return json.loads(path.read_text()) if path.is_file() else None

            def write_json(self, path, value):
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(json.dumps(value))

            def boot_dir(self, id):
                return self.STATE / 'boots' / id

            def now(self):
                return 100

        with tempfile.TemporaryDirectory() as root:
            service = Service(Path(root), dict(id=self.current, state='powered', kind='persistent'))
            record = self.flash['record_path'](service, self.token)
            entry = dict(lease=self.current, paired=True, status='trial', armedAt=10)
            service.write_json(record, entry)
            request = self.flash['request_reset']
            with self.assertRaises(ValueError):
                request(service, self.previous, self.token)
            request(service, self.current, self.token)
            self.assertEqual(service.read_json(service.boot_dir(self.current) / 'paired-reset.json')['token'],
                             self.token)
            service.write_json(record, dict(entry, status='acknowledged'))
            with self.assertRaises(ValueError):
                request(service, self.current, self.token)

    def test_failed_trials_do_not_acknowledge_and_return_only_after_rollback(self):
        flash = self.flash['run_paired'].__globals__
        current = 'gen-' + self.current
        prior_commit = 'c' * 40
        build = dict(size=16, sha256='a' * 64, baseNoteSha256='b' * 64, commit=self.commit,
                     userland=self.trial, baseCommit=prior_commit, previousRoot=current, image='/file')
        context = dict(lease=self.current, retainedRoots=[current], manifestVersion=2)
        trial_serial = (f'breenix-manager: started: test\n'
                        f'breenix-manager: live flash: trial {self.token} {self.commit}\n'
                        '[init] log boot-id=4-5-6\n')
        rollback_serial = (f'breenix-manager: started: test\n'
                           f'breenix-manager: live flash: rollback {self.token}\n'
                           f'breenix-manager: booting current {prior_commit}\n'
                           '[init] log boot-id=7-8-9\n')
        # DEV-385(3)(ii): remote-upgrade's broken and probe-failure cases drive the paired
        # deploy. A broken loader rolls back without help; a candidate without a working
        # SSH daemon boots without answering SSH, so the host resets it. A fault's trial stays
        # unacknowledged, and a fault trial that answers SSH fails the deploy.
        #   mode: answers (SSH, wrong root), silent (no SSH), unaided (manager rolls back),
        #   late (manager rolled back, SSH only after the host's reset), verified (the trial
        #   passes confirmation), unhealthy (authenticated, PID 1 check fails), dropped (the
        #   trial printed its boot ID, then the connection dropped), hung (a session to the
        #   running candidate timed out), racy (the recovered system answers SSH before its
        #   boot ID reaches the serial snapshot).
        # Expected: return code, events after the initial reboot, trial answered, rollback
        # forced by the host, unanswered attempts after the reboot, attempts while the
        # candidate ran.
        cases = [
            (None, 'answers', 1, ['guarded-reboot'], True, True, False, False),
            (None, 'silent', 1, ['lease-reset'], False, True, True, True),
            ('upgrade-service-down', 'silent', 0, ['lease-reset'], False, True, True, True),
            ('upgrade-no-ssh', 'unaided', 0, [], False, False, True, False),
            ('upgrade-no-ssh', 'late', 0, ['lease-reset'], False, False, True, False),
            ('upgrade-service-down', 'answers', 1, ['guarded-reboot'], True, True, False, False),
            ('upgrade-service-down', 'verified', 1, ['guarded-reboot'], True, True, False, False),
            ('upgrade-service-down', 'unhealthy', 1, ['lease-reset'], True, True, False, False),
            ('upgrade-service-down', 'dropped', 1, ['lease-reset'], True, True, False, False),
            ('upgrade-service-down', 'hung', 1, ['lease-reset'], True, True, False, False),
            ('upgrade-no-ssh', 'racy', 0, [], False, False, False, False),
        ]
        for inject, mode, code, steps, answered, forced, unanswered, during in cases:
            events = []
            phase = 'current'
            serial = ''
            observed_ssh = False
            receipts = []
            prepared = []
            def guest(script, **kwargs):
                nonlocal phase, serial
                if script.endswith('/sbin/reboot'):
                    if phase == 'current' and mode in ('unaided', 'late', 'racy'):
                        phase = 'post'
                        serial = '' if mode == 'racy' else rollback_serial
                        events.append('initial-reboot')
                    elif phase == 'current':
                        self.assertIn('/var/lib/accounts/pending', script)
                        phase = 'trial'
                        serial = trial_serial
                        events.append('initial-reboot')
                    else:
                        self.assertIn('= 4-5-6', script)
                        phase = 'rollback'
                        serial += rollback_serial
                        events.append('guarded-reboot')
                return subprocess.CompletedProcess([], 0, b'', b'')

            guest.install_uploader = lambda data: None

            def facts(_):
                nonlocal observed_ssh, phase, serial
                if phase == 'post' and mode == 'racy':
                    # The recovered system answers; its manager lines reach the serial
                    # capture only after this iteration's snapshot.
                    phase, serial, observed_ssh = 'rollback', rollback_serial, True
                    return '7-8-9', current, 'rw'
                if phase == 'post':
                    # The machine is in POST, or its recovered system's SSH is late:
                    # this attempt gets no answer.
                    if mode == 'unaided':
                        phase = 'rollback'
                    return None
                if phase == 'rollback':
                    observed_ssh = True
                    return '7-8-9', current, 'rw'
                if phase == 'trial':
                    if mode in ('answers', 'verified'):
                        return '4-5-6', 'gen-wrong' if mode == 'answers' else 'gen-' + self.trial, 'rw'
                    return None
                return '1-2-3', current, 'rw'

            def probe(_):
                if mode == 'unhealthy' and phase == 'trial':
                    return 1, '4-5-6', None
                if mode == 'dropped' and phase == 'trial':
                    return 255, '4-5-6', None
                if mode == 'hung' and phase == 'trial':
                    return 124, None, None
                found = facts(_)
                return (0, found[0], found) if found else (255, None, None)

            def service(_, *words, **kwargs):
                nonlocal phase, serial
                value = b''
                status = 0
                if words[0] == 'python3':
                    command = words[2]
                    if command == 'prepare':
                        prepared.append(words[3:])
                    if command in ('site', 'prepare', 'record'):
                        value = json.dumps(context if command == 'site' else build).encode()
                    elif command == 'installer':
                        value = b'tool'
                    elif command == 'paired-reset':
                        events.append('lease-reset')
                        phase = 'rollback'
                        serial += rollback_serial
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
            args = argparse.Namespace(branch=None, sha=None, inject=inject)
            with self.subTest(inject=inject, mode=mode), \
                    tempfile.TemporaryDirectory() as root, contextlib.ExitStack() as mocks:
                writer = Mock()
                patched = {
                    'guest_access': lambda _: contextlib.nullcontext(guest),
                    'guest_facts': facts, 'trial_probe': probe, 'publish': writer,
                    'stage_pair': lambda *args: dict(carried=[], deletedOnBox=[], onBox=[],
                                                     reclaimed=['gen-' + self.previous]),
                    'tempfile_image': lambda *args: contextlib.nullcontext(None),
                    # The toolchain carry has its own test below.
                    'box_toolchain': lambda *args: None,
                    'DEADLINE': 20,
                }
                if mode == 'verified':
                    patched['confirmed_pair'] = lambda *args: True
                mocks.enter_context(patch.dict(flash, patched))
                for key, value in [('monotonic', Mock(side_effect=range(100))),
                                   ('time', Mock(side_effect=range(1000, 1100))),
                                   ('strftime', Mock(return_value=self.trial.removesuffix('-metal'))),
                                   ('sleep', Mock())]:
                    mocks.enter_context(patch('time.' + key, value))
                mocks.enter_context(patch('secrets.token_hex', return_value=self.token))
                mocks.enter_context(patch('pathlib.Path.home', return_value=Path(root)))
                # An undamaged candidate that rolls back is a failed deploy; a fault's
                # rollback is the expected outcome unless its trial answered SSH.
                self.assertEqual(self.flash['run_paired'](runner, args), code)
                self.assertEqual(events, ['initial-reboot', *steps, 'receipt'])
                self.assertNotIn('committed', [call.args[1] for call in writer.call_args_list])
                broken, options = prepared[0][4], list(prepared[0][6:])
                self.assertEqual(broken, str(int(inject == 'upgrade-no-ssh')))
                self.assertEqual(options, ['--paired'] + (['--service-down'] if inject == 'upgrade-service-down'
                                                          else []))
                # The suite builds its S21 receipts from these: when the reboot and the
                # rollback began, and the SSH attempts that got no answer, in total and while
                # the candidate ran.
                receipt = receipts[0]
                self.assertEqual(receipt['inject'], inject)
                self.assertEqual(receipt['trialAnswered'], answered)
                self.assertEqual(receipt['unansweredSsh'] >= 1, unanswered)
                self.assertEqual(receipt['candidateUnanswered'] >= 1, during)
                self.assertLessEqual(receipt['candidateUnanswered'], receipt['unansweredSsh'])
                # A rollback the manager began itself is timed from the reboot request.
                self.assertEqual(receipt['rollbackAt'] > receipt['rebootAt'], forced)
                self.assertLessEqual(receipt['rebootAt'], receipt['rollbackAt'])
                self.assertEqual(receipt['tool'], hashlib.sha256(b'tool').hexdigest())
                self.assertEqual(receipt['toolsCommit'], self.commit)
                self.assertEqual(receipt['reclaimed'], ['gen-' + self.previous])
                # remote-upgrade reclamation compares what each deploy kept.
                self.assertEqual(receipt['retainedRoots'], [current])

    def test_the_candidate_runs_only_until_another_selection(self):
        running = self.flash['candidate_running']
        trial = (f'breenix-manager: live flash: trial {self.token} {self.commit}\n'
                 '[init] log boot-id=4-5-6\n')
        self.assertTrue(running(trial, self.token))
        # SOL lost the next manager start: the rollback or CURRENT selection still ends the trial.
        for after in (f'breenix-manager: live flash: rollback {self.token}\n',
                      'breenix-manager: booting current ' + self.commit + '\n',
                      'breenix-manager: live flash: candidate returned (0x1); restarting\n',
                      'breenix-manager: started: test\n'):
            with self.subTest(after=after):
                self.assertFalse(running(trial + after, self.token))

    def test_forced_rollback_waits_for_both_halves_of_the_old_pair(self):
        for trial_boot in (None, '4-5-6'):
            with self.subTest(trial_boot=trial_boot):
                rollback = (
                    'breenix-manager: started: test\n'
                    f'breenix-manager: live flash: rollback {self.token}\n'
                    f'breenix-manager: booting current {self.commit}\n'
                    '[init] log boot-id=7-8-9\n'
                )
                facts = Mock(side_effect=[('7-8-9', 'gen-' + self.trial, 'rw'),
                                          ('7-8-9', 'gen-' + self.current, 'rw')])
                read_serial = Mock(side_effect=['', rollback, rollback])
                reboot = Mock()
                reset = Mock()
                with patch('time.monotonic', side_effect=range(30)), patch('time.sleep'):
                    self.assertEqual(self.flash['force_rollback'](
                        self.token, '1-2-3', trial_boot, self.commit, 'gen-' + self.current,
                        read_serial, facts, reboot, reset), '7-8-9')
                self.assertEqual(facts.call_count, 2)
                if trial_boot:
                    reboot.assert_called_once_with(trial_boot)
                    reset.assert_not_called()
                else:
                    reboot.assert_not_called()
                    reset.assert_called_once_with(self.token)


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
        runner = dict(host_env=dict, in_metal=service, STATE='/state', TOOLS='/tools', build=unexpected,
                      resolve=unexpected, verify_target=unexpected,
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
        for executable in ('/sbin/init', '/bin/sh'):
            with self.subTest(executable=executable):
                result = subprocess.run(['sh', '-c', shell + module['HEALTH']],
                                        env={'PID1': executable}, capture_output=True, text=True)
                self.assertEqual(result.returncode, int(executable != '/sbin/init'))
                self.assertEqual(result.stdout, '12-34-56\n' if executable == '/sbin/init' else '')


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
        self.assertIn('breenfs_siphash.rs', [path.name for path in stub])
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
