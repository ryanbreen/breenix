//! Plan section 24.7(3): the owner-local magazine protocol of section 24.3,
//! through the kernel's own `magazine.rs`, with simulated CPUs, a simulated
//! page layer and a fake clock. No threads and no timing: each CPU's steps run
//! in the order a test names, and a CPU's drain interrupt runs only where a
//! test delivers it (`serve_mailbox`).
//!
//! - Bound: a free that spills a full magazine with an empty spare present
//!   leaves one populated magazine with the owner and the spilled rounds in the
//!   depot. An owner that does not take its drain interrupt keeps at most that
//!   one magazine; the requester's wait ends at its deadline, its one retry
//!   fails when those rounds are the only supply, and the delayed interrupt
//!   then moves them exactly once. A request published after the owner read
//!   its requests stays pending.
//! - Mutual drain: two masked requesters, each asking for the class the other
//!   holds, serve each other's requests from their wait loops and both
//!   complete; neither edits the other's magazines.
//! - Freeze: a diagnostic freeze completes only once each owner has
//!   acknowledged it, and an acknowledgement that arrives after the
//!   controller cancelled leaves the owner unfrozen and does not satisfy a
//!   later freeze.
//!
//! Check-first: on origin/main eae00a31a a requester drains other CPUs'
//! magazines itself under their locks, and a free keeps a full magazine as
//! the previous one, so each test here fails there.
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ptr::NonNull;
use std::sync::atomic::AtomicPtr;

#[allow(dead_code)]
#[path = "../../../kernel/src/memory/magazine.rs"]
mod magazine;
#[allow(dead_code)]
#[path = "../../../kernel/src/memory/slab_cache.rs"]
mod slab_cache;

use magazine::owner::{FreezeKind, RemoteEnv, WaitEnd, DRAIN_WAIT_NS};
use magazine::{CpuCaches, Kmem, ROUNDS};
use slab_cache::{class_of, Backing, Short, Slab, CLASSES};

const PAGE: usize = 4096;

struct SimPages {
    limit: Cell<usize>,
    in_use: RefCell<HashSet<usize>>,
    slabs: RefCell<HashMap<usize, usize>>,
}

fn page_layout() -> std::alloc::Layout {
    std::alloc::Layout::from_size_align(PAGE, PAGE).unwrap()
}

impl Backing for SimPages {
    fn take_page(&self, _wait: bool) -> Result<NonNull<u8>, Short> {
        if self.in_use.borrow().len() >= self.limit.get() {
            return Err(Short::NoPage);
        }
        let page = NonNull::new(unsafe { std::alloc::alloc(page_layout()) }).ok_or(Short::NoPage)?;
        self.in_use.borrow_mut().insert(page.as_ptr() as usize);
        Ok(page)
    }

    fn give_page(&self, page: NonNull<u8>) {
        assert!(self.in_use.borrow_mut().remove(&(page.as_ptr() as usize)));
        unsafe { std::alloc::dealloc(page.as_ptr(), page_layout()) };
    }

    fn set_slab(&self, page: NonNull<u8>, slab: *mut Slab) {
        let address = page.as_ptr() as usize;
        if slab.is_null() {
            self.slabs.borrow_mut().remove(&address);
        } else {
            self.slabs.borrow_mut().insert(address, slab as usize);
        }
    }

    fn slab(&self, page: NonNull<u8>) -> *mut Slab {
        self.slabs.borrow().get(&(page.as_ptr() as usize)).map_or(std::ptr::null_mut(), |&slab| slab as *mut Slab)
    }

    fn now_ms(&self) -> u64 {
        0
    }
}

/// `cpus` registered CPUs over an ample page layer.
fn world(cpus: usize) -> &'static Kmem<SimPages> {
    let kmem: &'static Kmem<SimPages> = Box::leak(Box::new(Kmem::new(SimPages {
        limit: Cell::new(usize::MAX),
        in_use: RefCell::new(HashSet::new()),
        slabs: RefCell::new(HashMap::new()),
    })));
    let slots: Vec<AtomicPtr<CpuCaches>> = (0..cpus).map(|_| AtomicPtr::new(std::ptr::null_mut())).collect();
    assert!(kmem.install_slots(Box::leak(slots.into_boxed_slice())));
    for cpu in 0..cpus {
        assert!(kmem.register(cpu, Box::leak(Box::new(CpuCaches::new()))));
    }
    kmem
}

