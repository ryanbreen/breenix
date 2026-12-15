"""Execute the server remote-upgrade category on the boot host through metal-run."""
import hashlib
import json
from pathlib import Path
import re
import runpy
import shlex
import tempfile
import time


INSTALLER_TESTS = (
    ('interruption_enospc_and_io_error_at_each_operation_keep_current_bootable', ('enospc', 'io', 'interruption')),
    ('promotion_and_rollback_recover_paired_trees_byte_for_byte', ('paired-rollback',)),
    ('reclamation_retains_recovered_slots_and_shared_data_after_each_failure', ('reclamation',)),
    ('reclamation_preserves_directory_aliases_and_reclaims_plain_scratch', ('directory-aliases',)),
)


# The boot host's slot records: the CURRENT and PREVIOUS generations, and those of unresolved
# paired attempts (metal_live_flash.unresolved_attempts).
RECOVERED_ROOTS = ('import sys,json;sys.path.insert(0,"/opt/breenix-metal");'
                   'import metal_lib,metal_persist,metal_live_flash as f;'
                   's=metal_persist.read_disk().get("slots") or {};u=metal_persist.slot_userland;'
                   'print(json.dumps(dict(slots=[u(s.get(k)) for k in ("current","previous")],'
                   'attempts=[u(e) for e in f.unresolved_attempts(metal_lib,s)])))')


def capture_gaps(events):
    """The driver's console-gap and capture-incomplete events (metal-boot heal_console)."""
    return [event for event in events
            if event.get('event') in ('console-gap', 'console-gap-start', 'console-gap-end', 'capture-incomplete')]


def installer_test_archive(repo, sha, output):
    # Keep module directories and symlink targets at their repository paths.
    return ['git', '-C', str(repo), 'archive', '--format=tar', '-o', str(output), sha, '--',
            'userspace/programs/src', 'libs/libbreenix/src', 'kernel/src', 'scripts/metal/efi-stub/src']


def installer_test_build(source, rustc):
    source = Path(source)
    compiler = ['nice', '-n', '15', rustc, '--edition=2021', '-Dwarnings']
    library = str(source / 'libmetal_efi.rlib')
    return (
        compiler + ['--crate-name', 'metal_efi', '--crate-type', 'rlib',
                    str(source / 'scripts/metal/efi-stub/src/lib.rs'), '-o', library],
        compiler + ['--test', '--extern', 'metal_efi=' + library,
                    str(source / 'userspace/programs/src/persistent_install.rs'),
                    '-o', str(source / 'installer-tests')],
    )


