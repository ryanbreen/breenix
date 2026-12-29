//! clone(2) and clone3(2)'s arguments, and the robust futexes of a thread that
//! has ended (set_robust_list(2)).

use crate::clone_rules::{Order::*, *};
use crate::errno::{E2BIG, EINVAL};
use crate::robust::{let_go, Memory};
use std::cell::RefCell;
use std::collections::BTreeMap;

/// What a C library's pthread_create asks.
const THREAD: u64 = CLONE_VM | CLONE_FS | CLONE_FILES | CLONE_SIGHAND | CLONE_THREAD | CLONE_SYSVSEM
    | CLONE_SETTLS | CLONE_PARENT_SETTID | CLONE_CHILD_CLEARTID;
const LIMIT: u64 = 1 << 47;

/// The raw call's order, in clone(2) under "C library/kernel differences":
/// x86-64 has the child's word before the thread pointer, and arm64 after it.
#[test]
fn clone_takes_each_processors_order() {
    let asked = Request { flags: THREAD, stack: 0x9000, parent_tid: 0x10, child_tid: 0x20, tls: 0x30, pidfd: 0x10, ..Request::default() };
    assert_eq!(from_clone(X86_64, [THREAD, 0x9000, 0x10, 0x20, 0x30]), Ok(asked));
    assert_eq!(from_clone(Aarch64, [THREAD, 0x9000, 0x10, 0x30, 0x20]), Ok(asked));
    let native = if cfg!(target_arch = "x86_64") { X86_64 } else { Aarch64 };
    assert_eq!(ORDER, native);
}

#[test]
fn clone_has_its_signal_in_the_flags_and_none_of_clone3s() {
    let asked = from_clone(Aarch64, [0xffff_ffff_0000_0000 | CLONE_FS | 10, 0, 0, 0, 0]).unwrap();
    assert_eq!((asked.flags, asked.exit_signal, asked.stack), (CLONE_FS, 10, 0));
    assert!(from_clone(Aarch64, [CLONE_PIDFD | CLONE_PARENT_SETTID, 0, 0, 0, 0]) == Err(EINVAL));
    assert!(from_clone(Aarch64, [CLONE_PIDFD | CLONE_DETACHED, 0, 0, 0, 0]) == Err(EINVAL));
    assert!(from_clone(Aarch64, [CLONE_DETACHED | 17, 0, 0, 0, 0]).is_ok_and(|asked| asked.flags == 0));
}

#[test]
fn clone3_reads_the_struct_it_knows_and_wants_the_rest_to_be_zero() {
    assert_eq!((args_size(0), args_size(63)), (Err(EINVAL), Err(EINVAL)));
    assert_eq!((args_size(64), args_size(88)), (Ok((64, 0)), Ok((88, 0))));
    assert_eq!((args_size(96), args_size(4096)), (Ok((88, 8)), Ok((88, 4008))));
    assert_eq!(args_size(4097), Err(E2BIG));
    let words = [THREAD, 1, 2, 3, 0, 0x8000, 0x1000, 7, 8, 1, 0];
    let asked = from_clone3(&CloneArgs::from(words), LIMIT).unwrap();
    assert_eq!((asked.pidfd, asked.child_tid, asked.parent_tid, asked.stack, asked.tls, asked.set_tid), (1, 2, 3, 0x9000, 7, (8, 1)));
}

#[test]
fn flags_that_do_not_go_together_are_refused() {
    let ask = |args: CloneArgs| from_clone3(&args, LIMIT).err();
    let flags = |flags| CloneArgs { flags, ..CloneArgs::default() };
    assert_eq!(ask(flags(THREAD)), None);
    for refused in [
        CLONE_THREAD | CLONE_VM, CLONE_SIGHAND, CLONE_THREAD | CLONE_SIGHAND,
        CLONE_VM | CLONE_SIGHAND | CLONE_CLEAR_SIGHAND, CLONE_DETACHED, 17, 1 << 34,
        CLONE_PIDFD | CLONE_PARENT_SETTID,
    ] {
        assert_eq!(ask(flags(refused)), Some(EINVAL), "{refused:#x}");
        let legacy = refused & !CSIGNAL;
        if legacy == refused && refused >> 32 == 0 && refused != CLONE_DETACHED {
            assert_eq!(from_clone(X86_64, [refused, 0, 0, 0, 0]), Err(EINVAL), "{refused:#x}");
        }
    }
    let plain = CloneArgs::default();
    for refused in [
        CloneArgs { exit_signal: 65, ..plain }, CloneArgs { exit_signal: 17, ..flags(THREAD) },
        CloneArgs { exit_signal: 17, ..flags(CLONE_PARENT) }, CloneArgs { stack: 0x1000, ..plain },
        CloneArgs { stack_size: 0x1000, ..plain }, CloneArgs { stack: LIMIT, stack_size: 16, ..plain },
        CloneArgs { stack: u64::MAX, stack_size: 16, ..plain }, CloneArgs { set_tid: 8, ..plain },
        CloneArgs { set_tid_size: 1, ..plain }, CloneArgs { set_tid: 8, set_tid_size: 33, ..plain },
        CloneArgs { cgroup: 1 << 31, ..flags(CLONE_INTO_CGROUP) },
    ] {
        assert_eq!(ask(refused), Some(EINVAL), "{refused:?}");
    }
    assert_eq!((chosen_number(300, 400), chosen_number(400, 400)), (Ok(300), Err(EINVAL)));
    assert_eq!((chosen_number(0, 400), chosen_number(-1, 400)), (Err(EINVAL), Err(EINVAL)));
    // One number for each PID namespace that the new process is in, and no more.
    assert_eq!([(1, 0), (2, 0), (2, 1), (3, 1), (33, 32)].map(|(count, level)| levels(count, level).is_ok()), [true, false, true, false, true]);
}

