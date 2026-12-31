//! What happens when memory runs out: the kernel ends the process that has the
//! most (`oom_score`), so that everything else goes on.
//!
//! A page fault asks for it (`end_a_process`) after reclaim and `swapd` did not
//! help it. The thread `oomd` does the work. The fault can come from a system
//! call that holds what the chosen process needs in order to exit, and can be
//! that process's own. One process is ended at a time, and the next is chosen
//! once the first has given its memory back.

use super::address_space::AddressSpace;
use super::anon_map;
use super::oom_score::{self, Requests, Row, Tried, LEAVING, SOON_NS};
use super::refused_call::{Memory, Then, Waited};
use crate::process::{Process, ProcessId, ProcessManager};
use crate::signal::constants::SIGKILL;
use crate::sync::{IrqSpinLock, Progress, ProgressEnd};
use crate::task::park::{self, WaitMode};
use crate::task::waitqueue::WaitQueue;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Moves when frames came free by the page daemon, `swapd`, or the end of an
/// address space. Set by `start`, as `TURNS` is.
static FREED: spin::Once<Progress> = spin::Once::new();
/// Move at the end of `oomd`'s turns with an even and with an odd number. So the
/// end of one turn wakes nobody who waits for the next.
static TURNS: spin::Once<[Progress; 2]> = spin::Once::new();
static WAKE: WaitQueue = WaitQueue::new();
/// No other lock is taken under this one.
static REQUESTS: IrqSpinLock<Requests> = IrqSpinLock::new(Requests::new());
/// The address space (`ProcessPageTable::address_space`) whose end `oomd` waits
/// for.
static ENDING: AtomicU64 = AtomicU64::new(0);
/// Whether `oomd` is in a turn.
static TURN: AtomicBool = AtomicBool::new(false);
static KILLS: AtomicU64 = AtomicU64::new(0);
/// Those of them that have given their memory back.
static ENDINGS: AtomicU64 = AtomicU64::new(0);
/// The turns that had to end a process and found none.
static NOBODY_LEFT: AtomicU64 = AtomicU64::new(0);
/// When a process was last asked for.
static ASKED: AtomicU64 = AtomicU64::new(0);
/// How long after that memory counts as on its way. A turn can let the one that
/// asked try once more, and no turn runs until it asks again. That ends with memory
/// for it or with a process that is ended.
const ASKED_LATELY_NS: u64 = 50_000_000;

/// The waiters that need no memory to wait with. Others look again after a pause.
const WAITERS: usize = 64;
/// How often a call that waits looks at what nobody is woken for (`Leaving`).
const LOOK_NS: u64 = 2_000_000;
/// How long a process that is being ended has to give its memory back before
/// the next one is chosen.
const MOST_TO_END_NS: u64 = 5_000_000_000;

/// Start `oomd`. Called once, before any user process exists.
pub fn start() {
    FREED.call_once(Progress::new).try_reserve(WAITERS);
    for turns in TURNS.call_once(|| [Progress::new(), Progress::new()]) {
        turns.try_reserve(WAITERS);
    }
    WAKE.try_reserve_waiters(1);
    crate::task::kthread::kthread_run(oomd, "oomd").expect("could not spawn the out-of-memory kernel thread");
}

/// What a thread waits on for memory to come free, and where it is now.
pub(crate) fn freed() -> Option<(&'static Progress, u64)> {
    let freed = FREED.get()?;
    Some((freed, freed.seq()))
}

/// Frames came free.
pub(crate) fn note_freed() {
    if let Some(freed) = FREED.get() {
        freed.advance();
    }
}

/// The address space `space` is gone, with its frames. The caller can hold any
/// lock that the scheduler path takes. Reclaim frees no address space, so none is an
/// allocation's.
pub(crate) fn note_gone(space: u64) {
    if ENDING.load(Ordering::SeqCst) == space {
        // Before `oomd` goes on: its next turn has to see it.
        ENDINGS.fetch_add(1, Ordering::SeqCst);
        let _ = ENDING.compare_exchange(space, 0, Ordering::SeqCst, Ordering::Relaxed);
    }
    if let Some(freed) = FREED.get() {
        freed.advance_deferred();
    }
}

/// Whether a request for one frame finds one.
fn finds_a_frame() -> bool {
    let Some(frame) = anon_map::user_frame() else { return false };
    let _ = super::frame_allocator::deallocate_leaf_frame(frame);
    true
}

