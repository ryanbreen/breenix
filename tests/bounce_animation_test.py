"""Drive the desktop timeout, tick delivery and Bounce callback without a GPU."""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

from demo_attach_probe_test import callback
from gt710_gr_live_unwind_test import item
from ui_host_check import ROOT, fixture_command, rustc_dependencies


class BounceAnimation(unittest.TestCase):
    def test_desktop_dispatch(self):
        window = (ROOT / 'libs/breengel/src/window.rs').read_text()
        provider = (ROOT / 'libs/libbreenix/src/ui_clock.rs').read_text()
        app = (ROOT / 'userspace/programs/src/bounce.rs').read_text()
        state = app.split('let mut fps = FpsOverlay::new()', 1)[1].split(';', 1)[1].split('let mut first_frame', 1)[0]
        batch = app.split('if !redraw {', 1)[1].split('let count = win.wait_dispatch', 1)[0]
        harness = r'''
use breengel::{Delivered, Event, Handled, timer};
use libbreenix::{errno::Errno, error::Error, window::abi};
use std::cell::Cell;
#[path="SIM_PATH"] pub mod sim;

// Simulate the clock reads and empty event queue with no pending GPU work.
mod clock {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    pub use breengel::clock::{Participant, Stamp};
    thread_local! {
        pub static MONO: Cell<u64> = const { Cell::new(0) };
        pub static WALL: Cell<u64> = const { Cell::new(0) };
    }
    static REAL_READS: AtomicU64 = AtomicU64::new(0);
    struct Timespec { sec: i64, nsec: i64 }
    unsafe fn clock_gettime(id: i32, ts: &mut Timespec) -> i32 {
        let ns = if id == 0 { WALL.get() } else { MONO.get() };
        ts.sec = (ns / 1_000_000_000) as i64;
        ts.nsec = (ns % 1_000_000_000) as i64;
        0
    }
    fn page() -> Option<breengel::clock::ClockPage> {
        std::env::var_os("BREENIX_UI_CLOCK")
            .map(|path| breengel::clock::ClockPage::open(path.as_ref()).unwrap())
    }
    PROVIDER
}
mod window {
    use super::*;
    pub fn read_events(_: u64, _: &mut [abi::WindowEvent], block: bool, ns: u64) -> Result<usize, Error> {
        if !block {
            assert_eq!(ns, 0);
            return Ok(0);
        }
        assert_eq!(ns, 16_000_000);
        clock::MONO.set(clock::MONO.get() + ns);
        Err(Error::Os(Errno::ETIMEDOUT))
    }
}
#[derive(Default)]
struct Client {
    id: u64, animating: bool, timers: timer::Timers, clock_redraw: bool,
    clock_participant: Option<clock::Participant>, ui_stamp: clock::Stamp, clock_dispatched: clock::Stamp,
}
impl Client {
    fn finish_pending(&mut self) -> Result<(), Error> { Ok(()) }
    fn read_error(&self, _: &str, _: bool, _: u64, error: Error) -> Error { error }
    fn schedule_timers(&self) {}
    METHODS
}

fn run(mut frame: impl FnMut(&mut Client, &mut dyn FnMut(&Delivered) -> Handled, usize),
       frames: usize) -> sim::Simulation {
    clock::MONO.set(0);
    let mut win = Client { animating: true, ..Default::default() };
    let mut simulation = sim::Simulation::new(400, 300);
    STATE
    for i in 0..frames {
        let mut redraw = false;
        BATCH
        frame(&mut win, &mut |delivered| { CALLBACK }, i);
        assert!(!close && resize.is_none());
        assert!(redraw || handled_input);
    }
    simulation
}

#[test]
fn idle_ticks_and_motion_survive_wall_set_and_restore() {
    let start = sim::Simulation::new(400, 300);
    let mut sim = run(|win, handler, i| {
        let offset = if (2000..3000).contains(&i) { 3_600_000_000_000 } else { 0 };
        clock::WALL.set(1_700_000_000_000_000_000 + offset + clock::MONO.get());
        assert!(win.read(true, 100_000_000).unwrap().is_empty());
        assert_eq!(win.ui_stamp.now_ns, (i as u64 + 1) * 16_000_000);
        assert_eq!(win.deliver_clock(handler), 16);
    }, 50_000);
    assert_eq!(sim.epochs(), 50_000);
    let energy = |s: &sim::Simulation| s.spheres.iter()
        .map(|b| b.mass * (b.vx*b.vx + b.vy*b.vy)).sum::<i64>();
    let ratio = energy(&sim) as f64 / energy(&start) as f64;
    assert!((0.99..=1.01).contains(&ratio), "kinetic energy ratio {ratio}");
    // The terminal covered the lower right. Look for motion in an exposed
    // strip, even if the rest of the scene stays unchanged.
    let mut moved = false;
    for _ in 0..64 {
        let before = sim.spheres.clone();
        sim.advance(16);
        moved |= before.iter().zip(&sim.spheres).any(|(a, b)| {
            (a.px() < 80 || a.py() < 80) && (a.px(), a.py()) != (b.px(), b.py())
        });
    }
    assert!(moved);
}

#[test]
fn raise_and_press_in_separate_reads_share_a_source() {
    let initial = sim::Simulation::new(400, 300);
    let click = |frames| run(|_, handler, i| {
        let (serial, event) = if i == 0 {
            (libbreenix::input::abi::derived_serial(42, 2).unwrap(), Event::FocusGained)
        } else {
            (41+i as u64, Event::MouseButton { button: breengel::buttons::LEFT, pressed: true, x: 8, y: 8 })
        };
        handler(&Delivered { serial, event, time_ns: 100, clicks: 1 });
    }, frames);
    assert_eq!(click(2).spheres, initial.spheres);
    assert_ne!(click(3).spheres, initial.spheres);
}

#[test]
fn a_late_dispatch_drops_backlog() {
    let sim = run(|win, handler, i| {
        if i == 0 { clock::MONO.set(10_000_000_000); }
        win.read(true, 100_000_000).unwrap();
        win.deliver_clock(handler);
    }, 2);
    assert_eq!(sim.epochs(), 5);
}

#[test]
fn explicit_clock_step_keeps_all_requested_frames() {
    // Run serially because the session page is process-wide.
    let path = std::env::current_exe().unwrap().with_extension("clock");
    breengel::clock::ClockPage::create(&path, 0).unwrap();
    std::env::set_var("BREENIX_UI_CLOCK", &path);
    let sim = run(|win, handler, _| {
        win.clock_participant = clock::Participant::configured(1).unwrap();
        win.clock_participant.as_ref().unwrap().page().advance(9600).unwrap();
        assert!(win.read(true, 100_000_000).unwrap().is_empty());
        assert_eq!(win.deliver_clock(handler), 9600);
    }, 1);
    std::env::remove_var("BREENIX_UI_CLOCK");
    assert_eq!(sim.epochs(), 600);
}
'''
        harness = harness.replace('SIM_PATH', str(ROOT / 'userspace/programs/src/bounce/sim.rs'))
        harness = harness.replace('PROVIDER', item(provider, 'pub fn real_now_ns(') + item(provider, 'pub fn stamp()'))
        harness = harness.replace('METHODS', item(window, 'fn read(&mut self, block:') + item(window, 'fn deliver_clock('))
        harness = harness.replace('STATE', state).replace('BATCH', batch).replace('CALLBACK', callback('bounce'))
        with tempfile.TemporaryDirectory() as scratch:
            path = Path(scratch) / 'animation'
            path.with_suffix('.rs').write_text(harness)
            subprocess.run(['rustc', '--edition=2021', '-Dwarnings', '-O', '--test', path.with_suffix('.rs'),
                            *rustc_dependencies('breengel', 'libbreenix'), '-o', path], check=True)
            env = os.environ.copy()
            env.pop('BREENIX_UI_CLOCK', None)
            subprocess.run([*fixture_command(path), '--test-threads', '1'], env=env, check=True)


if __name__ == '__main__':
    unittest.main()
