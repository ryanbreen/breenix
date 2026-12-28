"""A native flip that is accepted and never latches, while other programs go on drawing.

The core's watchdog and the composite's wait for its presentation run against a simulated
clock: the composite fails at the watchdog's bound, and the device is reset 2 s after the
quarantine, which is what ends the wait of every later PRESENT.
"""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from gt710_gr_live_unwind_test import item

ROOT = Path(__file__).resolve().parents[1]

FIXTURE = r'''
#[path = "ROWS"] #[allow(dead_code)] mod rows;
extern crate alloc;
use rows::Rows;
use std::cell::RefCell;
const EIO: i64 = 5;
const EINTR: i64 = 4;
const MS: u64 = 1_000_000;
mod abi { pub mod backend { pub const GK208: u32 = 6; } }
mod dev { pub fn backend() -> u32 { 6 } pub fn resource_id(id: u32) -> Option<u32> { Some(id) } }
mod limits { pub const WATCHDOG_NS: u64 = 2_000_000_000; }
mod fence_status { pub const DEVICE_HUNG: u32 = 2; }
mod gk208 { pub fn completed_present_time(_: u32, at: u64) -> Result<Option<u64>, ()> {
    Ok(super::CORE.with(|c| c.borrow().head_counts).then_some(at)) } }
struct Device;
impl Device { fn outstanding(&self) -> usize { 1 } }
struct Sub { ctx: u32, published: bool, present: Option<()>, sent_ns: Option<u64> }
struct Sync { ctx: u32, failed: bool, why: u32, sent_ns: Option<u64> }
#[derive(Clone, Copy)] struct Binding { id: u32, fence: u64 }
struct Display { outstanding: u32, known: bool, binding: Option<Binding> }
struct Core { now: u64, latches_at: u64, head_counts: bool, draws: bool,
    dev: Option<Device>, reset_wanted: bool, quarantined_at: Option<u64>, stalled: bool, backlog: Vec<()>,
    last_progress: u64, subs: Rows<u64, Sub>, syncs: Rows<u64, Sync>, display: Display }
fn notify() {}
fn wake_reaper() {}
impl Core {
    fn new(draws: bool) -> Self {
        let mut subs = Rows::new();
        // PRESENT's fence is published at acceptance; its latch is still owed.
        subs.try_insert(17, Sub { ctx: 1, published: true, present: Some(()), sent_ns: Some(0) }).ok().unwrap();
        Self { now: 0, latches_at: u64::MAX, head_counts: true, draws, dev: Some(Device), reset_wanted: false,
            quarantined_at: None, stalled: false, backlog: vec![], last_progress: 0, subs, syncs: Rows::new(),
            display: Display { outstanding: 1, known: true, binding: Some(Binding { id: 7, fence: 9 }) } }
    }
    fn note_hung(&mut self, _: u64, _: bool, _: u32, _: u64, _: u64) {}
    fn quarantine(&mut self, _: u32, now: u64) { self.quarantined_at.get_or_insert(now); }
    fn step(&mut self) {
        self.now += MS;
        if self.draws { self.last_progress = self.now; }
        if self.now >= self.latches_at { self.subs.remove(&17); self.display.outstanding = 0; }
        self.watchdog(self.now);
    }
    // WATCHDOG
}
thread_local! { static CORE: RefCell<Core> = RefCell::new(Core::new(true)); }
fn now_ns() -> u64 { CORE.with(|c| c.borrow().now) }
#[allow(dead_code)] enum Stop { Timeout, Interrupted }
#[allow(dead_code)] enum CompletionWait { Worker, Presentation }
fn wait_for_completion<T>(deadline: Option<u64>, _: bool, _: CompletionWait, mut f: impl FnMut(&mut Core) -> Option<T>) -> Result<T, Stop> {
    loop {
        // The core is taken out, as `f` asks the head for its time by itself.
        let mut c = CORE.with(|c| c.replace(Core::new(true)));
        let (head_counts, now) = (c.head_counts, c.now);
        CORE.with(|s| { s.borrow_mut().head_counts = head_counts; });
        let found = f(&mut c);
        if found.is_none() { c.step(); }
        CORE.with(|s| s.replace(c));
        if let Some(found) = found { return Ok(found); }
        if deadline.is_some_and(|d| now >= d) { return Err(Stop::Timeout); }
        assert!(now < 60_000 * MS, "the composite still waits after a minute");
    }
}
// PRESENT_TIME
/// When the device is reset, if it is within a minute.
fn reset_at(mut c: Core) -> Option<u64> {
    while c.now < 60_000 * MS { c.step(); if c.reset_wanted { return Some(c.now / MS); } }
    None
}
#[test] fn a_flip_that_never_latches_resets_the_device_whoever_else_draws() {
    assert_eq!(reset_at(Core::new(false)), Some(4000));
    assert_eq!(reset_at(Core::new(true)), Some(4000), "other programs' work put the reset off");
}
#[test] fn work_that_goes_on_after_a_quarantine_resets_nothing_else() {
    let mut late = Core::new(true);
    late.latches_at = 3900 * MS;
    assert_eq!(reset_at(late), None, "a late latch");
    // A quarantine that is long past says nothing of a flip that was just sent.
    let mut fresh = Core::new(true);
    (fresh.quarantined_at, fresh.now, fresh.latches_at) = (Some(0), 9000 * MS, 9016 * MS);
    fresh.subs.get_mut(&17).unwrap().sent_ns = Some(9000 * MS);
    assert_eq!(reset_at(fresh), None, "a fresh flip");
    // The same for a submission that draws: the context is given up, the device is not.
    let mut draw = Core::new(true);
    let sub = draw.subs.get_mut(&17).unwrap();
    (sub.present, sub.published) = (None, false);
    assert_eq!(reset_at(draw), None, "a lost drawing");
}
#[test] fn a_composite_ends_at_the_bound() {
    let ends = |c: Core| { CORE.with(|s| s.replace(c)); (composite_present_time(9, 5), now_ns() / MS) };
    let (answer, at) = ends(Core::new(true));
    assert!(answer == Err(EIO) && (2000..2010).contains(&at), "no latch: {answer:?} after {at} ms");
    let mut stopped = Core::new(true);
    (stopped.latches_at, stopped.head_counts) = (16 * MS, false);
    let (answer, at) = ends(stopped);
    assert!(answer == Err(EIO) && (2000..2010).contains(&at), "a stopped head: {answer:?} after {at} ms");
    let mut healthy = Core::new(true);
    healthy.latches_at = 16 * MS;
    assert_eq!(ends(healthy), (Ok(5), 16));
}
'''


class UnlatchedFlip(unittest.TestCase):
    def test_it_ends_the_composite_and_resets_the_device(self):
        core = (ROOT / 'kernel/src/gpu/mod.rs').read_text()
        display = (ROOT / 'kernel/src/gpu/display.rs').read_text()
        fixture = (FIXTURE.replace('ROWS', str(ROOT / 'kernel/src/gpu/rows.rs'))
                   .replace('// WATCHDOG', item(core, '    fn watchdog('))
                   .replace('// PRESENT_TIME', item(display, 'pub(super) fn composite_present_time(')
                            .replace('pub(super) ', '').replace('#[cfg(target_arch = "x86_64")]', '')))
        priority = ['taskpolicy', '-b'] if sys.platform == 'darwin' else []
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp)
            (path / 'flip.rs').write_text(fixture)
            subprocess.run(priority + ['rustc', '--edition=2021', '--test', str(path / 'flip.rs'),
                                       '-o', str(path / 'flip')], check=True)
            subprocess.run([str(path / 'flip')], check=True)


if __name__ == '__main__':
    unittest.main()
