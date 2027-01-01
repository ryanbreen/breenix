//! Unit conversions and reductions shared by the process and system interfaces.
use core::fmt::{self, Write};

/// A table's resident user pages: the count, its peak, and its area, the
/// pages held times how long, for acct(5)'s average (`area_at`).
#[derive(Default, Debug, Clone, Copy)]
pub struct Resident {
    pub pages: u64,
    pub peak: u64,
    /// Page-milliseconds up to `since`.
    area: u64,
    /// The monotonic millisecond the count last changed.
    since: u64,
}
impl Resident {
    /// A page mapped at monotonic millisecond `now`.
    pub fn add(&mut self, now: u64) {
        self.settle(now);
        self.pages += 1;
        self.peak = self.peak.max(self.pages);
    }
    /// A page unmapped at monotonic millisecond `now`.
    pub fn remove(&mut self, now: u64) {
        self.settle(now);
        self.pages -= 1;
    }
    /// Page-milliseconds held up to monotonic millisecond `now`.
    pub fn area_at(&self, now: u64) -> u64 {
        self.area.saturating_add(self.pages.saturating_mul(now.saturating_sub(self.since)))
    }
    /// `area_at`, which then counts from 0 again: each page-millisecond is charged once.
    pub fn take_area(&mut self, now: u64) -> u64 {
        self.settle(now);
        core::mem::take(&mut self.area)
    }
    fn settle(&mut self, now: u64) {
        self.area = self.area_at(now);
        self.since = self.since.max(now);
    }
}

/// getrusage(2). Block counts are operations. Only the largest RSS (KiB) survives a merge.
#[derive(Default, Debug, Clone, Copy)]
pub struct Usage {
    /// proc_pid_io(5), in report order excluding unsupported cancellation.
    pub io: [u64; 6],
    pub maxrss: u64,
    pub minor: u64,
    pub major: u64,
    pub input: u64,
    pub output: u64,
    pub voluntary: u64,
    pub forced: u64,
    /// How often a thread waited, and for how many ticks of the counter: for a processor, and then by
    /// `scheduler::pressure::Delay`.
    pub delays: [[u64; 2]; 4],
}
impl Usage {
    pub fn merge(&mut self, other: Self) {
        for (dst, n) in self.io.iter_mut().zip(other.io) {
            *dst += n;
        }
        self.maxrss = self.maxrss.max(other.maxrss);
        self.minor += other.minor;
        self.major += other.major;
        self.input += other.input;
        self.output += other.output;
        self.voluntary += other.voluntary;
        self.forced += other.forced;
        for (dst, n) in self.delays.as_flattened_mut().iter_mut().zip(other.delays.as_flattened()) {
            *dst += n;
        }
    }
    /// struct rusage, libc crate LP64 layout, shared with wait4(2).
    pub fn abi(self, (u, s): (u64, u64)) -> [i64; 18] {
        [
            u / 1_000_000_000,
            u % 1_000_000_000 / 1000,
            s / 1_000_000_000,
            s % 1_000_000_000 / 1000,
            self.maxrss,
            0,
            0,
            0,
            self.minor,
            self.major,
            0,
            self.input,
            self.output,
            0,
            0,
            0,
            self.voluntary,
            self.forced,
        ]
        .map(|n| n as i64)
    }
}

