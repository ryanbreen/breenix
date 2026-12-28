"""A native flip that is accepted and never latches, while other programs go on drawing.

The core's answers and watchdog and the composite's wait for its presentation run against a
simulated clock and device: the composite fails at the watchdog's bound, and the device is reset
4 s after the head accepted the flip, which is what ends the wait of every later PRESENT. The
flip is a program's PRESENT, or the kernel's own, as when it restores a saved frame.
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
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, Ordering};
const EIO: i64 = 5;
const EINTR: i64 = 4;
const MS: u64 = 1_000_000;
mod abi { pub mod backend { pub const GK208: u32 = 6; } }
mod dev { pub fn backend() -> u32 { 6 } pub fn resource_id(id: u32) -> Option<u32> { Some(id) } }
mod limits { pub const WATCHDOG_NS: u64 = 2_000_000_000; }
mod fence_status { pub const DEVICE_HUNG: u32 = 2; }
mod gk208 { pub fn completed_present_time(_: u32, at: u64) -> Result<Option<u64>, ()> {
    Ok(super::HEAD_COUNTS.get().then_some(at)) } }
mod completion { pub fn finish_write(_: &mut bool, _: &mut u64, _: u64, _: bool, _: bool) {} }
thread_local! {
    static NOW: Cell<u64> = const { Cell::new(0) };
    static HEAD_COUNTS: Cell<bool> = const { Cell::new(true) };
    static CORE: RefCell<Option<Core>> = const { RefCell::new(None) };
}
static CONFIG_CHANGED: AtomicBool = AtomicBool::new(false);
fn now_ns() -> u64 { NOW.get() }
fn notify() {}
fn wake_reaper() {}
#[derive(Clone, Copy, PartialEq)] #[allow(dead_code)]
enum Tag { Sync(u64), Submit { serial: u64, last: bool }, Background }
#[allow(dead_code)] enum Reap { Empty, Accepted(Tag), Done(Tag), Fault, Reset(Tag) }
/// One flip that waits for its turn, is accepted, and latches, and other programs' drawing.
struct Adapter { sent: Option<Tag>, accepted_at: u64, flipping: Option<Tag>, latches_at: u64, draws: bool, drew: u64 }
enum Device { Gk208(Adapter) }
impl Adapter {
    fn recovery_pending(&self) -> bool { false }
}
impl Device {
    fn needs_reset(&self) -> bool { false }
    fn outstanding(&self) -> usize { 1 }
    #[allow(dead_code)] fn flipping(&self) -> bool { let Self::Gk208(d) = self; d.flipping.is_some() }
    fn reap(&mut self) -> Reap {
        let Self::Gk208(d) = self;
        if now_ns() >= d.accepted_at {
            if let Some(tag) = d.sent.take() { d.flipping = Some(tag); return Reap::Accepted(tag); }
        }
        if now_ns() >= d.latches_at {
            if let Some(tag) = d.flipping.take() { return Reap::Done(tag); }
        }
        if d.draws && d.drew < now_ns() { d.drew = now_ns(); return Reap::Done(Tag::Submit { serial: 99, last: true }); }
        Reap::Empty
    }
}
struct Sub { ctx: u32, published: bool, present: Option<()>, sent_ns: Option<u64> }
struct Sync { ctx: u32, failed: bool, why: u32, sent_ns: Option<u64>, upload: Option<(u32, u64)> }
struct Resource { invalid: bool, invalidated_by: u64 }
#[derive(Clone, Copy)] struct Binding { id: u32, fence: u64 }
struct Display { outstanding: u32, known: bool, binding: Option<Binding> }
struct Core { dev: Option<Device>, reset_wanted: bool, quarantined_at: Option<u64>, stalled: bool, backlog: Vec<()>,
    last_progress: u64, #[allow(dead_code)] flip_accepted: u64, subs: Rows<u64, Sub>, syncs: Rows<u64, Sync>,
    resources: Rows<u32, Resource>, display: Display }
const PRESENT: Tag = Tag::Submit { serial: 17, last: true };
const RESTORE: Tag = Tag::Sync(18);
/// A flip sent now, that the head accepts at `accepted_at` and shows at `latches_at`.
fn flip(tag: Tag, accepted_at: u64, latches_at: u64, draws: bool) -> Core {
    let (mut subs, mut syncs, sent_ns) = (Rows::new(), Rows::new(), Some(now_ns()));
    match tag {
        Tag::Submit { serial, .. } => { subs.try_insert(serial, Sub { ctx: 1, published: false, present: Some(()), sent_ns }).ok().unwrap(); }
        Tag::Sync(serial) => { syncs.try_insert(serial, Sync { ctx: 2, failed: false, why: 0, sent_ns, upload: None }).ok().unwrap(); }
        Tag::Background => unreachable!(),
    };
    Core { dev: Some(Device::Gk208(Adapter { sent: Some(tag), accepted_at, flipping: None, latches_at, draws, drew: now_ns() })),
        reset_wanted: false, quarantined_at: None, stalled: false, backlog: vec![], last_progress: now_ns(), flip_accepted: 0,
        subs, syncs, resources: Rows::new(),
        display: Display { outstanding: 1, known: true, binding: Some(Binding { id: 7, fence: 9 }) } }
}
impl Core {
    fn note_hung(&mut self, _: u64, _: bool, _: u32, _: u64, _: u64) {}
    fn quarantine(&mut self, _: u32, now: u64) { self.quarantined_at.get_or_insert(now); }
    fn fault(&mut self) { panic!("no device fault here"); }
    fn ended_tag(&mut self, _: Tag) { panic!("no engine reset here"); }
    // PRESENT's fence is published at acceptance; its latch is still owed.
    fn present_accepted(&mut self, serial: u64) { self.subs.get_mut(&serial).unwrap().published = true; }
    fn returned(&mut self, tag: Tag) {
        match tag {
            Tag::Submit { serial, .. } => if self.subs.remove(&serial).is_some() { self.display.outstanding = 0; },
            Tag::Sync(serial) => { self.syncs.remove(&serial); }
            Tag::Background => {}
        }
    }
    fn pump(&mut self) { self.reap_all(); self.watchdog(now_ns()); }
    // REAP_ALL
    // WATCHDOG
}
#[allow(dead_code)] enum Stop { Timeout, Interrupted }
#[allow(dead_code)] enum CompletionWait { Worker, Presentation }
fn wait_for_completion<T>(deadline: Option<u64>, _: bool, _: CompletionWait, mut f: impl FnMut(&mut Core) -> Option<T>) -> Result<T, Stop> {
    CORE.with(|core| {
        let mut core = core.borrow_mut();
        let c = core.as_mut().unwrap();
        loop {
            c.pump();
            if let Some(found) = f(c) { return Ok(found); }
            if deadline.is_some_and(|d| now_ns() >= d) { return Err(Stop::Timeout); }
            assert!(now_ns() < 60_000 * MS, "the composite still waits after a minute");
            NOW.set(now_ns() + MS);
        }
    })
}
// PRESENT_TIME
/// When the device is reset, if it is within a minute.
fn reset_at(mut c: Core) -> Option<u64> {
    while now_ns() < 60_000 * MS {
        c.pump();
        if c.reset_wanted { return Some(now_ns() / MS); }
        NOW.set(now_ns() + MS);
    }
    None
}
#[test] fn a_flip_that_never_latches_resets_the_device_whoever_else_draws() {
    for (name, tag) in [("a PRESENT", PRESENT), ("the kernel's own flip", RESTORE)] {
        for draws in [false, true] {
            NOW.set(0);
            assert_eq!(reset_at(flip(tag, 0, u64::MAX, draws)), Some(4000), "{name}, other programs draw: {draws}");
        }
    }
}
#[test] fn a_flip_that_waited_for_its_turn_is_timed_from_its_acceptance() {
    for (name, tag) in [("a PRESENT", PRESENT), ("the kernel's own flip", RESTORE)] {
        NOW.set(0);
        assert_eq!(reset_at(flip(tag, 5000 * MS, u64::MAX, true)), Some(9000), "{name}, no latch");
        NOW.set(0);
        assert_eq!(reset_at(flip(tag, 5000 * MS, 5016 * MS, true)), None, "{name}, a latch");
    }
}
#[test] fn work_that_goes_on_after_a_quarantine_resets_nothing_else() {
    for (name, tag) in [("a PRESENT", PRESENT), ("the kernel's own flip", RESTORE)] {
        NOW.set(0);
        assert_eq!(reset_at(flip(tag, 0, 3900 * MS, true)), None, "{name}, a late latch");
        // A quarantine that is long past says nothing of a flip that was just sent.
        NOW.set(9000 * MS);
        let mut fresh = flip(tag, 9000 * MS, 9016 * MS, true);
        fresh.quarantined_at = Some(0);
        assert_eq!(reset_at(fresh), None, "{name}, a fresh flip");
    }
    // The same for a submission that draws: the context is given up, the device is not.
    NOW.set(0);
    let mut draw = flip(PRESENT, u64::MAX, u64::MAX, true);
    draw.subs.get_mut(&17).unwrap().present = None;
    assert_eq!(reset_at(draw), None, "a lost drawing");
}
#[test] fn a_composite_ends_at_the_bound() {
    let ends = |latches_at: u64, head_counts: bool| {
        NOW.set(0);
        HEAD_COUNTS.set(head_counts);
        CORE.with(|c| c.replace(Some(flip(PRESENT, 0, latches_at, true))));
        (composite_present_time(9, 5), now_ns() / MS)
    };
    let (answer, at) = ends(u64::MAX, true);
    assert!(answer == Err(EIO) && (2000..2010).contains(&at), "no latch: {answer:?} after {at} ms");
    let (answer, at) = ends(16 * MS, false);
    assert!(answer == Err(EIO) && (2000..2010).contains(&at), "a stopped head: {answer:?} after {at} ms");
    assert_eq!(ends(16 * MS, true), (Ok(5), 16));
}
'''


class UnlatchedFlip(unittest.TestCase):
    def test_it_ends_the_composite_and_resets_the_device(self):
        core = (ROOT / 'kernel/src/gpu/mod.rs').read_text()
        display = (ROOT / 'kernel/src/gpu/display.rs').read_text()
        fixture = (FIXTURE.replace('ROWS', str(ROOT / 'kernel/src/gpu/rows.rs'))
                   .replace('// REAP_ALL', item(core, '    fn reap_all('))
                   .replace('// WATCHDOG', item(core, '    fn watchdog('))
                   .replace('// PRESENT_TIME', item(display, 'pub(super) fn composite_present_time(')
                            .replace('pub(super) ', '')).replace('#[cfg(target_arch = "x86_64")]', ''))
        priority = ['taskpolicy', '-b'] if sys.platform == 'darwin' else []
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp)
            (path / 'flip.rs').write_text(fixture)
            subprocess.run(priority + ['rustc', '--edition=2021', '--test', str(path / 'flip.rs'),
                                       '-o', str(path / 'flip')], check=True)
            subprocess.run([str(path / 'flip')], check=True)


if __name__ == '__main__':
    unittest.main()
