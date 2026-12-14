"""Exercise the actual install driver's S21 verification and rollback control flow."""
import io
from pathlib import Path
import runpy
import sys
from types import SimpleNamespace
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import metal_tools_test as existing
from metal_persistent_test import disk_read_result, persistent_disk_records
import metal_live_flash  # noqa: E402
import metal_persist  # noqa: E402
import metal_score  # noqa: E402


class UpgradeSuiteStop(unittest.TestCase):
    def test_requested_stop_waits_for_finalization_and_other_failures_remain_errors(self):
        module = runpy.run_path(str(Path(__file__).resolve().parents[1] / 'scripts/metal/upgrade_suite.py'))
        suite = module['UpgradeSuite'].__new__(module['UpgradeSuite'])
        suite.active = 'own-boot'
        suite.console = None
        suite.host = {'command': lambda _: SimpleNamespace(returncode=0), '__file__': '/tmp/server-suite'}
        reads = iter(['', '143', 'finished', '143'])
        suite.read = lambda *args, **kwargs: next(reads)
        with patch.object(module['time'], 'sleep'):
            suite.stop()
        self.assertIsNone(suite.active)
        # A boot that ended after a lost console (capture-incomplete, 137) is not a clean stop.
        suite.active = 'own-boot'
        reads = iter(['finished', '137'])
        with self.assertRaisesRegex(ValueError, '137'):
            suite.stop()
        # The audit keeps the console-gap and capture-incomplete events the driver writes.
        events = [dict(event=name) for name in ('console-gap-start', 'console-gap-end', 'capture-incomplete',
                                                'console-gap', 'power-on')]
        self.assertEqual([event['event'] for event in module['capture_gaps'](events)],
                         ['console-gap-start', 'console-gap-end', 'capture-incomplete', 'console-gap'])
        suite.read = lambda boot, name, **kwargs: '124' if name == 'exit-status' else ''
        with self.assertRaisesRegex(ValueError, '124'):
            suite.wait('own-boot', 'ended', allowed_status=('0', '143'))


