"""Automated R240 resting-state category under S20 and operator ruling S25."""
import json
from pathlib import Path
import re
import subprocess
import tempfile
import time


class Lab:
    def __init__(self, api, args, scratch):
        self.api, self.args = api, args
        self.runner = api['runpy'].run_path(str(Path(api['__file__']).with_name('metal-run')))
        self.env = self.runner['host_env']()
        self.site = json.loads(self.remote('python3', '-c',
            'import sys,json;sys.path.insert(0,"/opt/breenix-metal");import metal_lib;'
            's=metal_lib.load_site();print(json.dumps({k:s.get(k) for k in '
            '("SERVER_SSH_HOST","OPERATOR_USER","OPERATOR_UID","OPERATOR_PASSWORD",'
            '"OPERATOR_SSH_PUBLIC_KEY","CONSOLE_USER","CONSOLE_PASSWORD")}))').stdout)
        identity = next((p.with_suffix('') for p in (Path.home() / '.ssh').glob('*.pub')
            if p.read_text().split()[:2] == self.site['OPERATOR_SSH_PUBLIC_KEY'].split()[:2]
            and p.with_suffix('').is_file()), None)
        if identity is None:
            raise ValueError('no operator private key on boot host')
        self.probe = api['Probe'](self.site['SERVER_SSH_HOST'], self.site['OPERATOR_USER'], identity, scratch)
        self.current = args.boot

    def remote(self, *cmd, **kw):
        return self.runner['in_metal'](self.env, *cmd, capture_output=True, text=True, **kw)

    def read(self, boot, name):
        result = self.remote('cat', '/var/lib/breenix-metal/boots/' + boot + '/' + name)
        return result.stdout if result.returncode == 0 else ''

    def save(self, name, value):
        self.remote('python3', '-c', 'import sys,json;sys.path.insert(0,"/opt/breenix-metal");'
            'import metal_lib as m;m.write_json(m.boot_dir(sys.argv[1])/sys.argv[2],json.load(sys.stdin))',
            self.args.boot, name, input=json.dumps(value), stdin=None, check=True)

    def lease(self):
        result = self.remote('cat', '/var/lib/breenix-metal/lease.json')
        return json.loads(result.stdout) if result.returncode == 0 else {}

    def locked(self):
        return self.remote('test', '-d', '/var/lib/breenix-metal/branch-tools.lock').returncode == 0

    def wait(self, predicate, seconds, why):
        until = time.monotonic() + seconds
        while True:
            value = predicate()
            if value:
                return value
            if time.monotonic() >= until:
                raise ValueError(why)
            time.sleep(2)

    def events(self, boot):
        return [json.loads(line) for line in self.read(boot, 'events.jsonl').splitlines()]

    def launch(self, *words):
        result = subprocess.run(['python3', str(Path(self.api['__file__']).with_name('metal-run')), *words],
            capture_output=True, text=True, timeout=300)
        if result.returncode:
            raise ValueError('boot launch refused: ' + result.stderr[-300:])
        ids = re.findall(r'"id":\s*"(\d{8}T\d{6}Z-metal)"', result.stdout)
        if not ids:
            raise ValueError('boot launch returned no identity')
        return ids[0]

    def ended(self, boot):
        return bool(self.read(boot, 'ended'))

    def queued_at(self, source, test):
        lease = self.lease()
        if lease.get('id') != source:
            raise ValueError('baseline lost lease before queue admission was observed')
        for entry in lease.get('queue', []):
            if entry['id'] == test:
                return entry['enqueued']
        if self.ended(test):
            raise ValueError('test ended before queue admission')

    def pin(self):
        self.wait(lambda: 'bsshd: listening on ' in self.read(self.current, 'serial.txt'), 600, 'SSH never started')
        console = self.api['Console'](lambda *c, **kw: self.runner['in_metal'](self.env, *c, **kw),
            self.current, '/var/lib/breenix-metal/boots/' + self.current,
            self.site['CONSOLE_USER'], self.site['CONSOLE_PASSWORD'])
        try:
            self.probe.run_case('host-key', console.service_log('bsshd'))
        finally:
            console.logout()

    def boot_id(self):
        def read():
            result = self.probe.ssh('cat /run/breenix/boot-id')
            # bsshd binds before DHCP completes. Only initial transport
            # readiness is retried; authentication and command failures fail.
            if (result.returncode == 255 and any(message in result.stderr
                    for message in ('Connection refused', 'Connection timed out', 'No route to host'))):
                return None
            self.probe.require(result)
            return result.stdout.strip()
        return self.wait(read, 600, 'persistent SSH transport never became ready')

    def idle(self, source, seconds=1800):
        self.wait(lambda: self.ended(source), seconds, 'test did not finish')
        def candidate():
            lease = self.lease()
            return lease.get('id') if lease.get('id') != source and lease.get('kind') == 'persistent' else None
        self.current = self.wait(candidate, 120, 'empty queue did not start a persistent boot')
        self.wait(lambda: 'bsshd: listening on ' in self.read(self.current, 'serial.txt'), 600, 'idle SSH never started')
        self.boot_id()
        self.probe.require(self.probe.ssh('id -u'), self.site['OPERATOR_UID'])
        run = json.loads(self.read(self.current, 'run.json'))
        serial = self.read(self.current, 'serial.txt')
        entry = re.findall(r'breenix-manager: booting (current|previous) [a-f0-9]{40}', serial)
        return dict(boot=self.current, source=source, sourceEndedAt=float(self.read(source, 'ended')),
            startedAt=run['startedAt'], run=run, serial=serial, entry=entry[-1] if entry else None,
            authenticated=True, strictHostKey=True, queueEmpty=not self.lease().get('queue'))

    def slots(self):
        result = self.remote('python3', '-c', 'import sys,json;sys.path.insert(0,"/opt/breenix-metal");'
            'import metal_persist;print(json.dumps(metal_persist.read_disk()["slots"]))', check=True)
        return json.loads(result.stdout)

    def power(self, action):
        """Request the shutdown through the operator's passwordless wheel rule (#3196); the boot driver alone acts
        on the clean receipt."""
        request = self.api['PowerRequest'](self.probe, action)
        try:
            # init terminates the SSH session during its stop sequence.
            request.process.wait(timeout=120)
            request.check()
        finally:
            request.close()


