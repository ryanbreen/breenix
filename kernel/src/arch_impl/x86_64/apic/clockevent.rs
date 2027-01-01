//! Driver clock-event sequencing; timestamp units are monotonic nanoseconds.
//!
//! A regular tick comes every period. Two things come between ticks: requested fine
//! wakes, and the scheduler's earliest deadline (`sleep`), which a later call
//! replaces. An idle CPU gets no interrupt of its own for that deadline: its tick
//! moves there, and the ticks after it give back the time (`idle`).
use crate::time::deadlines::Deadlines;
/// How soon an idle CPU looks again at a deadline that has passed already.
const SOONEST_NS: u64 = 50_000;
pub struct ClockEvent {
    active: bool,
    /// When the next tick is due, and when it would be had `idle` not moved it.
    tick: u64,
    regular: u64,
    wakes: Deadlines,
    /// The scheduler's deadline before the next tick, `u64::MAX` for none.
    sleep: u64,
    /// How much sooner than a period apart the ticks that `idle` moved came.
    early: u64,
}
impl ClockEvent {
    pub const fn new() -> Self { Self { active: false, tick: 0, regular: 0, wakes: Deadlines::new(), sleep: u64::MAX, early: 0 } }
    /// Whether the one-shot runs, so that the time to the next tick is known here.
    pub fn is_active(&self) -> bool { self.active }
    /// Whether no idle tick has to give back time.
    pub fn is_regular(&self) -> bool { self.early == 0 }
    fn next(&self) -> u64 { self.tick.min(self.wakes.next()).min(self.sleep) }
    fn start(&mut self, now: u64, tick_remaining: u64) {
        if self.active { return; }
        self.tick = now.saturating_add(tick_remaining);
        self.regular = self.tick;
        self.active = true;
    }
    pub fn wake_deadline(&self) -> u64 { self.wakes.next() }
    pub fn request(&mut self, now: u64, tick_remaining: u64, wake: u64) -> Option<u64> {
        if !self.wakes.insert(wake) { return None; }
        self.start(now, tick_remaining);
        Some(self.next())
    }
    /// The scheduler's earliest deadline is `deadline` now. Returns the time to
    /// program when that is sooner than what is programmed. One that is not before
    /// the next tick is left to it: a tick asks again.
    pub fn sleep(&mut self, now: u64, tick_remaining: u64, deadline: u64) -> Option<u64> {
        let programmed = if self.active { self.next() } else { now.saturating_add(tick_remaining) };
        let tick = if self.active { self.tick } else { programmed };
        if deadline >= tick { self.sleep = u64::MAX; return None; }
        self.start(now, tick_remaining);
        self.sleep = deadline;
        (deadline < programmed).then_some(deadline)
    }
    /// This CPU waits idle, and `deadline` is the scheduler's earliest. Its tick moves
    /// there, up to three quarters of a period past its regular time, and otherwise
    /// gives back what earlier ones took. Returns the time to program if it moved.
    pub fn idle(&mut self, now: u64, tick_remaining: u64, deadline: u64, period: u64) -> Option<u64> {
        let (tick, regular) = if self.active { (self.tick, self.regular) } else {
            let tick = now.saturating_add(tick_remaining);
            (tick, tick)
        };
        let latest = regular.saturating_add(period / 4 * 3);
        let to = if deadline < latest { deadline.max(now.saturating_add(SOONEST_NS)) }
            else { tick.saturating_add(self.early).min(latest).max(tick) };
        if to == tick { return None; }
        self.start(now, tick_remaining);
        self.early = self.early.saturating_add(tick).saturating_sub(to).min(period);
        self.tick = to;
        self.sleep = u64::MAX;
        Some(self.next())
    }
    /// Return regular-tick due, fine-wake due, and the next one-shot deadline.
    /// A completed regular tick with no fine request restores periodic mode.
    pub fn interrupt(&mut self, now: u64, period: u64) -> (bool, bool, Option<u64>) {
        let tick = now >= self.tick;
        let wake = now >= self.wakes.next() || now >= self.sleep;
        if tick {
            self.tick = self.tick.saturating_add((now.saturating_sub(self.tick) / period + 1).saturating_mul(period));
            self.regular = self.tick;
        }
        if wake { self.wakes.expire(now); }
        if now >= self.sleep { self.sleep = u64::MAX; }
        if tick && self.wakes.next() == u64::MAX { self.active = false; (true, wake, None) }
        else { (tick, wake, Some(self.next())) }
    }
}
