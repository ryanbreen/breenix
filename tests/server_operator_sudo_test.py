"""The operator category and the power requests under the shipped sudo policy (#3195, #3196).

The persistent install's operator is in wheel, and `%wheel ALL=(root) NOPASSWD: ALL`
runs its sudo without a password. A synthetic guest applies that policy. The prompt and
`sudo -n` refusal cases must reach an account that a password rule governs, which
the runner sets up and removes. No QEMU is launched.
"""
import hashlib
from pathlib import Path
import re
import runpy
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest

ROOT = Path(__file__).resolve().parents[1]
HOST = runpy.run_path(str(ROOT / 'scripts/metal/server-suite'))
SHIPPED = '%wheel ALL=(root) NOPASSWD: ALL\n'
ALICE = 'alice ALL=(root) /usr/bin/id\n'
OPERATOR_KEY = 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIHostTestOnlyOperatorKey'


class Guest:
    """Accounts, keys and /etc/sudoers, with sudo's decision for each caller."""

    def __init__(self, policy=SHIPPED):
        self.policy = policy
        self.wheel = {'operator'}
        self.passwords = {'operator': 'operator-password'}
        self.keys = {}
        self.calls = []
        # Edits an administrator saves once a policy write has been sent, before the guest's shell reaches the file.
        self.edits_before_write = []

    def password_needed(self, user):
        """True or False for the last matching rule, None when no rule matches (denied)."""
        needed = None
        for line in self.policy.splitlines():
            words = line.split()
            if not words or words[0].startswith('#'):
                continue
            if words[0] == user or (words[0] == '%wheel' and user in self.wheel):
                needed = 'NOPASSWD:' not in words
        return needed


def done(stdout='', stderr='', code=0):
    return subprocess.CompletedProcess([], code, stdout, stderr)


class Probe:
    def __init__(self, guest, directory):
        self.guest, self.user, self.identity = guest, 'operator', directory / 'operator'
        self.edkey = directory / 'ed25519'
        self.edkey.with_suffix('.pub').write_text('ssh-ed25519 AAAAfixture breenix-server-suite-fixture\n')
        self.transcript = []

    def authorized(self, user, identity):
        if user == 'operator':
            return identity in (None, self.identity)
        return identity == self.edkey and self.guest.keys.get(user) == self.edkey.with_suffix('.pub').read_text()

    def ssh(self, script, user=None, identity=None, input=None, binary=False, **_):
        result = self.text_ssh(script, user, identity, input.decode() if binary else input)
        if binary:
            result.stdout, result.stderr = result.stdout.encode(), result.stderr.encode()
        return result

    def text_ssh(self, script, user, identity, input):
        guest, user = self.guest, user or self.user
        guest.calls.append((user, script))
        if not self.authorized(user, identity):
            return done(stderr='Permission denied (publickey).', code=255)
        sudo = script.startswith('sudo -n ')
        if sudo and guest.password_needed(user) is not False:
            refusal = 'a password is required' if guest.password_needed(user) else user + ' is not in the sudoers file.'
            if script.endswith('echo "sudo-status=$?"'):
                return done(stdout='sudo-status=1\n', stderr='sudo: ' + refusal + '\n')
            return done(stderr='sudo: ' + refusal + '\n', code=1)
        if script == 'id':
            return done('uid=1000(operator) gid=1000(operator) groups=1000(operator),10(wheel)\n')
        if script == 'sudo -n id -u':
            return done('0\n')
        if script == 'sudo -n /bin/cat /etc/sudoers':
            return done(guest.policy)
        if script.startswith('sudo -n /usr/sbin/useradd -m '):
            name = script.split()[-1]
            if name in guest.passwords:
                return done(stderr='useradd: name exists\n', code=1)
            guest.passwords[name] = None
            return done()
        if script.startswith('sudo -n /usr/sbin/userdel -r '):
            name = script.split()[-1]
            guest.passwords.pop(name)
            guest.keys.pop(name, None)
            return done()
        if script.startswith('sudo -n /bin/sh -c ') and '/etc/sudoers' in script:
            while guest.edits_before_write:
                guest.policy = guest.edits_before_write.pop(0)(guest.policy)
            # A guarded write renames only over the bytes it was computed from.
            guard = re.search(r'"\$1" != ([0-9a-f]{64}) ', script)
            if guard and hashlib.sha256(guest.policy.encode()).hexdigest() != guard[1]:
                return done('policy-changed\n', code=3)
            guest.policy = input
            return done()
        if script.startswith('sudo -n /bin/sh -c ') and 'authorized_keys' in script:
            name = re.search(r'/home/([a-z0-9]+)/\.ssh', script)[1]
            guest.keys[name] = input
            return done()
        raise AssertionError('unexpected guest command: ' + script)

    def require(self, result, output=None):
        HOST['Probe'].require(self, result, output)

    def session(self, user=None, identity=None, secrets=()):
        return Session(self, user or self.user, identity)


