"""Exercise the actual install driver's S21 verification and rollback control flow."""
from pathlib import Path
import runpy
import sys
from types import SimpleNamespace
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import metal_tools_test as existing
from metal_persistent_test import disk_read_result, persistent_disk_records


class UpgradeSuiteStop(unittest.TestCase):
    def test_requested_stop_waits_for_finalization_and_other_failures_remain_errors(self):
        module = runpy.run_path(str(Path(__file__).resolve().parents[1] / 'scripts/metal/upgrade_suite.py'))
        suite = module['UpgradeSuite'].__new__(module['UpgradeSuite'])
        suite.active = 'own-boot'
        suite.console = None
        suite.host = {'command': lambda _: SimpleNamespace(returncode=0), '__file__': '/tmp/server-suite'}
        reads = iter(['', '143', 'finished'])
        suite.read = lambda *args, **kwargs: next(reads)
        with patch.object(module['time'], 'sleep'):
            suite.stop()
        self.assertIsNone(suite.active)
        suite.read = lambda boot, name, **kwargs: '124' if name == 'exit-status' else ''
        with self.assertRaisesRegex(ValueError, '124'):
            suite.wait('own-boot', 'ended', allowed_status=('0', '143'))


class PairedUpgradeCases(unittest.TestCase):
    """DEV-385(3)(ii): on a writable root the metal cases drive the paired deploy."""

    SHA = 'a' * 40
    LEASE = '20261214T100000Z-metal'
    GENERATIONS = dict(Q='20261214T080000Z-metal', P='20261214T090000Z-metal', G1='20261214T110000Z-metal',
                       G2='20261214T120000Z-metal', G3='20261214T130000Z-metal')

    def suite(self):
        import json
        module = runpy.run_path(str(Path(__file__).resolve().parents[1] / 'scripts/metal/upgrade_suite.py'))
        suite = module['UpgradeSuite'].__new__(module['UpgradeSuite'])
        g = self.GENERATIONS
        now = module['time'].time()
        deploys = {
            None: dict(result='committed', root='gen-' + g['G1'], previousRoot='gen-' + g['P'],
                       retainedRoots=['gen-' + g['P'], 'gen-' + g['Q']], reclaimed=[], rebootAt=now - 120,
                       rollbackAt=None, unansweredSsh=4, trialAnswered=True),
            'upgrade-no-ssh': dict(result='rolled-back', root='gen-' + g['G2'], previousRoot='gen-' + g['G1'],
                                   retainedRoots=['gen-' + g['G1'], 'gen-' + g['P']], reclaimed=['gen-' + g['Q']],
                                   rebootAt=now - 100, rollbackAt=now - 100, unansweredSsh=30, trialAnswered=False),
            'upgrade-service-down': dict(result='rolled-back', root='gen-' + g['G3'], previousRoot='gen-' + g['G1'],
                                         retainedRoots=['gen-' + g['G1'], 'gen-' + g['P']],
                                         reclaimed=['gen-' + g['G2']], rebootAt=now - 700, rollbackAt=now - 90,
                                         unansweredSsh=290, trialAnswered=False),
        }
        state = dict(current=g['P'], serial='Breenix login: \n', connects=0, commands=[])
        baseline = dict(commit=self.SHA, fingerprint='SHA256:pin', rootSentinel='r' * 64, homeSentinel='h' * 64)

        def command(arguments, **kwargs):
            words = arguments[2:]
            state['commands'].append(words)
            inject = words[words.index('--inject') + 1] if '--inject' in words else None
            receipt = dict(deploys[inject], token='1' * 32, commit=self.SHA, lease=self.LEASE, inject=inject,
                           tool='b' * 64, bootId='7-8-9')
            if receipt['result'] == 'committed':
                state['current'] = receipt['root'][4:]
            if inject == 'upgrade-service-down':
                state['serial'] += ('breenix-manager: started: test\n'
                                    'breenix-manager: live flash: trial ' + '1' * 32 + ' ' + self.SHA + '\n'
                                    'INFO : Jumping to kernel entry point at VirtAddr(0x1)\n'
                                    'Breenix login: \n'
                                    'breenix-manager: started: test\n'
                                    'breenix-manager: live flash: rollback ' + '1' * 32 + '\n')
            return SimpleNamespace(returncode=0, stdout='[metal-run] armed\n' + json.dumps(receipt) + '\n', stderr='')

        class Probe:
            def ssh(self, script, **kwargs):
                output = {'id -u': '1000\n', '/bin/cat /proc/mounts': 'gen-' + state['current'] + ' / breenfs rw 0 0\n',
                          'cat /run/breenix/services': 'services\n', '/bin/ls -a "$HOME"': '.\n'}[script]
                return SimpleNamespace(returncode=0, stdout=output, stderr='')

            def require(self, result, output=None):
                if result.returncode or output is not None and result.stdout.strip() != output:
                    raise ValueError('probe refused')

        class Console:
            def logout(self):
                pass

        def connect():
            state['connects'] += 1
            suite.console, suite.probe = Console(), Probe()

        def read(boot, name, optional=False):
            self.assertEqual(boot, self.LEASE)
            return dict(serial=state['serial'], run=json.dumps(dict(toolsCommit=self.SHA)))[name.split('.')[0].replace('-', '')]

        suite.args = SimpleNamespace(sha=self.SHA, branch='metal-persist/test', boot=self.LEASE)
        suite.active = suite.anchor = self.LEASE
        suite.boots, suite.results = [self.LEASE], {}
        suite.site = dict(OPERATOR_UID='1000')
        suite.fingerprint, suite.baseline = 'SHA256:pin', baseline
        suite.console, suite.probe = Console(), Probe()
        suite.connect, suite.read = connect, read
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
        self.assertEqual((broken['outcome'], broken['rollback']['generation']), ('rolled-back', g['G1']))
        self.assertEqual(broken['verification'], dict(generation=g['G2'], passed=False, authenticated=False,
                                                      sshAttempts=30))
        self.assertEqual(probe['rollback']['powerOn'], probe['deploy']['rollbackAt'])
        self.assertIs(probe['candidateBooted'], True)
        self.assertEqual(suite.results['physicalReclamation'], dict(generations=['gen-' + g['Q']],
                                                                    install=self.LEASE))

    def test_reclamation_without_the_upgrades_fails_with_a_reason(self):
        _, suite, _ = self.suite()
        with self.assertRaisesRegex(ValueError, 'reclamation needs the good and broken deploy receipts'):
            suite.run_case('reclamation')

    def test_a_reclaim_that_kept_the_released_generation_fails(self):
        _, suite, _ = self.suite()
        for name in ('good', 'broken'):
            suite.run_case(name)
        suite.results['broken']['reclaimed'] = []
        with self.assertRaisesRegex(ValueError, 'did not reclaim'):
            suite.run_case('reclamation')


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
