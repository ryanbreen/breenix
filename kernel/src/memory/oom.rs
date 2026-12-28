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
use super::oom_score::{self, Row};
use crate::process::{Process, ProcessId, ProcessManager};
use crate::signal::constants::SIGKILL;
use crate::sync::{Progress, ProgressEnd};
use crate::task::park::{self, WaitMode};
use crate::task::waitqueue::WaitQueue;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Moves when frames came free by the page daemon, `swapd`, or the end of an
/// address space. Set by `start`, as `TURNS` is.
static FREED: spin::Once<Progress> = spin::Once::new();
/// Moves at the end of each of `oomd`'s turns.
static TURNS: spin::Once<Progress> = spin::Once::new();
static WAKE: WaitQueue = WaitQueue::new();
/// The process that asked last, for the log. 0 when none waits.
static ASKER: AtomicU64 = AtomicU64::new(0);
static INSIST: AtomicBool = AtomicBool::new(false);
/// The address space (`ProcessPageTable::address_space`) whose end `oomd` waits
/// for.
static ENDING: AtomicU64 = AtomicU64::new(0);
static KILLS: AtomicU64 = AtomicU64::new(0);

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
    TURNS.call_once(Progress::new).try_reserve(WAITERS);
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
    let _ = ENDING.compare_exchange(space, 0, Ordering::SeqCst, Ordering::Relaxed);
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

/// The processes ended for their memory since boot (proc_vmstat(5) oom_kill).
pub(crate) fn kills() -> u64 {
    KILLS.load(Ordering::Relaxed)
}

/// `FaultEnv::end_a_process`.
pub(super) fn end_a_process(insist: bool) -> Option<(&'static Progress, u64)> {
    let turns = TURNS.get()?;
    let asker = super::address_space::current_pid();
    // Read before the request: the turn that sees the request ends later.
    let seen = turns.seq();
    INSIST.fetch_or(insist, Ordering::SeqCst);
    ASKER.store(asker.max(1), Ordering::SeqCst);
    WAKE.notify_all();
    Some((turns, seen))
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
        let _ = park::wait(&WAKE, || ASKER.load(Ordering::SeqCst) != 0, None, WaitMode::Uninterruptible);
        let asker = ASKER.swap(0, Ordering::SeqCst);
        if asker == 0 {
            continue;
        }
        let insist = INSIST.swap(false, Ordering::SeqCst);
        if let Some(freed) = freed() {
            oom_score::turn(&mut Turn { asker: ProcessId::new(asker), freed }, insist);
        }
        if let Some(turns) = TURNS.get() {
            turns.advance();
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

    fn headroom(&mut self) -> u64 {
        super::frame_allocator::fault_ahead_headroom()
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
    name: [u8; 15],
    uid: u32,
    adj: i16,
}

impl Named {
    fn of(pid: ProcessId) -> Option<Self> {
        with_row(pid, |row| {
            let mut name = [0; 15];
            let from = crate::fs::procfs::command_name(&row.name).as_bytes();
            name[..from.len()].copy_from_slice(from);
            Self { name, uid: row.cred.uid, adj: row.oom_score_adj.value }
        })
    }

    fn name(&self) -> &str {
        let end = self.name.iter().position(|&byte| byte == 0).unwrap_or(self.name.len());
        core::str::from_utf8(&self.name[..end]).unwrap_or("?")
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