class Session:
    """bsh over an OpenSSH terminal: sudo prompts for the caller's password when its rule asks for one."""

    def __init__(self, probe, user, identity):
        self.probe, self.guest, self.user = probe, probe.guest, user
        if not probe.authorized(user, identity):
            raise ValueError('the SSH session did not authenticate')
        self.output, self.reply = 'bsh ~> ', None

    def __enter__(self):
        return self

    def __exit__(self, *_):
        return False

    def until(self, pattern, what, timeout=20):
        found = re.search(pattern if isinstance(pattern, bytes) else pattern.encode(), self.output.encode())
        if not found:
            raise ValueError('the SSH session did not show ' + what)
        self.output = self.output.encode()[found.end():].decode()
        return found

    def send(self, data):
        line = data.decode().rstrip('\n')
        self.guest.calls.append((self.user, 'tty: ' + ('<secret>' if self.reply else line)))
        if self.reply is not None:
            reply, self.reply = self.reply, None
            self.output += reply(line)
            return
        if line == 'exit':
            self.output += ''
        elif line.startswith('sudo -n /usr/bin/passwd ') and self.guest.password_needed(self.user) is False:
            name = line.split()[-1]
            first = []
            def retype(again):
                if again != first[0]:
                    return 'passwd: the passwords do not match\r\nbsh ~> '
                self.guest.passwords[name] = again
                return 'passwd: password updated for ' + name + '\r\nbsh ~> '
            def new(password):
                first.append(password)
                self.reply = retype
                return 'Retype new password: '
            self.reply = new
            self.output += 'New password: '
        elif line == 'sudo id':
            root = 'uid=0(root) gid=0(root) groups=0(root)\r\nbsh ~> '
            needed = self.guest.password_needed(self.user)
            if needed is None:
                self.output += 'sudo: refused\r\nbsh ~> '
            elif needed:
                self.reply = lambda typed: root if typed == self.guest.passwords[self.user] else 'sudo: 3 incorrect password attempts\r\nbsh ~> '
                self.output += '[sudo] password for ' + self.user + ': '
            else:
                self.output += root
        else:
            raise AssertionError('unexpected terminal line: ' + line)


