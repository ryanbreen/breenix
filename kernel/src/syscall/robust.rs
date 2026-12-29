//! The robust futexes of a thread that has ended (set_robust_list(2), and the
//! kernel's description of the list, "The robust futex ABI"): each lock word on
//! its list that still names it loses the number and gets FUTEX_OWNER_DIED, and
//! one waiter is woken.
//!
//! The list is the program's memory, so nothing in it is trusted: a link that
//! cannot be read ends the walk, a word that cannot be is passed over, and a
//! ring that never comes back to its head ends after `LIMIT` entries.

/// The kernel's bits of a lock word (linux/futex.h; rust-lang libc crate).
const FUTEX_WAITERS: u32 = 0x8000_0000;
const FUTEX_OWNER_DIED: u32 = 0x4000_0000;
const FUTEX_TID_MASK: u32 = 0x3fff_ffff;

/// linux/futex.h ROBUST_LIST_LIMIT, against a list that is a ring.
const LIMIT: usize = 2048;

/// `struct robust_list_head`'s size: the first link, the offset of a lock word
/// from its link, and the link of a lock being taken or let go.
pub const HEAD_SIZE: u64 = 24;

/// The ended thread's memory. None where the thread could not reach it.
pub trait Memory {
    fn word(&self, at: u64) -> Option<u64>;
    fn lock(&self, at: u64) -> Option<u32>;
    /// Store `new` at `at` if it holds `old`: whether it did.
    fn exchange(&self, at: u64, old: u32, new: u32) -> Option<bool>;
    /// Wake one waiter on the lock word at `at`.
    fn wake(&self, at: u64);
}

/// Let go of what thread `tid` holds by the list at `head`.
pub fn let_go(memory: &impl Memory, head: u64, tid: u32) {
    let read = |at: u64| memory.word(at);
    let (Some(first), Some(offset)) = (read(head), read(head.wrapping_add(8))) else {
        return;
    };
    let Some(pending) = read(head.wrapping_add(16)) else {
        return;
    };
    // The low bit of a link says that its lock is a priority-inheritance one.
    let split = |link: u64| (link & !1, link & 1 != 0);
    let (pending, pending_pi) = split(pending);
    let mut link = first;
    for _ in 0..LIMIT {
        let (at, pi) = split(link);
        if at == head {
            break;
        }
        // Read before the word is let go: its next owner may reuse the link.
        let next = read(at);
        if at != pending {
            owner_died(memory, at.wrapping_add(offset), tid, pi, false);
        }
        match next {
            Some(next) => link = next,
            // Nor is the pending lock let go, as seen on Linux.
            None => return,
        }
    }
    if pending != 0 {
        owner_died(memory, pending.wrapping_add(offset), tid, pending_pi, true);
    }
}

/// The owner of the lock word at `at` has ended, if that was `tid`. Of a
/// `pending` lock it may have let go just before it could wake a waiter.
fn owner_died(memory: &impl Memory, at: u64, tid: u32, pi: bool, pending: bool) {
    if at % 4 != 0 {
        return;
    }
    // Only another thread's store makes an exchange fail, and one that takes
    // the lock ends the loop.
    while let Some(word) = memory.lock(at) {
        if pending && !pi && word == 0 {
            memory.wake(at);
            return;
        }
        if word & FUTEX_TID_MASK != tid {
            return;
        }
        match memory.exchange(at, word, word & FUTEX_WAITERS | FUTEX_OWNER_DIED) {
            Some(true) => {
                // The futexes of `futex::pi_thread_exit` pass to a waiter.
                if !pi && word & FUTEX_WAITERS != 0 {
                    memory.wake(at);
                }
                return;
            }
            Some(false) => {}
            None => return,
        }
    }
}