/// Sleep until memory came free since `seen`, but not past `until`. Whether it
/// did. For a kernel thread, which no kill ends.
pub(crate) fn wait_for_freed((freed, seen): (&Progress, u64), until: u64) -> bool {
    while freed.seq() == seen {
        if now() >= until {
            return false;
        }
        if !matches!(freed.wait_past_by(seen, until), ProgressEnd::Advanced | ProgressEnd::Woken) {
            // There was no memory to wait with. Others get the CPU even so.
            park::retry_pause();
        }
    }
    true
}

/// How long a pass of `swapd` has for a system call that waits.
const PASS_NS: u64 = 1_000_000_000;

/// There was no memory for a request of `frames` frames. If a system call made
/// it, that call waits for memory when it fails (`call_again`). A request for so
/// much of the memory that waiting does not help is none of these.
#[cold]
pub(crate) fn note_refused(frames: usize) {
    let Some((_, seq)) = freed() else { return };
    if crate::per_cpu::in_irq_context() || frames as u64 > super::frame_allocator::present_frames() / 8 {
        return;
    }
    if let Some(call) = park::call() {
        call.refused(seq);
    }
}

/// How long a call looks for others to have memory given back when none is on its
/// way: a fault asks for a process to end soon after it found none.
const ASKED_SOON_NS: u64 = 10_000_000;

/// The current system call, or a step of it, failed for want of memory and has
/// changed nothing. What becomes of it. It is made again if the kernel refused it
/// memory, and not a limit of the caller. This waits until there can be some, from
/// reclaim, from `swapd`, or from a process that is being ended, for a limited time
/// or until a signal. It ends no process itself.
///
/// This is the one place where a request of a system call waits so: for the two
/// system call dispatchers, with `whole`, and for `with_memory`. A caller that may
/// not sleep is refused with a receipt.
#[cold]
#[inline(never)]
#[track_caller]
fn wait_for_call(whole: bool) -> Then {
    let (Some((freed, _)), Some(call)) = (freed(), park::call()) else { return Then::Fails };
    let kernel = &mut ForCall { freed, free: super::frame_allocator::memory_stats().free_frames };
    if whole { call.dispatch_again(kernel) } else { call.go_on(kernel) }
}

/// `wait_for_call` for the dispatchers, about a whole call that `syscall::again`
/// lists.
#[track_caller]
pub(crate) fn call_again() -> Then {
    wait_for_call(true)
}

/// An error that a step of a system call fails with.
pub(crate) trait StepError {
    fn number(&self) -> i32;
    fn from_number(number: i32) -> Self;
}

impl StepError for i32 {
    fn number(&self) -> i32 {
        *self
    }
    fn from_number(number: i32) -> Self {
        number
    }
}

impl StepError for u64 {
    fn number(&self) -> i32 {
        *self as i32
    }
    fn from_number(number: i32) -> Self {
        number as u64
    }
}

impl StepError for crate::fs::errno::Errno {
    fn number(&self) -> i32 {
        self.0
    }
    fn from_number(number: i32) -> Self {
        Self(number)
    }
}

impl StepError for crate::fs::vfs::WriteError {
    fn number(&self) -> i32 {
        self.errno().0
    }
    fn from_number(number: i32) -> Self {
        Self::Filesystem(crate::fs::errno::Errno(number))
    }
}

/// Do a step of the current system call, and wait for memory if it fails for want
/// of it: a call that is not to be made again as a whole, as it may have moved data
/// or waited, waits at the place of the request. A step that says ENOMEM or ENOBUFS
/// has changed nothing. The caller holds nothing that another thread needs in order
/// to give memory back. A signal ends the wait, with the error for that.
#[track_caller]
pub(crate) fn with_memory<T, E: StepError>(mut step: impl FnMut() -> Result<T, E>) -> Result<T, E> {
    let Some(call) = park::call() else { return step() };
    loop {
        call.begin_step();
        let changes = call.changes();
        let done = step();
        match &done {
            Err(error) if crate::syscall::again::no_memory(error.number() as u64) => {}
            _ => {
                call.step_done();
                return done;
            }
        }
        match wait_for_call(false) {
            Then::Again => assert_eq!(call.changes(), changes, "a step that has changed something is made again"),
            Then::Fails => return done,
            Then::Interrupted(error) => return Err(E::from_number(error)),
        }
    }
}

