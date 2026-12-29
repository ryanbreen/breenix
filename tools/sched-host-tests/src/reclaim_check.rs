//! x86-64's reclamation of an ended thread against the switch by which its
//! CPU leaves the thread's stack (`rq::reclaim`, compiled as it is).
//!
//! The dying thread runs on CPU 1 and CPU 0 reclaims. The grace is over
//! already: interrupts in the thread's last stretch counted. The switch is
//! made whole at one of the places where the pass holds no lock of CPU 1.

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicU64, Ordering};

const DYING: u64 = 7;
const NEXT: u64 = 8;
const IDLE: u64 = 1;
const STACK: u64 = 0x2_0000;
const NEXT_STACK: u64 = 0x4_0000;

static LEAVING_STACK: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static TERMINATED_UNRECLAIMED: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// CPU 1's current thread and the top of the stack its TSS names.
    static CURRENT: Cell<u64> = const { Cell::new(DYING) };
    static RSP0: Cell<u64> = const { Cell::new(STACK) };
    /// Where the pass is to meet the switch.
    static SWITCH_AT: Cell<Option<Place>> = const { Cell::new(None) };
    static THREAD: RefCell<Option<*mut Thread>> = const { RefCell::new(None) };
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Place {
    /// Before the pass asks for the thread's grace.
    Grace,
    /// Before it reads who owns the thread.
    Owner,
    /// After that, before it has the owner's lock.
    Lock,
}

/// CPU 1 commits its switch away (`schedule`, then `switch_in`), if this is
/// the place for it. It stays on the outgoing stack until its `iretq`.
fn reach(place: Place) {
    if SWITCH_AT.get() == Some(place) {
        SWITCH_AT.set(None);
        CURRENT.set(NEXT);
        LEAVING_STACK[1].store(DYING, Ordering::Release);
        RSP0.set(NEXT_STACK);
    }
}

fn is_kernel_stack_slot_live(top: u64) -> bool {
    RSP0.get() == top
}

fn retirement_grace_target() -> u64 {
    0
}

fn retirement_grace_elapsed(_: &u64) -> bool {
    reach(Place::Grace);
    true
}

fn current_cpu_id_raw() -> usize {
    0
}

#[derive(PartialEq)]
enum ThreadState {
    Terminated,
}

#[derive(Clone, Copy)]
struct Top;

impl Top {
    fn as_u64(self) -> u64 {
        STACK
    }
}

struct Thread {
    state: ThreadState,
    kernel_stack_top: Option<Top>,
}

struct Scheduler {
    threads: Vec<Box<Thread>>,
    unpinned_free: Vec<Box<Thread>>,
    retirement_grace: crate::retired::Retired<u64>,
}

impl Scheduler {
    fn collect_unlinked_threads(&mut self, freed: &mut Vec<Box<Thread>>) {
        freed.append(&mut self.unpinned_free);
    }
}

mod rq {
    use super::{reach, Place, Scheduler, Thread, ThreadState, CURRENT, DYING, IDLE, LEAVING_STACK, THREAD};
    use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};

    const DEAD: u8 = 2;

    struct Slot {
        key: AtomicU64,
        flags: AtomicU8,
    }

    static INDEX: [Slot; 1] = [Slot { key: AtomicU64::new(DYING + 1), flags: AtomicU8::new(DEAD) }];

    fn slots_in_use() -> impl Iterator<Item = &'static Slot> {
        INDEX.iter()
    }

    fn live_key(_: u64) -> bool {
        true
    }

    fn splice_spawned(_: &mut Scheduler) {}

    fn owner(_: u64) -> Option<usize> {
        reach(Place::Owner);
        Some(1)
    }

    fn remove(_: u64) {}

    struct State {
        current_thread: Option<u64>,
        idle_thread: u64,
    }

    struct Held(State);

    impl Held {
        fn state(&mut self) -> &mut State {
            &mut self.0
        }

        fn thread(&mut self, _: u64) -> Option<&mut Thread> {
            // SAFETY: the box outlives the pass, and nothing else borrows it.
            THREAD.with_borrow(|thread| thread.map(|thread| unsafe { &mut *thread }))
        }

        fn remove_from_ready_queue(&mut self, _: u64) {}
    }

    fn local() -> Option<Held> {
        panic!("the thread is another CPU's");
    }

    fn try_remote(_: usize) -> Option<Held> {
        reach(Place::Lock);
        Some(Held(State { current_thread: Some(CURRENT.get()), idle_thread: IDLE }))
    }

    include!(concat!(env!("OUT_DIR"), "/reclamation.rs"));
}

#[test]
fn a_stack_is_freed_only_when_its_cpu_has_left_it() {
    for place in [None, Some(Place::Grace), Some(Place::Owner), Some(Place::Lock)] {
        CURRENT.set(DYING);
        RSP0.set(STACK);
        LEAVING_STACK[1].store(0, Ordering::Release);
        SWITCH_AT.set(place);
        let mut dying = Box::new(Thread { state: ThreadState::Terminated, kernel_stack_top: Some(Top) });
        THREAD.set(Some(&mut *dying));
        let mut scheduler =
            Scheduler { threads: vec![dying], unpinned_free: Vec::new(), retirement_grace: crate::retired::Retired::new() };
        assert!(rq::reclaim(&mut scheduler).is_empty(), "{place:?}: freed under the CPU that is on it");

        // The switch, if it is still to come, and the CPU's next interrupt.
        SWITCH_AT.set(Some(Place::Grace));
        assert!(rq::reclaim(&mut scheduler).is_empty(), "{place:?}: freed before the CPU has left it");
        LEAVING_STACK[1].store(0, Ordering::Release);
        assert_eq!(rq::reclaim(&mut scheduler).len(), 1, "{place:?}");
    }
}
