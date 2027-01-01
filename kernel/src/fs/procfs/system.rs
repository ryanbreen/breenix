//! System-wide proc(5) reports.
use super::{oom, procfs_online_cpus, Text};
use crate::process::pid_ns::PidNs;
use crate::task::{accounting, deferred_work, scheduler, usage};
use crate::tracing::providers::counters::CTX_SWITCH_TOTAL;
use alloc::string::String;
use core::{fmt::Write, sync::atomic::Ordering::Relaxed};

pub(super) fn uptime() -> Result<String, i32> {
    let mut out = Text::default();
    let (seconds, nanos) = crate::time::get_monotonic_time_ns();
    accounting::uptime(
        &mut out,
        seconds,
        nanos,
        (0..procfs_online_cpus()).map(|cpu| usage::cpu_sample(cpu)[3] / 1_000_000).sum(),
    )
    .map_err(oom)?;
    Ok(out.finish())
}
/// The last number is that of the newest process, in `pids`.
pub(super) fn loadavg(pids: &PidNs) -> Result<String, i32> {
    let mut out = Text::default();
    let tasks = scheduler::task_counts(Default::default());
    accounting::load_line(
        &mut out,
        usage::loads(),
        tasks.running,
        tasks.total,
        pids.last().map_or_else(|| usage::LAST.load(Relaxed), u64::from),
    )
    .map_err(oom)?;
    Ok(out.finish())
}

/// proc_stat(5). Sum exactly the same whole ticks shown in the cpuN rows.
pub(super) fn stat() -> Result<String, i32> {
    let mut rows = Text::default();
    let mut out = Text::default();
    let mut sum: accounting::CpuTicks = [0; 5];
    let n = procfs_online_cpus();
    for i in 0..n {
        let ticks = usage::cpu_report(i);
        accounting::cpu_line(&mut rows, format_args!("cpu{i}"), ticks).map_err(oom)?;
        for (total, value) in sum.iter_mut().zip(ticks) {
            *total += value;
        }
    }
    accounting::cpu_line(&mut out, "cpu", sum).map_err(oom)?;
    out.write_str(rows.as_str()).map_err(oom)?;
    #[cfg(target_arch = "aarch64")]
    crate::arch_impl::aarch64::exception::IRQ_SOURCES
        .write_intr_line(&mut out, n, crate::tracing::providers::counters::IRQ_TOTAL.aggregate())
        .map_err(oom)?;
    #[cfg(target_arch = "x86_64")]
    crate::arch_impl::x86_64::irq::write_intr_line(&mut out, n).map_err(oom)?;
    let (real, nanos) = crate::time::get_real_time_ns();
    let (up, frac) = crate::time::get_monotonic_time_ns();
    let boot = real - up as i64 - i64::from(nanos < frac as i64);
    let tasks = scheduler::task_counts(Default::default());
    writeln!(
        out,
        "ctxt {}\nbtime {boot}\nprocesses {}\nprocs_running {}\nprocs_blocked {}",
        CTX_SWITCH_TOTAL.aggregate(),
        usage::CREATED.aggregate(),
        tasks.running,
        tasks.blocked
    )
    .map_err(oom)?;
    crate::irq_count::write_softirq_line(&mut out, n, deferred_work::softirqs).map_err(oom)?;
    Ok(out.finish())
}

/// A file in /proc/pressure.
pub(super) fn pressure([some, full]: [accounting::Pressure; 2]) -> Result<String, i32> {
    let mut out = Text::default();
    some.line(&mut out, "some").and_then(|()| full.line(&mut out, "full")).map_err(oom)?;
    Ok(out.finish())
}

/// proc_softirqs(5).
pub(super) fn softirqs() -> Result<String, i32> {
    let mut out = Text::default();
    crate::irq_count::write_softirqs(&mut out, procfs_online_cpus(), deferred_work::softirqs).map_err(oom)?;
    Ok(out.finish())
}
fn vm() -> accounting::Vm {
    let (swapped_in, swapped_out) = crate::memory::swap::traffic();
    accounting::Vm {
        input: usage::INPUT.aggregate(),
        output: usage::OUTPUT.aggregate(),
        minor: usage::MINOR.aggregate(),
        major: usage::MAJOR.aggregate(),
        free: crate::memory::frame_allocator::memory_stats().free_frames as u64,
        dirty: crate::fs::breenfs::vfs::dirty_limit_counts()[0],
        writing: crate::memory::file_map::writeback_pages(),
        swapped_in,
        swapped_out,
        oom_kills: crate::memory::oom::kills(),
        shmem: 0,
        anon: 0,
        mapped: 0,
        slab: 0,
    }
}
pub(super) fn meminfo(out: &mut Text, slab: u64) -> Result<(), i32> {
    let mut snapshot = vm();
    let (anon, mapped, shared) = crate::memory::frame_allocator::mapped_page_counts();
    snapshot.anon = anon;
    snapshot.shmem = shared;
    snapshot.mapped = mapped;
    snapshot.slab = slab;
    snapshot.meminfo(out).map_err(oom)
}
pub(super) fn vmstat() -> Result<String, i32> {
    let mut out = Text::default();
    vm().vmstat(&mut out).map_err(oom)?;
    Ok(out.finish())
}
