"""Exercise the production miss-only trace through its receipt and export interfaces."""
from pathlib import Path
import unittest

from gt710_gr_live_unwind_test import item
import gt710_receipt_timing_test as timing

ROOT = Path(__file__).resolve().parents[1]


class PresentMissTrace(unittest.TestCase):
    run_fixture = timing.ReceiptTiming.run_fixture

    def test_miss_only_trace(self):
        gk208 = ROOT / 'kernel/src/gpu/gk208'
        native = (gk208 / 'native.rs').read_text()
        raster = '\n'.join([
            timing.statement(native, 'static RASTER_LATE:'),
            item(native, 'pub(in crate::gk208) fn take_raster_late(')
            .replace('pub(in crate::gk208)', 'pub(super)'),
        ])
        # Execute all existing Rust cases with the same production trace module.
        cases = (ROOT / 'tools/gpu-host-tests/tests/gk208_present_trace.rs').read_text()
        cases = cases.replace('../../../kernel/src/gpu/gk208/presentation_trace.rs',
                              str(gk208 / 'presentation_trace.rs'))
        # The original cases keep their std mutexes for output and serialization.
        cases = (cases.replace('use std::sync::Mutex;', 'use std::sync::Mutex as HostMutex;')
                 .replace(': Mutex<', ': HostMutex<').replace('= Mutex::new(', '= HostMutex::new('))
        boundaries = '''
extern crate self as spin;
pub struct Mutex<T>(std::sync::Mutex<T>);
impl<T> Mutex<T> {
    pub const fn new(value: T) -> Self { Self(std::sync::Mutex::new(value)) }
    pub fn lock(&self) -> std::sync::MutexGuard<'_, T> { self.0.lock().unwrap() }
}
mod native {
    // RASTER_LATE
}
'''.replace('// RASTER_LATE', raster)
        self.run_fixture(cases + boundaries)


if __name__ == '__main__':
    unittest.main()
