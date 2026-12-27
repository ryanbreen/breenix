//! ARM64's IRQ-side lookup of scheduler threads. Only the live scheduler
//! writes the buckets; IRQ readers pin records across lookup and publication.

use core::ptr;
use core::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

use alloc::sync::Arc;

use super::Thread;
use crate::signal::ThreadSignals;
use crate::task::{thread::ThreadWake, wake_inbox::WakeNode};

const BUCKETS: usize = 1024;
static HEADS: [AtomicPtr<ThreadWake>; BUCKETS] =
    [const { AtomicPtr::new(ptr::null_mut()) }; BUCKETS];

/// Every wake on every CPU writes this, so it is on a cache line of its own.
/// Beside a run-queue lock it slows each wake.
#[repr(align(128))]
struct Readers(AtomicUsize);
static READERS: Readers = Readers(AtomicUsize::new(0));

pub(super) struct Pin(());

impl Pin {
    pub(super) fn new() -> Self {
        READERS.0.fetch_add(1, Ordering::SeqCst);
        Self(())
    }

    pub(super) fn lookup(&self, tid: u64) -> Option<(&WakeNode, usize)> {
        let wake = self.record(find(tid))?;
        Some((&wake.node, wake.cpu.load(Ordering::Acquire)))
    }

    /// `tid`'s thread. The pin keeps it allocated: a thread is freed only
    /// once no pin is held (`unpinned`). Read only its atomics.
    pub(super) fn thread(&self, tid: u64) -> Option<&Thread> {
        self.thread_of(self.record(find(tid))?)
    }

    fn record(&self, wake: *mut ThreadWake) -> Option<&ThreadWake> {
        // SAFETY: the file's callers pass null or a link of the index, and this
        // pin defers reclamation of any record they can reach.
        unsafe { wake.as_ref() }
    }

    fn thread_of(&self, wake: &ThreadWake) -> Option<&Thread> {
        // SAFETY: this pin defers reclamation of the thread the record names.
        unsafe { wake.thread.load(Ordering::Acquire).as_ref() }
    }

    pub(super) fn owner(&self, tid: u64) -> Option<usize> {
        self.lookup(tid).map(|(_, cpu)| cpu)
    }

    /// The signal state of the record's thread, if it receives the timers at
    /// `group` and has not terminated. Membership is atomic; the pin keeps the
    /// record and thread alive even if an exit unlinks either meanwhile.
    fn signals_in(&self, group: usize, wake: &ThreadWake) -> Option<&ThreadSignals> {
        if wake.timer_group.load(Ordering::Acquire) != group || wake.terminated.load(Ordering::Acquire) {
            return None;
        }
        self.thread_of(wake).map(|thread| &*thread.signals)
    }

    pub(super) fn member(&self, group: usize, tid: u64) -> Option<&ThreadSignals> {
        self.signals_in(group, self.record(find(tid))?)
    }

    /// Each thread that receives the timers at `group`, with its signal state.
    /// Returns how many entries of the index it read.
    pub(super) fn each_of_group<'a>(&'a self, group: usize, mut f: impl FnMut(u64, &'a ThreadSignals)) -> usize {
        let mut read = BUCKETS;
        for head in &HEADS {
            let mut next = head.load(Ordering::SeqCst);
            while let Some(wake) = self.record(next) {
                next = wake.index_next.load(Ordering::SeqCst);
                read += 1;
                if let Some(signals) = self.signals_in(group, wake) {
                    f(wake.node.tid(), signals);
                }
            }
        }
        read
    }
}