/// Memory of words, and those that were woken. A word that is not there cannot
/// be read.
#[derive(Default)]
struct Words { at: RefCell<BTreeMap<u64, u64>>, woken: RefCell<Vec<u64>>, reads: RefCell<usize> }
impl Memory for Words {
    fn word(&self, at: u64) -> Option<u64> {
        *self.reads.borrow_mut() += 1;
        self.at.borrow().get(&at).copied()
    }
    fn lock(&self, at: u64) -> Option<u32> { self.at.borrow().get(&at).map(|&word| word as u32) }
    fn exchange(&self, at: u64, old: u32, new: u32) -> Option<bool> {
        let mut words = self.at.borrow_mut();
        let word = words.get_mut(&at)?;
        let same = *word as u32 == old;
        if same { *word = u64::from(new); }
        Some(same)
    }
    fn wake(&self, at: u64) { self.woken.borrow_mut().push(at); }
}

const HEAD: u64 = 0x1000;
const WAITERS: u64 = 0x8000_0000;
const DIED: u64 = 0x4000_0000;

/// A list of `locks`, each its link and its word, 16 bytes past the link, with
/// `pending` as the lock being taken; and the words once thread 7 has ended.
fn ended(locks: &[(u64, u64)], pending: u64) -> (Vec<u64>, Vec<u64>) {
    let memory = Words::default();
    let mut from = HEAD;
    for &(link, word) in locks {
        memory.at.borrow_mut().extend([(from, link), ((link & !1) + 16, word)]);
        from = link & !1;
    }
    memory.at.borrow_mut().extend([(from, HEAD), (HEAD + 8, 16), (HEAD + 16, pending)]);
    let_go(&memory, HEAD, 7);
    let words = memory.at.borrow();
    (locks.iter().map(|(link, _)| words[&((link & !1) + 16)]).collect(), memory.woken.into_inner())
}

#[test]
fn a_robust_lock_of_an_ended_thread_says_so_and_wakes_one_waiter() {
    let (words, woken) = ended(&[(0x2000, 7), (0x3000, 7 | WAITERS), (0x4000, 8 | WAITERS), (0x5000, 0)], 0);
    assert_eq!(words, [DIED, DIED | WAITERS, 8 | WAITERS, 0]);
    assert_eq!(woken, [0x3010]);
    // A priority-inheritance lock (the link's low bit) is handed on elsewhere.
    assert_eq!(ended(&[(0x3001, 7 | WAITERS)], 0), (vec![DIED | WAITERS], vec![]));
}

#[test]
fn a_lock_being_taken_or_let_go_is_seen_to_once() {
    // On the list already, and only named as pending.
    assert_eq!(ended(&[(0x2000, 7 | WAITERS)], 0x2000), (vec![DIED | WAITERS], vec![0x2010]));
    // Let go, but its waiter not yet woken.
    assert_eq!(ended(&[(0x2000, 0)], 0x2000), (vec![0], vec![0x2010]));
    assert_eq!(ended(&[(0x2000, 9)], 0x2000), (vec![9], vec![]));
}

#[test]
fn a_list_that_is_no_list_ends() {
    let memory = Words::default();
    let_go(&memory, HEAD, 7);
    // Two links that name each other, and never the head.
    memory.at.borrow_mut().extend([(HEAD, 0x2000), (HEAD + 8, 16), (HEAD + 16, 0), (0x2000, 0x3000), (0x3000, 0x2000)]);
    let_go(&memory, HEAD, 7);
    assert!((2048..2100).contains(&*memory.reads.borrow()));
    // A link that cannot be read: the locks before it are let go.
    memory.at.borrow_mut().extend([(0x2010, 7), (0x2000, 0x9000)]);
    let_go(&memory, HEAD, 7);
    assert_eq!(memory.at.borrow()[&0x2010], DIED);
}

/// eventfd(2): a read takes the whole count or 1 of a semaphore's, a write
/// waits for room, and only the largest number never fits.
#[test]
fn an_eventfd_counts_to_its_most_and_no_further() {
    use crate::errno::EAGAIN;
    use crate::eventfd_rules::{Count, EFD_CLOEXEC, EFD_NONBLOCK, EFD_SEMAPHORE, MOST};
    let mut count = Count::new(3, EFD_CLOEXEC | EFD_NONBLOCK).unwrap();
    assert_eq!((count.events(), count.take(), count.take(), count.events()), (5, Ok(3), Err(EAGAIN), 4));
    assert_eq!((count.add(u64::MAX), count.add(MOST), count.events()), (Err(EINVAL), Ok(()), 1));
    assert_eq!((count.add(1), count.add(0), count.take()), (Err(EAGAIN), Ok(()), Ok(MOST)));
    // Each write is news to EPOLLET, though the count was readable before it.
    assert_eq!(count.changes(), (2, 2));
    let mut count = Count::new(2, EFD_SEMAPHORE).unwrap();
    assert_eq!([count.take(), count.take(), count.take()], [Ok(1), Ok(1), Err(EAGAIN)]);
    assert!(Count::new(0, 4).is_err());
}