/// One requester's CPU: a fake clock, the kicks it sent, and its mask.
struct Env {
    now: u64,
    kicks: Vec<usize>,
    masked: bool,
    cpu: Option<usize>,
}

impl Env {
    fn on(cpu: usize, masked: bool) -> Self {
        Self { now: 1_000, kicks: Vec::new(), masked, cpu: Some(cpu) }
    }
}

impl RemoteEnv for Env {
    fn kick(&mut self, cpu: usize) {
        self.kicks.push(cpu);
    }

    fn now_ns(&mut self) -> u64 {
        self.now
    }

    fn masked(&self) -> bool {
        self.masked
    }

    fn quiet<R>(&mut self, f: impl FnOnce(Option<usize>) -> R) -> R {
        f(self.cpu)
    }

    fn relax(&mut self) {}
}

fn class(size: usize) -> usize {
    class_of(size, 8).unwrap()
}

/// `n` objects of `class` from the shared path, which touches no magazine.
fn objects(kmem: &Kmem<SimPages>, class: usize, n: usize) -> Vec<NonNull<u8>> {
    (0..n).map(|_| kmem.owner_alloc(class, None, true).expect("an object")).collect()
}

/// Give owner `cpu` one populated magazine of `class` holding `n` rounds.
fn populate(kmem: &Kmem<SimPages>, cpu: usize, class: usize, n: usize) {
    for object in objects(kmem, class, n) {
        kmem.owner_free(object, class, Some(cpu));
    }
    assert_eq!(kmem.cpu_rounds(cpu, class), (n, 0), "setup: CPU {cpu} holds one magazine of {n} rounds");
}

/// Take the free objects left in `class`'s slabs and allow no new page, so
/// the only supply left is in magazines and the depot.
fn exhaust(kmem: &Kmem<SimPages>, class: usize) -> Vec<NonNull<u8>> {
    let backing = kmem.backing();
    backing.limit.set(backing.in_use.borrow().len());
    let mut taken = Vec::new();
    while let Ok(object) = kmem.owner_alloc(class, None, true) {
        taken.push(object);
    }
    taken
}

/// Poll `wait` with the clock advancing `step` ns per poll, running `deliver`
/// after each poll that did not end it.
fn run_wait(
    kmem: &Kmem<SimPages>,
    wait: &magazine::owner::RemoteWait,
    env: &mut Env,
    step: u64,
    mut deliver: impl FnMut(&mut Env),
) -> WaitEnd {
    for _ in 0..10_000 {
        if let Some(end) = kmem.step_remote_drain(wait, env) {
            return end;
        }
        env.now += step;
        deliver(env);
    }
    panic!("a wait neither completed nor reached its deadline");
}

/// Plan 24.3(3) and 24.7(3): a free that spills a full magazine, with an
/// empty spare present, publishes the full one to the depot and refills the
/// loaded slot from the spare, so the owner keeps one populated magazine.
/// On origin/main the full magazine stays as the previous one.
#[test]
fn a_spill_with_an_empty_spare_leaves_one_populated_magazine_with_the_owner() {
    let kmem = world(2);
    let c = class(64);
    let size = ROUNDS[0];
    populate(kmem, 1, c, size);
    let mut held: Vec<NonNull<u8>> = objects(kmem, c, 1);
    kmem.owner_free(held.pop().unwrap(), c, Some(1));
    // Two allocations: the loaded magazine runs out and the next exchange
    // installs a filled one, leaving the emptied one as the spare.
    for _ in 0..size + 1 {
        held.push(kmem.owner_alloc(c, Some(1), true).expect("an object"));
    }
    // Free until the loaded magazine is full, then once more: the spill.
    let (loaded, _) = kmem.cpu_rounds(1, c);
    for _ in 0..(size - loaded) + 1 {
        kmem.owner_free(held.pop().unwrap(), c, Some(1));
    }
    assert_eq!(
        kmem.cpu_rounds(1, c),
        (1, 0),
        "after the spill the owner holds the one round it pushed into its spare, and no other round"
    );
    assert_eq!(kmem.depot_rounds(c), size, "the spilled magazine's rounds are in the depot");
}