class PairedUpgradeCases(unittest.TestCase):
    """DEV-385(3)(ii): on a writable root the metal cases drive the paired deploy."""

    SHA = 'a' * 40
    LEASE = '20261214T100000Z-metal'
    GENERATIONS = dict(Q='20261214T080000Z-metal', P='20261214T090000Z-metal', G1='20261214T110000Z-metal',
                       G2='20261214T120000Z-metal', G3='20261214T130000Z-metal', G4='20261214T140000Z-metal')
    # The candidate root of each deploy, in deploy order.
    CANDIDATES = ('G1', 'G2', 'G3', 'G4')
    TOKENS = {None: '1' * 32, 'upgrade-no-ssh': '2' * 32, 'upgrade-service-down': '3' * 32}
    # The boot each deploy's S21 probe must reach: good's trial, and the rollbacks.
    BOOTS = {None: '4-5-6', 'upgrade-no-ssh': '7-8-9', 'upgrade-service-down': '7-8-a'}

    def suite(self):
        import json
        module = runpy.run_path(str(Path(__file__).resolve().parents[1] / 'scripts/metal/upgrade_suite.py'))
        suite = module['UpgradeSuite'].__new__(module['UpgradeSuite'])
        g = self.GENERATIONS
        now = module['time'].time()
        # The box starts on CURRENT P with PREVIOUS Q. Each deploy reclaims the roots that no
        # slot, unresolved attempt or the running system keeps; its reboot first promotes an
        # acknowledged trial. In case order: good's trial G1 is acknowledged but still running
        # when broken deploys, so broken keeps P, Q and G1; broken's reboot promotes G1, so
        # probe-failure's deploy is the one that reclaims Q and broken's G2.
        deploys = {
            None: dict(result='committed', rebootAt=now - 120,
                       rollbackAt=None, unansweredSsh=4, candidateUnanswered=2, trialAnswered=True),
            'upgrade-no-ssh': dict(result='rolled-back', rebootAt=now - 100, rollbackAt=now - 100, unansweredSsh=30,
                                   candidateUnanswered=0, trialAnswered=False),
            'upgrade-service-down': dict(result='rolled-back', rebootAt=now - 700,
                                         rollbackAt=now - 90, unansweredSsh=290, candidateUnanswered=250,
                                         trialAnswered=False),
        }
        layout = persistent_disk_records()[3]['layout']
        ranges = ', '.join(f"{layout['partitions'][role]['first']}-{layout['partitions'][role]['last']}"
                           for role in metal_score.BREENFS_ROLES)
        state = dict(current=g['P'], serial='Breenix login: \n', connects=0, commands=[], checks=[],
                     boot='1-2-3', committed='', lose_start=False, exit=0, tools=self.SHA, pin=self.SHA,
                     fence='[block] write fence: AHCI port 0 LBA ' + ranges + '\n', drop=None,
                     lose_rollback_start=False, slots=dict(current=g['P'], previous=g['Q']), attempts=[],
                     disk={g['P'], g['Q']}, deploys=0, boots=set(), receipt=None, logout_fails=False)
        baseline = dict(commit=self.SHA, fingerprint='SHA256:pin', rootSentinel='r' * 64, homeSentinel='h' * 64)
        start = 'breenix-manager: started: test\n'

        def recovered(token, boot):
            return (start + 'breenix-manager: live flash: rollback ' + token + '\n'
                    'breenix-manager: booting current ' + self.SHA + '\n'
                    'INFO : Jumping to kernel entry point at VirtAddr(0x1)\n'
                    + state['fence'] + '[init] log boot-id=' + boot + '\nBreenix login: \n')

        def command(arguments, **kwargs):
            words = arguments[2:]
            state['commands'].append(words)
            inject = words[words.index('--inject') + 1] if '--inject' in words else None
            token, boot = self.TOKENS[inject], self.BOOTS[inject]
            if boot in state['boots']:
                boot += '-' + str(state['deploys'])
            state['boots'].add(boot)
            candidate = g[self.CANDIDATES[state['deploys']]]
            state['deploys'] += 1
            kept = {state['slots']['current'], state['slots']['previous'], *state['attempts'], state['current']}
            reclaimed = sorted(state['disk'] - kept)
            state['disk'] = (state['disk'] - set(reclaimed)) | {candidate}
            receipt = dict(deploys[inject], token=token, commit=self.SHA, lease=self.LEASE, inject=inject,
                           tool='b' * 64, toolsCommit=state['tools'], bootId=boot, root='gen-' + candidate,
                           previousRoot='gen-' + state['current'], retainedRoots=['gen-' + r for r in sorted(kept)],
                           reclaimed=['gen-' + r for r in reclaimed])
            if state['receipt']:
                state['receipt'](inject, receipt)
            # The deploy's reboot: the manager promotes an acknowledged trial first.
            for promoted in state['attempts']:
                state['slots'] = dict(current=promoted, previous=state['slots']['current'])
            state['attempts'] = [candidate] if inject is None else []
            trial = start + 'breenix-manager: live flash: trial ' + token + ' ' + self.SHA + '\n'
            if inject is not None:
                state['current'] = state['slots']['current']
            if inject is None:
                state['current'], state['committed'] = receipt['root'][4:], token
                state['serial'] += (trial + 'INFO : Jumping to kernel entry point at VirtAddr(0x1)\n'
                                    + state['fence'] + '[init] log boot-id=' + boot + '\nBreenix login: \n')
            elif inject == 'upgrade-no-ssh':
                state['serial'] += (trial + 'breenix-manager: live flash: candidate returned (0x1); restarting\n'
                                    + recovered(token, boot))
            elif state['lose_start']:
                # The candidate stops before its login prompt, and SOL loses the next
                # manager start: the rollback's prompt follows the trial directly.
                state['serial'] += (trial + 'INFO : Jumping to kernel entry point at VirtAddr(0x1)\n'
                                    + recovered(token, boot)[len(start):])
            else:
                rollback = recovered(token, boot)
                if state['lose_rollback_start']:
                    # SOL lost the rollback's manager start and its kernel's fence line.
                    rollback = rollback[len(start):].replace(state['fence'], '')
                state['serial'] += (trial + 'INFO : Jumping to kernel entry point at VirtAddr(0x1)\n'
                                    + state['fence'] + '[init] log boot-id=4-5-b\nBreenix login: \n' + rollback)
            state['boot'] = boot
            return SimpleNamespace(returncode=state['exit'], stdout='[metal-run] armed\n' + json.dumps(receipt) + '\n',
                                   stderr='')

        class Probe:
            def ssh(self, script, **kwargs):
                output = {'id -u': '1000\n', 'cat /run/breenix/boot-id': state['boot'] + '\n',
                          '/bin/cat /proc/mounts': ''.join(
                              line for line in ['gen-' + state['current'] + ' / breenfs rw 0 0\n',
                                                'home /home breenfs rw,nosuid,nodev 0 0\n']
                              + ['shared ' + path + ' breenfs rw 0 0\n'
                                 for path in ('/etc', '/var', '/opt', '/srv', '/tmp', '/run', '/root')]
                              if line.split()[1] != state['drop']),
                          'cat /run/breenix/services': 'services\n', '/bin/ls -a "$HOME"': '.\n',
                          '/usr/bin/sync': '',
                          'sudo -n /bin/cat /root/.breenix-flash/committed': state['committed'] + '\n'}[script]
                return SimpleNamespace(returncode=0, stdout=output, stderr='')

            def require(self, result, output=None):
                if result.returncode or output is not None and result.stdout.strip() != output:
                    raise ValueError('probe refused')

        class Console:
            def logout(self):
                if state['logout_fails']:
                    state['logout_fails'] = False
                    raise ValueError('SOL logout fixture failed')

        def connect():
            state['connects'] += 1
            suite.console, suite.probe = Console(), Probe()

        def read(boot, name, optional=False):
            self.assertEqual(boot, self.LEASE)
            return dict(serial=state['serial'], run=json.dumps(dict(toolsCommit=self.SHA)))[name.split('.')[0].replace('-', '')]

        def remote(*words, **kwargs):
            # The boot host runs metal-boot's writable-root checks where the metal tools live;
            # here the generated program runs against this fixture's layout.
            self.assertEqual(words[:2], ('python3', '-c'))
            if 'input' not in kwargs:
                # The boot host's slot records and unresolved paired attempts.
                slots = {name: dict(userland=root) for name, root in state['slots'].items()}
                attempts = [dict(userland=root, status='acknowledged') for root in state['attempts']]
                output = io.StringIO()
                with patch.object(metal_persist, 'read_disk', return_value={'layout': layout, 'slots': slots}), \
                     patch.object(metal_live_flash, 'unresolved_attempts', return_value=attempts), \
                     patch.object(sys, 'stdout', output), patch.object(sys, 'path', sys.path.copy()):
                    exec(words[2], {})
                return SimpleNamespace(returncode=0, stdout=output.getvalue(), stderr='')
            state['checks'].append(json.loads(kwargs['input']))
            with patch.object(metal_persist, 'read_disk', return_value={'layout': layout}), \
                 patch.object(sys, 'stdin', io.StringIO(kwargs['input'])), patch.object(sys, 'path', sys.path.copy()):
                try:
                    exec(words[2], {})
                except SystemExit as error:
                    if error.code not in (None, 0):
                        return SimpleNamespace(returncode=1, stdout='', stderr=str(error.code) + '\n')
                except ValueError as error:
                    return SimpleNamespace(returncode=1, stdout='', stderr=str(error) + '\n')
            return SimpleNamespace(returncode=0, stdout='', stderr='')

        suite.args = SimpleNamespace(sha=self.SHA, branch='metal-persist/test', boot=self.LEASE)
        suite.runner = dict(paired_tools_commit=lambda: state['pin'])
        suite.active = suite.anchor = self.LEASE
        suite.boots, suite.results = [self.LEASE], {}
        suite.site = dict(OPERATOR_UID='1000')
        suite.fingerprint, suite.baseline = 'SHA256:pin', baseline
        suite.console, suite.probe = Console(), Probe()
        suite.connect, suite.read, suite.remote = connect, read, remote
        suite.snapshot = lambda: dict(baseline, generation=state['current'], boot=self.LEASE)
        suite.generation_proofs = lambda: suite.results.setdefault('generationProof', {
            name: dict(exit=0, executed=True) for name in ('enospc', 'io', 'interruption', 'paired-rollback',
                                                            'reclamation', 'directory-aliases')})
        suite.host = dict(command=command, __file__='/tools/server-suite',
                          upgrade_cases=runpy.run_path(str(Path(__file__).resolve().parents[1]
                                                           / 'scripts/metal/upgrade_cases.py')),
                          parse_state=lambda text: (None, {name: dict(starts=1, state='running', pid=5)
                                                           for name in ('bsshd', 'ntp')}),
                          Services=SimpleNamespace(REQUIRED=['bsshd', 'ntp']))
        return module, suite, state

    def test_each_case_deploys_a_pair_in_the_running_session(self):
        _, suite, state = self.suite()
        for name in ('good', 'broken', 'probe-failure', 'reclamation'):
            if name == 'broken':
                # The previous case's teardown left no console: the next case reconnects.
                suite.console = None
            with self.subTest(name=name):
                suite.run_case(name)
        injects = [None, 'upgrade-no-ssh', 'upgrade-service-down']
        self.assertEqual(state['commands'], [
            ['install-persistent', '--paired', '--branch', 'metal-persist/test', '--sha', self.SHA]
            + (['--inject', inject] if inject else []) for inject in injects])
        # Each deploy reboots the machine, so each case logs in to its console again, and
        # broken first reconnects the console good's teardown left behind.
        self.assertEqual(state['connects'], 4)
        g = self.GENERATIONS
        good, broken, probe = (suite.results[name] for name in ('good', 'broken', 'probe-failure'))
        self.assertEqual((good['outcome'], good['verification']['generation']), ('verified', g['G1']))
        self.assertEqual(good['verification']['powerOn'], suite.results['good']['deploy']['rebootAt'])
        # The box holds good's acknowledgement, so the manager promotes its trial.
        self.assertEqual(good['committedToken'], self.TOKENS[None])
        self.assertEqual((broken['outcome'], broken['rollback']['generation']), ('rolled-back', g['G1']))
        self.assertEqual(broken['verification'], dict(generation=g['G2'], passed=False, authenticated=False,
                                                      sshAttempts=30))
        self.assertEqual(probe['rollback']['powerOn'], probe['deploy']['rollbackAt'])
        self.assertIs(probe['candidateBooted'], True)
        # The bootable fault counts only the attempts made while its candidate ran.
        self.assertEqual(probe['verification']['sshAttempts'], 250)
        # Each S21 probe reaches the boot its deploy selected and checks that boot's
        # mounts, sync and write fence.
        receipts = (good['verification'], broken['rollback'], probe['rollback'])
        self.assertEqual([receipt['bootId'] for receipt in receipts],
                         [self.BOOTS[inject] for inject in injects])
        self.assertTrue(all(receipt['passed'] and receipt['synced'] for receipt in receipts))
        self.assertEqual([check['serial'].splitlines()[-1] for check in state['checks']],
                         ['[init] log boot-id=' + self.BOOTS[inject] for inject in injects])
        self.assertTrue(all(check['serial'].startswith('breenix-manager: started:') for check in state['checks']))
        self.assertEqual(suite.results['physicalReclamation'], dict(
            generations=['gen-' + g['Q']], install=self.LEASE,
            released=[dict(generation='gen-' + g['Q'], deploy='probe-failure'),
                      dict(generation='gen-' + g['G2'], deploy='probe-failure')]))

    def test_reclamation_deploys_until_a_completed_generation_is_released(self):
        # DEV-385(3)(ii): reclamation does not depend on the upgrade cases. With fewer earlier
        # deploys it runs plain paired deploys of its own until the slot records release one.
        g = self.GENERATIONS
        for earlier, extra in (((), 3), (('good',), 2), (('good', 'broken'), 1)):
            with self.subTest(earlier=earlier):
                _, suite, state = self.suite()
                for name in earlier:
                    suite.run_case(name)
                suite.run_case('reclamation')
                self.assertEqual(state['deploys'], len(earlier) + extra)
                self.assertEqual(state['commands'][len(earlier):], [
                    ['install-persistent', '--paired', '--branch', 'metal-persist/test', '--sha', self.SHA]] * extra)
                self.assertEqual(suite.results['physicalReclamation']['generations'], ['gen-' + g['Q']])

    def test_a_case_that_failed_before_its_deploy_does_not_fail_reclamation(self):
        _, suite, state = self.suite()
        suite.run_case('good')
        state['logout_fails'] = True
        with self.assertRaisesRegex(ValueError, 'SOL logout fixture failed'):
            suite.run_case('broken')
        suite.run_case('probe-failure')
        suite.run_case('reclamation')
        # probe-failure's reboot promoted good's trial; reclamation's own deploy released Q.
        self.assertEqual(state['deploys'], 3)
        self.assertEqual(suite.results['physicalReclamation']['generations'], ['gen-' + self.GENERATIONS['Q']])

    def test_a_reclaim_that_kept_a_released_generation_fails(self):
        _, suite, state = self.suite()
        g = self.GENERATIONS

        def keep_q(inject, receipt):
            if inject == 'upgrade-service-down':
                receipt['reclaimed'] = ['gen-' + g['G2']]

        state['receipt'] = keep_q
        for name in ('good', 'broken', 'probe-failure'):
            suite.run_case(name)
        with self.assertRaisesRegex(ValueError, 'did not reclaim gen-' + g['Q']):
            suite.run_case('reclamation')

    def test_a_reclaim_of_a_root_the_slots_keep_fails_whatever_the_receipt_says(self):
        # The receipt swaps P (now PREVIOUS) for Q in both lists; the suite's own slot read
        # before the deploy still names P as kept.
        _, suite, state = self.suite()
        g = self.GENERATIONS

        def swap(inject, receipt):
            if inject == 'upgrade-service-down':
                receipt['retainedRoots'] = ['gen-' + g['G1'], 'gen-' + g['Q']]
                receipt['reclaimed'] = ['gen-' + g['P'], 'gen-' + g['G2']]

        state['receipt'] = swap
        for name in ('good', 'broken', 'probe-failure'):
            suite.run_case(name)
        with self.assertRaisesRegex(ValueError, 'reclaimed gen-' + g['P'] + ', which the slot records keep'):
            suite.run_case('reclamation')

    def test_rollback_output_does_not_prove_the_candidate_booted(self):
        _, suite, state = self.suite()
        for name in ('good', 'broken'):
            suite.run_case(name)
        state['lose_start'] = True
        with self.assertRaisesRegex(ValueError, 'never booted'):
            suite.run_case('probe-failure')
        self.assertIs(suite.results['probe-failure']['candidateBooted'], False)

    def test_s21_needs_the_selected_boot_and_its_write_fence(self):
        for change in ('boot', 'fence', 'range', 'mounts'):
            _, suite, state = self.suite()
            if change == 'boot':
                # Another boot of the same generation answers.
                answer = suite.probe.ssh
                suite.probe.ssh = lambda script, **kwargs: (
                    SimpleNamespace(returncode=0, stdout='9-9-9\n', stderr='')
                    if script == 'cat /run/breenix/boot-id' else answer(script, **kwargs))
            elif change == 'fence':
                state['fence'] = ''
            elif change == 'range':
                # A fence that grants another LBA range.
                state['fence'] = state['fence'].replace(', ', ', 1')
            else:
                # A missing shared bind mount.
                state['drop'] = '/etc'
            with self.subTest(change=change), self.assertRaisesRegex(ValueError, 'S21'):
                suite.run_case('good')
            verification = suite.results['good']['verification']
            self.assertIs(verification['passed'], False)
            self.assertIn('error', verification)

    def test_a_rollback_without_its_own_manager_start_and_fence_fails_s21(self):
        _, suite, state = self.suite()
        for name in ('good', 'broken'):
            suite.run_case(name)
        state['lose_rollback_start'] = True
        with self.assertRaisesRegex(ValueError, 'S21'):
            suite.run_case('probe-failure')
        self.assertIs(suite.results['probe-failure']['rollback']['passed'], False)

    def test_tools_other_than_the_category_head_do_not_deploy(self):
        _, suite, state = self.suite()
        state['pin'] = 'c' * 40
        with self.assertRaisesRegex(ValueError, 'tools commit'):
            suite.run_case('good')
        self.assertEqual(state['commands'], [])

    def test_a_deploy_that_fails_or_used_other_tools_fails_its_case_with_its_receipt(self):
        for key, value, message in (('exit', 1, 'exited 1'), ('tools', 'c' * 40, 'tools commit')):
            _, suite, state = self.suite()
            state[key] = value
            with self.subTest(key=key), self.assertRaisesRegex(ValueError, message):
                suite.run_case('good')
            self.assertEqual(suite.results['good']['deploy']['token'], self.TOKENS[None])

    def test_reconnecting_in_one_session_publishes_only_a_checked_login(self):
        import tempfile
        module = runpy.run_path(str(Path(__file__).resolve().parents[1] / 'scripts/metal/upgrade_suite.py'))
        suite = module['UpgradeSuite'].__new__(module['UpgradeSuite'])
        logins = []
        key = ['SHA256:pin']

        class Console:
            def __init__(self, run, boot, directory, user, password):
                self.out = False
                logins.append(self)

            def service_log(self, name):
                return 'bsshd: host key ED25519 ' + key[0] + '\n'

            def logout(self):
                self.out = True

        class Probe:
            def __init__(self, host, user, identity, directory):
                self.known = directory / 'known_hosts'
                # The real probe generates its temporary keys here and refuses old ones.
                (directory / 'ed25519').open('x').close()

            def run_case(self, name, log):
                self.known.write_text('pinned\n')

            def ssh(self, script, **kwargs):
                return SimpleNamespace(returncode=0, stdout='1000\n', stderr='')

            def require(self, result, output=None):
                if result.returncode or output is not None and result.stdout.strip() != output:
                    raise ValueError('probe refused')

        def read(boot, name, optional=False):
            return {'serial.txt': 'Breenix login: \n', 'exit-status': '',
                    'run.json': '{"bootedCommit": "%s", "toolsCommit": "%s", "evidenceEligible": true}'
                    % (self.SHA, self.SHA)}[name]

        stops = []
        suite.args = SimpleNamespace(sha=self.SHA, boot=self.LEASE)
        suite.active = self.LEASE
        suite.root = '/state/boots/'
        suite.runner = dict(STATE='/state', in_metal=None)
        suite.env = {}
        suite.site = dict(CONSOLE_USER='root', CONSOLE_PASSWORD='x', SERVER_SSH_HOST='host',
                          OPERATOR_USER='operator', OPERATOR_UID='1000')
        suite.identity = Path('/key')
        suite.baseline = None
        suite.console = suite.probe = None
        suite.read = read
        suite.remote = lambda *words, **kwargs: SimpleNamespace(returncode=0, stdout='{"id": "%s"}' % self.LEASE)
        suite.host = dict(Console=Console, Probe=Probe, __file__='/tools/server-suite',
                          command=lambda words, **kwargs: stops.append(words) or SimpleNamespace(returncode=0))
        with tempfile.TemporaryDirectory() as scratch:
            suite.scratch = SimpleNamespace(name=scratch, cleanup=lambda: None)
            suite.connect()
            suite.baseline = dict(fingerprint='SHA256:pin')
            # A deploy's reboot ends the login, and the case logs in again on the same lease.
            suite.console = suite.probe = None
            suite.connect()
            self.assertIs(suite.console, logins[1])
            # A changed host key is refused, and that login is not kept.
            suite.console = suite.probe = None
            key[0] = 'SHA256:other'
            with self.assertRaisesRegex(ValueError, 'host-key fingerprint changed'):
                suite.connect()
            self.assertIsNone(suite.console)
            self.assertIsNone(suite.probe)
            self.assertTrue(logins[2].out)
            # A failed logout still stops this suite's boot.
            failing = Console(None, None, None, None, None)
            failing.logout = lambda: (_ for _ in ()).throw(ValueError('logout failed'))
            suite.console = failing
            suite.wait = lambda *args, **kwargs: 'ended'
            suite.read = lambda boot, name, optional=False: '143' if name == 'exit-status' else read(boot, name)
            with self.assertRaisesRegex(ValueError, 'logout failed'):
                suite.stop()
            self.assertEqual(len(stops), 1)
            self.assertIsNone(suite.console)


