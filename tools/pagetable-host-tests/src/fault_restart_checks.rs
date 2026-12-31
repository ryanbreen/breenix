//! `AddressSpaceCore::resolve_fault` (E2.9, docs/plans/e2-sleepable-contexts.md
//! §5.2 and the E2.9 section): restartable sleeping faults, as fixed
//! interleavings driven through the production step both architectures'
//! fault handlers call.
//!
//! Each case places the other side's change at a named point of the fault's
//! wait: while it sleeps (the hook runs the change, then reports the wake),
//! or after the fault dropped the mapping lock and before it registered (the
//! hook runs the change, then registers for real, which finds the sequence
//! moved). The model lookup is the kernel's shape: the VMA, the access
//! against its protection, a page an mmap is still installing, a page being
//! filled, a frame, and an install under the page-table lock that rechecks
//! the entry.
//!
//! Check-first: against the pre-change step, which answers a wait with
//! `Busy` (a refault) and does not park, each case but
//! `an_atomic_fault_that_would_wait_does_not_park` fails on its outcome or on
//! the park it expects. That one is a guard of the atomic rule, which the
//! pre-change step already kept.
//!
//! The #3377 review's cases (a kill pending when a wake wins, a kill in one
//! of a handler's steps, a wait that cannot register) fail on the review
//! seam (`FaultSteps::step` runs each step; `kill_pending` is not read; a
//! park with no queue entry is out of memory) on their outcome.
use crate::address_space_checks::HostCpu;
use crate::memory::address_space_core::{
    install_absent, AddressSpaceCore, FaultEnv, FaultMode, FaultSteps, Installed, Lookup, PageInstall, Resolution,
    FAULT_ENDS, FAULT_INSISTS, FAULT_MEMORY_WAITS,
};
use crate::oom_score::{self, Requests, Tried, TRIES};
use crate::sync::sleep_lock::{Progress, ProgressEnd};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

const PAGE: u64 = 0x1000;
const BASE: u64 = 0x40_0000;
const SIGSEGV: u32 = 11;

/// A VMA: its end, whether it is writable, and the identity of its backing
/// object (a new mapping at the same address has a new one).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Vma {
    end: u64,
    write: bool,
    backing: u64,
}

/// The mapping metadata under the mapping lock.
#[derive(Default)]
struct Map {
    vmas: BTreeMap<u64, Vma>,
    /// Pages an mmap has published but not installed yet (`Vma::reservation`).
    reserved: BTreeSet<u64>,
    /// Pages being filled, each with its fill's progress.
    filling: BTreeMap<u64, Arc<Progress>>,
}

impl Map {
    fn covering(&self, address: u64) -> Option<Vma> {
        self.vmas
            .range(..=address)
            .next_back()
            .and_then(|(_, vma)| (address < vma.end).then_some(*vma))
    }
}

/// A page table: one leaf per page, naming its frame and the backing it was
/// installed for.
#[derive(Default)]
struct Table {
    leaves: BTreeMap<u64, (u64, u64)>,
}

impl PageInstall for Table {
    type Frame = (u64, u64);
    fn mapped(&self, address: u64) -> bool {
        self.leaves.contains_key(&(address & !(PAGE - 1)))
    }
    fn install(&mut self, address: u64, frame: (u64, u64)) -> Result<(), (u64, u64)> {
        self.leaves.insert(address & !(PAGE - 1), frame);
        Ok(())
    }
}

type Space = AddressSpaceCore<Map, Table, HostCpu>;

fn space(vmas: &[(u64, u64, bool, u64)]) -> Space {
    let mut map = Map::default();
    for &(start, end, write, backing) in vmas {
        map.vmas.insert(start, Vma { end, write, backing });
    }
    Space::new(1, map, Table::default())
}

/// Frames to back pages, and the ones handed back.
#[derive(Default)]
struct Frames {
    free: Mutex<Vec<u64>>,
    returned: Mutex<Vec<u64>>,
}

impl Frames {
    fn with(frames: &[u64]) -> Self {
        Self { free: Mutex::new(frames.to_vec()), returned: Mutex::default() }
    }
    fn take(&self) -> Option<u64> {
        self.free.lock().unwrap().pop()
    }
    fn give_back(&self, frame: u64) {
        self.returned.lock().unwrap().push(frame);
    }
}

/// The kernel's lookup shape, run under the mapping lock shared.
fn lookup(space: &Space, map: &Map, address: u64, write: bool, frames: &Frames, lookups: &Cell<u32>) -> Lookup<Arc<Progress>> {
    lookups.set(lookups.get() + 1);
    let page = address & !(PAGE - 1);
    let Some(vma) = map.covering(address) else {
        return Lookup::Signal(SIGSEGV);
    };
    if write && !vma.write {
        return Lookup::Signal(SIGSEGV);
    }
    if map.reserved.contains(&page) && !space.tables().mapped(page) {
        return Lookup::WaitMapping;
    }
    if let Some(fill) = map.filling.get(&page) {
        return Lookup::Wait(fill.clone(), fill.seq());
    }
    if space.tables().mapped(page) {
        return Lookup::Resolved;
    }
    let Some(frame) = frames.take() else {
        return Lookup::NoMemory;
    };
    let mut tables = space.tables();
    match install_absent(&mut *tables, page, (frame, vma.backing)) {
        Installed::Installed => Lookup::Resolved,
        Installed::AlreadyMapped((frame, _)) | Installed::Failed((frame, _)) => {
            frames.give_back(frame);
            Lookup::Resolved
        }
    }
}