/// sysinfo(2), libc SI_LOAD_SHIFT.
const ONE: u64 = 1 << 16;
/// Five-second EWMA, weights round(2^32 * (1 - exp(-5 / seconds))).
pub fn decay(old: [u64; 3], active: u64) -> [u64; 3] {
    let weights = [343406624u64, 70989565, 23794772];
    core::array::from_fn(|i| {
        let w = weights[i];
        ((old[i] as u128 * ((1u64 << 32) - w) as u128
            + (active * ONE) as u128 * w as u128
            + (1 << 31))
            >> 32) as u64
    })
}
/// When the load is sampled for the `n`th time, in monotonic nanoseconds: once in each five
/// seconds, at a place in them that moves by the golden ratio and so keeps step with nothing.
/// Samples at equal distances would always meet, or always miss, a thread that a timer wakes
/// at round times.
pub fn sample_at(n: u64) -> u64 {
    let place = n.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    n * SAMPLE_PERIOD + ((u128::from(place) * u128::from(SAMPLE_PERIOD)) >> 64) as u64
}
const SAMPLE_PERIOD: u64 = 5_000_000_000;
/// How many load samples were due by monotonic nanosecond `now`, sample 0 included: `sample_at`
/// puts one in each period.
pub fn samples_due(now: u64) -> u64 {
    let n = now / SAMPLE_PERIOD;
    n + u64::from(sample_at(n) <= now)
}

/// The samples that a thread's record keeps apart (`changed`).
pub const SAMPLES_KEPT: u64 = 32;
const SAMPLES_SEEN: u64 = (1 << 31) - 1;
/// A thread's load record, `word`, when the thread becomes a load (`active`) or ceases to be one
/// after `due` samples were due. Bit 0 is whether it is one now, bits 1 to 31 are `due` as of the
/// last change that found a sample due and not yet taken, and bits 32 to 63 are whether it was one
/// at each sample before that, the latest first. A new thread's record is 0.
pub fn changed(word: u64, active: bool, due: u64) -> u64 {
    let seen = word >> 1 & SAMPLES_SEEN;
    let since = due.saturating_sub(seen).min(SAMPLES_KEPT);
    let was = if word & 1 == 1 { (1 << since) - 1 } else { 0 };
    let past = (word >> 32 << since | was) & u64::from(u32::MAX);
    past << 32 | due.max(seen) << 1 | u64::from(active)
}
/// Whether the thread with this record was a load when sample `n` was due. Beyond the samples kept,
/// it was what it was at the oldest of them.
pub fn active_at(word: u64, n: u64) -> bool {
    match (word >> 1 & SAMPLES_SEEN).checked_sub(n + 1) {
        None => word & 1 == 1,
        Some(ago) => word >> (32 + ago.min(SAMPLES_KEPT - 1)) & 1 == 1,
    }
}
pub fn hundredths(q: u64) -> u64 {
    (q * 100 + ONE / 2) / ONE
}
/// proc_loadavg(5)
pub fn load_line(
    out: &mut impl Write,
    loads: [u64; 3],
    running: u64,
    total: u64,
    last: u64,
) -> fmt::Result {
    for q in loads {
        let n = hundredths(q);
        write!(out, "{}.{:02} ", n / 100, n % 100)?;
    }
    writeln!(out, "{running}/{total} {last}")
}
/// One line of a file in /proc/pressure: the share of the last 10, 60, and 300 seconds, each in
/// 1 / `SHARE`, and the whole time in nanoseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pressure {
    pub shares: [u64; 3],
    pub total: u64,
}
pub const SHARE: u64 = 1 << 32;
impl Pressure {
    /// https://docs.kernel.org/accounting/psi.html
    pub fn line(&self, out: &mut impl Write, name: &str) -> fmt::Result {
        write!(out, "{name}")?;
        for (share, seconds) in self.shares.iter().zip(PRESSURE_SECONDS) {
            let hundredths = (share * 10_000 + SHARE / 2) / SHARE;
            write!(out, " avg{seconds}={}.{:02}", hundredths / 100, hundredths % 100)?;
        }
        writeln!(out, " total={}", self.total / 1000)
    }
}
const PRESSURE_SECONDS: [u64; 3] = [10, 60, 300];