def run(api, args):
    checks = api['runpy'].run_path(str(Path(api['__file__']).with_name('resting_cases.py')))
    with tempfile.TemporaryDirectory(prefix='server-resting-') as scratch:
        lab = Lab(api, args, Path(scratch))
        if not lab.locked():
            raise ValueError('machine-event acceptance requires the branch-tools lock')
        records = dict(boot=args.boot, commit=args.sha, milestone='server/resting-state', cases=[],
            evidence={}, cleanup=True, consoleGaps=[])
        lab.pin()
        print('SUITE server START cases=6', flush=True)
        returned_boot = None
        cancelled = None
        for name, _ in checks['CASES'][:-1]:
            started = time.monotonic()
            try:
                if name in ('one-shot', 'reboot-return', 'watchdog-return'):
                    # A failed assertion can leave a usable idle session, but
                    # a failed handoff can leave a different lane on the box.
                    lease = lab.lease()
                    if (lease.get('id') != lab.current or lease.get('kind') != 'persistent'
                            or lease.get('queue') or not json.loads(lab.read(lab.current, 'run.json')).get('resting')):
                        raise ValueError('no uncontested resting lease for ' + name)
                    source = lab.current
                    start = len(lab.read(source, 'serial.txt'))
                if name == 'clean-preempt':
                    source = lab.current
                    start = len(lab.read(source, 'serial.txt'))
                    test = lab.launch('boot', '--branch', args.branch, '--sha', args.sha, '--no-wait')
                    records['testBoot'] = test
                    # Share the test completion budget with admission. Polling
                    # latency must not buy extra time after the queue timestamp.
                    finish_by = time.monotonic() + 1800
                    queued = lab.wait(lambda: lab.queued_at(source, test), 1800, 'test never joined the lease queue')
                    records['queuedAt'] = queued
                    remaining = queued + checks['PREEMPT_SECONDS'] - time.time()
                    lab.wait(lambda: lab.ended(source), max(0, remaining), checks['PREEMPT_FAILURE'])
                    events = lab.events(source)
                    checks['preempted_at'](events, queued)
                    lab.wait(lambda: any(e['event'] == 'lease-claimed' for e in lab.events(test)), 60, 'test never acquired released lease')
                    preemption = lab.wait(lambda: lab.read(source, 'preemption.json'), 30, 'queued test has no preemption receipt')
                    value = dict(run=json.loads(lab.read(source, 'run.json')), exit=lab.read(source, 'exit-status').strip(),
                        serial=lab.read(source, 'serial.txt')[start:], events=events, queuedAt=queued,
                        test=test, preemption=json.loads(preemption),
                        testClaimedAt=next(e['t'] for e in lab.events(test) if e['event'] == 'lease-claimed'))
                    checks['clean'](value, args.sha)
                elif name == 'idle-return':
                    if cancelled or 'testBoot' not in records:
                        raise ValueError('not run, ' + (cancelled or 'no test boot') + ' after clean-preempt failed, '
                                         + records['cases'][0]['reason'])
                    test = records['testBoot']
                    value = lab.idle(test, max(0, finish_by - time.monotonic()))
                    if lab.read(test, 'exit-status').strip() != '0':
                        raise ValueError('preempting test boot failed')
                    build = json.loads(lab.read(test, 'delivery.json'))['build']
                    if build['commit'] != args.sha or json.loads(lab.read(test, 'run.json'))['toolsCommit'] != args.sha:
                        raise ValueError('test boot has wrong kernel or tools')
                    value['shutdownSerial'] = lab.read(source, 'serial.txt')[start:]
                    checks['returned'](value, args.sha)
                elif name == 'one-shot':
                    before = lab.slots()
                    once = lab.launch('boot', '--persistent', '--entry', 'previous', '--no-wait')
                    lab.wait(lambda: 'bsshd: listening on ' in lab.read(once, 'serial.txt'), 600, 'previous slot did not reach SSH')
                    if lab.lease().get('id') != once:
                        raise ValueError('one-shot lost the machine lease')
                    lab.current = once
                    once_run = json.loads(lab.read(once, 'run.json'))
                    once_serial = lab.read(once, 'serial.txt')
                    old_id = lab.boot_id()
                    lab.power('reboot')
                    lab.wait(lambda: any(e['event'] == 'requested-reboot-ready' for e in lab.events(once)),
                        600, 'one-shot reboot did not return to SSH')
                    new_id = lab.boot_id()
                    reset_run = json.loads(lab.read(once, 'run.json'))
                    entries = [e['entry'] for e in lab.events(once) if e['event'] == 'slot-boot']
                    serial = lab.read(once, 'serial.txt')
                    entry = re.findall(r'breenix-manager: booting (current|previous) [a-f0-9]{40}', serial)
                    lab.power('poweroff')
                    back = lab.idle(once)
                    back['shutdownSerial'] = lab.read(once, 'serial.txt')[len(serial):]
                    if lab.read(once, 'exit-status').strip() != '0':
                        raise ValueError('one-shot session did not complete normally')
                    value = dict(preemptSerial=lab.read(source, 'serial.txt')[start:], onceSerial=once_serial,
                        resetSerial=serial[len(once_serial):], onceRun=once_run, onceEntry=entry[0] if entry else None,
                        resetRun=reset_run, resetEntries=entries, beforeId=old_id, afterId=new_id,
                        beforeSlots=before, afterSlots=lab.slots(), returned=back)
                    checks['one_shot'](value, args.sha)
                elif name == 'reboot-return':
                    offset = len(lab.events(lab.current))
                    before = json.loads(lab.read(lab.current, 'run.json'))
                    old_id = lab.boot_id()
                    lab.power('reboot')
                    lab.wait(lambda: any(e['event'] == 'requested-reboot-ready' for e in lab.events(lab.current)[offset:]),
                        600, 'reboot did not return unaided')
                    serial = lab.read(lab.current, 'serial.txt')
                    entry = re.findall(r'breenix-manager: booting (current|previous) [a-f0-9]{40}', serial)
                    value = dict(resetSerial=serial[start:], beforeRun=before, afterRun=json.loads(lab.read(lab.current, 'run.json')),
                        beforeId=old_id, afterId=lab.boot_id(), entry=entry[-1] if entry else None,
                        events=lab.events(lab.current)[offset:], authenticated=True, strictHostKey=True)
                    checks['reboot'](value, args.sha)
                else:
                    target = api['Watchdog'](lab.probe, None, lab.remote, lab.runner, lab.env,
                        lab.current, args.sha, args.branch)
                    # Enqueue the fault without a runner stop: it must cleanly preempt too.
                    target.stopped = True
                    def poweroff():
                        nonlocal recovered
                        recovered = lab.read(target.boots[-1], 'serial.txt')
                        lab.power('poweroff')
                    recovered = ''
                    target.run_case('feeder-hang', clean_shutdown=poweroff)
                    value = json.loads(lab.read(target.boots[-1], 'watchdog-verdict.json'))
                    value['returned'] = lab.idle(target.boots[-1])
                    value['preemptSerial'] = lab.read(source, 'serial.txt')[start:]
                    value['recoveredSerial'] = recovered[recovered.rfind('UEFI bootloader started'):]
                    value['returned']['shutdownSerial'] = lab.read(target.boots[-1], 'serial.txt')[len(recovered):]
                    checks['watchdog'](value, args.sha)
                if name != 'clean-preempt':
                    returned_boot = lab.current
                records['evidence'][name] = value
                result, reason = 'PASS', ''
            except Exception as error:
                result, reason = 'FAIL', str(error)
                if name == 'clean-preempt' and 'testBoot' in records:
                    # A claimed test can still supply idle-return evidence.
                    # Cancel only our own waiter if it is still queued.
                    test = records['testBoot']
                    try:
                        if any(q['id'] == test for q in lab.lease().get('queue', [])):
                            subprocess.run(['python3', str(Path(api['__file__']).with_name('metal-run')),
                                            'stop', test], check=True)
                            cancelled = 'test boot ' + test + ' cancelled'
                    except Exception as cleanup:
                        records['cleanup'] = False
                        reason += ' (queue cleanup failed: ' + str(cleanup) + ')'
            records['cases'].append(dict(id='resting-state/' + name, result=result, reason=reason,
                ms=int((time.monotonic() - started) * 1000)))
            print('SUITE server CASE resting-state/' + name + ' ' + result + ' msg=' + reason, flush=True)
            records['session'] = lab.current
            records['known'] = lab.probe.known.read_text()
            lab.save('server-resting-state.json', records)
        started = time.monotonic()
        try:
            if returned_boot != lab.current:
                raise ValueError('not run, no session returned with verified evidence for the current lease')
            if lab.lease().get('id') != lab.current:
                raise ValueError('returned session does not hold the lease')
            run = json.loads(lab.read(lab.current, 'run.json'))
            entries = [e['entry'] for e in lab.events(lab.current) if e['event'] == 'slot-boot']
            value = dict(boot=lab.current, run=run, bootId=lab.boot_id(), lease=lab.lease().get('id'),
                entry=entries[-1] if entries else None, authenticated=True, strictHostKey=True)
            checks['ssh'](value, args.sha)
            records['evidence']['returned-ssh'] = value
            result, reason = 'PASS', ''
        except Exception as error:
            result, reason = 'FAIL', str(error)
        records['cases'].append(dict(id='resting-state/returned-ssh', result=result, reason=reason,
            ms=int((time.monotonic() - started) * 1000)))
        lab.save('server-resting-state.json', records)
        print('SUITE server CASE resting-state/returned-ssh ' + result + ' msg=' + reason, flush=True)
        passed = sum(case['result'] == 'PASS' for case in records['cases'])
        if passed != len(records['cases']):
            not_run = sum(case['reason'].startswith('not run,') for case in records['cases'])
            print(f'SUITE server DONE passed={passed} failed={6-passed} skipped=0 total=6 not_run={not_run}', flush=True)
            return 1
        checks['validate'](records['evidence'], args.sha)
        # The original baseline retains the definition and authenticated pinning capture.
        boot = json.loads(lab.read(args.boot, 'run.json'))
        serial = lab.read(args.boot, 'serial.txt')
        verdict = api['score'](json.loads(lab.read(args.boot, 'definition/docs/suites/server.json')),
            json.loads(lab.read(args.boot, 'definition/docs/efforts/path.json')), records, serial, boot, args.sha, ['KERNEL PANIC:'])
        lab.save('server-resting-state.json', records)
        lab.remote('python3', '-c', api['WATCHDOG_ARCHIVE'], '/var/lib/breenix-metal/boots/' + args.boot, check=True)
        print('SUITE server DONE passed=6 failed=0 skipped=0 total=6\n' + verdict, flush=True)
        return 0
