"""Drive the desktop timeout, tick delivery, the app runner, and Bounce without a GPU."""
import os
from pathlib import Path
import re
import subprocess
import tempfile
import unittest

from gt710_gr_live_unwind_test import item
from ui_host_check import ROOT, fixture_command, rustc_dependencies


class BounceAnimation(unittest.TestCase):
    def test_desktop_dispatch(self):
        window = (ROOT / 'libs/breengel/src/window.rs').read_text()
        provider = (ROOT / 'libs/libbreenix/src/ui_clock.rs').read_text()
        # The whole app is the fixture's root, so the scene's `crate::` paths hold.
        app = '\n'.join(line for line in (ROOT / 'userspace/programs/src/bounce.rs').read_text().splitlines()
                        if not line.startswith('//!')).replace('#[path = "', f'#[path = "{ROOT}/userspace/programs/src/')
        harness = r'''
APP
use breengel::app::{Next, Runner};
use breengel::{Delivered, Event, timer};
use libbreenix::{errno::Errno, error::Error, window::abi};
use std::cell::Cell;

LOOKS

// Simulate the clock reads and empty event queue with no pending GPU work.
mod clock {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    pub use breengel::clock::{Participant, Stamp};
    thread_local! {
        pub static MONO: Cell<u64> = const { Cell::new(0) };
        /// When the last wait ended, and so the last frame began.
        pub static FRAME: Cell<u64> = const { Cell::new(0) };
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
        let now = clock::MONO.get();
        assert_eq!(ns, (clock::FRAME.get() + 16_000_000).saturating_sub(now), "what is left of the frame");
        clock::MONO.set(now + ns);
        clock::FRAME.set(now + ns);
        Err(Error::Os(Errno::ETIMEDOUT))
    }
}
#[derive(Default)]
struct Client {
    id: u64, broken: bool, animating: bool, hidden: bool, looked_ns: u64, timers: timer::Timers, clock_redraw: bool,
    clock_participant: Option<clock::Participant>, ui_stamp: clock::Stamp, clock_dispatched: clock::Stamp,
}
impl Client {
    fn finish_pending(&mut self) -> Result<(), Error> { Ok(()) }
    fn read_error(&self, _: &str, _: bool, _: u64, error: Error) -> Error { error }
    fn schedule_timers(&self) {}
    fn again_ns(&self) -> u64 { u64::MAX }
    fn hidden(&self) -> bool { false }
    METHODS
}

fn play(mut frame: impl FnMut(&mut Client, &mut dyn FnMut(&Delivered) -> Handled, usize),
       frames: usize) -> sim::Simulation {
    clock::MONO.set(0);
    clock::FRAME.set(0);
    let mut win = Client { animating: true, ..Default::default() };
    let mut app = Bounce::new(0);
    let mut runner = Runner::new(&mut app, (400, 300), 1, 1);
    runner.layout();
    assert_eq!(runner.next(false), Next::Frame);
    for i in 0..frames {
        frame(&mut win, &mut |delivered| runner.deliver(delivered), i);
        assert!(!runner.quit());
        assert_ne!(runner.next(false), Next::Nothing);
    }
    // Animation ticks are not frames; only drawing one counts.
    assert_eq!(app.fps(), 0);
    app.sim
}

#[test]
fn idle_ticks_and_motion_survive_wall_set_and_restore() {
    let start = sim::Simulation::new(400, 300);
    let mut sim = play(|win, handler, i| {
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
    let click = |frames| play(|_, handler, i| {
        let (serial, event) = if i == 0 {
            (libbreenix::input::abi::derived_serial(42, 2).unwrap(), Event::FocusGained)
        } else {
            // Press, release, and press again.
            (41+i as u64, Event::MouseButton { button: breengel::buttons::LEFT, pressed: i % 2 == 1, x: 8, y: 8 })
        };
        handler(&Delivered { serial, event, time_ns: 100, clicks: 1, modifiers: Default::default(), num_lock: false });
    }, frames);
    assert_eq!(click(3).spheres, initial.spheres);
    assert_ne!(click(4).spheres, initial.spheres);
}

#[test]
fn a_late_dispatch_drops_backlog() {
    let sim = play(|win, handler, i| {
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
    let sim = play(|win, handler, _| {
        win.clock_participant = clock::Participant::configured(1).unwrap();
        win.clock_participant.as_ref().unwrap().page().advance(9600).unwrap();
        assert!(win.read(true, 100_000_000).unwrap().is_empty());
        assert_eq!(win.deliver_clock(handler), 9600);
    }, 1);
    std::env::remove_var("BREENIX_UI_CLOCK");
    assert_eq!(sim.epochs(), 600);
}
'''
        harness = harness.replace('PROVIDER', item(provider, 'pub fn real_now_ns(') + item(provider, 'pub fn stamp()')
                                  + item(provider, 'pub fn now_ns()'))
        harness = harness.replace('METHODS', ''.join(item(window, method) for method in
            ('fn moves(', 'fn next_frame_ns(', 'fn read(&mut self, block:', 'fn deliver_clock(')))
        harness = harness.replace('LOOKS', '\n'.join(re.findall(r'(?m)^const \w+_LOOK_NS: .*', window)))
        with tempfile.TemporaryDirectory() as scratch:
            path = Path(scratch) / 'animation'
            # The scene's own tests draw without a GPU, which only the gallery's Surface can.
            scene = ROOT / 'userspace/programs/src/bounce/scene.rs'
            path.with_name('scene.rs').write_text(scene.read_text().split('#[cfg(test)]')[0])
            harness = harness.replace('APP', app.replace(str(scene), 'scene.rs'))
            path.with_suffix('.rs').write_text(harness)
            subprocess.run(['rustc', '--edition=2021', '-Dwarnings', '-O', '--test', path.with_suffix('.rs'),
                            *rustc_dependencies('breengel', 'libbreenix', 'libbui', 'libgfx', 'libjson'), '-o', path], check=True)
            env = os.environ.copy()
            env.pop('BREENIX_UI_CLOCK', None)
            subprocess.run([*fixture_command(path), '--test-threads', '1'], env=env, check=True)


if __name__ == '__main__':
    unittest.main()