/// There was no memory for a place in a queue to wait in. Waits until there may be
/// some, and then the caller looks again at what it waits for. `error` when there is
/// none, or the error for a signal.
#[cold]
#[track_caller]
pub(crate) fn before_another_look(error: i32) -> Result<(), i32> {
    match wait_for_call(false) {
        Then::Again => Ok(()),
        Then::Fails => Err(error),
        Then::Interrupted(error) => Err(error),
    }
}

/// The current system call is not made again as a whole from here on: it has changed
/// something that it cannot undo, and may still fail for want of memory.
pub(crate) fn only_once() {
    if let Some(call) = park::call() {
        call.only_once();
    }
}

/// The current system call has changed a file, a descriptor, a name, a queue, or a
/// child. A testing build checks with this that no such call is made again.
#[inline]
pub(crate) fn note_changed() {
    #[cfg(any(debug_assertions, feature = "testing"))]
    if let Some(call) = park::call() {
        call.changed();
    }
}

/// It has undone the last of these.
#[inline]
pub(crate) fn note_undone() {
    #[cfg(any(debug_assertions, feature = "testing"))]
    if let Some(call) = park::call() {
        call.undone();
    }
}

struct ForCall {
    freed: &'static Progress,
    /// The fewest frames that were free since the wait began. The first of these were
    /// not enough, so only a frame beyond them has come free.
    free: usize,
}

impl Memory for ForCall {
    fn now(&mut self) -> u64 {
        now()
    }

    fn ends(&mut self) -> bool {
        park::kill_pending()
    }

    fn freed(&mut self) -> u64 {
        self.freed.seq()
    }

    fn is_coming(&mut self) -> bool {
        super::file_map::may_reclaim()
            || super::swap::ask(1, super::swap::ANY_ZONE).is_some()
            || TURN.load(Ordering::SeqCst)
            || REQUESTS.lock().waiting()
            || now().saturating_sub(ASKED.load(Ordering::SeqCst)) < ASKED_LATELY_NS
            || LEAVING.any()
            || memory_leaves()
    }

    fn wait(&mut self, seen: u64, coming: bool) -> Waited {
        if park::paging() || park::require_sleepable().is_err() {
            return Waited::Not;
        }
        let start = now();
        super::file_map::wake_page_daemon();
        if let Some((passes, at)) = super::swap::ask(1, super::swap::ANY_ZONE) {
            match passes.wait_past_unless_signaled(at, start + PASS_NS) {
                ProgressEnd::Interrupted(error) => return Waited::Interrupted(error),
                ProgressEnd::Killed => return Waited::Not,
                _ => {}
            }
        }
        // After a pass that freed nothing too: a process can be on its way out.
        let until = start + if coming { SOON_NS } else { ASKED_SOON_NS };
        loop {
            let leaving = LEAVING.any();
            match self.freed.wait_past_unless_signaled(seen, until.min(now() + LOOK_NS)) {
                ProgressEnd::Advanced | ProgressEnd::Woken => {}
                ProgressEnd::Interrupted(error) => return Waited::Interrupted(error),
                ProgressEnd::Killed | ProgressEnd::NotSleepable => return Waited::Not,
                ProgressEnd::NoMemory => park::retry_pause(),
            }
            if self.freed.seq() != seen || now() >= until {
                return Waited::Slept;
            }
            let free = super::frame_allocator::memory_stats().free_frames;
            if leaving && free > self.free && finds_a_frame() {
                // For `Call::go_on`, and for others that wait. This thread may
                // sleep, so it holds no lock that a wake takes.
                note_freed();
                return Waited::Slept;
            }
            self.free = self.free.min(free);
        }
    }
}

/// Whether a process is on its way out with memory that it has yet to give back.
fn memory_leaves() -> bool {
    let (queued, parked) = crate::task::process_task::reclaim_queue_lengths();
    queued + parked != 0
        || crate::process::with_process_manager(|manager| {
            manager.processes_from(ProcessId::new(0)).any(|(_, row)| {
                row.address_space.is_some()
                    && (row.exit_started || row.is_terminated() || row.signals.is_pending(SIGKILL))
            })
        })
        .unwrap_or(false)
}

/// The processes ended for their memory since boot (proc_vmstat(5) oom_kill).
pub(crate) fn kills() -> u64 {
    KILLS.load(Ordering::Relaxed)
}

