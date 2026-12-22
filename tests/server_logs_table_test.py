"""logs/table checks the services init supervises this boot from the table.

Console-mode init (Scope::All in userspace/programs/src/init_services.rs) leaves the desktop's
bdm out, so a console boot has no bdm.log written for it. A synthetic guest gives the case its table,
its published service state and its logs. No QEMU is launched.
"""
from pathlib import Path
import re
import runpy
from types import SimpleNamespace
import unittest

ROOT = Path(__file__).resolve().parents[1]
HOST = runpy.run_path(str(ROOT / 'scripts/metal/server-suite'))
BOOT = 'boot-now'
TABLE = (ROOT / 'libs/libbreenix/src/service-tables/aarch64').read_text()
NAMES = re.findall(r'^\[([a-z0-9-]+)\]', TABLE, re.M)


class Guest:
    """The table, init's published state and each log's header boot ID."""

    def __init__(self, supervised):
        self.supervised = list(supervised)
        # The model gives each table service a log; one that did not run this boot keeps an earlier boot's header.
        self.headers = {name: BOOT if name in self.supervised else 'boot-earlier' for name in NAMES}

    def state(self):
        lines = ['supervisor pid=1 began=1 entropy=2 network-up=3']
        for name in self.supervised:
            lines.append(f'service {name} state=running user=root restart=always needs=- pid=5 starts=1 '
                         'first=2 since=2 next=0 quick-failures=0 exit=- output=open')
        return '\n'.join(lines) + '\n'

    def ssh(self, command):
        if command == 'cat /etc/breenix/services':
            return SimpleNamespace(returncode=0, stdout=TABLE, stderr='')
        if command == 'cat /run/breenix/services':
            return SimpleNamespace(returncode=0, stdout=self.state(), stderr='')
        if command in ('cat /var/log/sshd.log', 'cat /var/log/kernel.log.1'):
            return SimpleNamespace(returncode=1, stdout='', stderr='Permission denied')
        raise AssertionError('unexpected ssh command: ' + command)

    def root(self, script):
        """Root's shell on the console: True when every assertion in the script holds."""
        for name, header in re.findall(r'test "\$\(head -n 1 /var/log/([a-z0-9-]+)\.log\)" = \'([^\']*)\'', script):
            want = f'BREENIX-LOG 1 boot={self.headers[name]} source={name} limit=262144 archives=4'
            if header != want:
                return False, ''
        if script.startswith('set -e; ls -ln '):
            paths = script[len('set -e; ls -ln '):].split(';')[0].split()
            return True, ''.join(f'-rw-r----- 1 0 4 120 Dec 12 12:00 {p}\n' for p in paths)
        return True, ''


class Console:
    def __init__(self, guest):
        self.guest = guest

    def run(self, command, timeout=30, done=None):
        inner = re.fullmatch(r"sh -c '(.*)'", command, re.S)
        script = inner.group(1).replace("'\"'\"'", "'") if inner else command
        ok, out = self.guest.root(script)
        return out + ('\nlogs-check-ok\n' if ok else '')


def logs_case(guest):
    case = object.__new__(HOST['Logs'])
    case.probe = SimpleNamespace(ssh=guest.ssh, require=lambda result: None)
    case.console = Console(guest)
    case.boot_id = BOOT
    return case


class LogsTableTest(unittest.TestCase):
    def test_table_includes_bdm(self):
        self.assertIn('bdm', NAMES)
        self.assertNotIn('bwm', NAMES)

    def test_console_boot_checks_the_supervised_services(self):
        guest = Guest(n for n in NAMES if n != 'bdm')
        logs_case(guest).case_table()

    def test_a_missing_daemon_still_fails(self):
        guest = Guest(n for n in NAMES if n not in ('bdm', 'ntp'))
        with self.assertRaisesRegex(ValueError, 'ntp'):
            logs_case(guest).case_table()

    def test_a_supervised_bdm_is_checked(self):
        guest = Guest(NAMES)
        guest.headers['bdm'] = 'boot-earlier'
        with self.assertRaises(ValueError):
            logs_case(guest).case_table()


if __name__ == '__main__':
    unittest.main()
