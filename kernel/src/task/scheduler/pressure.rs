//! How long threads were kept waiting for a processor, for memory, and for a disk: /proc/pressure,
//! by the kernel's documentation of PSI (https://docs.kernel.org/accounting/psi.html), and the
//! delays of each thread, which TASKSTATS reports.
//!
//! `some` is the time in which at least one thread waited, and `full` the part of it in which no
//! processor did anything else. Both are measured and not sampled: each begins and ends with
//! the event that makes it true or false. A thread waits for a processor while a run queue holds
//! it. It waits for a disk or for memory inside a [`Stall`], which only a program's thread has.

use super::{rq, MAX_CPUS, QUEUED_CPUS};
use crate::signal::types::ThreadUsage;
use crate::task::accounting::{Pressure, Trend};
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering::*};

/// What a thread can be stalled on, by its place in `WAITING` and by its bit in `ThreadUsage::stall`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Resource {
    Disk = 0,
    Memory = 1,
}
impl Resource {
    const fn bit(self) -> u8 {
        1 << self as u8
    }
    const fn one(self) -> u64 {
        1 << (32 * self as u32)
    }
}

/// The time in which something held, in ticks of the counter. While it holds, `total` lacks the
/// moment at which it will have ended, so that a beginning and an end that two processors
/// report in either order give the same sum.
struct Span {
    holds: AtomicBool,
    total: AtomicU64,
}
impl Span {
    const fn new() -> Self {
        Self { holds: AtomicBool::new(false), total: AtomicU64::new(0) }
    }

    /// Say whether it holds now.
    fn set(&self, holds: bool) {
        if self.holds.load(Relaxed) != holds && self.holds.swap(holds, AcqRel) != holds {
            self.total.fetch_add(turned(holds), Relaxed);
        }
    }
}

/// What the sum of a `Span` changes by when it begins to hold, or no longer does.
#[inline]
fn turned(holds: bool) -> u64 {
    let now = crate::time::tsc::read_tsc();
    if holds { now.wrapping_neg() } else { now }
}

/// The ticks of a span up to now, and the counter's value, if `holds` and `sum` go together:
/// another processor can be between the two, and the result is then far outside of
/// `[last, last + passed]`.
fn read(holds: impl Fn() -> bool, sum: impl Fn() -> u64, (last, at): (u64, u64)) -> (u64, u64) {
    for _ in 0..64 {
        let held = holds();
        let sum = sum();
        let now = crate::time::tsc::read_tsc().max(at);
        let ticks = if held { sum.wrapping_add(now) } else { sum };
        if holds() == held && ticks.wrapping_sub(last) <= now - at {
            return (ticks, now);
        }
        core::hint::spin_loop();
    }
    (last, at)
}

/// Threads stalled for a disk, and in the upper half for memory. Every pass of the scheduler
/// reads it, and it is written only when a thread stalls.
#[repr(align(128))]
struct Waiting(AtomicU64);
static WAITING: Waiting = Waiting(AtomicU64::new(0));

/// The sum of the span in which `QUEUED_CPUS` is not 0, in a part for each run queue, which the
/// holder of its lock adds to. So a switch of threads writes no memory that processors share.
#[repr(align(128))]
struct Part(AtomicU64);
static QUEUED: [Part; MAX_CPUS] = [const { Part(AtomicU64::new(0)) }; MAX_CPUS];
/// `some` and `full` of each `Resource`.
static STALLS: [[Span; 2]; 2] = [const { [const { Span::new() }; 2] }; 2];
/// What the thread that a processor runs is stalled on (`ThreadUsage::stall`).
static RUNS_STALLED: [AtomicU8; MAX_CPUS] = [const { AtomicU8::new(0) }; MAX_CPUS];

/// The processors with a thread in their run queue were `was`, and are `is`, by what the holder of
/// run queue `cpu` published.
#[inline]
pub(super) fn queued(cpu: usize, was: u64, is: u64) {
    if (was == 0) != (is == 0) {
        let part = &QUEUED[cpu].0;
        part.store(part.load(Relaxed).wrapping_add(turned(is != 0)), Release);
    }
}

/// Whether any thread is stalled, and a change of what a processor does is of interest.
#[inline]
pub(super) fn watched() -> bool {
    WAITING.0.load(Relaxed) != 0
}

/// Processor `cpu` runs a thread that is stalled on `stall` now, or on nothing. `turned` is
/// whether anything else of it changed.
#[cold]
pub(super) fn runs(cpu: usize, stall: u8, turned: bool) {
    if RUNS_STALLED[cpu].swap(stall, SeqCst) != stall || turned {
        settle();
    }
}