/// Plan 24.3(4) and 24.7(3), the bound: an owner that does not take its
/// drain interrupt keeps at most one magazine; the requester's wait ends at
/// its deadline with the acknowledging owner's rounds moved; its one retry
/// fails when the withheld rounds are the only supply; the delayed interrupt
/// then moves them once; and a request published after the owner read its
/// requests stays pending.
#[test]
fn a_withheld_owner_strands_one_magazine_and_the_single_retry_fails() {
    let kmem = world(3);
    let c = class(64);
    let n = ROUNDS[0];
    let (requester, withheld, acknowledging) = (0, 1, 2);
    populate(kmem, withheld, c, n);
    populate(kmem, acknowledging, c, n);
    let _live = exhaust(kmem, c);
    assert!(kmem.owner_alloc(c, Some(requester), true).is_err(), "setup: the requester's first try misses");

    let mut env = Env::on(requester, false);
    let wait = kmem.begin_remote_drain(Some(requester), 1 << c, &mut env);
    assert_eq!(
        kmem.cpu_rounds(withheld, c),
        (n, 0),
        "the requester moved the withheld owner's magazine itself: a remote CPU edited a live magazine"
    );
    let end = run_wait(kmem, &wait, &mut env, DRAIN_WAIT_NS / 50, |env| {
        if let Some(index) = env.kicks.iter().position(|&cpu| cpu == acknowledging) {
            env.kicks.remove(index);
            while kmem.serve_mailbox(acknowledging) {}
        }
    });
    assert_eq!(end, WaitEnd::TimedOut, "the wait ends at its deadline while one owner has not acknowledged");
    assert!(env.now >= 1_000 + DRAIN_WAIT_NS, "the wait ended before its deadline");
    assert_eq!(kmem.cpu_rounds(acknowledging, c), (0, 0), "the acknowledging owner's magazine left it");
    assert_eq!(kmem.depot_rounds(c), n, "its rounds reached the depot");

    // A competitor takes what the acknowledging owner gave back.
    let competitor: Vec<_> = (0..n).map(|_| kmem.owner_alloc(c, Some(acknowledging), true).expect("a round")).collect();
    assert_eq!(competitor.len(), n);
    assert_eq!(
        kmem.owner_alloc(c, Some(requester), true).err(),
        Some(Short::NoPage),
        "the one retry fails: the withheld rounds are the only supply"
    );
    let (stranded, previous) = kmem.cpu_rounds(withheld, c);
    assert_eq!(previous, 0, "the withheld owner holds no second populated magazine");
    assert!(stranded * CLASSES[c] <= 127 * CLASSES[c], "stranded bytes exceed one maximum-capacity magazine");
    assert_eq!(stranded, n);

    // The delayed interrupt moves the withheld rounds once.
    while kmem.serve_mailbox(withheld) {}
    assert_eq!(kmem.cpu_rounds(withheld, c), (0, 0));
    assert_eq!(kmem.depot_rounds(c), n, "the delayed drain moved the withheld magazine to the depot");
    assert!(!kmem.serve_mailbox(withheld));
    assert_eq!(kmem.depot_rounds(c), n, "a second delivery moved the rounds again");

    // A newer request, published after the owner read the pending one, is
    // left pending by that owner's acknowledgement.
    let again = kmem.owner_alloc(c, Some(withheld), true).expect("a round from the depot");
    kmem.owner_free(again, c, Some(withheld));
    let mut first_env = Env::on(requester, false);
    let first = kmem.begin_remote_drain(Some(requester), 1 << c, &mut first_env);
    let mut newer_env = Env::on(acknowledging, false);
    let mut newer = None;
    kmem.serve_mailbox_observed(withheld, || {
        newer = Some(kmem.begin_remote_drain(Some(acknowledging), 1 << c, &mut newer_env));
    });
    let newer = newer.expect("the newer request was published inside the service");
    // The acknowledging owner still has its emptied magazine attached, so
    // the first request asked it too.
    while kmem.serve_mailbox(acknowledging) {}
    assert_eq!(kmem.step_remote_drain(&first, &mut first_env), Some(WaitEnd::Complete));
    assert_eq!(
        kmem.step_remote_drain(&newer, &mut newer_env),
        None,
        "the acknowledgement of the earlier request completed a request published after the owner read its requests"
    );
    while kmem.serve_mailbox(withheld) {}
    assert_eq!(kmem.step_remote_drain(&newer, &mut newer_env), Some(WaitEnd::Complete));
}

