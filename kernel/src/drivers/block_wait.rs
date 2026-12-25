//! Allocation-free admission waits for block requests. A waiter is pinned
//! on the requester's stack and linked only while a sleep is in progress.

use core::cell::Cell;
use core::marker::PhantomPinned;
use core::pin::Pin;
use core::ptr::NonNull;
use core::sync::atomic::{fence, AtomicBool, AtomicU64, Ordering};

use crate::sync::IrqSpinLock;
use crate::task::event_queue::Hooks;
use crate::task::park::{self, Arrival};
use crate::task::park_core::ParkHooks;
use crate::task::thread::KillCustody;
use crate::task::waitqueue::KernelHooks;

struct Waiter {
    tid: u64,
    next: Cell<Link>,
    linked: Cell<bool>,
    _pinned: PhantomPinned,
}

type Link = Option<NonNull<Waiter>>;

struct Waiters {
    head: Link,
    tail: Link,
}

// SAFETY: links only point into pinned stacks protected from termination by
// kill custody. Link accesses require the list lock, and a waiter takes
// that lock to unlink before its pinned storage goes out of scope.
unsafe impl Send for Waiters {}

impl Waiters {
    fn push(&mut self, waiter: Pin<&Waiter>) {
        let link = Some(NonNull::from(waiter.get_ref()));
        waiter.linked.set(true);
        if let Some(tail) = self.tail {
            // SAFETY: the tail is still linked under this lock.
            unsafe { tail.as_ref() }.next.set(link);
        } else {
            self.head = link;
        }
        self.tail = link;
    }

    fn pop(&mut self) -> Option<u64> {
        let head = self.head?;
        // SAFETY: the head is still linked under this lock.
        let waiter = unsafe { head.as_ref() };
        self.head = waiter.next.take();
        waiter.linked.set(false);
        if self.head.is_none() {
            self.tail = None;
        }
        Some(waiter.tid)
    }

    /// Unlink the waiter, if no waker has selected it.
    fn remove(&mut self, waiter: &Waiter) {
        if !waiter.linked.get() {
            return;
        }
        let target = NonNull::from(waiter);
        let mut previous: Link = None;
        let mut current = self.head;
        while let Some(link) = current {
            // SAFETY: traversal is confined to the list under its lock.
            let next = unsafe { link.as_ref() }.next.get();
            if link == target {
                if let Some(previous) = previous {
                    // SAFETY: the predecessor is still linked under the lock.
                    unsafe { previous.as_ref() }.next.set(next);
                } else {
                    self.head = next;
                }
                if self.tail == current {
                    self.tail = previous;
                }
                waiter.next.set(None);
                waiter.linked.set(false);
                return;
            }
            previous = current;
            current = next;
        }
        unreachable!("linked admission waiter missing from its list")
    }
}

pub(crate) struct AdmissionWait {
    waiters: IrqSpinLock<Waiters>,
    // Driver predicates can acquire driver locks, and an MMIO predicate can
    // drain an interrupt. Run them outside this lock and retry if a release
    // came between the predicate check and publication.
    generation: AtomicU64,
    irq_wake_all: AtomicBool,
}

impl AdmissionWait {
    pub(crate) const fn new() -> Self {
        Self {
            waiters: IrqSpinLock::new(Waiters {
                head: None,
                tail: None,
            }),
            generation: AtomicU64::new(0),
            irq_wake_all: AtomicBool::new(false),
        }
    }

