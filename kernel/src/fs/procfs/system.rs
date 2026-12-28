//! System-wide proc(5) reports.
use super::{oom, procfs_online_cpus, Text};
use crate::task::{accounting, scheduler, usage};
use crate::tracing::providers::counters::{CTX_SWITCH_TOTAL, IRQ_TOTAL};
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
pub(super) fn loadavg() -> Result<String, i32> {
    let mut out = Text::default();
    let tasks = scheduler::task_counts(Default::default());
    accounting::load_line(
        &mut out,
        usage::loads(),
        tasks.running,
        tasks.total,
        usage::LAST.load(Relaxed),
    )
    .map_err(oom)?;
    Ok(out.finish())
}

/// proc_stat(5). Sum exactly the same whole ticks shown in the cpuN rows.
pub(super) fn stat() -> Result<String, i32> {
    let mut rows = Text::default();
    let mut out = Text::default();
    let mut sum = [0u64; 3];
    let mut idle = 0;
    let n = procfs_online_cpus();
    for i in 0..n {
        let [user, nice, system, idle_ns] = usage::cpu_sample(i);
        let ns = [user, nice, system];
        let ms = idle_ns / 1_000_000;
        accounting::cpu_line(&mut rows, format_args!("cpu{i}"), ns, ms).map_err(oom)?;
        for (total, value) in sum.iter_mut().zip(ns) {
            *total += value;
        }
        idle += ms;
    }
    accounting::cpu_line(&mut out, "cpu", sum, idle).map_err(oom)?;
    out.write_str(rows.as_str()).map_err(oom)?;
    #[cfg(target_arch = "aarch64")]
    crate::arch_impl::aarch64::exception::IRQ_SOURCES
        .write_intr_line(&mut out, n, IRQ_TOTAL.aggregate())
        .map_err(oom)?;
    #[cfg(target_arch = "x86_64")]
    writeln!(out, "intr {}", IRQ_TOTAL.aggregate()).map_err(oom)?;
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
