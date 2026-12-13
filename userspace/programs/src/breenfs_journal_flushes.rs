//! DEV-363(3a): the BreenFS root's journal flush counter, from its row in
//! /proc/breenix/fs-mutation-costs. A BreenFS v2 fsync writes a journal entry
//! and flushes the device outside the buffer cache (design 3.2), so the
//! buffer cache's counters cannot show that flush; this counter can. Reading
//! the row does not publish a checkpoint (reading
//! /proc/breenix/filesystems does). Shared by the filesystem suite's
//! buffer-cache/fsync-flush case and its host check
//! (tools/vfs-host-tests/tests/journal_space.rs).

/// The root's `journal_flushes` from the mutation-cost text: the one row
/// named `root` or `/`.
pub fn root_journal_flushes(text: &str) -> Result<u64, String> {
    let mut rows = text.lines().filter_map(|line| {
        line.strip_prefix("root breenfs journal_flushes=")
            .or_else(|| line.strip_prefix("/ breenfs journal_flushes="))
    });
    let value = rows.next().ok_or_else(|| format!("no BreenFS root journal_flushes row: {text:?}"))?;
    if rows.next().is_some() {
        return Err(String::from("more than one BreenFS root journal_flushes row"));
    }
    value.parse().map_err(|_| format!("root journal_flushes {value:?} is not a count"))
}