/// `FaultEnv::endings`, and what a commit that insists counts from.
pub(crate) fn endings() -> u64 {
    ENDINGS.load(Ordering::SeqCst)
}

/// `FaultEnv::nobody_left`.
pub(crate) fn nobody_left() -> u64 {
    NOBODY_LEFT.load(Ordering::SeqCst)
}

/// `FaultEnv::end_a_process`. Also for a commit that swap waits for and that found
/// no memory twice: it does not wait here, and tries again when memory came free.
pub(crate) fn end_a_process(insist: Option<Tried>) -> Option<(&'static Progress, u64)> {
    let turns = TURNS.get()?;
    let asker = super::address_space::current_pid();
    ASKED.store(now(), Ordering::SeqCst);
    let end = {
        let mut requests = REQUESTS.lock();
        let turn = &turns[requests.ask(asker, insist) as usize % 2];
        // Under the lock: that turn has not begun.
        (turn, turn.seq())
    };
    WAKE.notify_all();
    Some(end)
}

/// The process that the system does not go on without.
fn first(manager: &ProcessManager) -> Option<u64> {
    manager.designated_init().map(ProcessId::as_u64)
}

/// Whether `pid` is that process. It is never ended for memory, neither as the
/// one with the most nor for a fault of its own.
pub(super) fn is_first(pid: u64) -> bool {
    crate::process::with_process_manager(|manager| first(manager) == Some(pid)).unwrap_or(false)
}

fn oomd() {
    // A kernel thread may start with interrupts masked, and this one sleeps.
    // SAFETY: the thread holds no lock.
    unsafe { crate::arch_enable_interrupts() };
    loop {
        let _ = park::wait(&WAKE, || REQUESTS.lock().waiting(), None, WaitMode::Uninterruptible);
        let Some(request) = ({
            let mut requests = REQUESTS.lock();
            let request = requests.take();
            // Under the lock, so that the request is seen in one place or the other.
            TURN.store(request.is_some(), Ordering::SeqCst);
            request
        }) else {
            continue;
        };
        if let Some(freed) = freed() {
            let tried = oom_score::turn(&mut Turn { asker: ProcessId::new(request.asker), freed }, request.insist);
            REQUESTS.lock().let_try(tried);
        }
        TURN.store(false, Ordering::SeqCst);
        if let Some(turns) = TURNS.get() {
            turns[request.number as usize % 2].advance();
        }
    }
}

fn now() -> u64 {
    crate::signal::monotonic_nanos()
}

/// A turn for a fault of `asker`. `freed` is from its start.
struct Turn {
    asker: ProcessId,
    freed: (&'static Progress, u64),
}

impl oom_score::Turn for Turn {
    fn now(&mut self) -> u64 {
        now()
    }

    fn finds_a_frame(&mut self) -> bool {
        finds_a_frame()
    }

    fn free(&mut self) -> u64 {
        super::frame_allocator::free_frames()
    }

    fn endings(&mut self) -> u64 {
        endings()
    }

    fn is_coming(&mut self) -> bool {
        // A process that is gone can still have its frames, `swapd` can be at
        // work, the page daemon can have yet to let go of what only the path cache
        // holds, and reclaim can have pages that no list shows. These come last: a
        // page that took the last slot of swap was counted before.
        let (queued, parked) = crate::task::process_task::reclaim_queue_lengths();
        queued + parked != 0
            || super::swap::ask(1, super::swap::ANY_ZONE).is_some()
            || super::file_map::page_daemon_looks()
            || LEAVING.any()
    }

    fn came_free(&mut self) -> bool {
        self.freed.0.seq() != self.freed.1
    }

    fn pause(&mut self) {
        // On the thread's own timer: this needs no memory.
        park::retry_pause();
    }