/// What happens at one of the fault's parks.
enum At<'a> {
    /// The fault registers and sleeps; this change runs; it is woken.
    Asleep(Box<dyn FnOnce() + 'a>),
    /// This change runs after the fault dropped the mapping lock and before
    /// it registers; then it registers for real.
    BeforeRegistering(Box<dyn FnOnce() + 'a>),
    /// The park ends this way, after this change.
    Ends(ProgressEnd, Box<dyn FnOnce() + 'a>),
}

/// A scripted `FaultEnv`: each park takes the next step.
#[derive(Default)]
struct Script<'a> {
    steps: RefCell<VecDeque<At<'a>>>,
    parks: Cell<u32>,
    slept: Cell<u32>,
    restarts: Cell<u32>,
    reclaim: Option<Arc<Progress>>,
    /// The faulting thread's pending kill, as the case sets it.
    kill: Option<&'a Cell<bool>>,
    /// Ends a process for its memory, if there is one to end.
    end: Option<Box<dyn Fn(Option<(u64, u32)>) + 'a>>,
    /// The processes that were ended and have given their memory back.
    endings: Option<&'a Cell<u64>>,
    /// The turns that found nobody to end. Without this, all of them.
    nobody_left: Option<&'a Cell<u64>>,
    /// Moves when that is done.
    turns: Progress,
    /// The pauses that this takes. The queue for its end is full for so long.
    full: Cell<u32>,
    pauses: Cell<u32>,
    /// What other threads do while the fault has given its CPU up.
    others: Option<Box<dyn Fn() + 'a>>,
    vital: bool,
}

impl<'a> Script<'a> {
    fn then(self, step: At<'a>) -> Self {
        self.steps.borrow_mut().push_back(step);
        self
    }
}

impl FaultEnv for Script<'_> {
    fn park<W: AsRef<Progress>>(&self, target: W, seen: u64) -> ProgressEnd {
        let progress = target.as_ref();
        if std::ptr::eq(progress, &self.turns) {
            return if progress.seq() == seen { ProgressEnd::NoMemory } else { ProgressEnd::Advanced };
        }
        self.parks.set(self.parks.get() + 1);
        match self.steps.borrow_mut().pop_front() {
            Some(At::Asleep(change)) => {
                self.slept.set(self.slept.get() + 1);
                change();
                assert_ne!(progress.seq(), seen, "the change the fault slept for moved its progress");
                ProgressEnd::Woken
            }
            Some(At::BeforeRegistering(change)) => {
                change();
                progress.wait_past(seen)
            }
            Some(At::Ends(end, change)) => {
                change();
                end
            }
            None => panic!("the fault parked more often than the case expects"),
        }
    }

    fn reclaim(&self) -> Option<(&Progress, u64)> {
        self.reclaim.as_deref().map(|progress| (progress, progress.seq()))
    }

    fn restarted(&self, restarts: u32) {
        assert_eq!(restarts, self.restarts.get() + 1, "restarts are counted one by one");
        self.restarts.set(restarts);
    }

    fn kill_pending(&self) -> bool {
        self.kill.is_some_and(Cell::get)
    }

    fn endings(&self) -> u64 {
        self.endings.map_or(0, Cell::get)
    }

    fn nobody_left(&self) -> u64 {
        self.nobody_left.map_or_else(|| self.turns.seq(), Cell::get)
    }

    fn end_a_process(&self, insist: Option<(u64, u32)>) -> Option<(&Progress, u64)> {
        let seen = self.turns.seq();
        self.end.as_ref()?(insist);
        if self.full.get() == 0 {
            self.turns.advance();
        }
        Some((&self.turns, seen))
    }

    fn pause(&self) {
        self.pauses.set(self.pauses.get() + 1);
        if let Some(others) = &self.others {
            return others();
        }
        self.full.set(self.full.get().checked_sub(1).expect("the fault paused after the turn"));
        if self.full.get() == 0 {
            self.turns.advance();
        }
    }

    fn is_vital(&self) -> bool {
        self.vital
    }
}

fn resolve(space: &Space, env: &Script<'_>, address: u64, write: bool, frames: &Frames, lookups: &Cell<u32>) -> Resolution {
    space.resolve_fault(env, true, FaultMode::Sleepable, |map| lookup(space, map, address, write, frames, lookups))
}

#[test]
fn a_fault_behind_a_munmap_sleeps_and_finds_the_vma_gone() {
    let space = space(&[(BASE, BASE + 4 * PAGE, true, 1)]);
    let frames = Frames::with(&[100]);
    let lookups = Cell::new(0);
    let munmap = RefCell::new(Some(space.write()));
    let env = Script::default().then(At::Asleep(Box::new(|| {
        let mut writer = munmap.borrow_mut().take().unwrap();
        writer.vmas.clear();
        drop(writer);
    })));
    assert_eq!(resolve(&space, &env, BASE, true, &frames, &lookups), Resolution::Signal(SIGSEGV));
    assert_eq!((env.parks.get(), env.slept.get()), (1, 1), "the fault slept once behind the munmap");
    assert!(space.tables().leaves.is_empty(), "no stale entry is installed");
    assert_eq!(lookups.get(), 1, "the one lookup ran after the wake");
}

#[test]
fn a_fault_behind_an_mprotect_gets_the_new_protection() {
    let space = space(&[(BASE, BASE + 4 * PAGE, false, 1)]);
    let frames = Frames::with(&[100]);
    let lookups = Cell::new(0);
    let mprotect = RefCell::new(Some(space.write()));
    let env = Script::default().then(At::Asleep(Box::new(|| {
        let mut writer = mprotect.borrow_mut().take().unwrap();
        writer.vmas.get_mut(&BASE).unwrap().write = true;
        drop(writer);
    })));
    assert_eq!(resolve(&space, &env, BASE, true, &frames, &lookups), Resolution::Resolved);
    assert_eq!(env.slept.get(), 1);
    assert_eq!(space.tables().leaves.get(&BASE), Some(&(100, 1)), "the write is resolved under the new protection");
}

#[test]
fn a_parent_fault_during_a_fork_copy_writes_no_entry_until_the_copy_ends() {
    let parent = space(&[(BASE, BASE + 4 * PAGE, true, 1)]);
    let frames = Frames::with(&[100]);
    let lookups = Cell::new(0);
    let copy = RefCell::new(Some(parent.write()));
    let child_copy = RefCell::new(None);
    let env = Script::default().then(At::Asleep(Box::new(|| {
        let writer = copy.borrow_mut().take().unwrap();
        // The copy reads the parent's entries while it holds the lock.
        *child_copy.borrow_mut() = Some(parent.tables().leaves.clone());
        drop(writer);
    })));
    assert_eq!(resolve(&parent, &env, BASE, true, &frames, &lookups), Resolution::Resolved);
    assert_eq!(env.slept.get(), 1, "the parent fault slept for the copy");
    assert_eq!(child_copy.borrow().as_ref().map(BTreeMap::len), Some(0), "no entry was written during the copy");
    assert_eq!(parent.tables().leaves.get(&BASE), Some(&(100, 1)), "the fault resolves after the copy");
}

#[test]
fn a_kill_during_the_sleep_installs_nothing() {
    for from_user in [true, false] {
        let space = space(&[(BASE, BASE + 4 * PAGE, true, 1)]);
        let frames = Frames::with(&[100]);
        let lookups = Cell::new(0);
        let munmap = RefCell::new(Some(space.write()));
        let env = Script::default().then(At::Ends(
            ProgressEnd::Killed,
            Box::new(|| drop(munmap.borrow_mut().take())),
        ));
        let end = space.resolve_fault(&env, from_user, FaultMode::Sleepable, |map| {
            lookup(&space, map, BASE, true, &frames, &lookups)
        });
        // A user access returns to the kill; a kernel copy takes its fixup.
        assert_eq!(end, Resolution::Killed, "from_user={from_user}");
        assert_eq!(lookups.get(), 0, "nothing is looked up after the kill");
        assert!(space.tables().leaves.is_empty(), "nothing is installed after the kill");
    }
}

