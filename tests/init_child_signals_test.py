"""A child of init starts with the default action of each signal, and with none blocked."""
from pathlib import Path
import re
import subprocess
import tempfile
import unittest

from gt710_gr_live_unwind_test import item

ROOT = Path(__file__).resolve().parents[1]
SOURCES = ROOT / 'userspace/programs/src'


class InitChildSignals(unittest.TestCase):
    def test_default_signals_undoes_what_init_ignores_and_blocks(self):
        reset = item((SOURCES / 'init_services.rs').read_text(), 'pub fn default_signals(')
        harness = r'''
mod host { unsafe extern "C" {
 pub fn signal(number: i32, handler: usize) -> usize;
 pub fn sigprocmask(how: i32, set: *const u32, old: *mut u32) -> i32;
} }
use host::{signal, sigprocmask};
const BLOCK: i32 = 1;
const SETMASK: i32 = 3;
mod signals {
 use super::host;
 pub const SIG_SETMASK: i32 = super::SETMASK;
 pub struct Sigaction { handler: usize }
 impl Sigaction { pub fn default_action() -> Self { Self { handler: 0 } } }
 pub fn sigaction(sig: i32, action: Option<&Sigaction>, _: Option<&mut Sigaction>) -> Result<(), String> {
  if sig < 32 { unsafe { host::signal(sig, action.unwrap().handler); } }
  Ok(())
 }
 pub fn sigprocmask(how: i32, set: Option<&u64>, _: Option<&mut u64>) -> Result<(), String> {
  let set = *set.unwrap() as u32;
  assert_eq!(unsafe { host::sigprocmask(how, &set, std::ptr::null_mut()) }, 0);
  Ok(())
 }
}
mod init { use super::signals as signal; RESET }
fn main() {
 let every = !0u32;
 for number in [1, 2, 13, 15, 17, 20] { unsafe { signal(number, 1); } }
 assert_eq!(unsafe { sigprocmask(BLOCK, &every, std::ptr::null_mut()) }, 0);
 init::default_signals();
 for number in (1..32).filter(|n| ![9, 17].contains(n)) {
  assert_eq!(unsafe { signal(number, 0) }, 0, "signal {number} kept an action");
 }
 let mut blocked = every;
 assert_eq!(unsafe { sigprocmask(BLOCK, std::ptr::null(), &mut blocked) }, 0);
 assert_eq!(blocked, 0, "signals stay blocked");
}
'''.replace('RESET', reset)
        with tempfile.TemporaryDirectory(prefix='init-signals-') as tmp:
            source, binary = Path(tmp) / 'signals.rs', Path(tmp) / 'signals'
            source.write_text(harness)
            subprocess.run(['rustc', '--edition=2021', '-Dwarnings', source, '-o', binary], check=True)
            subprocess.run([binary], check=True)

    def test_each_exec_in_init_follows_the_reset(self):
        for name in ('init.rs', 'init_services.rs'):
            source = (SOURCES / name).read_text()
            for call in re.finditer(r'\b(?:process::execve|execv)\(', source):
                before = source[:call.start()]
                child = before[before.rindex('ForkResult::Child'):]
                self.assertIn('default_signals();', child, f'{name} at {before.count(chr(10)) + 1}')

    def test_the_shells_give_their_jobs_the_default_pipe_signal(self):
        for path in (SOURCES / 'init_shell.rs', ROOT / 'libs/libbsh/src/lib.rs'):
            source = path.read_text()
            self.assertIn('SIGPIPE])', item(source, 'fn default_job_signals('))
            for call in re.finditer(r'\bprocess::execv\(|\bexecv\(', source):
                before = source[:call.start()]
                if 'ForkResult::Child' in (child := before[before.rindex('\nfn '):]):
                    child = child[child.rindex('ForkResult::Child'):]
                # bsh -c becomes sh without a fork, and takes only its own change back.
                self.assertRegex(child, r'default_job_signals\(\);|SIGPIPE, Some\(&dfl\)',
                                 f'{path.name} at {before.count(chr(10)) + 1}')


if __name__ == '__main__':
    unittest.main()
