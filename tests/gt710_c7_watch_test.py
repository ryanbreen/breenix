"""Stop the authorized production capture on clock loss or thermal trip."""
import importlib.util
from pathlib import Path
import unittest
import runpy
import subprocess
import tempfile

spec = importlib.util.spec_from_file_location('watch', Path(__file__).resolve().parents[1] / 'scripts/metal/gt710_c7_watch.py')
watch = importlib.util.module_from_spec(spec)
spec.loader.exec_module(watch)

class Watch(unittest.TestCase):
    def test_temperature_during_canonical_echo(self):
        root = Path(__file__).resolve().parents[1]
        driver = root / 'kernel/src/gpu/gk208'
        source = (driver / 'production.rs').read_text().split('fn guard_thread(')[1]
        # Run the worker's sampling and reporting code with a scripted
        # sensor and clock. Stop before the hardware shutdown path.
        body = source[source.index('let mut guard'):source.index('if guard.critical')]
        program = r'''
extern crate alloc;
use std::sync::atomic::{AtomicBool, Ordering};
static TRIPPED: AtomicBool = AtomicBool::new(false);
#[path="POLICY"] pub mod policy;
#[path="GRID_PATH"] pub mod grid;
mod raster {
    pub fn nearest_colour(_: [u8; 3]) -> u8 { unreachable!() }
    pub fn draws(character: u16) -> bool { character < 0x80 }
}
#[macro_export] macro_rules! diag_println { ($($arg:tt)*) => { println!($($arg)*) } }
pub use crate as log;
#[macro_export] macro_rules! info {
    (target: $target:literal, $($arg:tt)*) => { record!("INFO", $target, $($arg)*) }
}
#[macro_export] macro_rules! warn {
    (target: $target:literal, $($arg:tt)*) => { record!("WARN", $target, $($arg)*) }
}
fn main() {
    // Model the fully initialized x86 logger on an unclaimed tty1.
    let mut tty = grid::Grid::new();
    tty.set_storage(vec![grid::BLANK; 800].leak(), vec![grid::BLANK; 800].leak());
    tty.set_size(100, 8);
    let before = tty.generation();
    macro_rules! record {
        ($level:literal, $target:literal, $($arg:tt)*) => {{
            let text = format!($($arg)*);
            println!("[{:>5}] {}: {}", $level, $target, text);
            tty.write_kernel(format!("{:>5}: {}", $level, text).as_bytes(), true);
            tty.write_kernel(b"\n", false);
        }}
    }
    let base = 0;
    let mut tick = 0u64;
    let fallback = std::env::args().nth(1).as_deref() == Some("fallback");
    TRIPPED.store(fallback, Ordering::Release);
    BODY
        if fallback || tick == 241 {
            assert_ne!(tty.generation(), before, "trip missing from tty1");
        } else {
            assert_eq!(tty.generation(), before, "periodic sample drew on tty1");
        }
        if tick == 241 { break; }
        tick += 1;
    }
}
'''.replace('GRID_PATH', str(root / 'kernel/src/console/grid.rs')).replace(
            'POLICY', str(driver / 'production_policy.rs')).replace('BODY', body.replace(
            'read_temperature(base)', 'Ok(if tick == 241 {85} else {28 + (tick % 2) as u32 + base})'
        ).replace('now_ns()', 'tick * 250_000_000'))
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'guard.rs'
            path.write_text(program)
            subprocess.run(['rustc', '--edition=2021', '-Dwarnings', path, '-o', path.with_suffix('')], check=True)
            lines = subprocess.check_output([path.with_suffix('')], text=True).splitlines()
            fallback = subprocess.check_output([path.with_suffix(''), 'fallback'], text=True).splitlines()
        self.assertEqual(fallback, [
            '[ WARN] gt710: GT710_CLOCK_TEMPERATURE monotonic_ns=0 celsius=28 tripped=true',
            '[DEBUG] gt710: GT710_CLOCK_TEMPERATURE monotonic_ns=60000000000 celsius=28 tripped=true',
        ])
        echo = runpy.run_path(str(root / 'scripts/metal/server-suite'))['canonical_echo']
        self.assertEqual(echo('a'*8 + '\r\n' + lines[0] + '\r\n' + 'a'*56), 'a'*64)
        self.assertEqual(len(lines), 3)
        self.assertIn('monotonic_ns=60000000000 ', lines[1])
        self.assertTrue(lines[-1].startswith('[ WARN] gt710: '))
        self.assertIsNone(watch.stop_reason(lines[0]))
        self.assertEqual(watch.stop_reason(lines[-1]), 'thermal-guard-trip')
        trip = runpy.run_path(str(root / 'scripts/metal/gt710-suite'))['temperature_trip']
        self.assertFalse(trip(lines[0]))
        hot = lines[1].replace('celsius=28 ', 'celsius=85 ')
        self.assertTrue(trip(hot))
        self.assertEqual(watch.stop_reason(hot), 'thermal-guard-trip')
        self.assertTrue(trip('\n'.join(lines)))

    def test_startup_requires_full_clocks_and_counter(self):
        good = 'GT710_CLOCK_STARTUP full=true gpc_khz=1306451 gpc_counter_khz=81650 memory_khz=900001 temperature_c=34 status=ok'
        self.assertIsNone(watch.stop_reason(good))
        for old, new in [('full=true','full=false'), ('1306451','810000'), ('81650','50625'), ('900001','405000')]:
            self.assertIsNotNone(watch.stop_reason(good.replace(old, new)))
        self.assertIsNotNone(watch.stop_reason('GT710_CLOCK_FALLBACK reason=EXEC-timeout'))

    def test_startup_only_stops_at_the_record_and_keeps_fault_checks(self):
        good='GT710_CLOCK_STARTUP full=true gpc_khz=1306451 gpc_counter_khz=81650 memory_khz=900001 temperature_c=34 status=ok'
        self.assertEqual(watch.stop_reason(good,startup_only=True),'startup-observed')
        self.assertIsNone(watch.stop_reason('GT710_CLOCK_PMU_READY send=1 recv=2',startup_only=True))
        self.assertIsNotNone(watch.stop_reason(good.replace('full=true','full=false'),startup_only=True))

    def test_counter_attempts_are_checked_at_startup(self):
        bad = 'GT710_CLOCK_COUNTER attempt=1 khz=81650 cycles=1633000 b0_ns=210000 b1_ns=1000 interval_ns=20000000 bracket_ns=211000 accepted=false'
        good = 'GT710_CLOCK_COUNTER attempt=2 khz=81650 cycles=1633000 b0_ns=1000 b1_ns=1000 interval_ns=20000000 bracket_ns=2000 accepted=true'
        startup = 'GT710_CLOCK_STARTUP full=true gpc_khz=1306451 gpc_counter_khz=81650 memory_khz=900001 temperature_c=34 status=ok'
        def score(lines):
            state = watch.CounterEvidence()
            return [state.observe(line) for line in lines][-1]
        self.assertIsNone(score([bad, good, startup]))
        for line in (good.replace('b0_ns=1000', 'b0_ns=210000').replace('bracket_ns=2000', 'bracket_ns=211000'),
                     good.replace('khz=81650', 'khz=50000').replace('cycles=1633000', 'cycles=1000000'), good.replace('attempt=2 ', '')):
            self.assertIsNotNone(score([bad, line, startup]))
        self.assertIsNotNone(score([bad, startup]))
        self.assertIsNotNone(score([bad, startup.replace('full=true', 'full=false')]))

    def test_guard_display_fault_and_suite_completion(self):
        self.assertIsNone(watch.stop_reason('GT710_CLOCK_TEMPERATURE monotonic_ns=1000000000 celsius=84 tripped=false'))
        for line in ['GT710_CLOCK_TEMPERATURE monotonic_ns=2000000000 celsius=85 tripped=true',
                     'GT710_CLOCK_GUARD trip_c=85',
                     'GT710_NATIVE_FAULT reason=native present lost display health',
                     'GT710_C5F_ERROR C5f fresh display underflow or reporting state failure',
                     'PANIC: test']:
            self.assertIsNotNone(watch.stop_reason(line))
        # An attributed MMU fault is a required suite stimulus, not clock loss.
        self.assertIsNone(watch.stop_reason('GT710_NATIVE_MMU_FAULT code=0x60010002'))
        self.assertIsNone(watch.stop_reason('SUITE: gpu CASE 1 FAIL performance/coverage-throughput'))

if __name__ == '__main__': unittest.main()
