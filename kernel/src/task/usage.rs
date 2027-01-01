//! Accounting shared by procfs, sysinfo(2), getrusage(2) and wait4(2).
use super::accounting::{
    active_at, changed, decay, sample_at, samples_due, CpuReport, CpuTicks, Usage, SAMPLES_KEPT,
};
use super::cpu_time::{Clock, Mode};
use crate::tracing::counter::TraceCounter;
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

pub static CREATED: TraceCounter = TraceCounter::new("tasks", "admitted tasks");
pub static LAST: AtomicU64 = AtomicU64::new(0);
pub static MINOR: TraceCounter = TraceCounter::new("minor", "minor faults");
pub static MAJOR: TraceCounter = TraceCounter::new("major", "major faults");
pub static INPUT: TraceCounter = TraceCounter::new("input", "block read bytes");
pub static OUTPUT: TraceCounter = TraceCounter::new("output", "block write bytes");

static CPU: [Clock; super::scheduler::MAX_CPUS] = [const { Clock::new() }; super::scheduler::MAX_CPUS];

#[inline]
fn now_ns() -> u64 {
    // The same calibrated TSC or CNTVCT epoch as CLOCK_MONOTONIC.
    crate::time::tsc::nanoseconds_since_base().unwrap_or(0)
}

/// The nanoseconds of `ticks` of the counter.
pub fn nanos(ticks: u64) -> u64 {
    (u128::from(ticks) * 1_000_000_000 / u128::from(crate::time::tsc::frequency_hz().max(1))) as u64
}

/// Dispatch and privilege transitions update the local CPU. Remote
/// reads of a thread's CPU clock leave its processor's mode unchanged.
#[inline]
pub fn enter(mode: Mode) {
    crate::arch_without_interrupts(|| CPU[super::scheduler::current_cpu()].enter(mode, now_ns));
}

pub fn cpu_sample(cpu: usize) -> [u64; 4] {
    CPU[cpu].sample(now_ns)
}

/// The processor's columns in /proc/stat.
pub fn cpu_report(cpu: usize) -> CpuTicks {
    static REPORTS: crate::sync::IrqSpinLock<[CpuReport; super::scheduler::MAX_CPUS]> =
        crate::sync::IrqSpinLock::new([const { CpuReport::new() }; super::scheduler::MAX_CPUS]);
    #[cfg(target_arch = "x86_64")]
    let stolen = crate::arch_impl::x86_64::steal::stolen_ns(cpu);
    // Hypervisor.framework tells its guest nothing of it.
    #[cfg(target_arch = "aarch64")]
    let stolen = 0;
    let mut reports = REPORTS.lock();
    reports[cpu].read(cpu_sample(cpu), stolen)
}

/// Only used at exit/reap and by readers. Live threads update their own
/// cache-line-aligned row in ThreadSignals.
#[derive(Debug, Default)]
pub struct Totals([AtomicU64; 7], [AtomicU64; 6], [[AtomicU64; 2]; 4]);
impl Totals {
    pub fn add(&self, u: Usage) {
        self.peak(u.maxrss);
        for (dst,n) in self.1.iter().zip(u.io){dst.fetch_add(n,Relaxed);}
        for (dst, n) in
            self.0[1..]
                .iter()
                .zip([u.minor, u.major, u.input, u.output, u.voluntary, u.forced])
        {
            dst.fetch_add(n, Relaxed);
        }
        for (dst, &n) in self.2.as_flattened().iter().zip(u.delays.as_flattened()) {
            if n != 0 {
                dst.fetch_add(n, Relaxed);
            }
        }
    }
    pub fn peak(&self, kb: u64) {
        self.0[0].fetch_max(kb, Relaxed);
    }
    pub fn read(&self) -> Usage {
        let [maxrss, minor, major, input, output, voluntary, forced] =
            self.0.each_ref().map(|v| v.load(Relaxed));
        Usage {
            io: self.1.each_ref().map(|n| n.load(Relaxed)),
            delays: self.2.each_ref().map(|each| each.each_ref().map(|n| n.load(Relaxed))),
            maxrss,
            minor,
            major,
            input,
            output,
            voluntary,
            forced,
        }
    }
}

pub fn thread(s: &crate::signal::ThreadSignals) -> Usage {
    let [minor, major, input, output, voluntary, forced] =
        s.usage.counts.each_ref().map(|n| n.load(Relaxed));
    Usage {
        io: s.usage.io.each_ref().map(|n| n.load(Relaxed)),
        minor,
        major,
        input,
        output,
        voluntary,
        forced,
        delays: s.usage.delays.each_ref().map(|each| each.each_ref().map(|n| n.load(Relaxed))),
        maxrss: 0,
    }
}
pub fn group(
    manager: &crate::process::manager::ProcessManager,
    cpu: &super::thread::CpuAccount,
) -> Usage {
    let mut result = cpu.finished.read();
    for (_, p) in manager.iter_processes() {
        if !p.is_terminated() && core::ptr::eq(cpu, p.cpu.as_ref()) {
            result.merge(thread(&p.signals.thread));
        }
    }
    result
}
#[inline]
pub fn fault(major: bool) {
    if major {
        MAJOR.increment()
    } else {
        MINOR.increment()
    }
    if let Some(s) = super::thread::current_thread_signals() {
        s.usage.bump(major as usize);
    }
}
pub fn io(write: bool, bytes: usize) {
    if write {
        OUTPUT.add(bytes as u64)
    } else {
        INPUT.add(bytes as u64)
    }
    if let Some(s) = super::thread::current_thread_signals() {
        s.usage.bump(2 + write as usize);
        s.usage.io[4 + write as usize].fetch_add(bytes as u64, Relaxed);
    }
}

