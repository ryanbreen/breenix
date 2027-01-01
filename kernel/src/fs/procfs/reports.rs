//! Text ABIs shared with the host fixtures.
use core::fmt::{self, Write};

/// proc_locks(5), fields 1 through 8. The device is the same encoded
/// st_dev returned by fstat, split as in proc_pid_stat(5) field 7. One that is waited
/// for has an arrow, and the number of the lock that is in its way.
pub(super) fn lock(out: &mut impl Write, ordinal: usize, waits: bool, class: &str, exclusive: bool,
    pid: u64, dev: u64, ino: u64, start: i64, end: i64) -> fmt::Result {
    let class = format_args!("{}{class:<6}", if waits { "-> " } else { "" });
    let access = if exclusive { "WRITE" } else { "READ" };
    let major = (dev >> 8) & 0xfff;
    let minor = (dev & 255) | ((dev >> 12) & 0xfff00);
    write!(out, "{ordinal}: {class} ADVISORY  {access:<5} {pid} {major:02x}:{minor:02x}:{ino} {start} ")?;
    if end == i64::MAX { out.write_str("EOF\n") } else { writeln!(out, "{end}") }
}

// slabinfo(5) version 2.1. Breenix has no writable slab tunables or shared arrays.
pub(super) const HEADER: &str = "slabinfo - version: 2.1\n\
# name <active_objs> <num_objs> <objsize> <objperslab> <pagesperslab> : tunables <limit> <batchcount> <sharedfactor> : slabdata <active_slabs> <num_slabs> <sharedavail>\n";

pub(super) fn slab(out: &mut impl Write, name: impl fmt::Display, size: usize, per: usize,
    pages: usize, slabs: usize, empty: usize, live: usize) -> fmt::Result {
    let capacity = slabs * per;
    // Cache counters can move independently during the snapshot.
    let active = live.min(capacity);
    let used = slabs.saturating_sub(empty);
    writeln!(out, "{name} {active} {capacity} {size} {per} {pages} : tunables 0 0 0 : slabdata {used} {slabs} 0")
}

/// proc(5), /proc/partitions: the major and minor numbers, the number of
/// 1024-byte blocks, and the name. Its readers skip the heading and blank line.
pub(super) const PARTITIONS_HEADER: &str = "major minor  #blocks  name\n\n";

pub(super) fn partition(out: &mut impl Write, major: u32, minor: u32, bytes: u64,
    name: impl fmt::Display) -> fmt::Result {
    writeln!(out, "{major:4}  {minor:7} {:10} {name}", bytes / 1024)
}

/// proc(5), /proc/diskstats: the major and minor numbers, the name, and the
/// fields of the kernel's iostats document in order.
pub(super) fn disk(out: &mut impl Write, major: u32, minor: u32, name: impl fmt::Display,
    fields: &[u64]) -> fmt::Result {
    write!(out, "{major:4} {minor:7} {name}")?;
    for field in fields {
        write!(out, " {field}")?;
    }
    out.write_char('\n')
}