class UpgradeSuite:
    def __init__(self, args, host):
        self.args, self.host = args, host
        self.runner = runpy.run_path(str(Path(host['__file__']).with_name('metal-run')))
        self.runner['require_paired_inputs']()
        self.env = self.runner['host_env']()
        self.root = self.runner['STATE'] + '/boots/'
        self.active = args.boot
        self.anchor = args.boot
        self.boots = [args.boot]
        self.baseline = None
        self.results = {}
        self.console = None
        self.probe = None
        self.scratch = tempfile.TemporaryDirectory(prefix='remote-upgrade-')
        site = self.remote('python3', '-c', 'import sys,json;sys.path.insert(0,"/opt/breenix-metal");'
                           'import metal_lib;s=metal_lib.load_site();print(json.dumps({k:s.get(k) for k in '
                           + repr(('SERVER_SSH_HOST', 'OPERATOR_USER', 'OPERATOR_UID', 'OPERATOR_SSH_PUBLIC_KEY', 'CONSOLE_USER', 'CONSOLE_PASSWORD')) + '}))')
        self.site = json.loads(site.stdout)
        self.identity = next((p.with_suffix('') for p in (Path.home() / '.ssh').glob('*.pub')
                              if p.read_text().split()[:2] == self.site['OPERATOR_SSH_PUBLIC_KEY'].split()[:2]
                              and p.with_suffix('').is_file()), None)
        if self.identity is None: raise ValueError('boot host lacks the operator key')
        nonce = __import__('os').urandom(16).hex()
        self.root_file = '/root/.breenix-upgrade-' + nonce
        self.home_file = '.breenix-upgrade-' + nonce
        self.token = 'remote-upgrade-' + nonce

    def remote(self, *cmd, **kw):
        return self.runner['in_metal'](self.env, *cmd, capture_output=True, text=True, **kw)

    def read(self, boot, name, optional=False):
        result = self.remote('cat', self.root + boot + '/' + name)
        if result.returncode and not optional: raise ValueError('missing boot receipt: ' + name)
        return result.stdout if result.returncode == 0 else ''

    def wait(self, boot, name, timeout=15000, allowed_status=('0',)):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            value = self.read(boot, name, optional=True)
            if value: return value
            status = self.read(boot, 'exit-status', optional=True).strip()
            if status and status not in allowed_status: raise ValueError('boot failed before ' + name + ': ' + status)
            time.sleep(2)
        raise ValueError('boot did not produce ' + name)

    def connect(self):
        deadline = time.monotonic() + 600
        while time.monotonic() < deadline:
            serial = self.read(self.active, 'serial.txt', optional=True)
            boot = json.loads(self.read(self.active, 'run.json'))
            if boot.get('bootedCommit') == self.args.sha and 'Breenix login: ' in serial:
                break
            if self.read(self.active, 'exit-status', optional=True): raise ValueError('persistent boot ended')
            time.sleep(2)
        else: raise ValueError('persistent boot never reached login')
        if boot.get('toolsCommit') != self.args.sha or not boot.get('evidenceEligible'):
            raise ValueError('boot kernel and tools must match the category head')
        lease = json.loads(self.remote('cat', self.runner['STATE'] + '/lease.json').stdout)
        if lease.get('id') != self.active: raise ValueError('persistent boot has no lease')
        console = self.host['Console'](lambda *cmd, **kw: self.runner['in_metal'](self.env, *cmd, **kw),
                                       self.active, self.root + self.active,
                                       self.site['CONSOLE_USER'], self.site['CONSOLE_PASSWORD'])
        try:
            log = console.service_log('bsshd')
            fingerprint = re.search(r'host key ED25519 (SHA256:[A-Za-z0-9+/]+)', log)[1]
            # Each login gets its own directory: the probe generates its temporary keys there.
            directory = Path(tempfile.mkdtemp(prefix=self.active + '-', dir=self.scratch.name))
            probe = self.host['Probe'](self.site['SERVER_SSH_HOST'], self.site['OPERATOR_USER'], self.identity, directory)
            if self.baseline:
                if fingerprint != self.baseline['fingerprint']: raise ValueError('host-key fingerprint changed')
                probe.known.write_text(self.known)
            else:
                probe.run_case('host-key', log)
                self.known = probe.known.read_text()
            probe.require(probe.ssh('id -u'), self.site['OPERATOR_UID'])
        except BaseException:
            console.logout()
            raise
        # Only a login whose host key and operator SSH were checked is kept.
        self.console, self.probe, self.fingerprint = console, probe, fingerprint

    def snapshot(self):
        root = self.console.run('sha256sum ' + self.root_file)
        matches = re.findall(r'(?m)^([a-f0-9]{64}) +'+re.escape(self.root_file)+r'\r?$', root)
        home = self.probe.ssh('sha256sum "$HOME/' + self.home_file + '"')
        self.probe.require(home)
        if len(matches) != 1 or not re.match(r'^[a-f0-9]{64} ', home.stdout):
            raise ValueError('persistent sentinels could not be read')
        expected = hashlib.sha256((self.token + '\n').encode()).hexdigest()
        if matches[0] != expected or home.stdout.split()[0] != expected:
            raise ValueError('persistent sentinel bytes changed')
        generation = self.probe.ssh('cat /usr/share/factory/generation')
        self.probe.require(generation)
        return dict(commit=self.args.sha, fingerprint=self.fingerprint, rootSentinel=matches[0],
                    homeSentinel=home.stdout.split()[0], generation=generation.stdout.strip(), boot=self.active)

    def prepare(self):
        self.connect()
        self.console.run('sh -c ' + shlex.quote('set -e; set -C; printf "%s\\n" ' + self.token + ' > ' + self.root_file + '; sync'))
        self.probe.require(self.probe.ssh('set -e; set -C; printf "%s\\n" ' + self.token + ' > "$HOME/' + self.home_file + '"; sync'))
        self.baseline = self.snapshot()

    def stop(self):
        if not self.active: return
        console, self.console = self.console, None
        try:
            if console: console.logout()
        finally:
            # A failed SOL logout still stops this suite's boot.
            result = self.host['command']([__import__('sys').executable,
                                          str(Path(self.host['__file__']).with_name('metal-run')), 'stop', self.active])
            if result.returncode: raise ValueError('cannot stop this category boot')
            self.wait(self.active, 'ended', timeout=180, allowed_status=('0', '143'))
            # wait() returns on `ended`; the final status must still be a clean stop.
            status = self.read(self.active, 'exit-status', optional=True).strip()
            if status not in ('0', '143'): raise ValueError('category boot ended with status ' + status)
            self.active = None

    def recovered_roots(self):
        """The roots the boot host's own records keep: the CURRENT and PREVIOUS slots' generations,
        and those of unresolved paired attempts. Read by the suite, not taken from a receipt."""
        result = self.remote('python3', '-c', RECOVERED_ROOTS, stdin=None)
        if result.returncode:
            raise ValueError('cannot read the recovered slot records: ' + result.stderr.strip()[-300:])
        value = json.loads(result.stdout)
        return {key: sorted({'gen-' + root for root in value[key] if root}) for key in ('slots', 'attempts')}

    def paired(self, name, inject):
        """One paired deploy from a checked login. The roots the slot records keep just before it,
        with the running generation, join the reclamation history with the deploy's own result."""
        # The deploy builds its installer from the deployed tools; pin them before it stages anything.
        tools = self.runner['paired_tools_commit']()
        if tools != self.args.sha:
            raise ValueError('the deployed tools commit ' + tools + ' is not the category head')
        if self.console is None or self.probe is None:
            self.connect()
        before = self.snapshot()
        recovered = self.recovered_roots()
        offset = len(self.read(self.active, 'serial.txt'))
        # The deploy reboots the machine, ending this console login.
        console, self.console = self.console, None
        console.logout()
        receipt, status = self.deploy(inject)
        self.results.setdefault('deploys', []).append(dict(
            case=name, slots=recovered['slots'], root=receipt['root'], reclaimed=receipt['reclaimed'],
            kept=sorted(set(recovered['slots']) | set(recovered['attempts']) | {'gen-' + before['generation']})))
        return before, offset, receipt, status

    def deploy(self, inject):
        """Run one paired deploy in this persistent session; return metal-run's receipt and exit status."""
        arguments = ['install-persistent', '--paired', '--branch', self.args.branch, '--sha', self.args.sha]
        if inject: arguments += ['--inject', inject]
        result = self.host['command']([__import__('sys').executable,
                                      str(Path(self.host['__file__']).with_name('metal-run')), *arguments], timeout=15000)
        receipt = None
        for line in result.stdout.splitlines():
            try: value = json.loads(line)
            except ValueError: continue
            if isinstance(value, dict) and 'token' in value and 'result' in value: receipt = value
        if receipt is None:
            raise ValueError('paired deploy left no receipt (exit ' + str(result.returncode) + '): ' + result.stderr[-500:])
        if receipt.get('lease') != self.active or receipt.get('commit') != self.args.sha or receipt.get('inject') != inject:
            raise ValueError('paired deploy receipt names another session, commit or fault')
        return receipt, result.returncode

    def boot_segment(self, boot_id):
        """One boot's serial: from its manager start to its init's boot-ID line."""
        serial = self.read(self.active, 'serial.txt')
        ends = [found.end() for found in re.finditer(r'(?m)\[init\] log boot-id=' + re.escape(boot_id) + r'\r?$', serial)]
        if len(ends) != 1:
            raise ValueError('the capture does not hold boot ' + boot_id + ' exactly once')
        start = serial.rfind('breenix-manager: started:', 0, ends[0])
        if start < 0:
            raise ValueError('boot ' + boot_id + ' has no manager start in the capture')
        segment = serial[serial.rfind('\n', 0, start) + 1:ends[0]]
        # One manager start, one selection and one kernel: a segment that also holds another
        # boot's init means SOL lost this boot's own manager start.
        if (segment.count('[init] log boot-id=') != 1
                or not re.search(r'breenix-manager: (booting (current|previous) |live flash: trial )', segment)):
            raise ValueError('the capture does not hold boot ' + boot_id + ' with its own manager start')
        return segment

    def root_checks(self, mounts, boot_id):
        """metal-boot's writable-root checks, run where the metal tools are installed."""
        script = ('import sys,json;sys.path.insert(0,"/opt/breenix-metal");'
                  'import metal_migration,metal_persist,metal_score;d=json.load(sys.stdin);'
                  'metal_migration.verify_mounts(d["mounts"],"paired upgrade",writable_root=True);'
                  'layout=metal_persist.read_disk()["layout"];'
                  'sys.exit(0 if metal_score.exact_breenfs_fence(d["serial"].splitlines(),layout) else '
                  '"the selected boot lacks the exact BreenFS system and home write fence")')
        result = self.remote('python3', '-c', script, stdin=None,
                             input=json.dumps(dict(mounts=mounts, serial=self.boot_segment(boot_id))))
        if result.returncode:
            raise ValueError((result.stderr.strip().splitlines() or ['the writable-root checks failed'])[-1])

    def s21(self, generation, power_on, boot_id):
        """Strict operator SSH with the baseline's pinned host key, timed from the deploy's power event.

        It must reach boot_id, the boot the deploy selected, and pass metal-boot's
        writable-root checks: the mounts, a sync, and that boot's write fence.
        """
        receipt = dict(boot=self.active, powerOn=power_on, passed=False, sshAttempts=0)
        def ssh(command, output=None):
            receipt['sshAttempts'] += 1
            result = self.probe.ssh(command)
            self.probe.require(result, output)
            return result.stdout
        try:
            ssh('id -u', self.site['OPERATOR_UID'])
            # A later fence failure must not look like a changed SSH key.
            receipt['fingerprint'] = self.fingerprint
            ssh('cat /run/breenix/boot-id', boot_id)
            mounts = ssh('/bin/cat /proc/mounts')
            roots = [line.split()[0] for line in mounts.splitlines() if line.split()[1:3] == ['/', 'breenfs']]
            if len(roots) != 1 or not re.fullmatch(r'gen-[A-Za-z0-9-]{1,64}', roots[0]):
                raise ValueError('the writable root mount names no generation')
            state = ssh('cat /run/breenix/services')
            _, services = self.host['parse_state'](state)
            for name in self.host['Services'].REQUIRED:
                row = services.get(name, {})
                if row.get('starts', 0) < 1 or (name != 'ntp' and (row.get('state') != 'running' or not row.get('pid'))):
                    raise ValueError('service not started: ' + name)
            ssh('/bin/ls -a "$HOME"')
            ssh('/usr/bin/sync')
            self.root_checks(mounts, boot_id)
            receipt.update(authenticated=True, strictHostKey=True, servicesStarted=True, homeReadable=True,
                           synced=True, bootId=boot_id, generation=roots[0][4:],
                           mounts=mounts, serviceState=state)
            receipt['completedAt'] = time.time()
            receipt['passed'] = power_on < receipt['completedAt'] <= power_on + 600 and roots[0][4:] == generation
        except Exception as error:
            receipt.update(error=type(error).__name__ + ': ' + str(error), completedAt=time.time())
        return receipt

    def attempt(self, broken, bootable=False):
        # DEV-385(3)(ii): each case deploys a pair in the running persistent session.
        # It needs only a live console and probe, which it restores itself.
        name = 'probe-failure' if bootable else 'broken' if broken else 'good'
        inject = 'upgrade-service-down' if bootable else 'upgrade-no-ssh' if broken else None
        before, offset, receipt, status = self.paired(name, inject)
        # The tools that built and ran this deploy, from its own receipt.
        result = dict(install=self.active, deploy=receipt, toolsCommit=receipt.get('toolsCommit'),
                      outcome={'committed': 'verified'}.get(receipt['result'], receipt['result']),
                      candidateGeneration=receipt['root'][4:], previousGeneration=receipt['previousRoot'][4:],
                      retainedRoots=receipt['retainedRoots'], reclaimed=receipt['reclaimed'])
        self.results[name] = result
        if status:
            raise ValueError('paired deploy exited ' + str(status))
        if result['toolsCommit'] != self.args.sha:
            raise ValueError('paired deploy ran tools commit ' + str(result['toolsCommit']) + ', not the category head')
        if result['previousGeneration'] != before['generation']:
            raise ValueError('upgrade did not retain the original paired generation')
        if result['outcome'] == 'verified':
            result['verification'] = self.s21(result['candidateGeneration'], receipt['rebootAt'], receipt['bootId'])
            # The manager promotes good's trial at its next start only if this token is on the box.
            committed = self.probe.ssh('sudo -n /bin/cat /root/.breenix-flash/committed')
            self.probe.require(committed, receipt['token'])
            result['committedToken'] = committed.stdout.strip()
        else:
            # The candidate's own probe is the deploy's: its unanswered SSH attempts after
            # the reboot, and for a bootable candidate those made while it ran.
            attempts = receipt['candidateUnanswered'] if bootable else receipt['unansweredSsh']
            result['verification'] = dict(generation=result['candidateGeneration'], passed=False,
                                          authenticated=receipt['trialAnswered'], sshAttempts=attempts)
            result['rollback'] = self.s21(result['previousGeneration'], receipt['rollbackAt'], receipt['bootId'])
        if bootable:
            capture = self.read(self.active, 'serial.txt')[offset:]
            start = capture.find('breenix-manager: live flash: trial ' + receipt['token'] + ' ')
            # The trial ends at the first sign of another selection: a manager start, a
            # rollback, CURRENT booting, or the candidate returning.
            ends = [at for at in (capture.find(marker, start + 1) for marker in (
                'breenix-manager: started:', 'breenix-manager: live flash: rollback',
                'breenix-manager: booting current', 'breenix-manager: live flash: candidate returned')) if at >= 0]
            trial = capture[start:min(ends, default=len(capture))] if start >= 0 else ''
            result['candidateBooted'] = 'Jumping to kernel entry point at' in trial and 'Breenix login: ' in trial
        self.connect()
        after = self.snapshot()
        expected = result['previousGeneration'] if broken else result['candidateGeneration']
        if after['generation'] != expected: raise ValueError('default slot did not select its paired userland')
        result['observations'] = [before, after]
        self.host['upgrade_cases']['upgrade'](result, broken, self.baseline, bootable=bootable)

    def released_generations(self):
        """Replay this category's deploys in order. Each must reclaim every root an earlier deploy
        kept or tried that the slot records no longer keep, and none that they keep. A completed
        generation is a released root that a CURRENT or PREVIOUS slot once named."""
        known, gone, named, released = set(), set(), set(), []
        for entry in self.results.get('deploys', []):
            kept, reclaimed = set(entry['kept']), set(entry['reclaimed'])
            wrong = sorted(reclaimed & (kept | {entry['root']}))
            if wrong:
                raise ValueError('the paired installer reclaimed ' + ', '.join(wrong) + ', which the slot records keep')
            due = known - gone - kept
            missing = sorted(due - reclaimed)
            if missing:
                raise ValueError('the paired installer did not reclaim ' + ', '.join(missing))
            released += [dict(generation=root, deploy=entry['case']) for root in sorted(due)]
            gone |= reclaimed
            known |= kept | {entry['root']}
            named |= set(entry['slots'])
        return [entry['generation'] for entry in released if entry['generation'] in named], released

    def physical_reclamation(self):
        """The manager promotes an acknowledged trial at the next deploy's reboot, so the PREVIOUS
        it displaces is released by the deploy after that. When the earlier cases left fewer
        deploys than that (DEV-385(3)(ii)), reclamation runs plain paired deploys of its own."""
        completed, released = self.released_generations()
        for _ in range(3):
            if completed:
                break
            receipt, status = self.paired('reclamation', None)[2:]
            if status or receipt['result'] != 'committed' or receipt.get('toolsCommit') != self.args.sha:
                raise ValueError('reclamation deploy ended ' + str(receipt['result']) + ' (exit ' + str(status)
                                 + ', tools ' + str(receipt.get('toolsCommit')) + ')')
            self.connect()
            completed, released = self.released_generations()
        if not completed:
            raise ValueError('physical reclamation needs an unreferenced completed generation')
        self.results['physicalReclamation'] = dict(generations=completed, released=released, install=self.active)

    def generation_proofs(self):
        """Compile and execute production installer fault cases on the boot host's build container."""
        if 'generationProof' in self.results: return
        base = self.env['BUILD_ROOT'] + '/upgrade-cases-' + self.anchor
        call = lambda *cmd, **kw: self.runner['in_build'](self.env, *cmd, capture_output=True, text=True, **kw)
        proof = {}
        owned = False
        try:
            made = call('mkdir', base)
            if made.returncode: raise ValueError('private generation test directory already exists')
            owned = True
            archive = base + '/source.tar'
            call(*installer_test_archive(self.env['BUILD_REPO'], self.args.sha, archive), check=True)
            call('tar', '-xf', archive, '-C', base, check=True)
            compiler = call('python3', '-c', 'from pathlib import Path;print(Path.home()/".cargo/bin/rustc")', check=True).stdout.strip()
            for command in installer_test_build(base, compiler):
                built = call(*command)
                if built.returncode or built.stderr:
                    raise ValueError('installer host harness did not compile cleanly: ' + built.stderr)
            for test, names in INSTALLER_TESTS:
                namespace = ['unshare', '--mount', '--propagation', 'private', '--'] if names == ('directory-aliases',) else []
                result = call('nice', '-n', '15', *namespace, base + '/installer-tests',
                              '--exact', 'tests::' + test, '--nocapture')
                receipt = dict(exit=result.returncode, executed='1 passed' in result.stdout,
                               stdout=result.stdout, stderr=result.stderr, commit=self.args.sha)
                for name in names: proof[name] = receipt
        finally:
            if owned: call('rm', '-rf', base)
        self.results['generationProof'] = proof

    def run_case(self, name):
        if name in ('good', 'broken', 'probe-failure'):
            self.attempt(name != 'good', bootable=name == 'probe-failure')
        else:
            self.generation_proofs()
            self.host['upgrade_cases']['generations'](self.results['generationProof'], name == 'reclamation')
            if name == 'reclamation':
                self.physical_reclamation()

    def restore_console(self):
        # A failed case can end after its deploy logged the console out.
        if self.active and self.console is None and self.baseline:
            self.connect()

    def cleanup(self):
        try:
            self.restore_console()
            if self.active and self.console:
                root = ('if [ -e ' + self.root_file + ' ]; then test "$(cat ' + self.root_file + ')" = '
                        + self.token + ' && rm ' + self.root_file + '; fi')
                self.console.run('sh -c ' + shlex.quote(root))
                home = ('f="$HOME/' + self.home_file + '"; if [ -e "$f" ]; then '
                        'test "$(cat "$f")" = ' + self.token + ' && rm "$f"; fi')
                self.probe.require(self.probe.ssh(home))
                self.console.run('sync')
        finally:
            try:
                self.stop()
            finally:
                self.scratch.cleanup()