#[test]
fn a_change_before_registration_ends_the_wait_without_sleeping() {
    // A munmap that ends between the fault's try and its registration.
    let space = space(&[(BASE, BASE + 4 * PAGE, true, 1)]);
    let frames = Frames::with(&[100, 101]);
    let lookups = Cell::new(0);
    let munmap = RefCell::new(Some(space.write()));
    let env = Script::default().then(At::BeforeRegistering(Box::new(|| {
        let mut writer = munmap.borrow_mut().take().unwrap();
        writer.vmas.clear();
        drop(writer);
    })));
    assert_eq!(resolve(&space, &env, BASE, true, &frames, &lookups), Resolution::Signal(SIGSEGV));
    assert_eq!((env.parks.get(), env.slept.get()), (1, 0), "the wait ended at registration");

    // A fill that completes after the fault dropped the mapping lock.
    let space = self::space(&[(BASE, BASE + 4 * PAGE, true, 1)]);
    let fill = Arc::new(Progress::new());
    space.write().filling.insert(BASE, fill.clone());
    let lookups = Cell::new(0);
    let env = Script::default().then(At::BeforeRegistering(Box::new(|| {
        space.write().filling.remove(&BASE);
        fill.advance();
    })));
    assert_eq!(resolve(&space, &env, BASE, false, &frames, &lookups), Resolution::Resolved);
    assert_eq!((env.parks.get(), env.slept.get()), (1, 0), "the wait ended at registration");
    assert_eq!(lookups.get(), 2, "the retry looked again and found the fill done");
    assert!(space.tables().mapped(BASE));
    assert_eq!(fill.parks(), 0, "nothing slept on the fill");
}

#[test]
fn a_kill_that_arrives_with_the_wake_installs_nothing() {
    // The wake (or the advance before registering) wins the park word; the
    // kill is pending by the time the fault would look again (#3377 review).
    for from_user in [true, false] {
        for asleep in [true, false] {
            let space = space(&[(BASE, BASE + 4 * PAGE, true, 1)]);
            let frames = Frames::with(&[100]);
            let lookups = Cell::new(0);
            let kill = Cell::new(false);
            let munmap = RefCell::new(Some(space.write()));
            let change: Box<dyn FnOnce() + '_> = Box::new(|| {
                drop(munmap.borrow_mut().take());
                kill.set(true);
            });
            let step = if asleep { At::Asleep(change) } else { At::BeforeRegistering(change) };
            let env = Script { kill: Some(&kill), ..Script::default() }.then(step);
            let end = space.resolve_fault(&env, from_user, FaultMode::Sleepable, |map| {
                lookup(&space, map, BASE, true, &frames, &lookups)
            });
            let case = format!("from_user={from_user} asleep={asleep}");
            assert_eq!(end, Resolution::Killed, "{case}");
            assert_eq!(lookups.get(), 0, "{case}: nothing is looked up once the kill is pending");
            assert!(space.tables().leaves.is_empty(), "{case}: nothing is installed after the kill");
        }
    }
}

#[test]
fn a_kill_in_one_step_ends_the_handler_before_the_next_step() {
    // A kernel copy's copy-on-write step waits and is killed; the handler's
    // next step would back an absent writable page and retry the copy
    // (#3377 review). A user access's steps end the same way.
    for from_user in [true, false] {
        let space = space(&[(BASE, BASE + 4 * PAGE, true, 1)]);
        let frames = Frames::with(&[100]);
        let lookups = Cell::new(0);
        let sibling = RefCell::new(Some(space.write()));
        let env = Script::default().then(At::Ends(
            ProgressEnd::Killed,
            Box::new(|| drop(sibling.borrow_mut().take())),
        ));
        let steps = FaultSteps::new();
        let cow = steps.step(|| {
            space.resolve_fault(&env, from_user, FaultMode::Sleepable, |_| Lookup::<Arc<Progress>>::Unhandled)
        });
        assert_eq!(cow, Resolution::Killed, "from_user={from_user}");
        let mapping = steps.step(|| {
            space.resolve_fault(&env, from_user, FaultMode::Sleepable, |map| {
                lookup(&space, map, BASE, true, &frames, &lookups)
            })
        });
        assert_eq!(mapping, Resolution::Killed, "from_user={from_user}: the next step ends with the kill");
        assert_eq!(lookups.get(), 0, "from_user={from_user}: the next step looks nothing up");
        assert!(space.tables().leaves.is_empty(), "from_user={from_user}: nothing is installed after the kill");
    }
}

/// A step that fills a page waits for a disk, with a mount's lock held. A
/// fault in user mode is in no syscall's section, so its step is in one of its
/// own there, and a kill waits for the end of the step.
#[test]
fn a_step_that_fills_a_page_holds_off_a_kill_until_it_ends() {
    struct Section<'a>(&'a Cell<bool>);
    impl Drop for Section<'_> {
        fn drop(&mut self) { self.0.set(false); }
    }
    let open = Cell::new(false);
    let section = || {
        open.set(true);
        Some(Section(&open))
    };
    // The kill comes while the fill sleeps, and the fill's own end is lost.
    for end in [Resolution::Resolved, Resolution::Signal(7), Resolution::OutOfMemory] {
        let steps = FaultSteps::new();
        let asleep = Cell::new(false);
        let filled = steps.held_step(section, || !open.get(), || {
            asleep.set(open.get());
            end
        });
        assert!(asleep.get(), "the fill slept outside a section, where a kill takes the thread");
        assert_eq!(filled, Resolution::Killed);
        assert_eq!(steps.step(|| Resolution::Resolved), Resolution::Killed, "the handler goes on after a kill");
        // No kill: the fill's end stands.
        assert_eq!(FaultSteps::new().held_step(section, || false, || end), end);
        assert!(!open.get());
    }
    // A thread that a kill has already claimed starts no fill.
    let claimed = FaultSteps::new().held_step(|| None::<()>, || false, || panic!("a claimed thread took a lock"));
    assert_eq!(claimed, Resolution::Killed);
}

#[test]
fn a_wait_that_cannot_register_refaults_and_a_reclaim_wait_fails() {
    // The mapping lock held by a munmap; the park finds no memory for its
    // queue entry. The fault refaults (`Busy`), as before E2.9: the wait
    // was for progress that needs no frame.
    let space = self::space(&[(BASE, BASE + 4 * PAGE, true, 1)]);
    let frames = Frames::with(&[100]);
    let lookups = Cell::new(0);
    let munmap = RefCell::new(Some(space.write()));
    let env = Script { others: Some(Box::new(|| {})), ..Script::default() }.then(At::Ends(
        ProgressEnd::NoMemory,
        Box::new(|| drop(munmap.borrow_mut().take())),
    ));
    assert_eq!(resolve(&space, &env, BASE, true, &frames, &lookups), Resolution::Busy);
    assert_eq!((lookups.get(), env.restarts.get()), (0, 0), "the fault does not run again here");
    assert_eq!(env.pauses.get(), 1, "who holds the lock can need this CPU");
    assert!(space.tables().leaves.is_empty());

    // A page of an mmap that has its frames and is still installing them
    // (#3377 review): the same refault, with no frame taken.
    let space = self::space(&[(BASE, BASE + 4 * PAGE, true, 1)]);
    space.write().reserved.insert(BASE);
    let lookups = Cell::new(0);
    let env = Script { others: Some(Box::new(|| {})), ..Script::default() }
        .then(At::Ends(ProgressEnd::NoMemory, Box::new(|| {})));
    assert_eq!(resolve(&space, &env, BASE, true, &frames, &lookups), Resolution::Busy);
    assert_eq!(lookups.get(), 1);
    assert_eq!(frames.free.lock().unwrap().len(), 1, "the fault allocated nothing");

    // A wait on reclaim that cannot register, and no process to end: out of
    // memory.
    let space = self::space(&[(BASE, BASE + 4 * PAGE, true, 1)]);
    let none = Frames::default();
    let lookups = Cell::new(0);
    let reclaim = Arc::new(Progress::new());
    let env = Script { reclaim: Some(reclaim), ..Script::default() }
        .then(At::Ends(ProgressEnd::NoMemory, Box::new(|| {})));
    assert_eq!(resolve(&space, &env, BASE, true, &none, &lookups), Resolution::OutOfMemory);
    assert_eq!((env.parks.get(), lookups.get()), (1, 1));
}