    fn end_one(&mut self) -> bool {
        let total = total_pages();
        let victim = oom_score::choose(|from| next_row(from, total));
        match &victim {
            Some(victim) => end(victim, self.asker),
            None => {
                NOBODY_LEFT.fetch_add(1, Ordering::SeqCst);
            }
        }
        victim.is_some()
    }
}

/// The memory of a process, by identity.
#[derive(Clone)]
struct Space(Arc<AddressSpace>);

impl PartialEq for Space {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// `look` at the row of `pid`.
fn with_row<R>(pid: ProcessId, look: impl FnOnce(&Process) -> R) -> Option<R> {
    crate::process::with_process_manager(|manager| manager.get_process(pid).map(look)).flatten()
}

/// The pages of memory and swap.
fn total_pages() -> u64 {
    super::frame_allocator::memory_stats().total_bytes / 4096 + super::swap::totals().total
}

/// The pages `space` has in memory, in swap, and as page tables. None when it
/// has none left, or is being ended.
fn pages(space: &AddressSpace) -> Option<u64> {
    let tables = space.tables();
    let table = tables.table.as_deref().filter(|_| !tables.oom_chosen)?;
    Some(table.resident.pages + table.swapped.pages() + table.table_frames() as u64)
}

/// The first row from `from` up that has memory, for `oom_score::choose`.
fn next_row(from: u64, total: u64) -> Option<Row<Space>> {
    let (id, process, adj, space) = crate::process::with_process_manager(|manager| {
        let init = first(manager);
        manager.processes_from(ProcessId::new(from)).find_map(|(id, row)| {
            let space = row.address_space.clone()?;
            let process = row.thread_group_id.unwrap_or(id.as_u64());
            let adj = if init == Some(process) { -1000 } else { row.oom_score_adj.value };
            Some((id.as_u64(), process, adj, space))
        })
    })
    .flatten()?;
    // The locks are taken one after the other: the last reference to a space
    // must not go under the process table's.
    let points = pages(&space).and_then(|pages| oom_score::points(pages, adj, total));
    Some(Row { id, process, space: Space(space), points })
}

/// What `/proc/<pid>/oom_score` shows. None without such a process.
pub(crate) fn score(pid: u64) -> Option<u64> {
    let (adj, space) =
        with_row(ProcessId::new(pid), |row| (row.oom_score_adj.value, row.address_space.clone()))?;
    let total = total_pages();
    let points = space.and_then(|space| pages(&space)).and_then(|pages| oom_score::points(pages, adj, total));
    Some(oom_score::shown(points, total))
}

/// A process's command name, user, and adjustment, for the log.
struct Named {
    name: crate::process::comm::Comm,
    uid: u32,
    adj: i16,
}

impl Named {
    fn of(pid: ProcessId) -> Option<Self> {
        with_row(pid, |row| {
            Self { name: row.comm, uid: row.cred.uid.number(), adj: row.oom_score_adj.value }
        })
    }

    fn name(&self) -> &str {
        core::str::from_utf8(self.name.as_bytes()).unwrap_or("?")
    }
}

/// End `victim`, and wait until its memory is free.
fn end(victim: &Row<Space>, asker: ProcessId) {
    let space = &victim.space.0;
    let mapped = space.fault_mapping().map_or(0, |mapping| mapping.vmas.bytes() + mapping.image_size);
    let (memory, swapped, own_tables, ending) = {
        let mut tables = space.tables();
        // It can have ended since it was chosen.
        let Some(table) = tables.table.as_deref() else { return };
        let ending = table.address_space();
        let sizes = (table.resident.pages, table.swapped.pages(), table.table_frames() as u64, ending);
        tables.oom_chosen = true;
        // Under the lock: the table goes later, and `note_gone` says so.
        ENDING.store(ending, Ordering::SeqCst);
        sizes
    };
    if let Some(asker) = Named::of(asker) {
        log::warn!("{} invoked oom-killer: order=0, oom_score_adj={}", asker.name(), asker.adj);
    }
    if let Some(named) = Named::of(ProcessId::new(victim.process)) {
        log::error!(
            "Out of memory: Killed process {} ({}) total-vm:{}kB, rss:{}kB, swap:{}kB, UID:{} pgtables:{}kB oom_score_adj:{}",
            victim.process,
            named.name(),
            mapped / 1024,
            memory * 4,
            swapped * 4,
            named.uid,
            own_tables * 4,
            named.adj,
        );
    }
    KILLS.fetch_add(1, Ordering::Relaxed);
    // Each process that shares the memory has to go for it to come free.
    let (mut from, mut last) = (0, 0);
    while let Some(row) = next_row(from, 0) {
        from = row.id + 1;
        if row.space == victim.space && row.process != last {
            last = row.process;
            crate::syscall::signal::signal_process_from_kernel(ProcessId::new(row.process), SIGKILL);
        }
    }
    let until = now() + MOST_TO_END_NS;
    while let Some(freed) = freed() {
        if ENDING.load(Ordering::SeqCst) != ending || !wait_for_freed(freed, until) {
            break;
        }
    }
}
