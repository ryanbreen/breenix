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
use super::oom_score::{self, Requests, Row, Tried};
use super::refused_call::Memory;
use crate::process::{Process, ProcessId, ProcessManager};
use crate::signal::constants::SIGKILL;
use crate::sync::{IrqSpinLock, Progress, ProgressEnd};
use crate::task::park::{self, WaitMode};
use crate::task::waitqueue::WaitQueue;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicU64, Ordering};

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
static KILLS: AtomicU64 = AtomicU64::new(0);
/// Those of them that have given their memory back.
static ENDINGS: AtomicU64 = AtomicU64::new(0);

/// The waiters that need no memory to wait with. Others look again after a pause.
const WAITERS: usize = 64;
/// How long memory that is on its way has to come free.
const SOON_NS: u64 = 200_000_000;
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
/// lock.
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

/// The current system call failed for want of memory. Whether to make it once
/// more: when the kernel refused it memory, and not a limit of the caller. This
/// waits until there can be some, from reclaim, from `swapd`, or from a process
/// that is being ended, for a limited time or until a kill. It ends no process
/// itself.
///
/// This is the one place where a request of a system call waits so, and only the
/// two system call dispatchers call it. No lock is held there, and the thread does
/// not page. A caller that may not sleep is refused with a receipt.
#[cold]
#[inline(never)]
#[track_caller]
pub(crate) fn call_again() -> bool {
    let Some((freed, _)) = freed() else { return false };
    park::call().is_some_and(|call| call.go_on(&mut ForCall(freed)))
}

struct ForCall(&'static Progress);

impl Memory for ForCall {
    fn now(&mut self) -> u64 {
        now()
    }

    fn ends(&mut self) -> bool {
        park::kill_pending()
    }

    fn freed(&mut self) -> u64 {
        self.0.seq()
    }

    fn wait(&mut self, seen: u64) -> bool {
        if park::paging() || park::require_sleepable().is_err() {
            return false;
        }
        let start = now();
        super::file_map::wake_page_daemon();
        if let Some((passes, at)) = super::swap::ask(1, super::swap::ANY_ZONE) {
            if passes.wait_past_by(at, start + PASS_NS) == ProgressEnd::Killed {
                return false;
            }
        }
        // After a pass that freed nothing too: a process can be on its way out.
        match self.0.wait_past_by(seen, start + SOON_NS) {
            ProgressEnd::Advanced | ProgressEnd::Woken => true,
            ProgressEnd::Killed | ProgressEnd::NotSleepable => false,
            ProgressEnd::NoMemory => {
                park::retry_pause();
                true
            }
        }
    }
}

/// The processes ended for their memory since boot (proc_vmstat(5) oom_kill).
pub(crate) fn kills() -> u64 {
    KILLS.load(Ordering::Relaxed)
}

/// `FaultEnv::endings`, and what a commit that insists counts from.
pub(crate) fn endings() -> u64 {
    ENDINGS.load(Ordering::SeqCst)
}

/// `FaultEnv::end_a_process`. Also for a commit that swap waits for and that found
/// no memory twice: it does not wait here, and tries again when memory came free.
pub(crate) fn end_a_process(insist: Option<Tried>) -> Option<(&'static Progress, u64)> {
    let turns = TURNS.get()?;
    let asker = super::address_space::current_pid();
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
        let Some(request) = REQUESTS.lock().take() else { continue };
        if let Some(freed) = freed() {
            oom_score::turn(&mut Turn { asker: ProcessId::new(request.asker), freed }, request.insist);
        }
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
    fn finds_a_frame(&mut self) -> bool {
        let Some(frame) = anon_map::user_frame() else { return false };
        let _ = super::frame_allocator::deallocate_leaf_frame(frame);
        true
    }

    fn free(&mut self) -> u64 {
        super::frame_allocator::free_frames()
    }

    fn endings(&mut self) -> u64 {
        endings()
    }

    fn is_coming(&mut self) -> bool {
        // A process that is gone can still have its frames, and `swapd` can be
        // at work.
        let (queued, parked) = crate::task::process_task::reclaim_queue_lengths();
        queued + parked != 0 || super::swap::ask(1, super::swap::ANY_ZONE).is_some()
    }

    fn wait(&mut self) -> bool {
        wait_for_freed(self.freed, now() + SOON_NS)
    }

    fn end_one(&mut self) -> bool {
        let total = total_pages();
        let victim = oom_score::choose(|from| next_row(from, total));
        if let Some(victim) = &victim {
            end(victim, self.asker);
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
            Self { name: row.comm, uid: row.cred.uid, adj: row.oom_score_adj.value }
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