#[test]
fn an_allocation_reclaim_cannot_satisfy_fails_after_bounded_waits() {
    let space = space(&[(BASE, BASE + 4 * PAGE, true, 1)]);
    let frames = Frames::default();
    let lookups = Cell::new(0);
    let reclaim = Arc::new(Progress::new());
    let mut env = Script { reclaim: Some(reclaim.clone()), ..Script::default() };
    for _ in 0..FAULT_MEMORY_WAITS {
        // Each reclaim pass makes progress but frees no frame this fault can use.
        let reclaim = reclaim.clone();
        env = env.then(At::Asleep(Box::new(move || reclaim.advance())));
    }
    assert_eq!(resolve(&space, &env, BASE, true, &frames, &lookups), Resolution::OutOfMemory);
    assert_eq!(env.slept.get(), FAULT_MEMORY_WAITS, "the fault waited a bounded number of times");
    assert_eq!(env.restarts.get(), FAULT_MEMORY_WAITS, "the retry counter shows each wait");
    assert_eq!(lookups.get(), FAULT_MEMORY_WAITS + 1);

    // Reclaim that reports it cannot make progress: no wait at all.
    let env = Script::default();
    let lookups = Cell::new(0);
    assert_eq!(resolve(&space, &env, BASE, true, &frames, &lookups), Resolution::OutOfMemory);
    assert_eq!((env.parks.get(), lookups.get()), (0, 1));
}

/// Issue #1632: the fault that finds no memory gets what the process that is
/// ended gives up, whether swap was there to wait for or not.
#[test]
fn a_fault_that_reclaim_cannot_help_goes_on_with_an_ended_process_s_memory() {
    for swap in [false, true] {
        let space = space(&[(BASE, BASE + 4 * PAGE, true, 1)]);
        let frames = Frames::default();
        let (lookups, ended) = (Cell::new(0), Cell::new(0));
        let reclaim = Arc::new(Progress::new());
        let mut env = Script {
            reclaim: swap.then(|| reclaim.clone()),
            end: Some(Box::new(|insist| {
                assert!(space.try_write().is_some(), "the fault waited with the mapping lock");
                assert_eq!(insist, None);
                ended.set(ended.get() + 1);
                frames.free.lock().unwrap().push(100);
            })),
            ..Script::default()
        };
        for _ in 0..if swap { FAULT_MEMORY_WAITS } else { 0 } {
            let reclaim = reclaim.clone();
            env = env.then(At::Asleep(Box::new(move || reclaim.advance())));
        }
        assert_eq!(resolve(&space, &env, BASE, true, &frames, &lookups), Resolution::Resolved, "swap={swap}");
        assert_eq!(ended.get(), 1, "swap={swap}");
    }
}

/// The faulting process can be the one that is ended. A fault whose memory
/// always goes to others insists, and does not ask for ever.
#[test]
fn a_fault_that_ends_processes_ends_itself_or_gives_up() {
    let space = space(&[(BASE, BASE + 4 * PAGE, true, 1)]);
    let frames = Frames::default();
    let (kill, lookups) = (Cell::new(false), Cell::new(0));
    let env = Script { kill: Some(&kill), end: Some(Box::new(|_| kill.set(true))), ..Script::default() };
    assert_eq!(resolve(&space, &env, BASE, true, &frames, &lookups), Resolution::Killed);
    assert_eq!(lookups.get(), 1);

    let asked = RefCell::new(Vec::new());
    let env = Script { end: Some(Box::new(|insist| asked.borrow_mut().push(insist.is_some()))), ..Script::default() };
    assert_eq!(resolve(&space, &env, BASE, true, &frames, &lookups), Resolution::OutOfMemory);
    let mut expected = vec![false; FAULT_ENDS as usize];
    expected[(FAULT_ENDS - FAULT_INSISTS) as usize..].fill(true);
    assert_eq!(*asked.borrow(), expected);

    // One that may not wait asks for nothing.
    let end = space.resolve_fault(&env, true, FaultMode::Atomic, |map| {
        lookup(&space, map, BASE, true, &frames, &lookups)
    });
    assert_eq!((end, asked.borrow().len()), (Resolution::OutOfMemory, FAULT_ENDS as usize));
}

/// The system ends with its first process, so that one's fault waits for as long
/// as it takes. A kernel copy of its gives up as others do.
#[test]
fn a_fault_of_the_first_process_never_gives_up() {
    for from_user in [true, false] {
        let space = space(&[(BASE, BASE + 4 * PAGE, true, 1)]);
        let frames = Frames::default();
        let (lookups, asked, insisted) = (Cell::new(0), Cell::new(0), Cell::new(0));
        let env = Script {
            vital: true,
            end: Some(Box::new(|insist| {
                asked.set(asked.get() + 1);
                insisted.set(insisted.get() + u32::from(insist.is_some()));
                if asked.get() == 3 * FAULT_ENDS {
                    frames.free.lock().unwrap().push(100);
                }
            })),
            ..Script::default()
        };
        let end = space.resolve_fault(&env, from_user, FaultMode::Sleepable, |map| {
            lookup(&space, map, BASE, true, &frames, &lookups)
        });
        let expected = if from_user { (Resolution::Resolved, 3) } else { (Resolution::OutOfMemory, 1) };
        assert_eq!((end, asked.get()), (expected.0, expected.1 * FAULT_ENDS), "from_user={from_user}");
        // Once it insists, it goes on with that.
        assert_eq!(insisted.get(), asked.get() - (FAULT_ENDS - FAULT_INSISTS), "from_user={from_user}");
    }
}

/// Free frames, and the frames of each process that `oomd` can end, the largest
/// last.
#[derive(Default)]
struct Shortage {
    free: Cell<u64>,
    others: RefCell<Vec<u64>>,
    waits: Cell<u32>,
    endings: Cell<u64>,
    nobody_left: Cell<u64>,
    /// What is free when the fault finds that it is not enough goes to others.
    taken: bool,
    /// The frames that come free after so many pauses.
    coming: Cell<(u32, u64)>,
    clock: Cell<u64>,
}

impl Shortage {
    fn new(free: u64, others: &[u64]) -> Self {
        Self { free: Cell::new(free), others: RefCell::new(others.to_vec()), ..Self::default() }
    }