/// Plan 24.3(4) and 24.7(3), mutual drain: A and B, both masked, each ask
/// for the class the other holds before either polls. Each serves the other's
/// request from its own wait loop, sees the other's acknowledgement before
/// the deadline, and its one retry succeeds. Late interrupts move no round.
/// With the inline service off (unmasked waiters whose interrupts are withheld),
/// both reach the deadline.
#[test]
fn two_masked_owners_draining_each_other_both_complete() {
    for masked in [true, false] {
        let kmem = world(2);
        let (a, b) = (0, 1);
        let (ca, cb) = (class(64), class(128));
        let n = ROUNDS[0];
        populate(kmem, a, ca, n);
        populate(kmem, b, cb, n);
        let mut env_a = Env::on(a, masked);
        let mut env_b = Env::on(b, masked);
        let wait_a = kmem.begin_remote_drain(Some(a), 1 << cb, &mut env_a);
        let wait_b = kmem.begin_remote_drain(Some(b), 1 << ca, &mut env_b);
        assert_eq!(kmem.cpu_rounds(b, cb), (n, 0), "A edited B's live magazine");
        assert_eq!(kmem.cpu_rounds(a, ca), (n, 0), "B edited A's live magazine");
        assert_eq!(env_a.kicks, vec![b]);
        assert_eq!(env_b.kicks, vec![a]);

        let mut end_a = None;
        let mut end_b = None;
        for _ in 0..1_000 {
            if end_a.is_none() {
                end_a = kmem.step_remote_drain(&wait_a, &mut env_a);
            }
            if end_b.is_none() {
                end_b = kmem.step_remote_drain(&wait_b, &mut env_b);
            }
            if end_a.is_some() && end_b.is_some() {
                break;
            }
            env_a.now += DRAIN_WAIT_NS / 20;
            env_b.now += DRAIN_WAIT_NS / 20;
        }
        if !masked {
            assert_eq!(
                (end_a, end_b),
                (Some(WaitEnd::TimedOut), Some(WaitEnd::TimedOut)),
                "unmasked waiters whose interrupts never came still completed"
            );
            continue;
        }
        assert_eq!((end_a, end_b), (Some(WaitEnd::Complete), Some(WaitEnd::Complete)));
        assert!(env_a.now < 1_000 + DRAIN_WAIT_NS && env_b.now < 1_000 + DRAIN_WAIT_NS, "a mutual drain waited out its deadline");
        assert_eq!((kmem.depot_rounds(ca), kmem.depot_rounds(cb)), (n, n), "each side moved its magazine once");
        assert!(!kmem.serve_mailbox(a) && !kmem.serve_mailbox(b));
        assert_eq!((kmem.depot_rounds(ca), kmem.depot_rounds(cb)), (n, n), "the late interrupts moved rounds again");
        assert!(kmem.owner_alloc(cb, Some(a), false).is_ok(), "A's retry");
        assert!(kmem.owner_alloc(ca, Some(b), false).is_ok(), "B's retry");
    }
}