/// Say of each span whether it holds. Two processors can do so at once: each looks again at
/// what it said, and a thread that stalls changes what its processor does right afterwards.
fn settle() {
    for resource in [Resource::Disk, Resource::Memory] {
        let holds = || {
            let some = (WAITING.0.load(SeqCst) >> (32 * resource as u32)) as u32 != 0;
            let works = |cpu: usize| {
                !rq::CPU_IDLE[cpu].load(SeqCst) && RUNS_STALLED[cpu].load(SeqCst) & resource.bit() == 0
            };
            [some, some && QUEUED_CPUS.load(SeqCst) == 0 && !(0..rq::online()).any(works)]
        };
        for _ in 0..4 {
            let now = holds();
            for (span, holds) in STALLS[resource as usize].iter().zip(now) {
                span.set(holds);
            }
            if holds() == now {
                break;
            }
        }
    }
}

/// While it lives, the calling thread gets no further for want of a resource.
pub(crate) struct Stall {
    resource: Resource,
    /// The delay that it counts as, and when it began.
    delay: Delay,
    since: u64,
    counts: bool,
}

/// The delays of a thread, by their place in `ThreadUsage::delays`. The first there is the wait for
/// a processor.
#[derive(Clone, Copy)]
pub(crate) enum Delay {
    Disk = 1,
    SwapIn = 2,
    Reclaim = 3,
}

impl Stall {
    pub(crate) fn new(delay: Delay) -> Self {
        let resource = if matches!(delay, Delay::Disk) { Resource::Disk } else { Resource::Memory };
        let counts = with_usage(|usage, cpu| {
            let was = usage.stall.fetch_or(resource.bit(), Relaxed);
            let begins = was & resource.bit() == 0;
            if begins {
                WAITING.0.fetch_add(resource.one(), SeqCst);
                runs(cpu, was | resource.bit(), true);
            }
            begins
        });
        Self { resource, delay, since: crate::time::tsc::read_tsc(), counts: counts == Some(true) }
    }
}

impl Drop for Stall {
    fn drop(&mut self) {
        if !self.counts {
            return;
        }
        with_usage(|usage, cpu| {
            let ticks = crate::time::tsc::read_tsc().saturating_sub(self.since);
            let [count, total] = &usage.delays[self.delay as usize];
            count.fetch_add(1, Relaxed);
            total.fetch_add(ticks, Relaxed);
            leave(usage, self.resource.bit());
            runs(cpu, usage.stall.load(Relaxed), true);
        });
    }
}

/// What `f` makes of the calling thread's record and its processor, if a program runs in it.
fn with_usage<R>(f: impl FnOnce(&ThreadUsage, usize) -> R) -> Option<R> {
    crate::arch_without_interrupts(|| {
        let thread = crate::task::thread::current_cpu_thread().filter(|thread| thread.owner_pid.is_some())?;
        Some(f(&thread.signals.usage, super::current_cpu()))
    })
}

fn leave(usage: &ThreadUsage, bits: u8) {
    let left = usage.stall.fetch_and(!bits, Relaxed) & bits;
    for resource in [Resource::Disk, Resource::Memory] {
        if left & resource.bit() != 0 {
            WAITING.0.fetch_sub(resource.one(), SeqCst);
        }
    }
}

/// A thread ended. A kill can end one inside of a `Stall`, which is then never dropped.
pub(crate) fn ended(usage: &ThreadUsage) {
    if usage.stall.load(Relaxed) != 0 {
        leave(usage, u8::MAX);
        settle();
    }
}

/// What was last read of each span, when, and how the shares developed.
struct Readings {
    spans: [(u64, u64); 5],
    trends: [Trend; 5],
}
static READINGS: crate::sync::IrqSpinLock<Readings> =
    crate::sync::IrqSpinLock::new(Readings { spans: [(0, 0); 5], trends: [const { Trend::new() }; 5] });

/// Bring every total and every average up to now: for a reader, and each few seconds without
/// one, so that the averages know when a stall was. Lines 0 to 4 are cpu some, disk some, disk full,
/// memory some, and memory full.
fn fold() -> [Pressure; 5] {
    if watched() {
        settle();
    }
    let hz = u128::from(crate::time::tsc::frequency_hz().max(1));
    let nanos = |ticks: u64| (u128::from(ticks) * 1_000_000_000 / hz) as u64;
    let mut readings = READINGS.lock();
    core::array::from_fn(|line| {
        let last = readings.spans[line];
        let read = match line.checked_sub(1) {
            None => read(
                || QUEUED_CPUS.load(Acquire) != 0,
                || QUEUED.iter().fold(0, |sum, part| sum.wrapping_add(part.0.load(Acquire))),
                last,
            ),
            Some(at) => {
                let span = &STALLS[at / 2][at % 2];
                read(|| span.holds.load(Acquire), || span.total.load(Acquire), last)
            }
        };
        readings.spans[line] = read;
        readings.trends[line].fold(nanos(read.1), nanos(read.0))
    })
}

/// The load's sampler calls it.
pub(crate) fn sample() {
    fold();
}

/// `some` and `full` for the processors. No thread is stalled on every processor at once while
/// one runs, and the documentation has zeros for the whole system.
pub(crate) fn processor() -> [Pressure; 2] {
    [fold()[0], Pressure::default()]
}

pub(crate) fn resource(resource: Resource) -> [Pressure; 2] {
    let lines = fold();
    let first = 1 + 2 * resource as usize;
    [lines[first], lines[first + 1]]
}