    /// A fault that needs `need` frames at once. `before(n)` runs when it asks
    /// for the `n`th time, ahead of its turn. How the fault ends, and how often
    /// it asked.
    fn fault(&self, vital: bool, need: u64, before: impl Fn(u32)) -> (Resolution, u32) {
        let space = space(&[(BASE, BASE + 4 * PAGE, true, 1)]);
        let (asked, requests) = (Cell::new(0), RefCell::new(Requests::new()));
        let env = Script {
            vital,
            endings: Some(&self.endings),
            nobody_left: Some(&self.nobody_left),
            end: Some(Box::new(|insist| {
                asked.set(asked.get() + 1);
                assert!(asked.get() <= 4 * FAULT_ENDS, "the fault asks forever");
                let free = self.free.get();
                let mut requests = requests.borrow_mut();
                requests.ask(1, insist.map(|(endings, insisted)| Tried { endings, free, most: free, insisted }));
                before(asked.get());
                let request = requests.take().unwrap();
                requests.let_try(oom_score::turn(&mut &*self, request.insist));
            })),
            ..Script::default()
        };
        let end = space.resolve_fault(&env, true, FaultMode::Sleepable, |_| -> Lookup<Arc<Progress>> {
            let Some(left) = self.free.get().checked_sub(need) else {
                self.free.set(if self.taken { 0 } else { self.free.get() });
                return Lookup::NoMemory;
            };
            self.free.set(left);
            Lookup::Resolved
        });
        (end, asked.get())
    }
}

/// A fault that insists after `endings`.
fn tried(endings: u64) -> Tried {
    Tried { endings, free: u64::MAX, most: u64::MAX, insisted: 0 }
}

impl oom_score::Turn for &Shortage {
    fn free(&mut self) -> u64 {
        self.free.get()
    }
    fn finds_a_frame(&mut self) -> bool {
        self.free.get() != 0
    }
    fn endings(&mut self) -> u64 {
        self.endings.get()
    }
    fn now(&mut self) -> u64 {
        self.clock.get()
    }
    fn is_coming(&mut self) -> bool {
        self.coming.get().0 != 0
    }
    fn came_free(&mut self) -> bool {
        false
    }
    fn pause(&mut self) {
        self.waits.set(self.waits.get() + 1);
        let (pauses, frames) = self.coming.get();
        // A turn that waits for nothing in particular waits for as long as it may.
        self.clock.set(self.clock.get() + if pauses == 0 { oom_score::SOON_NS } else { 2_000_000 });
        self.coming.set((pauses.saturating_sub(1), frames));
        if pauses == 1 {
            self.free.set(self.free.get() + frames);
        }
    }
    fn end_one(&mut self) -> bool {
        let Some(gone) = self.others.borrow_mut().pop() else {
            self.nobody_left.set(self.nobody_left.get() + 1);
            return false;
        };
        self.free.set(self.free.get() + gone);
        self.endings.set(self.endings.get() + 1);
        true
    }
}

/// The first time that a fault insists.
const INSISTS: u32 = FAULT_ENDS - FAULT_INSISTS + 1;

/// A fault that needs its page and a page table finds one free frame, and gives
/// it back. One that needs several MiB for the kernel's own records does so with
/// more. Free frames do not end their turns forever: the largest process ends.
#[test]
fn a_fault_that_needs_more_than_what_is_free_has_a_process_ended() {
    for (free, need) in [(1, 2), (1000, 2000)] {
        for vital in [true, false] {
            let memory = Shortage::new(free, &[100, 4000]);
            assert_eq!(memory.fault(vital, need, |_| {}), (Resolution::Resolved, INSISTS), "need={need} vital={vital}");
            assert_eq!((memory.others.take(), memory.waits.get()), (vec![100], 0), "need={need} vital={vital}");
        }
    }
}

/// Defect: a fault that needed a page and a page table insisted while reclaim held
/// pages that no list showed, and its turn ended a process without a look at them. The
/// turn waits for these, but not for long.
#[test]
fn a_turn_for_a_fault_that_insists_waits_for_memory_that_is_coming() {
    for (pauses, left) in [(3, 1), (1000, 0)] {
        let memory = Shortage::new(1, &[100]);
        let begins = |asked| {
            if asked == INSISTS {
                memory.coming.set((pauses, 1));
            }
        };
        let (end, asked) = memory.fault(false, 2, begins);
        assert_eq!((end, asked, memory.others.borrow().len()), (Resolution::Resolved, INSISTS, left), "{pauses} pauses");
        assert_eq!(memory.waits.get(), pauses.min(100), "{pauses} pauses");
    }
}

/// Defect: with frames that came free each time, and were too few, a fault gave up
/// after `FAULT_ENDS` turns. That ended its process, although no turn had chosen
/// one. It goes on until one is ended, or enough is free, and gives up only when
/// nobody is left.
#[test]
fn a_fault_does_not_give_up_while_a_turn_lets_it_try() {
    for others in [&[4000][..], &[]] {
        let memory = Shortage { taken: true, ..Shortage::new(0, others) };
        let (end, asked) = memory.fault(false, 1000, |_| memory.free.set(50));
        let expected = if others.is_empty() { Resolution::OutOfMemory } else { Resolution::Resolved };
        assert_eq!((end, memory.others.take().len()), (expected, 0));
        assert!((INSISTS + TRIES..=INSISTS + TRIES + 1).contains(&asked), "asked {asked} times");
    }
    // Each time there is more, and in the end enough.
    let memory = Shortage::new(0, &[4000]);
    let more = |_| memory.free.set(memory.free.get() + 40);
    assert_eq!(memory.fault(false, 1000, more), (Resolution::Resolved, 25));
    assert_eq!(memory.others.take(), [4000]);
}

/// Two faults insist together, and one process is enough for both. The turn for
/// the second begins when that one is gone, which its last try did not see.
#[test]
fn two_faults_that_insist_together_end_one_process() {
    let memory = Shortage::new(1, &[100, 10]);
    let first = |asked| {
        if asked == INSISTS {
            oom_score::turn(&mut &memory, Some(tried(0)));
        }
    };
    assert_eq!(memory.fault(false, 2, first), (Resolution::Resolved, INSISTS));
    assert_eq!((memory.others.take(), memory.endings.get()), (vec![100], 1));
}

/// One turn serves all who asked before it began, and nobody who asked later. It
/// ends a process if one of them has tried with the memory of the last that ended.
#[test]
fn a_turn_serves_the_faults_that_asked_before_it() {
    for counts in [[Some(0), Some(1), None], [Some(1), None, Some(0)]] {
        let mut requests = Requests::new();
        assert!(requests.take().is_none());
        let asked = [7, 8, 9].map(|asker| requests.ask(asker, counts[asker as usize - 7].map(tried)));
        let turn = requests.take().unwrap();
        assert_eq!((asked, turn.asker, turn.insist), ([turn.number; 3], 9, Some(tried(1))));
        // The turn is at work, and another fault asks.
        assert_eq!(requests.ask(5, None), turn.number + 1);

        for (endings, left) in [(1, 0), (2, 1)] {
            let memory = Shortage { endings: Cell::new(endings), ..Shortage::new(1, &[10]) };
            oom_score::turn(&mut &memory, turn.insist);
            assert_eq!(memory.others.borrow().len(), left, "endings={endings}");
        }
        let next = requests.take().unwrap();
        assert_eq!((next.number, next.asker, next.insist), (turn.number + 1, 5, None));
        assert!(!requests.waiting());
    }
}