impl Drop for Pin {
    fn drop(&mut self) {
        READERS.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A scheduler writer has unlinked a thread. SeqCst pairs the links with
/// reader registration: a later reader cannot reach any unlinked record.
pub(super) fn unpinned() -> bool {
    READERS.0.load(Ordering::SeqCst) == 0
}

fn head(tid: u64) -> &'static AtomicPtr<ThreadWake> {
    &HEADS[tid as usize % BUCKETS]
}

/// Caller holds the scheduler lock, or a reader pin for lookup.
fn find(tid: u64) -> *mut ThreadWake {
    let mut wake = head(tid).load(Ordering::SeqCst);
    while !wake.is_null() {
        // SAFETY: the caller keeps records alive. The ID is immutable, the link atomic.
        unsafe {
            if (*wake).node.tid() == tid {
                break;
            }
            wake = (*wake).index_next.load(Ordering::SeqCst);
        }
    }
    wake
}

/// Only the live scheduler, under its lock, may insert a stable boxed thread.
/// Its wake record was allocated with its admission (`scheduler::Admission`)
/// or at boot (`scheduler::give_boot_wake`), so linking it does not allocate.
pub(super) fn insert(thread: &mut Thread) {
    let tid = thread.id();
    let group = timer_group(thread);
    let terminated = thread.state == super::ThreadState::Terminated;
    let stable = ptr::from_mut(thread);
    let wake = thread
        .wake
        .as_ref()
        .expect("an admitted thread carries its wake record");
    wake.thread.store(stable, Ordering::Relaxed);
    wake.timer_group.store(group, Ordering::Relaxed);
    wake.terminated.store(terminated, Ordering::Relaxed);
    let head = head(tid);
    wake.index_next
        .store(head.load(Ordering::Relaxed), Ordering::Relaxed);
    head.store(Arc::as_ptr(wake).cast_mut(), Ordering::SeqCst);
    thread.join_timers();
}

/// Caller is retiring the thread under the live scheduler lock. Keep its
/// successor link intact for readers already walking this chain.
pub(super) fn remove(thread: &Thread) {
    let wake = thread.wake.as_ref().expect("admitted thread");
    super::rq::release_held_place(wake.node.close());
    let mut link = head(thread.id());
    loop {
        let entry = link.load(Ordering::Relaxed);
        assert!(!entry.is_null(), "scheduler thread missing from wake index");
        // SAFETY: only this scheduler writer can unlink entries.
        let next = unsafe { &(*entry).index_next };
        if ptr::eq(entry, Arc::as_ptr(wake)) {
            link.store(next.load(Ordering::Relaxed), Ordering::SeqCst);
            return;
        }
        link = next;
    }
}

/// # Safety
/// Caller holds the live scheduler lock and controls the lifetime and
/// aliasing of the result, just like its boxed thread list.
pub(super) unsafe fn thread_mut<'a>(tid: u64) -> Option<&'a mut Thread> {
    let wake = unsafe { find(tid).as_ref() }?;
    unsafe { wake.thread.load(Ordering::Relaxed).as_mut() }
}

/// # Safety
/// Caller holds the live scheduler lock for the lifetime of the result.
pub(super) unsafe fn thread_ref<'a>(tid: u64) -> Option<&'a Thread> {
    let wake = unsafe { find(tid).as_ref() }?;
    unsafe { wake.thread.load(Ordering::Relaxed).as_ref() }
}

/// The caller holds the new and old owners' run-queue locks (or every lock).
pub(super) fn set_owner(tid: u64, cpu: usize) {
    // Unlinking an ARM64 thread takes every run-queue lock.
    if let Some(wake) = unsafe { find(tid).as_ref() } {
        wake.cpu.store(cpu, Ordering::Release);
    }
}

/// The caller holds the CPU's run-queue lock and controls the result's aliasing.
pub(super) unsafe fn owned_thread<'a>(tid: u64, cpu: usize) -> Option<&'a mut Thread> {
    // Unlinking takes every run-queue lock and moving a thread takes its
    // owner's lock. The owner must still match after acquiring the lock.
    let wake = unsafe { find(tid).as_ref() }?;
    if wake.cpu.load(Ordering::Acquire) != cpu {
        return None;
    }
    unsafe { wake.thread.load(Ordering::Relaxed).as_mut() }
}

/// The caller holds the CPU's run-queue lock for the duration of the borrow.
pub(super) unsafe fn owned_thread_ref<'a>(tid: u64, cpu: usize) -> Option<&'a Thread> {
    let wake = unsafe { find(tid).as_ref() }?;
    if wake.cpu.load(Ordering::Acquire) != cpu {
        return None;
    }
    unsafe { wake.thread.load(Ordering::Relaxed).as_ref() }
}


pub(super) fn timer_group(thread: &Thread) -> usize {
    thread.signal_timers.as_ref().map_or(0, |group| Arc::as_ptr(group) as usize)
}

pub(super) fn publish_group(thread: &Thread) {
    if let Some(wake) = &thread.wake {
        wake.timer_group.store(timer_group(thread), Ordering::Release);
        thread.join_timers();
    }
}
