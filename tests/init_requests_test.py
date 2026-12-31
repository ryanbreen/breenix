"""init's requests, on real sockets and tables: what it cannot read or write ends nothing that runs.

The methods are the production ones; processes, accounts, and the run level's records are stood in for."""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

from gt710_gr_live_unwind_test import item

ROOT = Path(__file__).resolve().parents[1]
SOURCE = 'userspace/programs/src/init_services.rs'
TABLES = 'libs/libbreenix/src/services.rs'

ITEMS = ('struct Pending ', 'struct Connection ', 'struct Ended ', 'enum AfterStop ', 'enum State ', 'impl State {\n    fn name(',
         'impl State {\n    /// A process', 'struct Entry ', 'impl Entry ', 'pub enum Scope ', 'fn login_terminal(', 'fn in_scope(',
         'fn console_login(', 'fn own_login(', 'fn elsewhere(', 'fn rescue_login(', 'fn spare_descriptors(', 'fn open_control(',
         'fn whole_session(', 'fn asks_root(',
         'fn root_can_sign_in(', 'fn as_it_starts(')
METHODS = ('fn serve(', 'fn request(', 'fn enable(', 'fn control(', 'fn reload(', 'fn stop(', 'fn answer_waiting(',
           'fn send_answers(', 'fn publish_state(', 'fn write_state(', 'fn needs_hold(', 'fn unmet(', 'fn start_due(',
           'fn start(', 'fn finish(', 'fn schedule(', 'fn read_table(', 'fn has_name(', 'fn keep_a_login(', 'fn waits_for_console(',
           'fn console_holder(', 'fn no_login(', 'fn mark_stable(')
CONSTANTS = ('PORTION', 'REQUEST_MS', 'REQUESTS', 'REQUESTS_OF_USERS', 'SPARE_DESCRIPTORS', 'STATE_RETRY_MS', 'PROCESSES_STAY',
             'OVERTAKEN', 'UNRECORDED', 'DESKTOP', 'EBUSY', 'OWN_LOGIN', 'SULOGIN', 'LOGIN_WAIT_MS')


class Requests(unittest.TestCase):
    def test_what_init_cannot_read_or_write_ends_nothing(self):
        old = os.environ.get('INIT_OLD_COMMIT')

        def text(path):
            return subprocess.check_output(['git', 'show', f'{old}:{path}'], text=True) if old else (ROOT / path).read_text()

        # The commit before the rule about what a service should be had this name for it.
        source = text(SOURCE).replace('answer_overtaken(', 'answer_waiting(')
        derive = '#[derive(Clone, Copy, PartialEq, Eq, Debug)]\n'
        parts = {name: '\n'.join((derive if 'enum ' in marker else '') + item(source, marker)
                                 for marker in markers if marker in source)
                 for name, markers in (('ITEMS', ITEMS), ('METHODS', METHODS))}
        parts['CONSTANTS'] = '\n'.join(line for line in source.splitlines()
                                       if line.startswith(tuple(f'const {name}: ' for name in CONSTANTS)))
        harness = (ROOT / 'tests/fixtures/init_requests.rs').read_text()
        with tempfile.TemporaryDirectory(prefix='init-requests-') as tmp:
            tables = Path(tmp) / 'services.rs'
            tables.write_text(text(TABLES).split('#[cfg(test)]')[0])
            if 'pub const OVERTAKEN' in tables.read_text(): parts['CONSTANTS'] += '\nuse services::OVERTAKEN;'
            for name, part in parts.items():
                part = part.replace('Path::new("/")', '&root()').replace('services::STATE', 'state()')
                for place in ('SOCKET', 'RUN_DIR', 'RUNTIME_TABLES'):
                    part = part.replace(f'services::{place}', f'&*here(services::{place})')
                harness = harness.replace(f'// {name}\n', part + '\n')
            path, binary = Path(tmp) / 'requests.rs', Path(tmp) / 'requests'
            path.write_text(harness)
            subprocess.run(['rustc', '--edition=2021', '--test', path, '-o', binary], check=True)
            subprocess.run([binary, '--test-threads=1'], check=True)


if __name__ == '__main__':
    unittest.main()
