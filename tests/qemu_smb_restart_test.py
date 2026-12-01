#!/usr/bin/env python3
import json
import fcntl
import os
from pathlib import Path
import signal
import subprocess
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parents[1]
HELPER = Path(os.environ.get('QEMU_SMB_HELPER', ROOT / 'scripts/qemu-smb-restart.py'))


class RestartTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.path = Path(self.tmp.name)
        self.metal_state = self.path / 'metal'
        self.metal_state.mkdir()
        self.qemu_state = self.path / 'qemu'
        self.qemu_state.mkdir()
        (self.qemu_state / 'ready').touch()
        self.serial = self.path / 'serial'
        self.serial.touch()
        self.log = self.path / 'ssh.log'
        ssh = self.path / 'ssh'
        ssh.write_text('''#!/usr/bin/env python3
import os, shlex, sys
command = sys.argv[-1]
if 'exec sudo -n incus ' in command:
    parts = shlex.split(command.split('exec sudo -n incus ', 1)[1])
    os.execvp('incus', ['incus', *parts])
parts = shlex.split(command.split('exec python3 -u -c ', 1)[1])
exec(parts[0])
''')
        incus = self.path / 'incus'
        incus.write_text('''#!/usr/bin/env python3
import os, sys
instance = sys.argv[2]
args = sys.argv[sys.argv.index('--') + 1:]
if instance == 'breenix-qemu-smb':
    assert args[:3] == ['python3', '-u', '-c'], args[:3]
    args[3] = args[3].replace('/var/lib/breenix-qemu-smb', os.environ['QEMU_STATE'])
    args[3] = args[3].replace('/srv/smb/rw', os.environ['QEMU_STATE'])
os.execvp(args[0], args)
''')
        incus.chmod(0o755)
        systemctl = self.path / 'systemctl'
        systemctl.write_text('''#!/usr/bin/env python3
import fcntl, os, sys
from pathlib import Path
with (Path(os.environ['QEMU_STATE']) / 'lease.lock').open('a') as lock:
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        state = 'unlocked'
    except BlockingIOError:
        state = 'locked'
with open(os.environ['SSH_LOG'], 'a') as log:
    log.write('action ' + sys.argv[1] + ' ' + state + '\\n')
''')
        systemctl.chmod(0o755)
        sudo = self.path / 'sudo'
        sudo.write_text('#!/bin/sh\nshift\nexec "$@"\n')
        sudo.chmod(0o755)
        site = self.path / 'site'
        import sys
        sys.path.insert(0, str(ROOT / 'scripts'))
        from vm_site import REQUIRED
        site.write_text(''.join(f'{key}=fixture\n' for key in REQUIRED) + 'SMB_TEST_SSH_HOST=fixture\n')
        site.chmod(0o600)
        ssh.chmod(0o755)
        self.env = dict(os.environ, PATH=str(self.path) + os.pathsep + os.environ['PATH'], SSH_LOG=str(self.log), BREENIX_VM_SITE=str(site),
                        BREENIX_METAL_STATE=str(self.metal_state), QEMU_STATE=str(self.qemu_state),
                        METAL_INSTANCE='metal-fixture', SMB_TEST_INSTANCE='fixture')

    def run_helper(self, *args):
        return subprocess.run(['python3', str(HELPER), *args], env=self.env, capture_output=True, text=True, timeout=5)

    def watch(self):
        proc = subprocess.Popen(['python3', str(HELPER), 'watch', '--serial', str(self.serial)], env=self.env)
        self.addCleanup(lambda: proc.poll() is None and proc.kill())
        return proc

    def wait_requests(self, count):
        record = Path(str(self.serial) + '.smb-restart.json')
        for _ in range(100):
            if record.exists():
                data = json.loads(record.read_text())
                if len(data['requests']) >= count and all('exit' in x for x in data['requests']):
                    return data
            time.sleep(.05)
        self.fail('helper did not process requests')

    def test_admission_isolated_from_metal_lease(self):
        lease = self.metal_state / 'lease.json'
        contents = '{"id":"r240","kind":"persistent","state":"powered"}'
        lease.write_text(contents)
        result = self.run_helper('check')
        self.assertEqual(result.returncode, 0, result.stderr)
        with (self.qemu_state / 'lease.lock').open('a') as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            result = self.run_helper('check')
            self.assertNotEqual(result.returncode, 0)
            self.assertIn('admission', result.stderr.lower())
        self.assertEqual(lease.read_text(), contents)

    def test_boot_holds_qemu_admission_through_smb_cleanup(self):
        marker, release = self.path / 'running', self.path / 'release'
        child = self.path / 'guest.py'
        child.write_text("from pathlib import Path\nimport os, time\n"
                         "assert os.environ['BREENIX_QEMU_SMB_GUARDED'] == '1'\n"
                         f"Path({str(marker)!r}).touch()\n"
                         f"while not Path({str(release)!r}).exists(): time.sleep(.02)\n")
        proc = subprocess.Popen(['python3', str(HELPER), 'run', '--serial', str(self.serial),
                                 '--', 'python3', str(child)],
                                env=self.env, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        self.addCleanup(lambda: proc.poll() is None and proc.kill())
        for _ in range(100):
            if marker.exists() or proc.poll() is not None: break
            time.sleep(.05)
        self.assertTrue(marker.exists(), proc.communicate(timeout=5) if proc.poll() is not None else 'no child')
        with (self.qemu_state / 'lease.lock').open('a') as lock:
            with self.assertRaises(BlockingIOError):
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        contender = self.run_helper('check')
        self.assertNotEqual(contender.returncode, 0)
        self.serial.write_text('SUITE gui-apps SMBSTOP guskit/smb-share-gone seq=1\n')
        self.wait_requests(1)
        release.touch()
        stdout, stderr = proc.communicate(timeout=10)
        self.assertEqual(proc.returncode, 0, (stdout, stderr))
        with (self.qemu_state / 'lease.lock').open('a') as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        self.assertEqual([line for line in self.log.read_text().splitlines()
                          if line.startswith('action ')], ['action stop locked', 'action start locked'])

    def test_requests_and_cleanup(self):
        proc = self.watch()
        with self.serial.open('a') as f:
            f.write('SUITE gui-apps SMBSTOP guskit/smb-share-gone seq=1\n' * 2)
            f.write('SUITE other SMBSTOP guskit/smb-share-gone seq=2\n')
            f.write('SUITE gui-apps SMBSTART guskit/smb-share-gone seq=2\n')
        self.wait_requests(2)
        proc.send_signal(signal.SIGTERM)
        self.assertEqual(proc.wait(timeout=5), 0)
        calls = self.log.read_text().splitlines()
        self.assertEqual(calls, ['action stop locked', 'action start locked'])

    def test_network_shares_restart_request_is_answered_once(self):
        proc = self.watch()
        self.serial.write_text('SUITE network-shares SMBRESTART smb/server-restart seq=7\n' * 2)
        try:
            record = self.wait_requests(1)
        finally:
            proc.send_signal(signal.SIGTERM)
            self.assertEqual(proc.wait(timeout=5), 0)
        self.assertTrue(record['requests'][0]['ok'])
        self.assertEqual(self.log.read_text().splitlines(), ['action restart locked'])
        self.assertEqual((self.qemu_state / '.restarted-7').read_bytes(), b'')

    def test_lone_stop_is_restored(self):
        proc = self.watch()
        self.serial.write_text('SUITE gui-apps SMBSTOP guskit/smb-share-gone seq=3\n')
        self.wait_requests(1)
        proc.send_signal(signal.SIGTERM)
        self.assertEqual(proc.wait(timeout=5), 0)
        self.assertEqual(self.log.read_text().splitlines(), ['action stop locked', 'action start locked'])
        self.assertEqual(json.loads(Path(str(self.serial) + '.smb-restart.json').read_text())['cleanupStartExit'], 0)


if __name__ == '__main__':
    unittest.main()
