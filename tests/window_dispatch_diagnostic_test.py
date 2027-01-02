"""Run the production idle read against a finite kernel timeout.

A requested finite idle timeout is returned without a failure diagnostic;
other errors retain the full diagnostic and their original return value.
An animating window waits for what is left of its frame after drawing. A window that lost a
frame waits out the pause, and then asks for the frame once. An idle window learns before it
waits for an event that a frame it committed without waiting was lost.
"""
from pathlib import Path
import subprocess
import tempfile
import unittest

from gt710_gr_live_unwind_test import item

ROOT = Path(__file__).resolve().parents[1]


class DispatchDiagnostic(unittest.TestCase):
    def test_idle_timeout_and_other_errors(self):
        source = (ROOT / 'libs/breengel/src/window.rs').read_text()
        read = ''.join(item(source, f'    fn {name}(') for name in ['read', 'next_frame_ns', 'again_ns', 'events'])
        seam = (ROOT / 'libs/system/src/window.rs').read_text()
        frame = item(seam, 'pub fn next_frame_ns(')
        diagnostic = item(source, '    fn read_error(') if '    fn read_error(' in source else ''
        fixture = r'''
#[path = "PACE"] mod pace;
#[derive(Debug)] enum Errno { ETIMEDOUT, EIO, EINTR }
#[derive(Debug)] enum Error { Os(Errno) }
impl std::fmt::Display for Error {
 fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "{self:?}") }
}
mod abi {
 pub trait Plain { const ZERO: Self; }
 #[derive(Clone)] pub struct WindowEvent { pub kind: u32, pub width: u32, pub height: u32, pub pressed: u32 }
 impl Plain for WindowEvent { const ZERO: Self = Self { kind: 0, width: 0, height: 0, pressed: 0 }; }
 pub mod event_kind { pub const RESIZE_REQUESTED: u32 = 7; }
}
mod look { pub fn appearance(_dark: bool) {} }
mod window {
 use super::*;
 pub mod more { pub mod kind { pub const APPEARANCE: u32 = 69; } }
 use std::time::Duration;
 // FRAME
 pub fn read_events(id: u64, _: &mut [abi::WindowEvent], block: bool, timeout: u64) -> Result<usize, Error> {
  let expected = match std::env::args().nth(1).as_deref() {
   Some("drew") => 9_000_000, // 7 ms of the frame's 16 went to drawing.
   Some("drew-long") => 0,
   Some("lost" | "late") if timeout != u64::MAX => {
    assert!(timeout <= 16_000_000);
    std::thread::sleep(std::time::Duration::from_nanos(timeout));
    timeout
   }
   Some("signal-drawing") => 16_000_000,
   Some("lost" | "late" | "signal") => u64::MAX,
   _ => 100_000_000,
  };
  assert_eq!((id, block, timeout), (42, true, expected));
  Err(Error::Os(match std::env::args().nth(1).as_deref() {
   Some("eio") => Errno::EIO, Some("signal" | "lost") if timeout == u64::MAX => Errno::EINTR,
   Some("signal-drawing") => Errno::EINTR, _ => Errno::ETIMEDOUT }))
 }
}
mod clock {
 #[derive(Clone, Copy)] pub struct Stamp { pub epoch: u64, pub now_ns: u64 }
 pub fn stamp() -> Stamp {
  Stamp { epoch: 0, now_ns: match std::env::args().nth(1).as_deref() {
   Some("drew") => 107_000_000, Some("drew-long") => 140_000_000, _ => 0 } }
 }
 pub fn configured() -> bool { false }
}
mod breengel_system { pub mod time {
 pub struct Time;
 impl Time { pub fn as_nanos(&self) -> u64 { 123_456_789 } }
 pub fn now_monotonic() -> Result<Time, &'static str> { Ok(Time) }
}}
struct Timers;
impl Timers { fn next_deadline(&self) -> u64 { u64::MAX } }
struct Participant;
impl Participant { fn page(&self) -> Self { Self }
 fn wake_generation(&self) -> u32 { 0 }
 fn wait(&self, _: u32, _: u64) {}
}
const HIDDEN_LOOK_NS: u64 = 100_000_000;
struct Window { id: u64, width: u32, height: u32, broken: bool, asked: bool, pace: pace::Pace, hidden: bool, looked_ns: u64, clock_participant: Option<Participant>, timers: Timers,
 animating: bool, ui_stamp: clock::Stamp, pending_fails: bool }
impl Window {
 fn finish_pending(&mut self) -> Result<(), Error> {
  if !std::mem::take(&mut self.pending_fails) { return Ok(()); }
  (self.broken, self.asked) = (true, false);
  self.pace.refused();
  Err(Error::Os(Errno::EIO))
 }
 // READ
 // DIAGNOSTIC
}
fn main() {
 let mut win = Window { id: 42, width: 320, height: 200, broken: false, asked: false, pace: Default::default(), hidden: false, looked_ns: 0, clock_participant: None, timers: Timers,
  animating: false, ui_stamp: clock::stamp(), pending_fails: false };
 match std::env::args().nth(1).as_deref() {
  Some("lost") => {
   win.broken = true;
   while win.pace.left().is_zero() { win.pace.refused(); }
   let asked = win.events(true, u64::MAX).unwrap();
   assert!(matches!(asked[..], [abi::WindowEvent { kind: 7, width: 320, height: 200, .. }]) && win.pace.left().is_zero());
   assert!(win.events(true, u64::MAX).unwrap().is_empty(), "asked again");
   win.pace.worked();
   win.pace.wait();
  }
  Some("late") => {
   win.pending_fails = true;
   let asked = win.events(true, u64::MAX).unwrap();
   assert!(matches!(asked[..], [abi::WindowEvent { kind: 7, width: 320, height: 200, .. }]), "waits for an event with its frame lost");
  }
  Some("signal") => assert!(win.events(true, u64::MAX).unwrap().is_empty()),
  Some("signal-drawing") => {
   win.animating = true;
   assert!(win.events(true, u64::MAX).unwrap().is_empty());
  }
  Some("eio") => assert!(matches!(win.read(true, 100_000_000), Err(Error::Os(Errno::EIO)))),
  Some("drew" | "drew-long") => {
   (win.animating, win.ui_stamp.now_ns) = (true, 100_000_000);
   assert!(matches!(win.read(true, u64::MAX), Ok(events) if events.is_empty()));
  }
  Some("hidden") => {
   (win.animating, win.hidden) = (true, true);
   assert!(matches!(win.read(true, u64::MAX), Ok(events) if events.is_empty()));
  }
  Some("infinite") => assert!(matches!(win.read_error("idle-read-events", true, u64::MAX, Error::Os(Errno::ETIMEDOUT)), Error::Os(Errno::ETIMEDOUT))),
  _ => assert!(matches!(win.read(true, 100_000_000), Err(Error::Os(Errno::ETIMEDOUT)))),
 }
}
'''.replace('// READ', read).replace('// FRAME', frame).replace('// DIAGNOSTIC', diagnostic).replace('PACE', str(ROOT / 'libs/breengel/src/pace.rs'))
        with tempfile.TemporaryDirectory(prefix='window-dispatch-diagnostic-') as directory:
            path = Path(directory)
            (path / 'check.rs').write_text(fixture)
            compiler = ['rustc', '--edition=2021']
            # These two helpers are used only after diagnostics are added.
            if not diagnostic:
                fixture = fixture.replace(' pub fn configured() -> bool { false }', '')
                start = fixture.index('mod breengel_system { pub mod time {')
                end = fixture.index('struct Timers;', start)
                fixture = fixture[:start] + fixture[end:]
                (path / 'check.rs').write_text(fixture)
            subprocess.run(compiler + ['-Dwarnings', str(path / 'check.rs'), '-o', str(path / 'check')], check=True)
            timeout = subprocess.run([str(path / 'check')], capture_output=True, text=True, check=True)
            self.assertNotIn('WINDOW_READ_ERROR', timeout.stderr)
            for mode in ['drew', 'drew-long', 'hidden', 'lost', 'late', 'signal', 'signal-drawing']:
                with self.subTest(mode=mode):
                    subprocess.run([str(path / 'check'), mode], check=True)
            for mode, errno, timeout_ns in [('eio', 'EIO', '100000000'),
                                             ('infinite', 'ETIMEDOUT', '18446744073709551615')]:
                with self.subTest(mode=mode):
                    result = subprocess.run([str(path / 'check'), mode], capture_output=True, text=True, check=True)
                    for field in ['WINDOW_READ_ERROR', 'pid=', 'window=42', 'path=idle-read-events',
                                  'participant=false', 'clock_configured=false',
                                  'next_timer_ms=18446744073709551615', 'animating=false',
                                  'block=true', f'timeout_ns={timeout_ns}', 'at_ns=123456789', errno]:
                        self.assertIn(field, result.stderr)


if __name__ == '__main__':
    unittest.main()