class OperatorSudoTest(unittest.TestCase):
    def operator(self, guest, directory):
        probe = Probe(guest, directory)
        session = SimpleNamespace(logout=lambda: None)
        return HOST['Operator'](probe, session, session, 1000, 'operator-password', OPERATOR_KEY,
                                lambda user, password: session)

    def test_prompt_and_refusal_run_as_a_password_rule_account_and_cleanup_restores_the_policy(self):
        guest = Guest()
        with tempfile.TemporaryDirectory() as directory:
            operator = self.operator(guest, Path(directory))
            for case in ('ssh-id', 'sudo-n-refused', 'sudo-password-root'):
                operator.run_case(case)
            name = operator.rule['name']
            self.assertNotIn(name, guest.wheel)
            # The account's rule asks for its password; the operator keeps the shipped rule.
            self.assertTrue(guest.password_needed(name))
            self.assertFalse(guest.password_needed('operator'))
            self.assertIn((name, 'sudo -n true; echo "sudo-status=$?"'), guest.calls)
            self.assertIn((name, 'tty: sudo id'), guest.calls)
            self.assertEqual(guest.passwords[name], operator.rule['password'])
            operator.cleanup()
        self.assertEqual(guest.policy, SHIPPED)
        self.assertNotIn(name, guest.passwords)

    def test_cleanup_removes_only_its_rule_and_keeps_edits_made_during_the_run(self):
        guest = Guest()
        with tempfile.TemporaryDirectory() as directory:
            operator = self.operator(guest, Path(directory))
            operator.run_case('sudo-n-refused')
            guest.policy += 'alice ALL=(root) /usr/bin/id\n'
            operator.cleanup()
        self.assertEqual(guest.policy, SHIPPED + 'alice ALL=(root) /usr/bin/id\n')

    def test_cleanup_keeps_an_edit_saved_between_its_read_and_its_write(self):
        # The fix review's first reproduction: the rule is saved after cleanup has read the policy.
        guest = Guest()
        with tempfile.TemporaryDirectory() as directory:
            operator = self.operator(guest, Path(directory))
            operator.run_case('sudo-n-refused')
            guest.edits_before_write.append(lambda policy: policy + ALICE)
            operator.cleanup()
        self.assertEqual(guest.edits_before_write, [])
        self.assertEqual(guest.policy, SHIPPED + ALICE)

    def test_cleanup_never_comments_out_a_rule_beside_an_edited_fixture_block(self):
        # The fix review's second reproduction: Alice's rule is there first, the fixture block is moved above it
        # and its marker gains a second '#'. Cleanup must not touch a line it did not write.
        guest = Guest(SHIPPED + ALICE)
        with tempfile.TemporaryDirectory() as directory:
            operator = self.operator(guest, Path(directory))
            operator.run_case('sudo-n-refused')
            lines = guest.policy.splitlines(keepends=True)
            start = next(i for i, line in enumerate(lines) if HOST['FIXTURE_MARK'] in line)
            block = lines[start:start + 2]
            del lines[start:start + 2]
            block[0] = '#' + block[0]
            at = lines.index(ALICE)
            lines[at:at] = block
            edited = guest.policy = ''.join(lines)
            try:
                operator.cleanup()
                reported = ''
            except ValueError as error:
                reported = str(error)
        self.assertIn(ALICE, guest.policy.splitlines(keepends=True))
        self.assertEqual(guest.policy, edited)
        self.assertIn("fixture's sudo rule was changed during the run and is left in place", reported)

    def test_operator_must_hold_the_shipped_passwordless_rule(self):
        # A policy that still asks wheel for a password fails ssh-id instead of passing.
        guest = Guest(policy='%wheel ALL=(root) ALL\n')
        with tempfile.TemporaryDirectory() as directory:
            operator = self.operator(guest, Path(directory))
            with self.assertRaisesRegex(ValueError, 'remote output differs|OpenSSH failed'):
                operator.run_case('ssh-id')


class PowerRequestTest(unittest.TestCase):
    """The reboot and resting runners request shutdowns through sudo -n; nothing waits for a prompt."""

    def request(self, directory, mode):
        fake = directory / 'ssh'
        fake.write_text('import sys\n'
                        'open(sys.argv[1], "w").write(sys.argv[-1])\n'
                        'if sys.argv[2] == "refused":\n'
                        '    sys.stdout.write("sudo: a password is required\\r\\n"); sys.exit(1)\n'
                        'sys.exit(255)\n')
        probe = SimpleNamespace(common=[sys.executable, str(fake), str(directory / 'argv'), mode],
                                identity=directory / 'operator', user='operator', host='127.0.0.1')
        return HOST['PowerRequest'](probe, 'reboot')

    def test_request_runs_sudo_n_and_reports_a_refusal(self):
        with tempfile.TemporaryDirectory() as scratch:
            directory = Path(scratch)
            request = self.request(directory, 'refused')
            request.process.wait(timeout=10)
            with self.assertRaisesRegex(ValueError, 'sudo refused the request: sudo: a password is required'):
                request.check()
            request.close()
            self.assertEqual((directory / 'argv').read_text(), 'sudo -n /sbin/reboot')

    def test_session_ended_by_the_shutdown_is_not_a_refusal(self):
        with tempfile.TemporaryDirectory() as scratch:
            request = self.request(Path(scratch), 'reset')
            request.process.wait(timeout=10)
            request.check()
            request.close()


if __name__ == '__main__':
    unittest.main()