/// Plan 24.3(5): a diagnostic freeze completes only after each registered
/// owner acknowledges it; a frozen owner leaves its magazines alone and
/// takes the shared path; an acknowledgement that arrives after the
/// controller cancelled leaves the owner unfrozen and does not satisfy the
/// next freeze.
#[test]
fn a_freeze_completes_only_on_acknowledgement_and_a_late_one_after_cancel_is_dropped() {
    let kmem = world(2);
    let c = class(64);
    let n = ROUNDS[0];
    populate(kmem, 1, c, n);
    let mut env = Env::on(0, false);

    let turn = kmem.freeze_begin(FreezeKind::Stamp, &mut env).expect("the freeze turn");
    assert_eq!(kmem.freeze_step(&turn, &mut env), None, "the freeze completed before either owner acknowledged");
    while kmem.serve_mailbox(0) {}
    while kmem.serve_mailbox(1) {}
    assert_eq!(kmem.freeze_step(&turn, &mut env), Some(WaitEnd::Complete));
    let live = kmem.frozen_class_live(&turn, c).expect("a frozen reading");
    assert_eq!(live.live, 0, "the magazine's rounds are not live objects");
    let shared = kmem.owner_alloc(c, Some(1), true).expect("a frozen owner's allocation");
    assert_eq!(kmem.cpu_rounds(1, c), (n, 0), "a frozen owner took a round from its magazine");
    assert!(kmem.freeze_begin(FreezeKind::Stamp, &mut Env::on(1, false)).is_none(), "a second controller took the turn");
    kmem.freeze_end(turn);
    kmem.owner_free(shared, c, None);
    let _thawed = kmem.owner_alloc(c, Some(1), true).expect("a thawed owner's allocation");
    assert_eq!(kmem.cpu_rounds(1, c), (n - 1, 0), "the owner did not thaw after the freeze ended");

    // Cancel: owner 1 does not acknowledge before the deadline.
    let turn = kmem.freeze_begin(FreezeKind::Stamp, &mut env).expect("the freeze turn");
    while kmem.serve_mailbox(0) {}
    env.now += DRAIN_WAIT_NS + 1;
    assert_eq!(kmem.freeze_step(&turn, &mut env), Some(WaitEnd::TimedOut));
    kmem.freeze_end(turn);
    while kmem.serve_mailbox(1) {}
    let _late = kmem.owner_alloc(c, Some(1), true).expect("an allocation after the late acknowledgement");
    assert_eq!(kmem.cpu_rounds(1, c), (n - 2, 0), "the late acknowledgement left the owner frozen");
    let turn = kmem.freeze_begin(FreezeKind::Stamp, &mut env).expect("the next freeze turn");
    while kmem.serve_mailbox(0) {}
    assert_eq!(kmem.freeze_step(&turn, &mut env), None, "a stale acknowledgement satisfied a later freeze");
    while kmem.serve_mailbox(1) {}
    assert_eq!(kmem.freeze_step(&turn, &mut env), Some(WaitEnd::Complete));
    kmem.freeze_end(turn);

    // A release freeze moves each owner's magazines to the depots before it
    // acknowledges, one magazine per service step.
    let turn = kmem.freeze_begin(FreezeKind::Release, &mut env).expect("a release turn");
    assert_eq!(kmem.freeze_step(&turn, &mut env), None);
    let mut steps = 0;
    while kmem.serve_mailbox(1) {
        steps += 1;
    }
    while kmem.serve_mailbox(0) {}
    assert!(steps >= 1, "the owner moved its magazine and acknowledged in one step");
    assert_eq!(kmem.freeze_step(&turn, &mut env), Some(WaitEnd::Complete));
    assert_eq!(kmem.cpu_rounds(1, c), (0, 0), "a released owner still holds rounds");
    assert_eq!(kmem.depot_rounds(c), n - 2);
    kmem.freeze_end(turn);
}

/// Review of #3537 (Major): a masked wait poll makes one service step of its
/// own mailbox and then reads the clock, so requests that keep arriving
/// while it serves cannot hold a requester or a freeze controller past its
/// deadline. Here three classes are pending on the polling CPU and the clock
/// is already at the deadline: the poll moves one class's magazine to the
/// depot and ends the wait.
#[test]
fn a_masked_poll_serves_one_step_and_then_reads_the_clock() {
    let (me, other) = (0, 1);
    let classes = [class(64), class(128), class(256)];
    let mask = classes.iter().fold(0u32, |mask, &c| mask | 1 << c);
    let moved = |kmem: &Kmem<SimPages>| classes.iter().filter(|&&c| kmem.depot_rounds(c) > 0).count();

    // A requester's poll.
    let kmem = world(2);
    for &c in &classes {
        populate(kmem, me, c, ROUNDS[0]);
    }
    let silent = class(512);
    populate(kmem, other, silent, ROUNDS[0]);
    let _pending = kmem.begin_remote_drain(Some(other), mask, &mut Env::on(other, false));
    let mut env = Env::on(me, true);
    let wait = kmem.begin_remote_drain(Some(me), 1 << silent, &mut env);
    env.now += DRAIN_WAIT_NS;
    assert_eq!(kmem.step_remote_drain(&wait, &mut env), Some(WaitEnd::TimedOut));
    assert_eq!(moved(kmem), 1, "one requester poll at its deadline served {} classes before it read the clock", moved(kmem));

    // A freeze controller's poll: a release freeze has the controller's own
    // CPU move its three classes, one per step.
    let kmem = world(2);
    for &c in &classes {
        populate(kmem, me, c, ROUNDS[0]);
    }
    let mut env = Env::on(me, true);
    let turn = kmem.freeze_begin(FreezeKind::Release, &mut env).expect("the freeze turn");
    env.now += DRAIN_WAIT_NS;
    assert_eq!(kmem.freeze_step(&turn, &mut env), Some(WaitEnd::TimedOut));
    assert_eq!(moved(kmem), 1, "one freeze poll at its deadline served {} classes before it read the clock", moved(kmem));
    kmem.freeze_end(turn);
}