def run(args, host):
    target = UpgradeSuite(args, host)
    manifest = json.loads(target.read(args.boot, 'definition/docs/suites/server.json'))
    effort = json.loads(target.read(args.boot, 'definition/docs/efforts/path.json'))
    fatal = json.loads(target.read(args.boot, 'definition/docs/boot-path.json'))['fatal'] + ['KERNEL PANIC:']
    records = dict(boot=args.boot, commit=args.sha, milestone='server/remote-upgrade', cases=[], cleanup=False, consoleGaps=[])
    captures = []
    try:
        target.prepare()
        records['baseline'] = target.baseline
        count = len(host['REMOTE_UPGRADE'])
        print(f'SUITE server START cases={count}', flush=True)
        for name, _ in host['REMOTE_UPGRADE']:
            start = time.monotonic()
            try:
                target.run_case(name)
                result, reason = 'PASS', ''
            except Exception as error:
                result, reason = 'FAIL', type(error).__name__ + ': ' + str(error)
            ms = int((time.monotonic() - start)*1000)
            records['cases'].append(dict(id='remote-upgrade/'+name, result=result, ms=ms, reason=reason))
            print(f'SUITE server CASE remote-upgrade/{name} {result} ms={ms} msg={reason}', flush=True)
    finally:
        try:
            target.cleanup()
            records['cleanup'] = True
        except Exception as error:
            records['cleanupError'] = str(error)
        records.update(target.results)
        try:
            for boot_id in target.boots:
                run = json.loads(target.read(boot_id, 'run.json'))
                if run.get('toolsCommit') != args.sha or not run.get('evidenceEligible'):
                    raise ValueError('category boot is ineligible or used another tools commit')
                events = [json.loads(line) for line in target.read(boot_id, 'events.jsonl').splitlines()]
                records['consoleGaps'].extend(dict(event, boot=boot_id) for event in capture_gaps(events))
                capture = target.read(boot_id, 'serial.txt')
                if any(re.search(pattern, capture) for pattern in fatal):
                    raise ValueError('fatal output in category boot ' + boot_id)
                captures.append(capture)
        except Exception as error:
            records.update(cleanup=False, auditError=str(error))
        target.remote('tee', target.root + args.boot + '/server-remote-upgrade.json', stdin=None,
                      input=json.dumps(records)+'\n')
    passed = sum(case['result'] == 'PASS' for case in records['cases'])
    print(f'SUITE server DONE passed={passed} failed={count-passed} skipped=0 total={count}', flush=True)
    serial = '\n'.join(captures)
    boot = json.loads(target.read(args.boot, 'run.json'))
    verdict = host['score'](manifest, effort, records, serial, boot, args.sha, fatal)
    print(verdict, flush=True)
    return 0