/// How the shares of a `Pressure` develop.
pub struct Trend {
    at: u64,
    last: Pressure,
}
impl Trend {
    pub const fn new() -> Self {
        Self { at: 0, last: Pressure { shares: [0; 3], total: 0 } }
    }
    /// The whole time is `total` at monotonic nanosecond `now`. Each share is an average in which
    /// what is older counts for less, by e for each 10, 60, or 300 seconds. What came since the last
    /// step counts as if spread evenly over it, so a step is a second or longer.
    pub fn fold(&mut self, now: u64, total: u64) -> Pressure {
        let passed = now.saturating_sub(self.at);
        if passed < 1_000_000_000 {
            return Pressure { total, ..self.last };
        }
        let came = total.saturating_sub(self.last.total).min(passed);
        let share = u128::from(came) * u128::from(SHARE) / u128::from(passed);
        for (old, seconds) in self.last.shares.iter_mut().zip(PRESSURE_SECONDS) {
            let keep = u128::from(faded(passed, seconds * 1_000_000_000));
            let one = u128::from(SHARE);
            *old = ((u128::from(*old) * keep + share * (one - keep) + one / 2) / one) as u64;
        }
        (self.at, self.last.total) = (now, total);
        self.last
    }
}
/// exp(-`passed` / `span`), in 1 / `SHARE`.
fn faded(passed: u64, span: u64) -> u64 {
    const ONE: u128 = 1 << 60;
    let x = u128::from(passed) * ONE / u128::from(span);
    if x >= 32 * ONE {
        return 0;
    }
    // Five terms of the series are exact enough for 1/1024 of it, and ten squares give it back.
    let y = x >> 10;
    let times = |a: u128, b: u128| a * b / ONE;
    let mut e = ONE;
    for n in (1..=4).rev() {
        e = ONE - times(y, e) / n;
    }
    for _ in 0..10 {
        e = times(e, e);
    }
    (e >> 28) as u64
}
// proc_stat(5), USER_HZ = 100 as in times(2).
const TICK_NS: u64 = 10_000_000;
/// The columns of a processor in /proc/stat that are measured, in ticks:
/// user, nice, system, idle, and steal.
pub type CpuTicks = [u64; 5];

/// proc_stat(5). The other five classes aren't accounted separately.
pub fn cpu_line(out: &mut impl Write, label: impl fmt::Display, ticks: CpuTicks) -> fmt::Result {
    let [user, nice, system, idle, steal] = ticks;
    writeln!(out, "{label} {user} {nice} {system} {idle} 0 0 0 {steal} 0 0")
}

/// What /proc/stat last said of a processor. Its clock (`cpu_time`) runs on
/// while the host of a virtual machine holds the processor back, so that time
/// is in the first four columns too. Each reading takes what was stolen since
/// the last one out of the time that they gained since then: first from the
/// three busy ones, in proportion, because the host counts only the time in
/// which the processor had work. No column ever falls, and their sum stays
/// the time that has passed.
pub struct CpuReport {
    seen: [u64; 4],
    stolen: u64,
    ticks: CpuTicks,
}
impl CpuReport {
    pub const fn new() -> Self {
        Self { seen: [0; 4], stolen: 0, ticks: [0; 5] }
    }