class UpgradeWorker(unittest.TestCase):
    def test_install_ended_does_not_end_child_probe_and_worker_failure_retries(self):
        import json
        module = runpy.run_path(str(Path(__file__).resolve().parents[1] / 'scripts/metal/upgrade_probe.py'))
        calls = []
        def remote(env, *cmd, **kw):
            boot, name = Path(cmd[-1]).parts[-2:]
            value = ''
            if name == 'events.jsonl':
                value = json.dumps(dict(event='persistent-verification-next', verification='child') if boot == 'install'
                                   else dict(event='power-on', t=module['time'].time()))
            elif name == 'ended' and boot == 'install': value = 'phase ended'
            elif name in ('ssh-verification.json', 'upgrade-result.json') and len(calls) == 2: value = '{}'
            return SimpleNamespace(returncode=0, stdout=value)
        runner = dict(host_env=lambda: {}, in_metal=remote, STATE='/state')
        def run(*args, **kwargs): calls.append(args); return SimpleNamespace(returncode=1 if len(calls)==1 else 0)
        with patch.object(module['subprocess'], 'run', side_effect=run), patch.object(module['time'], 'sleep'):
            self.assertEqual(module['watch'](runner, 'install'), 0)
        self.assertEqual(len(calls), 2)


class UpgradeAssertions(unittest.TestCase):
    def test_bootable_fault_requires_booted_console_and_actual_ssh_failure(self):
        cases = runpy.run_path(str(Path(__file__).resolve().parents[1] / 'scripts/metal/upgrade_cases.py'))
        baseline = dict(commit='a'*40, fingerprint='pin', rootSentinel='root', homeSentinel='home')
        result = dict(outcome='rolled-back', toolsCommit=baseline['commit'], candidateGeneration='new',
                      previousGeneration='old', candidateBooted=True,
                      verification=dict(sshAttempts=3, authenticated=False),
                      rollback=dict(generation='old', fingerprint='pin', authenticated=True, strictHostKey=True,
                                    servicesStarted=True, powerOn=1000, completedAt=1100),
                      observations=[baseline, baseline])
        cases['upgrade'](result, True, baseline, bootable=True)
        for changes, message in ((dict(candidateBooted=False), 'never booted'),
                                 (dict(verification=dict(sshAttempts=0)), 'no actual SSH')):
            with self.assertRaisesRegex(ValueError, message):
                cases['upgrade'](dict(result, **changes), True, baseline, bootable=True)


