"""The time client's marker of a clock that is no more, and what the preferences helper makes of init's answers.

Both are the production functions, on files in a folder of the test."""
from pathlib import Path
import os
import subprocess
import tempfile
import unittest

from gt710_gr_live_unwind_test import item

ROOT = Path(__file__).resolve().parents[1]

CLOCK = r'''
use std::{cell::Cell, fs};
const STEPPED: &str = "stepped";
thread_local! { static WALL: Cell<i128> = const { Cell::new(5_000_000_000_000) }; static RAW: Cell<u64> = const { Cell::new(0) }; }
fn both() -> (i128, u64) { (WALL.get(), RAW.get()) }
SEEN
CODE
fn pass(seconds: u64) { WALL.set(WALL.get() + i128::from(seconds) * 1_000_000_000); RAW.set(RAW.get() + seconds * 1_000_000_000); }
fn main() {
    let mut clock = Clock::load();
    pass(1);
    assert!(!clock.is_set());
    fs::write(STEPPED, "1 0 0").unwrap();
    pass(1);
    assert!(!clock.is_set() && fs::exists(STEPPED).unwrap());
    // Somebody sets the clock, and the marker cannot be removed: it is a folder here.
    fs::remove_file(STEPPED).unwrap();
    fs::create_dir(STEPPED).unwrap();
    WALL.set(WALL.get() - 7_200_000_000_000);
    clock.is_set();
    pass(5);
    clock.is_set();
    fs::remove_dir(STEPPED).unwrap();
    fs::write(STEPPED, "1 0 0").unwrap();
    pass(5);
    assert!(clock.is_set(), "the change is still there to be found");
    assert!(!fs::exists(STEPPED).unwrap());
    pass(5);
    assert!(!clock.is_set());
}
'''

ANSWERS = r'''
use std::{cell::RefCell, fs};
mod libbreenix { pub mod services { pub const OVERTAKEN: &str = "a later request overtook this one"; } }
mod network_time { pub const FLAG: &str = "flag"; }
mod timeconf { pub const SNTP_SERVERS: &str = "servers"; }
mod timechange {
    pub fn servers_file(_: &[u8], servers: &[String]) -> Vec<u8> { servers.join(" ").into_bytes() }
    pub fn flag_file(on: bool) -> &'static [u8] { if on { b"on" } else { b"off" } }
}
const SVC: &str = "svc";
const NTP_SERVICE: &[u8] = b"ntp";
thread_local! { static ANSWER: RefCell<String> = Default::default(); }
fn publish(path: &str, bytes: &[u8]) -> Result<(), String> { fs::write(path, bytes).map_err(|e| e.to_string()) }
fn snapshot(path: &str) -> Result<Option<Vec<u8>>, String> { Ok(fs::read(path).ok()) }
fn run(_: &str, _: &[&[u8]]) -> Result<(), String> {
    // Somebody turns it off meanwhile.
    fs::write("flag", "off").unwrap();
    Err(ANSWER.with(|answer| answer.borrow().clone()))
}
CODE
fn main() {
    let files = || (fs::read_to_string("flag").unwrap(), fs::read_to_string("servers").unwrap());
    for (answer, kept) in [("svc: error init is busy", ("on", "old")), ("svc: ntp does not start: a later request overtook this one", ("off", "new"))] {
        fs::write("flag", "on").unwrap();
        fs::write("servers", "old").unwrap();
        ANSWER.with(|text| *text.borrow_mut() = answer.into());
        let made = network_time(true, &["new".into()]);
        assert_eq!((files(), made.is_ok()), ((kept.0.into(), kept.1.into()), kept.0 == "off"), "{answer}");
    }
}
'''


def text(path):
    old = os.environ.get('INIT_OLD_COMMIT')
    return subprocess.check_output(['git', 'show', f'{old}:{path}'], text=True) if old else (ROOT / path).read_text()


class NetworkTime(unittest.TestCase):
    def run_program(self, program):
        with tempfile.TemporaryDirectory(prefix='network-time-') as tmp:
            path, binary = Path(tmp) / 'test.rs', Path(tmp) / 'test'
            path.write_text(program)
            subprocess.run(['rustc', '--edition=2021', '-Adead_code', path, '-o', binary], check=True)
            subprocess.run([binary], cwd=tmp, check=True)

    def test_a_marker_that_cannot_be_removed_is_tried_again(self):
        source, rate = (text(f'userspace/programs/src/{name}.rs') for name in ('ntp_client', 'clock_rate'))
        seen = '#[derive(Clone, Copy)]\n' + item(rate, 'pub struct Seen ') + item(rate, 'impl Seen ')
        # The structure is a tuple, so this has the methods after it too.
        self.run_program(CLOCK.replace('SEEN', seen).replace('CODE', item(source, 'struct Clock(')))

    def test_an_overtaken_request_puts_nothing_back(self):
        source = text('userspace/programs/src/bprefs_helper/ops.rs')
        parts = '\n'.join(item(source, marker) for marker in ('fn put_back(', 'fn network_time('))
        self.run_program(ANSWERS.replace('CODE', parts))


if __name__ == '__main__':
    unittest.main()