/// Defect: a commit that insisted had a process ended although enough memory had
/// come free since it was refused: first as only a process that ended was news, and
/// then as 64 frames were not. It tries with one frame more, too.
#[test]
fn memory_that_came_free_is_tried_before_a_process_ends_for_a_commit() {
    let mut requests = Requests::new();
    // Whether a process ends for a commit that insists while `free` frames are free.
    let mut ends = |free, tried| {
        let memory = Shortage { endings: Cell::new(3), ..Shortage::new(free, &[10]) };
        requests.ask(1, Some(tried));
        let request = requests.take().unwrap();
        requests.let_try(oom_score::turn(&mut &memory, request.insist));
        memory.others.take().is_empty()
    };
    for (had, free, ended) in [(0, 0, true), (0, 1, false), (0, 64, false), (1000, 999, true), (1000, 1000, true), (1000, 1001, false)] {
        assert_eq!(ends(free, Tried::after(None, 3, had)), ended, "{free} free after {had}");
    }
    // As many come each time and go to others before it is refused. That holds up the
    // end of a process only so often.
    let (mut tried, mut spared) = (Tried::after(None, 3, 0), 0);
    while !ends(2000, tried) {
        spared += 1;
        assert!(spared <= TRIES, "no process ends");
        tried = Tried::after(Some(tried), 3, 0);
    }
    assert_eq!(spared, TRIES);
    // Defect: from then on one ended also when more came free than ever before, which
    // can be enough. That is tried, however often it was refused.
    for more in 2001..2020 {
        assert!(!ends(more, tried), "a process ended with {more} free, not tried");
        tried = Tried::after(Some(tried), 3, 0);
        assert!(ends(more, tried), "{more} were tried");
    }
    // Once one has ended, it begins again.
    assert_eq!(Tried::after(Some(tried), 4, 10), Tried { endings: 4, free: 10, most: 10, insisted: 0 });
}

/// With nobody left to end, each round of the first process waits.
#[test]
fn a_fault_of_the_first_process_waits_when_nobody_is_left() {
    let memory = Shortage::new(1, &[]);
    let comes_free = |asked| {
        if asked == 2 * FAULT_ENDS {
            memory.free.set(2);
        }
    };
    assert_eq!(memory.fault(true, 2, comes_free), (Resolution::Resolved, 2 * FAULT_ENDS));
    // The last turn finds the frame that came free, and lets the fault try.
    assert_eq!(memory.waits.get(), 2 * FAULT_ENDS - INSISTS);
}

/// A kernel copy or a user access with a kill pending is over, whether or not
/// there is swap to wait for: nobody else ends for it.
#[test]
fn a_killed_fault_without_memory_ends_no_other_process() {
    for (from_user, swap) in [(false, true), (true, true), (false, false), (true, false)] {
        let space = space(&[(BASE, BASE + 4 * PAGE, true, 1)]);
        let (kill, lookups, asked) = (Cell::new(true), Cell::new(0), Cell::new(0));
        let env = Script {
            reclaim: swap.then(|| Arc::new(Progress::new())),
            kill: Some(&kill),
            end: Some(Box::new(|_| asked.set(asked.get() + 1))),
            ..Script::default()
        }
        // The queue for reclaim has no place, so the wait does not see the kill.
        .then(At::Ends(ProgressEnd::NoMemory, Box::new(|| {})));
        let end = space.resolve_fault(&env, from_user, FaultMode::Sleepable, |map| {
            lookup(&space, map, BASE, true, &Frames::default(), &lookups)
        });
        assert_eq!((end, asked.get(), lookups.get()), (Resolution::Killed, 0, 1), "from_user={from_user} swap={swap}");
    }
}

/// More faults can wait for one process to end than its queue has room for,
/// when there is no memory for more room. Each still gets its memory.
#[test]
fn a_fault_without_a_place_in_the_queue_waits_for_the_process_to_end() {
    for swap in [false, true] {
        let space = space(&[(BASE, BASE + 4 * PAGE, true, 1)]);
        let frames = Frames::default();
        let lookups = Cell::new(0);
        let env = Script {
            reclaim: swap.then(|| Arc::new(Progress::new())),
            end: Some(Box::new(|_| frames.free.lock().unwrap().push(100))),
            full: Cell::new(3),
            ..Script::default()
        }
        // Nor has the queue for reclaim.
        .then(At::Ends(ProgressEnd::NoMemory, Box::new(|| {})));
        assert_eq!(resolve(&space, &env, BASE, true, &frames, &lookups), Resolution::Resolved, "swap={swap}");
        assert_eq!((env.pauses.get(), lookups.get()), (3, 2), "swap={swap}");
    }

    // A kill ends that wait too: the process may be the one to end.
    let space = space(&[(BASE, BASE + 4 * PAGE, true, 1)]);
    let (kill, lookups) = (Cell::new(false), Cell::new(0));
    let env = Script {
        kill: Some(&kill),
        end: Some(Box::new(|_| kill.set(true))),
        full: Cell::new(3),
        ..Script::default()
    };
    assert_eq!(resolve(&space, &env, BASE, true, &Frames::default(), &lookups), Resolution::Killed);
    assert_eq!((env.pauses.get(), lookups.get()), (0, 1));
}

/// A file's page that is not in memory, as the kernel's fault finds it: the
/// lookup takes the page table's frame and leaves the read, and the read takes
/// a frame of its own once no lock is held.
struct AbsentPage<'a> {
    space: &'a Space,
    frames: &'a Frames,
    table: Cell<bool>,
    lookups: Cell<u32>,
    reads: Cell<u32>,
    in_memory: Cell<bool>,
}

impl<'a> AbsentPage<'a> {
    fn new(space: &'a Space, frames: &'a Frames) -> Self {
        let (zero, no) = (Cell::new(0), Cell::new(false));
        Self { space, frames, table: no.clone(), lookups: zero.clone(), reads: zero, in_memory: no }
    }

    fn look(&self, map: &Map, left: &mut Option<u64>) -> Lookup<Arc<Progress>> {
        self.lookups.set(self.lookups.get() + 1);
        if map.covering(BASE).is_none() {
            return Lookup::Signal(SIGSEGV);
        }
        if !self.table.get() {
            if self.frames.take().is_none() {
                return Lookup::NoMemory;
            }
            self.table.set(true);
        }
        if !self.in_memory.get() {
            *left = Some(BASE);
        }
        Lookup::Resolved
    }

    fn read(&self) -> Resolution {
        assert!(self.space.try_write().is_some(), "the read ran under the mapping lock");
        self.reads.set(self.reads.get() + 1);
        if self.frames.take().is_none() {
            return Resolution::OutOfMemory;
        }
        self.in_memory.set(true);
        Resolution::Resolved
    }