class UpgradePinRecovery(unittest.TestCase):
    def test_stale_pin_recovers_only_through_console_and_strict_authenticated_probe(self):
        result, calls, pin = self.run_probe()
        self.assertTrue(result['passed'], result)
        self.assertEqual(calls[:2], [('id -u', 'old'), ('id -u', 'new')])
        self.assertEqual(pin, 'new')

    def test_migration_verification_syncs_using_installed_utility(self):
        result, calls, _ = self.run_probe(version=2, phase='cutover')
        self.assertTrue(result['passed'], result)
        self.assertTrue(result['homeReadable'])
        self.assertEqual(calls[:2], [('id -u', 'old'), ('id -u', 'new')])
        self.assertIn(('/usr/bin/sync', 'new'), calls)

    def test_reclaimed_layout_learns_the_new_pin_through_the_console(self):
        result, calls, pin = self.run_probe(version=3)
        self.assertTrue(result['passed'], result)
        self.assertEqual(calls[0], ('id -u', 'new'))
        self.assertTrue(result['homeReadable'])
        self.assertEqual(pin, 'new')

    def run_probe(self, version=1, phase=None):
        import hashlib
        import json
        import tempfile
        module = runpy.run_path(str(Path(__file__).resolve().parents[1] / 'scripts/metal/server-suite'))
        fn = module['probe_upgrade_attempt']
        records = persistent_disk_records()
        old_system = records[1]['layout']['partitions']['system']['guid']
        record = records[version]
        shared_id = record['layout']['partitions']['breenfs-system']['guid'] if version == 3 else old_system
        with tempfile.TemporaryDirectory() as scratch:
            home = Path(scratch)
            (home / '.ssh').mkdir()
            (home / '.ssh/operator.pub').write_text('ssh-ed25519 public')
            (home / '.ssh/operator').touch()
            state = home / '.local/state/breenix-metal'
            state.mkdir(parents=True)
            def cache_for(guid):
                return state / ('pinned-hostkey-' + hashlib.sha256((guid + ':host').encode()).hexdigest() + '.json')
            old_cache = cache_for(old_system)
            old_cache.write_text(json.dumps(dict(known='old', fingerprint='old')))
            cache = cache_for(shared_id)
            calls = []
            now = 1000
            boot_id = '20261023T000000Z-metal'
            run = dict(migrationPhase=phase) if phase else dict(upgradeParent='parent')
            if version == 3:
                run['breenfsUpgrade'] = 'return'
            def remote(env, *cmd, **kw):
                if cmd[0] == 'python3':
                    if 'metal_persist' in cmd[2]:
                        return disk_read_result(cmd[2], record)
                    value = dict(SERVER_SSH_HOST='host', OPERATOR_USER='operator', OPERATOR_UID='1000',
                                 OPERATOR_SSH_PUBLIC_KEY='ssh-ed25519 public', CONSOLE_USER='root', CONSOLE_PASSWORD='secret')
                    return SimpleNamespace(returncode=0, stdout=json.dumps(value))
                name = Path(cmd[-1]).name
                values = {'run.json': json.dumps(run),
                          'lease.json': json.dumps(dict(id=boot_id)),
                          'events.jsonl': json.dumps(dict(event='power-on', t=now-1)),
                          'serial.txt': 'Jumping to kernel entry point at\nBreenix login: '}
                return SimpleNamespace(returncode=0, stdout=values[name])
            class FakeProbe:
                def __init__(self, host, user, identity, directory):
                    self.known = directory / 'known_hosts'
                def ssh(self, command, **kw):
                    pin = self.known.read_text()
                    calls.append((command, pin))
                    output = {
                        'id -u': '1000',
                        '/bin/cat /usr/share/factory/generation': 'generation',
                        'cat /run/breenix/services': 'services',
                        '/bin/cat /proc/mounts': 'mounts',
                        '/bin/ls -a "$HOME"': '',
                        '/usr/bin/sync': '',
                    }
                    if command not in output:
                        return SimpleNamespace(returncode=127, stdout='')
                    return SimpleNamespace(returncode=int(pin != 'new'), stdout=output[command])
                def run_case(self, name, log):
                    if log != 'trusted': raise ValueError('untrusted console')
                    self.known.write_text('new')
                def require(self, result, expected=None):
                    module['Probe'].require(self, result, expected)
            class FakeConsole:
                def __init__(self, *args): pass
                def service_log(self, name): return 'trusted'
                def logout(self): pass
            runner = dict(host_env=lambda: {}, in_metal=remote, STATE='/state')
            with patch.dict(fn.__globals__, Probe=FakeProbe, Console=FakeConsole,
                            parse_state=lambda _: ({}, {name: dict(starts=1, state='running', pid=1)
                                                       for name in module['Services'].REQUIRED})), \
                 patch.object(module['runpy'], 'run_path', return_value=runner), \
                 patch.object(Path, 'home', return_value=home), \
                 patch.object(module['time'], 'time', return_value=now), \
                 patch.object(module['re'], 'search', return_value=['', 'SHA256:new']):
                result = fn(SimpleNamespace(boot=boot_id))
            if version == 3:
                self.assertEqual(json.loads(old_cache.read_text())['known'], 'old')
            return result, calls, json.loads(cache.read_text())['known'] if cache.exists() else None


