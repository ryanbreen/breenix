//! pipe(7) "/proc files": what the pipes of one user may hold in all. The
//! expected values are those of Linux 7.0 in black-box runs.

use crate::fs::attrs::Kuid;
use crate::fifo::{open_fifo_read, open_fifo_readwrite, FifoEntry, FifoOpenResult};
use crate::pipe::{PipeBuffer, PipeUser, USER_PAGES_HARD, USER_PAGES_SOFT};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};

const EPERM: i32 = 1;
const ENOMEM: i32 = 12;
const ENFILE: i32 = 23;

/// The limits are the whole crate's, so one test at a time changes them. The
/// other tests make the kernel's pipes, which they do not hold for.
static LIMITS: Mutex<()> = Mutex::new(());

fn with_limits(soft: usize, hard: usize, body: impl FnOnce()) {
    let _one = LIMITS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let old = (USER_PAGES_SOFT.swap(soft, Relaxed), USER_PAGES_HARD.swap(hard, Relaxed));
    body();
    USER_PAGES_SOFT.store(old.0, Relaxed);
    USER_PAGES_HARD.store(old.1, Relaxed);
}

fn user(uid: u32) -> PipeUser {
    PipeUser { uid: Kuid::stored(uid), exempt: false }
}

fn resize(pipe: &mut PipeBuffer, bytes: usize, by: PipeUser) -> Result<(), i32> {
    pipe.set_capacity(vec![0; bytes], by).0
}

#[test]
fn past_the_soft_limit_a_users_pipes_are_small_and_do_not_grow() {
    with_limits(16384, 0, || {
        let mut pipes: Vec<_> = (0..1024).map(|_| PipeBuffer::try_new(user(71)).unwrap()).collect();
        assert!(pipes.iter().all(|pipe| pipe.capacity() == 65536));
        let mut small = PipeBuffer::try_new(user(71)).unwrap();
        assert_eq!(small.capacity(), 8192);
        assert_eq!(resize(&mut small, 16384, user(71)), Err(EPERM));
        assert_eq!(resize(&mut small, 8192, user(71)), Ok(()));
        assert_eq!(resize(&mut small, 4096, user(71)), Ok(()));
        assert_eq!(resize(&mut small, 8192, user(71)), Err(EPERM));
        // Another user has their own total, and a privileged caller has no limit.
        assert_eq!(PipeBuffer::try_new(user(72)).unwrap().capacity(), 65536);
        assert_eq!(PipeBuffer::try_new(PipeUser { uid: Kuid::stored(71), exempt: true }).unwrap().capacity(), 65536);
        assert_eq!(resize(&mut small, 1 << 20, PipeUser { uid: Kuid::stored(0), exempt: true }), Ok(()));
        drop(small);
        // What is closed or given back can be taken again.
        pipes.truncate(1023);
        assert_eq!(resize(&mut pipes[0], 131072, user(71)), Ok(()));
        assert_eq!(resize(&mut pipes[1], 131072, user(71)), Err(EPERM));
        assert_eq!(resize(&mut pipes[0], 65536, user(71)), Ok(()));
        assert_eq!(resize(&mut pipes[1], 131072, user(71)), Ok(()));
    });
}

#[test]
fn a_users_pipes_together_grow_to_the_soft_limit_only() {
    with_limits(16384, 0, || {
        let mut pipes: Vec<_> = (0..65).map(|_| PipeBuffer::try_new(user(73)).unwrap()).collect();
        let grown = pipes.iter_mut().filter_map(|pipe| resize(pipe, 1 << 20, user(73)).ok()).count();
        assert_eq!(grown, 63);
        assert_eq!(pipes.iter().map(PipeBuffer::capacity).sum::<usize>(), 63 * (1 << 20) + 2 * 65536);
    });
}

#[test]
fn past_the_hard_limit_a_user_gets_no_pipe() {
    with_limits(0, 40, || {
        let mut pipes: Vec<_> = (0..2).map(|_| PipeBuffer::try_new(user(74)).unwrap()).collect();
        assert_eq!(resize(&mut pipes[0], 131072, user(74)), Err(EPERM));
        // 8 pages are left: four small pipes.
        pipes.extend((0..4).map(|_| PipeBuffer::try_new(user(74)).unwrap()));
        assert_eq!(pipes[2].capacity(), 8192);
        assert_eq!(PipeBuffer::try_new(user(74)).err(), Some(ENFILE));
        assert!(PipeBuffer::try_new(PipeUser { uid: Kuid::stored(74), exempt: true }).is_ok());
        assert!(PipeBuffer::try_new(user(75)).is_ok());

        // A FIFO that nobody has open needs a pipe too: open(2) says ENOMEM.
        let entry = Arc::new(spin::Mutex::new(FifoEntry::new()));
        assert!(matches!(open_fifo_readwrite(&entry, user(74)), FifoOpenResult::Error(ENOMEM)));
        assert_eq!(entry.lock().readers, 0);
        // One that another user has open has its pipe.
        assert!(matches!(open_fifo_readwrite(&entry, user(75)), FifoOpenResult::Ready(_)));
        assert!(matches!(open_fifo_read(&entry, user(74), true), FifoOpenResult::Ready(_)));
        drop(pipes);
        assert_eq!(PipeBuffer::try_new(user(74)).unwrap().capacity(), 65536);
    });
}
