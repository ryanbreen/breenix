"""Exercise the production watchdog worker against ARM scheduling and I/O contracts."""
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


class WatchdogWorker(unittest.TestCase):
    def test_kcs_feeder_distinguishes_busy_and_wedged_root(self):
        harness = r'''
use std::cell::{Cell, RefCell};
#[path = "@ROOT@/kernel/src/drivers/watchdog_round.rs"] mod round;
#[path = "@ROOT@/kernel/src/drivers/watchdog_worker.rs"] mod worker;
use policy::wait;

thread_local! {
    static NOW: Cell<u64> = const { Cell::new(0) };
    static LAST_FEED: Cell<Option<u64>> = const { Cell::new(None) };
    static EXPIRED: Cell<bool> = const { Cell::new(false) };
    static ROOT_WEDGED: Cell<bool> = const { Cell::new(false) };
    static COMPLETED: Cell<u64> = const { Cell::new(0) };
    static STALL: Cell<bool> = const { Cell::new(false) };
    static RUNNING: Cell<bool> = const { Cell::new(false) };
    static FLAGS: Cell<u8> = const { Cell::new(0) };
    static EVENTS: RefCell<Vec<(u64, String)>> = const { RefCell::new(Vec::new()) };
}
mod policy {
    pub use super::round::{feed, Transport};
    pub fn health() -> Result<(), &'static str> {
        // The same disk either completes another command or stalls. Model
        // the device counters, but use the production rule to score them.
        let before = super::COMPLETED.get();
        let result = if super::NOW.get() == 0 {
            Ok(())
        } else {
            if !super::ROOT_WEDGED.get() { super::COMPLETED.set(before + 1); }
            Err("admission timeout")
        };
        super::round::allow_progress_on_admission_timeout(result, "admission timeout",
            || super::COMPLETED.get() != before)
    }
    pub fn wait(ms: u64) -> Result<(), &'static str> {
        let now = super::NOW.with(|v| {
            let delay = if v.get() == 0 && super::STALL.with(|stall| stall.get()) { 120_000 } else { ms };
            v.set(v.get() + delay);
            v.get()
        });
        if super::LAST_FEED.with(|v| v.get().is_some_and(|fed| now - fed >= 120_000)) {
            super::EXPIRED.with(|v| v.set(true));
            super::RUNNING.with(|v| v.set(false));
            super::FLAGS.with(|v| v.set(0x30));
        }
        if now < 180_000 { Ok(()) } else { Err("end of simulation") }
    }
}
#[macro_export]
macro_rules! serial_println {
    ($($arg:tt)*) => { record(format!($($arg)*)) }
}
#[macro_export]
macro_rules! diag_println {
    ($($arg:tt)*) => { record(format!($($arg)*)) }
}
fn record(message: String) {
    EVENTS.with(|events| events.borrow_mut().push((NOW.with(Cell::get), message)));
}
struct Kcs;
impl Kcs {
    fn new(_: u32) -> Self { Self }
    fn request(&mut self, command: u8, data: &[u8]) -> Result<([u8; 32], usize), &'static str> {
        match command {
            1 => assert!(data.is_empty()),
            0x24 => {
                assert_eq!(data, TIMER);
                record("set".to_string());
                FLAGS.with(|flags| flags.set(flags.get() & !data[3]));
                RUNNING.with(|v| v.set(false));
            }
            0x22 => {
                assert!(data.is_empty());
                RUNNING.with(|v| v.set(true));
                LAST_FEED.with(|v| v.set(Some(NOW.with(Cell::get))));
            }
            _ => panic!("unexpected request {command:#x}"),
        }
        Ok(([0; 32], 14))
    }
    fn get(&mut self) -> Result<[u8; 8], &'static str> {
        let running = RUNNING.with(Cell::get);
        let remaining = if running {
            let last = LAST_FEED.with(Cell::get).unwrap();
            ((120_000 - (NOW.with(Cell::get) - last)) / 100) as u16
        } else { 0 };
        let [lo, hi] = remaining.to_le_bytes();
        Ok([TIMER[0] | (u8::from(running) << 6), TIMER[1], TIMER[2], FLAGS.with(Cell::get),
            TIMER[4], TIMER[5], lo, hi])
    }
}
const PERIOD_MS: u64 = 20_000;
const TIMER: [u8; 6] = [4, 1, 0, 0x10, 0xb0, 4];
#[test]
fn scheduled_feeder_continues_through_healthy_storage_contention() {
    assert_eq!(worker::run(1), Err("end of simulation"));
    assert!(!EXPIRED.with(Cell::get));
    assert_eq!(LAST_FEED.with(Cell::get), Some(160_000));
}
#[test]
fn scheduled_feeder_lets_timer_expire_when_root_stops_progressing() {
    ROOT_WEDGED.with(|v| v.set(true));
    assert_eq!(worker::run(1), Err("end of simulation"));
    assert!(EXPIRED.with(Cell::get));
    assert_eq!(LAST_FEED.with(Cell::get), Some(0));
}
#[test]
fn an_expired_timer_is_reported_before_set_clears_the_flag() {
    STALL.with(|v| v.set(true));
    assert_eq!(worker::run(1), Err("end of simulation"));
    assert!(EXPIRED.with(Cell::get));
    assert_eq!(FLAGS.with(Cell::get), 0x20);
    EVENTS.with(|events| {
        let events = events.borrow();
        let expired = events.iter().position(|(ms, event)| *ms == 120_000 &&
            event == "[watchdog] expired-before-rearm flags=0x30 running=0 countdown-ticks=0")
            .expect("pre-Set expiry state should reach serial");
        let set = events.iter().position(|(ms, event)| *ms == 120_000 && event == "set").unwrap();
        assert!(expired < set);
    });
}
'''
        with tempfile.TemporaryDirectory() as scratch:
            test = Path(scratch) / 'kcs_worker.rs'
            binary = test.with_suffix('')
            test.write_text(harness.replace("@ROOT@", str(ROOT)))
            for cfg in ([], ['--cfg', 'feature="watchdog_fault_inject"']):
                with self.subTest(cfg=cfg):
                    subprocess.run(['rustc', '--edition=2021', '--test', '-Dwarnings', *cfg,
                                    str(test), '-o', str(binary)], check=True)
                    result = subprocess.run([str(binary)], capture_output=True, text=True)
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_workers_start_after_init_publication_before_init_runs(self):
        # Since E2.4 the init-loader kernel thread starts PID 1 through the
        # scheduler (design §6): the workers start once init's construction
        # is published and before its thread is made runnable.
        source = (ROOT / 'kernel/src/main_aarch64.rs').read_text()
        begin = source.index('fn start_init_from_elf(')
        end = source.index('\n}\n', begin)
        launch = source[begin:end]
        call = 'kernel::drivers::i6300esb::start();'
        self.assertEqual(source.count(call), 1)
        self.assertIn(call, launch, 'workers must not contend with init construction')
        self.assertLess(launch.index('manager.publish_init(publication)'), launch.index(call))
        self.assertLess(launch.index(call), launch.index('kernel::task::scheduler::spawn(init_thread);'))

    def test_timer_wait_switches_inline_and_health_io_can_sleep(self):
        fixture = (ROOT / "tests/fixtures/watchdog_worker_arm.rs.in").read_text()
        with tempfile.TemporaryDirectory() as scratch:
            source = Path(scratch) / "worker.rs"
            binary = source.with_suffix("")
            source.write_text(fixture.replace("@ROOT@", str(ROOT)))
            subprocess.run(["rustc", "--edition=2021", "-Dwarnings", str(source), "-o", str(binary)],
                           check=True, timeout=30)
            result = subprocess.run([str(binary)], capture_output=True, text=True, timeout=10)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)


if __name__ == '__main__':
    unittest.main()