    /// `ns` is the processor's clock, and `stolen_ns` what the host stole, both
    /// since the start.
    pub fn read(&mut self, ns: [u64; 4], stolen_ns: u64) -> CpuTicks {
        let now = ns.map(|n| n / TICK_NS);
        let mut gained: [u64; 4] = core::array::from_fn(|i| now[i].saturating_sub(self.seen[i]));
        // A processor changes its mode without a full barrier, so a reading that
        // crosses the change can give a column ticks that go to another one. They
        // are in `seen`, and come out of what the others gain, until the clock
        // gives the column as many: the sum is always the time that has passed.
        let mut ahead: u64 = (0..4).map(|i| self.seen[i].saturating_sub(now[i])).sum();
        for (gained, seen) in gained.iter_mut().zip(&mut self.seen) {
            let less = ahead.min(*gained);
            ahead -= less;
            *gained -= less;
            *seen += *gained;
        }
        let due = (stolen_ns / TICK_NS).saturating_sub(self.stolen);
        let busy: u64 = gained[..3].iter().sum();
        let from_busy = due.min(busy);
        let share = |n: u64| (from_busy * n).checked_div(busy).unwrap_or(0);
        let shares = [share(gained[0]), share(gained[1]), share(gained[2]), (due - from_busy).min(gained[3])];
        // What the division left over, less than a tick for each column.
        let mut rest = from_busy - shares[..3].iter().sum::<u64>();
        for (i, share) in shares.into_iter().enumerate() {
            let more = if i < 3 { rest.min(gained[i] - share) } else { 0 };
            rest -= more;
            gained[i] -= share + more;
            self.stolen += share + more;
            self.ticks[i] += gained[i];
        }
        self.ticks[4] = self.stolen;
        self.ticks
    }
}
/// proc_uptime(5)
pub fn uptime(out: &mut impl Write, secs: u64, nanos: u64, idle_ms: u64) -> fmt::Result {
    writeln!(
        out,
        "{secs}.{:02} {}.{:02}",
        nanos / 10_000_000,
        idle_ms / 1000,
        idle_ms % 1000 / 10
    )
}
pub struct Vm {
    pub input: u64,
    pub output: u64,
    pub minor: u64,
    pub major: u64,
    pub free: u64,
    pub dirty: u64,
    pub writing: u64,
    pub swapped_in: u64,
    pub swapped_out: u64,
    pub oom_kills: u64,
    pub shmem: u64,
    pub anon: u64,
    pub mapped: u64,
    pub slab: u64,
}
impl Vm {
    /// proc_vmstat(5).
    pub fn vmstat(&self, out: &mut impl Write) -> fmt::Result {
        writeln!(
            out,
            "pgpgin {}\npgpgout {}",
            self.input / 1024,
            self.output / 1024
        )?;
        writeln!(out, "pswpin {}\npswpout {}", self.swapped_in, self.swapped_out)?;
        writeln!(
            out,
            "pgfault {}\npgmajfault {}",
            self.minor + self.major,
            self.major
        )?;
        writeln!(
            out,
            "nr_free_pages {}\nnr_dirty {}\nnr_writeback {}\noom_kill {}",
            self.free, self.dirty, self.writing, self.oom_kills
        )
    }
    /// proc_meminfo(5). No slab shrinker. Breenix pages are 4 KiB.
    pub fn meminfo(&self, out: &mut impl Write) -> fmt::Result {
        writeln!(out, "Shmem: {} kB", self.shmem * 4)?;
        writeln!(out, "SReclaimable: 0 kB\nSUnreclaim: {} kB", self.slab)?;
        writeln!(
            out,
            "Dirty: {} kB\nWriteback: {} kB",
            self.dirty * 4,
            self.writing * 4
        )?;
        writeln!(
            out,
            "AnonPages: {} kB\nMapped: {} kB",
            self.anon * 4,
            self.mapped * 4
        )
    }
}
/// proc_pid_status(5)
pub fn state_text(state: u8) -> &'static str {
    match state {
        b'R' => "R (running)",
        b'T' => "T (stopped)",
        b't' => "t (tracing stop)",
        b'Z' => "Z (zombie)",
        b'D' => "D (disk sleep)",
        _ => "S (sleeping)",
    }
}
pub fn cpu_list(out: &mut impl Write, mask: u64) -> fmt::Result {
    let mut first = true;
    let mut i = 0;
    while i < 64 {
        if mask & (1 << i) == 0 {
            i += 1;
            continue;
        }
        if !first {
            out.write_char(',')?;
        }
        first = false;
        let start = i;
        write!(out, "{start}")?;
        while i < 63 && mask & (2 << i) != 0 {
            i += 1;
        }
        if i != start {
            write!(out, "-{i}")?;
        }
        i += 1;
    }
    Ok(())
}