class UpgradeDriver(existing.StateTest):
    def driver(self):
        args = SimpleNamespace(id='20261023T000000Z-metal', mode='persistent', payload='persistent',
                               session=False, target='main', task='', commit='a' * 40, inject=None,
                               nmi=False, verify=True, run=None, upgrade_parent='20261022T000000Z-metal')
        with patch.object(existing.m, 'load_site', return_value={}):
            driver = existing.boot.Driver(args)
        driver.dir.mkdir(parents=True, exist_ok=True)
        return driver

    def test_login_prompt_does_not_finish_verification_without_ssh(self):
        driver = self.driver()
        driver.final_marker = 'Breenix login: '
        driver.final_seen = True
        driver.required_stages = []
        driver.seen.add('manager-slot')
        # The prompt and required stages are insufficient without the host SSH probe.
        driver.maybe_complete(existing.m.now(), 50)
        self.assertFalse(driver.completion_reported)

    def test_receipt_requires_authentication_strict_key_and_services(self):
        driver = self.driver()
        driver.t0 = 1000
        driver.args.expected_generation = 'new'
        receipt = dict(boot=driver.id, powerOn=1000, completedAt=1100, passed=True, generation='new',
                       authenticated=True, strictHostKey=True, servicesStarted=True)
        existing.m.write_json(driver.dir / 'ssh-verification.json', receipt)
        self.assertTrue(driver.ssh_verified())
        for field in ('authenticated', 'strictHostKey', 'servicesStarted'):
            existing.m.write_json(driver.dir / 'ssh-verification.json', dict(receipt, **{field: False}))
            with self.subTest(field=field), self.assertRaises(existing.boot.Finish):
                driver.ssh_verified()

    def test_failed_probe_boots_previous_under_inherited_lease(self):
        driver = self.driver()
        existing.m.write_json(existing.m.STATE / 'disk.json', {'slots': {
            'current': {'commit': 'a' * 40, 'installedBy': 'old'},
            'next': {'commit': 'a' * 40, 'installedBy': 'new'}}})
        attempts = []
        def run(child, inherited=None):
            child.dir.mkdir(parents=True, exist_ok=True)
            child.on_slot_line('breenix-manager: slot ' + child.args.slot_action + ': current ' + 'a' * 40 + ', previous ' + 'a' * 40, existing.m.now())
            attempts.append((child.args.slot_action, inherited))
            if len(attempts) == 1:
                existing.m.write_json(child.dir / 'ssh-verification-progress.json', dict(sshAttempts=9))
            return 1 if len(attempts) == 1 else 0
        with patch.object(existing.boot.Driver, 'run', run), patch.object(existing.m, 'load_site', return_value={}):
            self.assertEqual(driver.continue_verification(), 0)
        self.assertEqual([action for action, _ in attempts], ['commit', 'rollback'])
        self.assertEqual(attempts[0][1], driver.id)
        self.assertEqual(existing.m.read_json(driver.dir / 'upgrade-result.json')['verification']['sshAttempts'], 9)
        self.assertTrue(attempts[1][1])
        self.assertEqual(existing.m.read_json(existing.m.STATE / 'disk.json')['slots']['current']['installedBy'], 'old')


if __name__ == '__main__':
    unittest.main()