    fn fault(&self, env: &Script<'_>, steps: &FaultSteps, mode: FaultMode) -> Resolution {
        self.space.resolve_fault_then(env, steps, true, mode, |map, left| self.look(map, left), |page, _| {
            assert_eq!(page, BASE);
            steps.held_step(|| Some(()), || env.kill_pending(), || self.read())
        })
    }
}

/// The page table took the last frame, and swap can free another (the review of
/// #4674). These four fail when `resolve_fault_then` returns the end of `then`.
#[test]
fn a_read_that_finds_no_frame_waits_for_reclaim_and_the_fault_looks_again() {
    let space = space(&[(BASE, BASE + 4 * PAGE, false, 1)]);
    let frames = Frames::with(&[100]);
    let page = AbsentPage::new(&space, &frames);
    let reclaim = Arc::new(Progress::new());
    let env = Script { reclaim: Some(reclaim.clone()), ..Script::default() }.then(At::Asleep(Box::new(|| {
        assert!(space.try_write().is_some(), "the fault waited with the mapping lock");
        frames.free.lock().unwrap().push(101);
        reclaim.advance();
    })));
    let steps = FaultSteps::new();
    assert_eq!(page.fault(&env, &steps, FaultMode::Sleepable), Resolution::Resolved);
    assert_eq!((page.lookups.get(), page.reads.get()), (2, 2), "the fault started again");
    assert_eq!((env.slept.get(), env.restarts.get()), (1, 1));

    // The mapping went while the fault waited: nothing is read for it.
    let space = self::space(&[(BASE, BASE + 4 * PAGE, false, 1)]);
    let frames = Frames::with(&[100]);
    let page = AbsentPage::new(&space, &frames);
    let env = Script { reclaim: Some(reclaim.clone()), ..Script::default() }.then(At::Asleep(Box::new(|| {
        space.write().vmas.clear();
        frames.free.lock().unwrap().push(101);
        reclaim.advance();
    })));
    assert_eq!(page.fault(&env, &FaultSteps::new(), FaultMode::Sleepable), Resolution::Signal(SIGSEGV));
    assert_eq!((page.lookups.get(), page.reads.get()), (2, 1));
}

#[test]
fn the_lookups_and_the_reads_of_one_fault_share_the_bound_on_its_waits() {
    // The lookup waits `first` times for its table, and then each read fails.
    // `own` more waits are a swapped page's, which waits for its frame itself.
    for (first, own) in [(0, 0), (1, 0), (FAULT_MEMORY_WAITS, 0), (1, 2), (0, FAULT_MEMORY_WAITS)] {
        let space = space(&[(BASE, BASE + 4 * PAGE, false, 1)]);
        let frames = Frames::default();
        let page = AbsentPage::new(&space, &frames);
        let reclaim = Arc::new(Progress::new());
        let mut env = Script { reclaim: Some(reclaim.clone()), ..Script::default() };
        for wait in 1..=FAULT_MEMORY_WAITS - own {
            let (reclaim, frames) = (reclaim.clone(), &frames);
            env = env.then(At::Asleep(Box::new(move || {
                if wait == first {
                    frames.free.lock().unwrap().push(100);
                }
                reclaim.advance();
            })));
        }
        if first == 0 {
            page.table.set(true);
        }
        let steps = FaultSteps::new();
        let mut waited = false;
        let end = space.resolve_fault_then(&env, &steps, true, FaultMode::Sleepable, |map, left| page.look(map, left), |_, waits| {
            if !std::mem::replace(&mut waited, true) {
                *waits += own;
            }
            page.read()
        });
        assert_eq!(end, Resolution::OutOfMemory, "first={first} own={own}");
        assert_eq!(env.slept.get() + own, FAULT_MEMORY_WAITS, "first={first} own={own}: one bound for the fault");
        assert_eq!(env.restarts.get(), env.slept.get(), "first={first} own={own}: the restarts are one count");
        assert!(!steps.killed());
    }
}

#[test]
fn a_kill_ends_the_wait_after_a_read_that_found_no_frame() {
    // The kill ends the wait, or comes with the wake that wins it.
    for woken in [false, true] {
        let space = space(&[(BASE, BASE + 4 * PAGE, false, 1)]);
        let frames = Frames::with(&[100]);
        let page = AbsentPage::new(&space, &frames);
        let reclaim = Arc::new(Progress::new());
        let kill = Cell::new(false);
        let change: Box<dyn FnOnce() + '_> = Box::new(|| {
            frames.free.lock().unwrap().push(101);
            kill.set(true);
            reclaim.advance();
        });
        let step = if woken { At::Asleep(change) } else { At::Ends(ProgressEnd::Killed, change) };
        let env = Script { reclaim: Some(reclaim.clone()), kill: Some(&kill), ..Script::default() }.then(step);
        let steps = FaultSteps::new();
        assert_eq!(page.fault(&env, &steps, FaultMode::Sleepable), Resolution::Killed, "woken={woken}");
        assert!(steps.killed(), "woken={woken}: the handler carries the kill out");
        assert_eq!((page.lookups.get(), page.reads.get()), (1, 1), "woken={woken}: the fault does not go on");
    }
}

/// Without a pass to wait for, and where the fault may not sleep, a read that
/// finds no frame ends the fault, as before. So does a wait without memory for
/// its queue entry, when no process can be ended.
#[test]
fn a_read_that_finds_no_frame_ends_a_fault_that_has_nothing_to_wait_for() {
    let reclaim = Arc::new(Progress::new());
    for (target, mode, parks) in [
        (None, FaultMode::Sleepable, 0),
        (Some(reclaim.clone()), FaultMode::Atomic, 0),
        (Some(reclaim), FaultMode::Sleepable, 1),
    ] {
        let space = space(&[(BASE, BASE + 4 * PAGE, false, 1)]);
        let frames = Frames::with(&[100]);
        let page = AbsentPage::new(&space, &frames);
        let env = Script { reclaim: target, ..Script::default() }.then(At::Ends(ProgressEnd::NoMemory, Box::new(|| {})));
        assert_eq!(page.fault(&env, &FaultSteps::new(), mode), Resolution::OutOfMemory, "{mode:?} {parks}");
        assert_eq!((env.parks.get(), page.lookups.get(), page.reads.get()), (parks, 1, 1), "{mode:?} {parks}");
    }
}

#[test]
fn a_vma_replaced_while_the_fault_sleeps_installs_the_new_mappings_page() {
    let space = space(&[(BASE, BASE + 4 * PAGE, true, 1)]);
    let frames = Frames::with(&[100]);
    let lookups = Cell::new(0);
    let remap = RefCell::new(Some(space.write()));
    let env = Script::default().then(At::Asleep(Box::new(|| {
        let mut writer = remap.borrow_mut().take().unwrap();
        writer.vmas.insert(BASE, Vma { end: BASE + 4 * PAGE, write: true, backing: 2 });
        drop(writer);
    })));
    assert_eq!(resolve(&space, &env, BASE, true, &frames, &lookups), Resolution::Resolved);
    assert_eq!(space.tables().leaves.get(&BASE), Some(&(100, 2)), "the page is the new mapping's");
}

