//! How many namespaces of each kind a user has made (namespaces(7),
//! `/proc/sys/user`).

use super::user_ns::UserNs;
use crate::fs::attrs::Kuid;
use crate::irq_safe_mutex::IrqSafeMutex;
use crate::syscall::errno::{ENOMEM, ENOSPC};
use alloc::boxed::Box;
use alloc::vec::Vec;
use core::sync::atomic::Ordering;

/// How many namespaces of a kind that a user made in a user namespace, which its
/// inode number names, still exist.
struct Line {
    of: (u64, Kuid, usize),
    count: u32,
}

/// A leaf lock.
static MADE: IrqSafeMutex<Vec<Line>> = IrqSafeMutex::new(Vec::new());

/// One namespace in the counts, until it ends.
struct Charge {
    ns: UserNs,
    user: Kuid,
    kind: usize,
}

/// The user namespace that something is made in and the user who makes it, then the
/// one above and the maker of the first, and so on: a namespace counts in each, and so
/// does a process (`limits::fork_allowed`).
pub(super) fn chain(ns: &UserNs, user: Kuid) -> impl Iterator<Item = (&UserNs, Kuid)> {
    core::iter::successors(Some((ns, user)), |(ns, _)| Some((ns.parent()?, ns.owner().0)))
}

/// Count a namespace of the kind in slot `kind` that `user` makes in `ns`, for as
/// long as what is returned lives. ENOSPC at the limit there or above.
pub fn charge(ns: &UserNs, user: Kuid, kind: usize) -> Result<Box<dyn Send + Sync>, u64> {
    let mut made = MADE.lock();
    let at = |made: &[Line], (ns, user): (&UserNs, Kuid)| made.iter().position(|line| line.of == (ns.inode(), user, kind));
    for (ns, user) in chain(ns, user) {
        let count = at(&made, (ns, user)).map_or(0, |at| made[at].count);
        if count >= ns.limit(kind).load(Ordering::Relaxed) {
            return Err(ENOSPC as u64);
        }
    }
    made.try_reserve(chain(ns, user).count()).map_err(|_| ENOMEM as u64)?;
    for (ns, user) in chain(ns, user) {
        match at(&made, (ns, user)) {
            Some(at) => made[at].count += 1,
            None => made.push(Line { of: (ns.inode(), user, kind), count: 1 }),
        }
    }
    drop(made);
    let charge = Box::try_new(Charge { ns: ns.clone(), user, kind }).map_err(|_| ENOMEM as u64)?;
    Ok(charge)
}

impl Drop for Charge {
    fn drop(&mut self) {
        let mut made = MADE.lock();
        for (ns, user) in chain(&self.ns, self.user) {
            let Some(at) = made.iter().position(|line| line.of == (ns.inode(), user, self.kind)) else { continue };
            made[at].count -= 1;
            if made[at].count == 0 {
                made.swap_remove(at);
            }
        }
    }
}
