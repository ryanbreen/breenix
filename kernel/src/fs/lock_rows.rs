//! Copies of a table of file locks, for proc_locks(5).

use alloc::vec::Vec;

use crate::syscall::errno::ENOMEM;

/// An entry of a list whose entries have rising numbers.
pub(crate) trait Numbered {
    fn number(&self) -> u64;
}

/// How many entries are looked at under the table's lock at a time.
pub(crate) const PART: usize = 256;

/// What `copy` makes of each entry of a list, in its order. `locked` shows the list and the
/// number of the next entry to come, under the lock. That is let go after each part, so a
/// long list holds up nobody. An entry that is there from the first part to the last is in
/// the copy, and none that came later is, so the copy ends.
pub(crate) fn in_parts<T: Numbered, R>(
    mut locked: impl FnMut(&mut dyn FnMut(&[T], u64)),
    mut copy: impl FnMut(&T) -> Option<R>,
) -> Result<Vec<R>, i32> {
    let mut rows = Vec::new();
    let (mut from, mut end) = (0, u64::MAX);
    loop {
        rows.try_reserve(PART).map_err(|_| ENOMEM)?;
        let mut seen = 0;
        locked(&mut |list, next| {
            end = end.min(next);
            let start = list.partition_point(|one| one.number() < from);
            for one in list[start..].iter().take(PART).take_while(|one| one.number() < end) {
                seen += 1;
                from = one.number() + 1;
                rows.extend(copy(one));
            }
        });
        if seen < PART {
            return Ok(rows);
        }
    }
}
