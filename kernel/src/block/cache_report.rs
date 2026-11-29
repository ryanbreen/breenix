//! Text representation of a buffer-cache counter snapshot.
use super::cache::Counters;
use alloc::string::String;
use core::fmt::Write;

pub fn render(counters: &Counters) -> String {
    try_render(counters).unwrap_or_default()
}

pub fn try_render(counters: &Counters) -> Result<String, crate::block::BlockError> {
    let mut report = String::new();
    // Each line has at most 14 bytes of label and two 20-digit u64 values.
    report.try_reserve_exact(6 * (14 + 2 * 20 + 3))
        .map_err(|_| crate::block::BlockError::OutOfMemory)?;
    write!(
        report,
        "hits {} {}\nmisses {} {}\ndevice_reads {} {}\ndevice_writes {} {}\npending_writes {} {}\nflushes {} {}\n",
        counters.hits.count, counters.hits.sequence,
        counters.misses.count, counters.misses.sequence,
        counters.device_reads.count, counters.device_reads.sequence,
        counters.device_writes.count, counters.device_writes.sequence,
        counters.pending_writes.count, counters.pending_writes.sequence,
        counters.flushes.count, counters.flushes.sequence,
    ).expect("writing into a reserved String");
    Ok(report)
}
