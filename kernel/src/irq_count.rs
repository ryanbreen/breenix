//! Per-CPU, per-source interrupt counts, read by /proc/stat's `intr` line and
//! /proc/interrupts in the layouts proc(5) gives them.
//!
//! Each CPU writes only its own row, from its interrupt entry. Readers sum
//! the rows without stopping the writers, so a snapshot can be a few counts
//! behind on a CPU that is taking interrupts while it is read.

use core::fmt::{self, Write};
use core::sync::atomic::{AtomicU64, Ordering};

/// One CPU's counts, on cache lines of its own: the writer is that CPU alone.
#[repr(align(128))]
struct Row<const SOURCES: usize>([AtomicU64; SOURCES]);

pub struct IrqCounts<const CPUS: usize, const SOURCES: usize> {
    rows: [Row<SOURCES>; CPUS],
}

impl<const CPUS: usize, const SOURCES: usize> IrqCounts<CPUS, SOURCES> {
    pub const fn new() -> Self {
        Self {
            rows: [const { Row([const { AtomicU64::new(0) }; SOURCES]) }; CPUS],
        }
    }

    /// Count one interrupt from `source` taken on `cpu`. A CPU or source
    /// outside the table is not counted; the caller's total still is.
    #[inline(always)]
    pub fn note(&self, cpu: usize, source: usize) {
        if let Some(count) = self.rows.get(cpu).and_then(|row| row.0.get(source)) {
            count.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn get(&self, cpu: usize, source: usize) -> u64 {
        self.rows
            .get(cpu)
            .and_then(|row| row.0.get(source))
            .map_or(0, |count| count.load(Ordering::Relaxed))
    }

    fn summed(&self, cpus: usize, source: usize) -> u64 {
        (0..cpus.min(CPUS)).map(|cpu| self.get(cpu, source)).sum()
    }

    /// All that the first `cpus` CPUs counted.
    #[cfg(target_arch = "x86_64")]
    pub fn total(&self, cpus: usize) -> u64 {
        (0..SOURCES).map(|source| self.summed(cpus, source)).sum()
    }

    /// `intr <total> <n0> <n1> ...`: the caller's total of interrupts
    /// serviced, which includes those with no number, then the count of each numbered
    /// source over the first `cpus` CPUs. Columns end at the highest source
    /// with a count.
    pub fn write_intr_line(&self, out: &mut impl Write, cpus: usize, total: u64) -> fmt::Result {
        write!(out, "intr {}", total)?;
        let last = (0..SOURCES).rev().find(|&source| self.summed(cpus, source) != 0);
        if let Some(last) = last {
            for source in 0..=last {
                write!(out, " {}", self.summed(cpus, source))?;
            }
        }
        out.write_char('\n')
    }

    /// A header of `CPU<n>` columns for the first `cpus` CPUs, then one row
    /// per source any of them has taken: `<source>:`, each CPU's count, and
    /// the controller and name `label` gives the source.
    pub fn write_table(
        &self,
        out: &mut impl Write,
        cpus: usize,
        label: impl Fn(usize) -> (&'static str, &'static str),
    ) -> fmt::Result {
        let cpus = cpus.min(CPUS);
        write_header(out, 5, cpus)?;
        for source in (0..SOURCES).filter(|&source| self.summed(cpus, source) != 0) {
            write!(out, "{:>4}", source)?;
            write_counts(out, cpus, |cpu| self.get(cpu, source))?;
            let (controller, name) = label(source);
            write!(out, "  {}", controller)?;
            if !name.is_empty() {
                write!(out, "  {}", name)?;
            }
            out.write_char('\n')?;
        }
        Ok(())
    }
}

/// `CPU<n>` for each CPU, right-aligned over its 10-wide count column, after
/// `label` blanks.
fn write_header(out: &mut impl Write, label: usize, cpus: usize) -> fmt::Result {
    write!(out, "{:label$}", "")?;
    for cpu in 0..cpus {
        // One digit more for each power of ten.
        let width = 3 + cpu.checked_ilog10().unwrap_or(0) as usize + 1;
        write!(out, "{:blanks$} CPU{cpu}", "", blanks = 10usize.saturating_sub(width))?;
    }
    out.write_char('\n')
}

fn write_counts(out: &mut impl Write, cpus: usize, count: impl Fn(usize) -> u64) -> fmt::Result {
    out.write_char(':')?;
    (0..cpus).try_for_each(|cpu| write!(out, " {:>10}", count(cpu)))
}

/// A row of /proc/interrupts for interrupts that have a name and no number.
#[cfg(any(target_arch = "x86_64", test))]
pub fn write_named_row(
    out: &mut impl Write,
    cpus: usize,
    name: &str,
    count: impl Fn(usize) -> u64,
    meaning: &str,
) -> fmt::Result {
    write!(out, "{name:>4}")?;
    write_counts(out, cpus, count)?;
    writeln!(out, "  {meaning}")
}

/// The soft interrupts of proc_softirqs(5), in its order, which is also the
/// order of the numbers in /proc/stat.
const SOFTIRQS: [&str; 10] =
    ["HI", "TIMER", "NET_TX", "NET_RX", "BLOCK", "IRQ_POLL", "TASKLET", "SCHED", "HRTIMER", "RCU"];

/// /proc/softirqs. `count` gives how often a CPU ran the one of a name.
pub fn write_softirqs(out: &mut impl Write, cpus: usize, count: impl Fn(usize, &str) -> u64) -> fmt::Result {
    write_header(out, 13, cpus)?;
    for name in SOFTIRQS {
        write!(out, "{name:>12}")?;
        write_counts(out, cpus, |cpu| count(cpu, name))?;
        out.write_char('\n')?;
    }
    Ok(())
}

/// The last line of /proc/stat: the total, then each soft interrupt over all CPUs.
pub fn write_softirq_line(out: &mut impl Write, cpus: usize, count: impl Fn(usize, &str) -> u64) -> fmt::Result {
    let sums = SOFTIRQS.map(|name| (0..cpus).map(|cpu| count(cpu, name)).sum::<u64>());
    write!(out, "softirq {}", sums.iter().sum::<u64>())?;
    sums.iter().try_for_each(|sum| write!(out, " {sum}"))?;
    out.write_char('\n')
}