#[test]
fn a_fault_on_a_page_an_mmap_is_still_installing_waits_for_the_install() {
    let space = space(&[(BASE, BASE + 4 * PAGE, true, 1)]);
    space.write().reserved.insert(BASE);
    let frames = Frames::with(&[100]);
    let lookups = Cell::new(0);
    let env = Script::default().then(At::Asleep(Box::new(|| {
        // The mmap's next batch installs the page, under the mapping lock.
        let mut writer = space.write();
        space.tables().leaves.insert(BASE, (7, 1));
        writer.reserved.remove(&BASE);
        drop(writer);
    })));
    assert_eq!(resolve(&space, &env, BASE, false, &frames, &lookups), Resolution::Resolved);
    assert_eq!(env.slept.get(), 1, "the fault waited for the install");
    assert_eq!(space.tables().leaves.get(&BASE), Some(&(7, 1)), "the mmap's page stands");
    assert_eq!(frames.free.lock().unwrap().len(), 1, "the fault allocated nothing");
}

#[test]
fn an_atomic_fault_that_would_wait_does_not_park() {
    let space = space(&[(BASE, BASE + 4 * PAGE, true, 1)]);
    let frames = Frames::with(&[100]);
    let lookups = Cell::new(0);
    let _munmap = space.write();
    let env = Script::default();
    for from_user in [true, false] {
        let end = space.resolve_fault(&env, from_user, FaultMode::Atomic, |map| {
            lookup(&space, map, BASE, true, &frames, &lookups)
        });
        assert_eq!(end, Resolution::Busy, "a nofault copy takes its fixup, a user access refaults");
    }
    assert_eq!(env.parks.get(), 0, "an atomic fault never parks");
}

/// A resize sleeps while its object is marked, and an mmap while its page is reserved. A
/// fault that runs its access again at once can keep the CPU from them for ever, and so can
/// one that only pauses, if they are of a lower class: it sleeps until they are done.
#[test]
fn a_fault_that_another_thread_holds_up_gives_way_to_it() {
    let space = space(&[(BASE, BASE + 4 * PAGE, true, 1)]);
    type Held = fn() -> Lookup<Arc<Progress>>;
    let cases: [(Held, Resolution); 3] = [
        (|| Lookup::Wait(Arc::default(), 0), Resolution::Held),
        (|| Lookup::WaitMapping, Resolution::Held),
        // Another CPU has it for a moment, so the access can run again.
        (|| Lookup::Again, Resolution::Busy),
    ];
    for (held, end) in cases {
        for from_user in [true, false] {
            let env = Script::default();
            assert_eq!(space.resolve_fault(&env, from_user, FaultMode::Atomic, |_| held()), end);
            assert_eq!((env.parks.get(), env.pauses.get()), (0, 0), "an atomic fault never parks");
        }
    }
    // The object, while its resize goes on.
    let (resizing, resized) = (Cell::new(true), Arc::new(Progress::new()));
    let env = Script::default().then(At::Asleep(Box::new(|| {
        assert!(space.try_write().is_some(), "the fault waited with the mapping lock");
        resizing.set(false);
        resized.advance();
    })));
    let look = || {
        let seen = resized.seq();
        if resizing.get() { Lookup::Wait(resized.clone(), seen) } else { Lookup::Resolved }
    };
    assert_eq!(space.resolve_fault(&env, true, FaultMode::Sleepable, |_| look()), Resolution::Resolved);
    assert_eq!((env.slept.get(), env.pauses.get()), (1, 0));

    // What another CPU has for a moment is looked at again, and the CPU given up in between.
    let held = cases[2].0;
    let (done, kill) = (Cell::new(false), Cell::new(false));
    let others = || {
        assert!(space.try_write().is_some(), "the fault waited with the mapping lock");
        done.set(true);
    };
    let env = Script { others: Some(Box::new(others)), ..Script::default() };
    let look = || if done.get() { Lookup::Resolved } else { held() };
    assert_eq!(space.resolve_fault(&env, true, FaultMode::Sleepable, |_| look()), Resolution::Resolved);
    assert_eq!((env.parks.get(), env.pauses.get()), (0, 1));

    let others = || kill.set(true);
    let env = Script { others: Some(Box::new(others)), kill: Some(&kill), ..Script::default() };
    assert_eq!(space.resolve_fault(&env, true, FaultMode::Sleepable, |_| held()), Resolution::Killed);
}

/// A `FaultEnv` that parks for real, for faults on several threads.
#[derive(Default)]
struct Parking {
    parks: AtomicU32,
}

impl FaultEnv for Parking {
    fn park<W: AsRef<Progress>>(&self, target: W, seen: u64) -> ProgressEnd {
        let progress = target.as_ref();
        self.parks.fetch_add(1, Ordering::SeqCst);
        progress.wait_past(seen)
    }
    fn reclaim(&self) -> Option<(&Progress, u64)> {
        None
    }
    fn restarted(&self, _restarts: u32) {}
    fn kill_pending(&self) -> bool {
        false
    }
    fn endings(&self) -> u64 {
        0
    }
    fn nobody_left(&self) -> u64 {
        0
    }
    fn end_a_process(&self, _insist: Option<(u64, u32)>) -> Option<(&Progress, u64)> {
        None
    }
    fn pause(&self) {}
    fn is_vital(&self) -> bool {
        false
    }
}

#[test]
fn two_faults_on_one_page_behind_one_change_install_one_frame() {
    let space = Arc::new(space(&[(BASE, BASE + 4 * PAGE, true, 1)]));
    let frames = Arc::new(Frames::with(&[100, 101]));
    let env = Arc::new(Parking::default());
    let writer = space.write();
    let faults: Vec<_> = (0..2)
        .map(|_| {
            let (space, frames, env) = (space.clone(), frames.clone(), env.clone());
            thread::spawn(move || {
                let lookups = Cell::new(0);
                space.resolve_fault(&*env, true, FaultMode::Sleepable, |map| {
                    lookup(&space, map, BASE, true, &frames, &lookups)
                })
            })
        })
        .collect();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while env.parks.load(Ordering::SeqCst) < 2 && std::time::Instant::now() < deadline {
        thread::yield_now();
    }
    let parked = env.parks.load(Ordering::SeqCst);
    drop(writer);
    let ends: Vec<_> = faults.into_iter().map(|fault| fault.join().unwrap()).collect();
    assert_eq!(parked, 2, "both faults parked behind the change (ends {ends:?})");
    assert_eq!(ends, vec![Resolution::Resolved; 2]);
    assert_eq!(space.tables().leaves.len(), 1, "one frame backs the page");
    let installed = space.tables().leaves[&BASE].0;
    let returned = frames.returned.lock().unwrap().clone();
    assert!(returned.is_empty() || returned == vec![201 - installed], "a second frame, if taken, was handed back");
}
