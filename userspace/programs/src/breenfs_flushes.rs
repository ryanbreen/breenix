//! The BreenFS root's counts of device flushes, from its rows in
//! /proc/breenix/fs-mutation-costs: `journal_flushes`, those of its journal
//! alone, and `device_flushes`, those of its checkpoints too. A BreenFS v2 fsync
//! writes a journal entry and flushes the device outside the buffer cache
//! (design 3.2), so the buffer cache's counters cannot show that flush. A mount
//! without a journal, as a persistent install's root is, makes a checkpoint
//! instead, so an fsync there never moves the journal's count. Reading the rows
//! does not publish a checkpoint (reading /proc/breenix/filesystems does).
//! Shared by the filesystem suite and its host checks
//! (tools/vfs-host-tests/tests/journal_space.rs and volatile_cache.rs).

/// The root's `field` from the mutation-cost text: the one row named `root` or `/`.
pub fn root_flushes(text: &str, field: &str) -> Result<u64, String> {
    let mut rows = text.lines().filter_map(|line| {
        line.strip_prefix("root breenfs ").or_else(|| line.strip_prefix("/ breenfs "))?.strip_prefix(field)?.strip_prefix('=')
    });
    let value = rows.next().ok_or_else(|| format!("no BreenFS root {field} row: {text:?}"))?;
    if rows.next().is_some() {
        return Err(format!("more than one BreenFS root {field} row"));
    }
    value.parse().map_err(|_| format!("root {field} {value:?} is not a count"))
}