    /// Recheck admission after one release. False means that a kill ended the
    /// wait and the caller must unwind. This uses the ordinary untimed
    /// scheduler sleep and the thread's park word, with no heap waiter or
    /// timer entry.
    ///
    /// `request` is the section the caller opened for its request, if it
    /// did. A kill ends the wait only when no section but the syscall's own
    /// encloses the request (`KillCustody::kill_ends_wait`): a write that a
    /// commit has begun keeps its place in the queue, and sleeps there.
    pub(crate) fn wait(&self, request: Option<&KillCustody>, ready: impl FnOnce() -> bool) -> bool {
        let generation = self.generation.load(Ordering::Acquire);
        let Some(custody) = KillCustody::try_enter() else {
            return false;
        };
        let request = request.unwrap_or(&custody);
        if request.kill_ends_wait() {
            return false;
        }
        if ready() {
            return true;
        }

        let hooks = KernelHooks;
        let (Some(tid), Some(word)) = (hooks.current_tid(), hooks.word()) else {
            return false;
        };
        let waiter = core::pin::pin!(Waiter {
            tid,
            next: Cell::new(None),
            linked: Cell::new(false),
            _pinned: PhantomPinned,
        });
        let publish = || {
            let seq = word.begin();
            (seq, hooks.publish_blocked(tid, None, self as *const Self as usize))
        };
        let irqs = hooks.mask_irqs();
        let mut published = {
            let mut waiters = self.waiters.lock();
            (self.generation.load(Ordering::Acquire) == generation).then(|| {
                waiters.push(waiter.as_ref());
                publish()
            })
        };
        self.pay_irq_wakes();

        let mut resume = true;
        while let Some((seq, blocked)) = published {
            // Check after publishing, so a deferred kill after this check
            // finds a blocked thread and wakes it.
            if !blocked || request.kill_ends_wait() {
                word.arrive(seq, Arrival::Killed);
            }
            if word.commit(seq).is_ok() {
                let released = park::release_baseline();
                hooks.sleep();
                hooks.set_irqs(false);
                park::retake_baseline(released);
            }
            let selected = {
                let mut waiters = self.waiters.lock();
                let selected = !waiter.linked.get();
                // Look for the kill after the selection: one that came before
                // a release chose this waiter ends its wait.
                resume = blocked && !request.kill_ends_wait();
                // A waiter that is awake and still linked was not chosen: a
                // kill that may not end its wait woke it. It publishes itself
                // again under the lock, at the place it has, so the next
                // release finds it there.
                published = (!selected && resume).then(&publish);
                if published.is_none() {
                    waiters.remove(&waiter);
                }
                selected
            };
            self.pay_irq_wakes();
            if published.is_none() {
                hooks.end_wait(tid);
                word.finish(seq);
                if selected && !resume {
                    // The release chose this waiter before cancellation.
                    // Give its turn to the next waiter.
                    self.wake_one();
                }
            }
        }
        hooks.restore_irqs(irqs);
        drop(custody);
        resume
    }

    pub(crate) fn wake_one(&self) {
        self.wake(1);
    }

    pub(crate) fn wake_all(&self) {
        self.wake(usize::MAX);
    }

    /// Whether a waiter is linked on this queue now (boot-test oracles).
    #[cfg(all(feature = "boot_tests", target_arch = "aarch64"))]
    pub(crate) fn has_waiters(&self) -> bool {
        self.waiters.lock().head.is_some()
    }

    fn wake(&self, limit: usize) {
        {
            let mut waiters = self.waiters.lock();
            self.generation.fetch_add(1, Ordering::Release);
            for _ in 0..limit {
                let Some(tid) = waiters.pop() else { break };
                KernelHooks.wake_task(tid);
            }
        }
        self.pay_irq_wakes();
    }

    /// A device stop in interrupt context wakes both chain and range waits.
    /// As with EventQueue, the interrupt uses a try-lock.
    pub(crate) fn wake_all_from_irq(&self) {
        self.generation.fetch_add(1, Ordering::Release);
        self.irq_wake_all.store(true, Ordering::SeqCst);
        self.pay_irq_wakes();
    }

    fn pay_irq_wakes(&self) {
        loop {
            // Either this try-lock succeeds or the task that held it sees
            // the owed wake after unlocking (the EventQueue handshake).
            fence(Ordering::SeqCst);
            if !self.irq_wake_all.load(Ordering::SeqCst) {
                break;
            }
            let Some(mut waiters) = self.waiters.try_lock() else {
                break;
            };
            if self.irq_wake_all.swap(false, Ordering::SeqCst) {
                while let Some(tid) = waiters.pop() {
                    KernelHooks.wake_from_interrupt(tid);
                }
            }
        }
    }
}
