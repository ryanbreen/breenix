//! Text ABIs shared with the host fixtures.
use core::fmt::{self, Write};

/// proc_locks(5), fields 1 through 8. The device is the same encoded
/// st_dev returned by fstat, split as in proc_pid_stat(5) field 7.
pub(super) fn lock(out: &mut impl Write, ordinal: usize, class: &str, exclusive: bool,
    pid: u64, dev: u64, ino: u64, start: i64, end: i64) -> fmt::Result {
    let access = if exclusive { "WRITE" } else { "READ" };
    let major = (dev >> 8) & 0xfff;
    let minor = (dev & 255) | ((dev >> 12) & 0xfff00);
    write!(out, "{ordinal}: {class} ADVISORY {access} {pid} {major:02x}:{minor:02x}:{ino} {start} ")?;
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