#[derive(Default)]
pub struct Tasks {
    pub running: u64,
    pub total: u64,
    pub blocked: u64,
    /// Count into `running` what was a load when this sample was due, and nothing else. None counts
    /// what each thread is now.
    pub at: Option<u64>,
}
impl Tasks {
    pub fn count(&mut self, t: &super::thread::Thread) {
        use super::thread::ThreadState::*;
        if let Some(n) = self.at {
            self.running += u64::from(active_at(t.signals.usage.load.load(Relaxed), n));
            return;
        }
        match t.state {
            Terminated => return,
            Running | Ready => self.running += 1,
            BlockedOnIO if t.uninterruptible_io => self.blocked += 1,
            _ => {}
        }
        self.total += 1;
    }
}

/// The counter value from which a change of a thread's state looks for samples that it passed:
/// when the next one is due, or a little before. Each sleep and each wake reads it, so nothing
/// that is written more often shares its cache line.
static DUE: Due = Due(AtomicU64::new(0));
#[repr(align(128))]
struct Due(AtomicU64);

/// A thread becomes a load, which is one that runs, is ready to, or waits for a disk, or it ceases
/// to be one. Its record then keeps what it was at each sample that is due and not yet taken. A
/// change between running and ready ends at the first test.
#[inline]
pub fn set_active(usage: &crate::signal::types::ThreadUsage, active: bool) {
    let word = usage.load.load(Relaxed);
    if (word & 1 == 1) != active {
        let now = crate::time::tsc::read_tsc();
        if active {
            usage.ready_at.store(now, Relaxed);
        }
        let word = if now < DUE.0.load(Relaxed) { word ^ 1 } else { past_due(word, active) };
        usage.load.store(word, Relaxed);
    }
}
#[cold]
#[inline(never)]
fn past_due(word: u64, active: bool) -> u64 {
    changed(word, active, samples_due(crate::signal::types::monotonic_nanos()))
}

static LOAD: crate::sync::IrqSpinLock<[u64; 3]> = crate::sync::IrqSpinLock::new([0; 3]);
pub fn loads() -> [u64; 3] {
    *LOAD.lock()
}
/// The reclamation thread takes sample `next` when it is due, and gets the time of the one
/// after it. Sample the run queues outside the load lock.
///
/// A sample is of the moment it was due, and not of the later one at which this thread runs. What
/// makes this thread late also gathers others: one interrupt wakes every thread whose time has
/// come since the last one, and a virtual machine whose host stopped it for a while wakes at once
/// all that the time without a processor held up. They run for microseconds, and slept when the
/// sample was due, so they are no load. That goes for this thread too. Each thread's record says
/// what it was at each sample that this one missed. Only a thread that ended and was freed
/// since then is missing.
pub fn sample(next: &mut u64) -> u64 {
    // In this order: a stop between the two makes `DUE` earlier, never later.
    let counter = crate::time::tsc::read_tsc();
    let now = crate::signal::types::monotonic_nanos();
    let (first, due) = (*next, samples_due(now));
    if due > first {
        let (mut values, mut active) = (loads(), 0);
        for n in first..due {
            // The records say the same of all the samples before those they keep.
            if n == first || due - n <= SAMPLES_KEPT {
                active = super::scheduler::task_counts(Tasks { at: Some(n), ..Tasks::default() }).running;
            }
            values = decay(values, active);
        }
        *LOAD.lock() = values;
        *next = due;
    }
    let wait = u128::from(sample_at(*next) - now) * u128::from(crate::time::tsc::frequency_hz());
    DUE.0.store(counter + (wait / 1_000_000_000) as u64, Relaxed);
    sample_at(*next)
}

/// A schedule decision that keeps the same thread is not a switch.
/// The CPU still publishes the outgoing thread until its context is saved.
#[inline]
pub fn switched_out() {
    if let Some(s) = super::thread::current_thread_signals() {
        s.usage.bump(if s.usage.blocked_out.load(Relaxed) {
            4
        } else {
            5
        });
    }
}

/// x86 publishes a new thread before the later splice into the global list.
pub fn admit(t: &super::thread::Thread) {
    if !t.signals.usage.idle.load(Relaxed) && !t.signals.usage.admitted.swap(true, Relaxed) {
        // Its record is of a thread that was no load until now.
        set_active(&t.signals.usage, !t.state.is_blocked());
        CREATED.increment();
        if let Some(pid) = t.owner_pid {
            LAST.store(pid, Relaxed);
        }
    }
}
