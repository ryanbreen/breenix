"""Run the present-rate measurement against periodic and damage-driven compositors.

The virtual clock and counter use integer nanoseconds; no wall-clock sleeps or
hardware are involved. Frame production keeps its own cadence, independent of
scanout, so the start phase covers arbitrary counter/clock boundaries.
"""
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest

from gt710_gr_live_unwind_test import item

ROOT = Path(__file__).resolve().parents[1]


class BreenGLPresentRate(unittest.TestCase):
    def test_rate_survives_production_value_emitter(self):
        suite = (ROOT / 'libs/libbreenix/src/suite.rs').read_text()
        case = item((ROOT / 'userspace/programs/src/suite_breengel/window_cases/composition.rs').read_text(),
                    'fn composition_present_rate(')
        unit = re.search(r'value\("composites-per-second", rate as i64, "([^"]+)"', case).group(1)
        fps = next(line.strip() for line in suite.splitlines() if 'let fps=readings.' in line)
        fixture = r'''
use std::sync::Mutex;
static RECORDS: Mutex<Vec<String>> = Mutex::new(Vec::new());
fn record(kind: &str, rest: &str) {
    assert_eq!(kind, "VALUE");
    RECORDS.lock().unwrap().push(rest.into());
}
#[path = "SUITE_VALUES"] mod values;
VALUE
struct Reading { name: String, number: i64, unit: String }
fn main() {
    value("composites-per-second", 60_020, "UNIT", Some((60_000, i64::MAX)));
    assert_eq!(*RECORDS.lock().unwrap(), vec![
        format!("composites-per-second=60020millihertz expect=60000..{}millihertz", i64::MAX)
    ], "the native acceptance rate must reach the serial VALUE path");
    for (number, unit, expected) in [(60_020, "millihertz", 60), (61, "hz", 61)] {
        let readings = [Reading { name: "composites-per-second".into(), number, unit: unit.into() }];
        FPS
        assert_eq!(fps, Some(expected), "stage FPS must be frames per second");
        std::hint::black_box(&readings[0].unit);
    }
}
'''.replace('SUITE_VALUES', str(ROOT / 'libs/libbreenix/src/suite_values.rs')).replace('VALUE\n', item(suite, 'pub fn value(') + '\n')
        fixture = fixture.replace('"UNIT"', '"' + unit + '"').replace('FPS\n', fps + '\n')
        with tempfile.TemporaryDirectory(prefix='breengel-rate-record-') as tmp:
            source = Path(tmp) / 'check.rs'
            source.write_text(fixture)
            binary = Path(tmp) / 'check'
            args = ['rustc', '--edition=2021', '-Dwarnings', str(source), '-o', str(binary)]
            if sys.platform == 'darwin':
                args = ['taskpolicy', '-b', *args]
            build = subprocess.run(args, capture_output=True, text=True)
            self.assertEqual(build.returncode, 0, build.stdout + build.stderr)
            run = subprocess.run([str(binary)], capture_output=True, text=True)
            self.assertEqual(run.returncode, 0, run.stdout + run.stderr)

    def test_periodic_compositor_across_start_phases(self):
        case = item((ROOT / 'userspace/programs/src/suite_breengel/window_cases/composition.rs').read_text(),
                    'fn composition_present_rate(')
        measurement = case[case.index('    let mut frame_times'):].rstrip()[:-1]
        fixture = r'''
use std::cell::RefCell;
type CaseResult = Result<(), breenix_suite::suite::CaseError>;
struct Model { ns: i128, centihz: i128, reported: Option<(i64, String)>, frames: u32, idle_tail: bool, idle_ns: i128, poll_lag: [i128; 2], damage_driven: bool }
thread_local! {
    static MODEL: RefCell<Model> = const { RefCell::new(Model {
        ns: 0, centihz: 6002, reported: None, frames: 0, idle_tail: false, idle_ns: 0, poll_lag: [0; 2], damage_driven: false,
    }) };
}
fn count(ns: i128, centihz: i128) -> u64 {
    (ns * centihz / 100_000_000_000) as u64
}
fn counter(name: &str) -> Result<u64, String> {
    assert_eq!(name, "composites");
    MODEL.with(|m| {
        let mut m = m.borrow_mut();
        if m.idle_tail && m.frames == 300 { m.ns += 230_000_000; m.idle_ns += 230_000_000; m.idle_tail = false; }
        let lag = if m.frames == 30 { m.poll_lag[0] } else if m.frames == 299 { m.poll_lag[1] } else { 0 };
        m.ns += 10_000 + lag; // Counter reads may finish after the event they observe.
        Ok(if m.damage_driven { u64::from(m.frames) } else { count(m.ns - m.idle_ns, m.centihz) })
    })
}
pub fn composite_clock() -> Result<Option<(u64, u64)>, String> {
    let n = counter("composites")?;
    MODEL.with(|m| {
        let hz = m.borrow().centihz;
        let at = (n as i128 * 100_000_000_000 + hz - 1) / hz;
        Ok(Some((n, at as u64)))
    })
}
mod time {
    pub struct Instant(i128);
    impl Instant { pub fn as_nanos(&self) -> i128 { self.0 } }
    pub fn now_monotonic() -> Result<Instant, String> {
        Ok(Instant(super::MODEL.with(|m| m.borrow().ns)))
    }
}
fn now_ms() -> u64 { (time::now_monotonic().unwrap().as_nanos() / 1_000_000) as u64 }
fn since(start: u64) -> u64 { now_ms() - start }
trait Cite<T> { fn cite(self, section: &str) -> Result<T, String>; }
impl<T> Cite<T> for Result<T, String> {
    fn cite(self, _: &str) -> Result<T, String> { self }
}
struct Window;
impl Window {
    fn id(&self) -> u64 { 1 }
    fn frame(&self, _: u32) -> Result<(), String> {
        MODEL.with(|m| { let mut m = m.borrow_mut();
            m.frames += 1;
            if m.damage_driven {
                // Every commit has completed before frame() returns. No damage
                // remains, so polling alone cannot create another composite.
                m.ns = (i128::from(m.frames) * 100_000_000_000 + m.centihz - 1) / m.centihz;
            } else { m.ns += 13_000_000; } });
        Ok(())
    }
}
fn report_present_gap(_: u64, start: u64, end: u64, composed: u64) {
    assert!(i128::from(composed) * 1_000_000_000 < 60 * i128::from(end - start));
}
mod breenix_suite { pub mod suite {
    pub type CaseError = String;
    pub fn timing(samples: &[u32], bound: u32) -> Result<(), String> {
        assert_eq!(samples.len(), 64);
        assert_eq!(bound, 16_667);
        Ok(())
    }
} }
fn ensure(ok: bool, _: &str, message: impl Into<String>) -> CaseResult {
    if ok { Ok(()) } else { Err(message.into()) }
}
fn value(name: &str, rate: i64, unit: &str, bounds: Option<(i64, i64)>) {
    assert_eq!(name, "composites-per-second");
    assert_eq!(bounds.unwrap().1, i64::MAX);
    MODEL.with(|m| m.borrow_mut().reported = Some((rate, unit.to_owned())));
}
fn measure() -> CaseResult {
    let w = Window;
MEASUREMENT
}
// The original arbitrary-endpoint, millisecond, integer-floor calculation.
fn legacy(centihz: i128, phase: i128) -> bool {
    MODEL.with(|m| *m.borrow_mut() = Model { ns: phase, centihz, reported: None, frames: 0, idle_tail: false, idle_ns: 0, poll_lag: [0; 2], damage_driven: false });
    let start = now_ms();
    let composites0 = counter("composites").unwrap();
    MODEL.with(|m| m.borrow_mut().ns += 270 * 13_000_000);
    let elapsed = since(start).max(1);
    let composed = counter("composites").unwrap() - composites0;
    let rate = composed * 1_000 / elapsed;
    rate >= 60
}
#[test]
fn legacy_flips_on_both_rates() {
    for centihz in [6002, 5994] {
        let mut passed = 0;
        for phase in 0..512 {
            passed += usize::from(legacy(centihz, phase * 100_000_000_000 / centihz / 512));
        }
        println!("legacy {centihz}/100 Hz: {passed}/512 phases pass");
        assert!(passed > 0 && passed < 512, "old formula must flip on both rates");
    }
}
#[test]
fn completed_damage_does_not_wait_for_unsubmitted_frame() {
    for centihz in [6002, 5994] {
        MODEL.with(|m| *m.borrow_mut() = Model {
            ns: 0, centihz, reported: None, frames: 0, idle_tail: false,
            idle_ns: 0, poll_lag: [0; 2], damage_driven: true,
        });
        let result = measure();
        MODEL.with(|m| {
            let m = m.borrow();
            let (rate, unit) = m.reported.as_ref().expect(
                "a drained compositor must reach rate judgment, not wait for unsubmitted damage");
            assert_eq!(unit, "millihertz");
            assert!((*rate - centihz as i64 * 10).abs() <= 1);
            assert_eq!(m.frames, 300);
        });
        assert_eq!(result.is_ok(), centihz >= 6000, "damage-driven {centihz}/100 Hz: {result:?}");
    }
}
#[test]
fn stopped_client_does_not_extend_window() {
    MODEL.with(|m| *m.borrow_mut() = Model {
        ns: 0, centihz: 6002, reported: None, frames: 0, idle_tail: true, idle_ns: 0, poll_lag: [0; 2], damage_driven: false,
    });
    assert!(measure().is_ok(), "idle after the final commit must not enter the measurement");
    MODEL.with(|m| assert!((m.borrow().reported.as_ref().unwrap().0 - 60_020).abs() <= 1));
}
#[test]
fn poll_latency_does_not_change_verdict() {
    for centihz in [6002, 5994] {
        for poll_lag in [[0,0], [2_500_000,0], [0,2_500_000], [1_000_000,2_500_000]] {
            for phase in 0..128 {
                MODEL.with(|m| *m.borrow_mut() = Model {
                    ns: phase * 100_000_000_000 / centihz / 128,
                    centihz, reported: None, frames: 0, idle_tail: false, idle_ns: 0, poll_lag, damage_driven: false,
                });
                assert_eq!(measure().is_ok(), centihz >= 6000,
                    "G33 rate {centihz}/100 phase {phase}, poll lags {poll_lag:?}");
            }
        }
    }
}
#[test]
fn whole_periods_classify_every_phase() {
    let mut results = Vec::new();
    for centihz in [6002, 5994] {
        let mut passed = 0;
        let mut reports_exact = true;
        for phase in 0..512 {
            MODEL.with(|m| *m.borrow_mut() = Model {
                ns: phase * 100_000_000_000 / centihz / 512,
                centihz, reported: None, frames: 0, idle_tail: false, idle_ns: 0, poll_lag: [0; 2], damage_driven: false,
            });
            let result = measure();
            passed += usize::from(result.is_ok());
            MODEL.with(|m| {
                let m = m.borrow();
                let (rate, unit) = m.reported.as_ref().unwrap();
                // 10 us poll jitter over 3.5 s changes the report by at most 1 mHz.
                reports_exact &= unit == "millihertz" && (*rate - centihz as i64 * 10).abs() <= 1;
            });
        }
        println!("production {centihz}/100 Hz: {passed}/512 phases pass");
        results.push((centihz, passed, reports_exact));
    }
    for (centihz, passed, reports_exact) in results {
        assert_eq!(passed, if centihz >= 6000 { 512 } else { 0 },
                   "G32: every start phase must classify {centihz}/100 Hz correctly");
        assert!(reports_exact, "VALUE must report the measured millihertz rate");
    }
}
'''.replace('MEASUREMENT', measurement)
        with tempfile.TemporaryDirectory(prefix='breengel-present-rate-') as tmp:
            source = Path(tmp) / 'check.rs'
            source.write_text(fixture)
            binary = Path(tmp) / 'check'
            target = 'x86_64-apple-darwin' if sys.platform == 'darwin' else 'x86_64-unknown-linux-gnu'
            args = ['rustc', '--edition=2021', '--target', target, '--test', '-Dwarnings',
                    str(source), '-o', str(binary)]
            if sys.platform == 'darwin':
                args = ['taskpolicy', '-b', *args]
            build = subprocess.run(args, capture_output=True, text=True)
            self.assertEqual(build.returncode, 0, build.stdout + build.stderr)
            run = subprocess.run([str(binary), '--nocapture', '--test-threads=1'],
                                 capture_output=True, text=True)
            print(run.stdout, end='')
            self.assertEqual(run.returncode, 0, run.stdout + run.stderr)


if __name__ == '__main__':
    unittest.main()
