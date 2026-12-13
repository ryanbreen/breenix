"""G26 amendment 2: run the core publisher through acceptance and real latch."""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'tests'))
from gt710_gr_live_unwind_test import item


class PresentAcceptance(unittest.TestCase):
    def test_acceptance_publishes_wait_without_retiring_the_latch(self):
        display = (ROOT / 'kernel/src/gpu/display.rs').read_text()
        core = (ROOT / 'kernel/src/gpu/mod.rs').read_text()
        fixture = (ROOT / 'tests/fixtures/gt710_present_acceptance.rs').read_text()
        methods = '\n'.join(item(source, marker) for source, marker in [
            (display, 'pub(super) fn present_accepted('),
            (display, 'pub(super) fn presented('),
            (display, '    fn unhold_scanouts_except('),
            (core, '    fn publish('),
            (core, '    fn submit_returned('),
            (core.replace('#[cfg(target_arch = "x86_64")]', ''), '    fn retire_if_done('),
        ]).replace('pub(super)', 'pub(crate)').replace('#[cfg(target_arch = "x86_64")]', '')
        # These are the actual return and zero-timeout WAIT predicates, with the
        # scheduler represented by a single poll of the fixture core.
        present = item(display, 'pub(super) fn present_as(')
        answer = present[present.index('    let outcome = wait_for'):present.index('    let outcome = match outcome')]
        answer = answer.replace('#[cfg(target_arch = "x86_64")]', '')
        wait = item(core, 'fn op_wait(')
        poll = wait[wait.index('    let outcome = wait_for_completion('):wait.index('    match outcome')]
        policy = '#[derive(Clone, Copy, PartialEq, Debug)]\n' + item(core, 'enum CompletionWait {')
        watchdog = item(core, '    fn watchdog(')
        start = watchdog.index('        use core::ops::Bound::{Excluded, Unbounded};')
        first_scan = watchdog.index('        let mut after = Unbounded;', start)
        hung = watchdog[start:watchdog.index('        let mut after = Unbounded;', first_scan + 1)]
        fixture = (fixture.replace('// WATCHDOG', hung).replace('// WAIT_POLICY', policy)
                   .replace('"../../kernel/', f'"{ROOT}/kernel/'))
        fixture = fixture.replace('// METHODS', methods).replace('// PRESENT_ANSWER', answer).replace('// WAIT_POLL', poll)
        priority = ['taskpolicy', '-b'] if sys.platform == 'darwin' else []
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp)
            (p / 'accept.rs').write_text(fixture)
            subprocess.run(priority + ['rustc', '--edition=2021', '--test', '-Dwarnings', str(p / 'accept.rs'), '-o', str(p / 'accept')], check=True)
            subprocess.run([str(p / 'accept'), '--nocapture'], check=True)


if __name__ == '__main__':
    unittest.main()
