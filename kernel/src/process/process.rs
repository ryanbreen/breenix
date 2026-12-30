//! Process structure and lifecycle

use super::child_list::ChildList;
use crate::fs::attrs::Kuid;
use crate::ipc::FdTable;
#[cfg(not(target_arch = "x86_64"))]
use crate::memory::arch_stub::VirtAddr;
use crate::memory::process_memory::ProcessPageTable;
use crate::signal::SignalState;
use crate::task::thread::Thread;
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
#[cfg(target_arch = "x86_64")]
use x86_64::VirtAddr;

/// Info about a framebuffer mmap'd into a process's address space.
/// The user buffer is a compact pane buffer (no cross-pane padding).
#[derive(Debug, Clone, Copy)]
pub struct FbMmapInfo {
    /// Userspace virtual address of the mapping
    pub user_addr: u64,
    /// Width in pixels: the whole screen for the display owner, else the left half.
    /// The pane starts at x 0.
    pub width: usize,
    /// Height in pixels
    pub height: usize,
    /// User buffer stride in bytes (width * bpp, compact)
    pub user_stride: usize,
    /// Bytes per pixel
    pub bpp: usize,
    /// Total mapping size in bytes (page-aligned)
    pub mapping_size: u64,
    /// Mapped as the display owner (the whole screen). Draws through it are
    /// refused once another process has taken the display.
    pub whole_screen: bool,
}

/// Process ID type
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ProcessId(u64);

impl ProcessId {
    pub const fn new(id: u64) -> Self {
        ProcessId(id)
    }

    pub fn as_u64(self) -> u64 {
        self.0
    }
}

/// What a process asked for about the ends of its relatives: to adopt orphans, and
/// a signal when its parent ends. It belongs to the process, shared by its thread
/// rows. Exec keeps this state; a fork gets a fresh, clear state (prctl(2)).
pub struct ReaperState {
    shared: alloc::sync::Arc<Relatives>,
}

struct Relatives {
    child_subreaper: core::sync::atomic::AtomicBool,
    /// PR_SET_PDEATHSIG(2const), 0 for none.
    death_signal: core::sync::atomic::AtomicU32,
    /// PROCESS_MANAGER is held at each use, so nobody waits for this lock.
    parent_deaths: crate::sync::SpinLock<ParentDeaths>,
}

/// The signals owed for the parents that ended, the oldest first: each the signal,
/// and the parent's process and real user IDs. An exit cannot be refused memory
/// (E1-13b), so one has its room here, and a later one that is refused it is counted in
/// `nameless` (signal 1 is the first), without the parent's IDs. signal(7): a real-time
/// signal is queued as often as it is sent, and a standard one that is pending already is
/// not sent again, so of those one is counted.
struct ParentDeaths {
    first: Option<ParentDeath>,
    later: alloc::collections::VecDeque<ParentDeath>,
    nameless: [u16; 64],
}

/// A signal, and the process and the real user of the parent that it is for.
pub type ParentDeath = (u32, ProcessId, Kuid);

impl ReaperState {
    /// A new process's clear state, refused before the process is published
    /// when it cannot be allocated (E1-13).
    pub fn try_new_process() -> Result<Self, alloc::alloc::AllocError> {
        Ok(Self { shared: alloc::sync::Arc::try_new(Relatives {
            child_subreaper: Default::default(),
            death_signal: Default::default(),
            parent_deaths: crate::sync::SpinLock::new(ParentDeaths {
                first: None,
                later: Default::default(),
                nameless: [0; 64],
            }),
        })? })
    }

    pub fn try_fork_child(&self) -> Result<Self, alloc::alloc::AllocError> {
        Self::try_new_process()
    }

    pub fn share_thread(&self) -> Self {
        Self { shared: self.shared.clone() }
    }

    /// Whether both rows are threads of one process.
    pub fn same_process(&self, other: &Self) -> bool {
        alloc::sync::Arc::ptr_eq(&self.shared, &other.shared)
    }

    pub fn death_signal(&self) -> u32 {
        self.shared.death_signal.load(core::sync::atomic::Ordering::Relaxed)
    }

    pub fn set_death_signal(&self, signal: u32) {
        self.shared.death_signal.store(signal, core::sync::atomic::Ordering::Relaxed);
    }

    /// The parent, process `pid` of real user `uid`, has ended: the process is owed the
    /// signal that it asks for now, if any, whatever it asks for later.
    pub fn parent_ended(&self, pid: ProcessId, uid: Kuid) {
        let signal = self.death_signal();
        if signal == 0 {
            return;
        }
        let mut deaths = self.shared.parent_deaths.lock();
        if deaths.first.is_none() {
            deaths.first = Some((signal, pid, uid));
        } else if deaths.later.try_reserve(1).is_ok() {
            deaths.later.push_back((signal, pid, uid));
        } else {
            let owed = &mut deaths.nameless[signal as usize - 1];
            *owed = if signal < 32 { 1 } else { owed.saturating_add(1) };
        }
    }

    /// The oldest signal owed for the end of a parent, and that parent's process and
    /// real user IDs, which are 0 where no memory was left for them. Each is owed once.
    pub fn take_parent_death(&self) -> Option<ParentDeath> {
        let mut deaths = self.shared.parent_deaths.lock();
        if let Some(death) = deaths.first.take() {
            deaths.first = deaths.later.pop_front();
            return Some(death);
        }
        let index = deaths.nameless.iter().position(|&owed| owed != 0)?;
        deaths.nameless[index] -= 1;
        Some((index as u32 + 1, ProcessId::new(0), Kuid::ROOT))
    }

    pub fn is_subreaper(&self) -> bool {
        self.shared.child_subreaper.load(core::sync::atomic::Ordering::Relaxed)
    }

    pub fn set_subreaper(&self, enabled: bool) {
        self.shared.child_subreaper.store(enabled, core::sync::atomic::Ordering::Relaxed);
    }
}

/// Choose the nearest live subreaper, walking from the exiting row's parent.
/// `ancestor` supplies (parent, live, subreaper). Missing ancestry falls back
/// to init; the row-count bound also terminates a malformed ancestry cycle.
pub fn select_child_reaper(
    mut parent: Option<ProcessId>,
    init: Option<ProcessId>,
    row_count: usize,
    mut ancestor: impl FnMut(ProcessId) -> Option<(Option<ProcessId>, bool, bool)>,
) -> Option<ProcessId> {
    for _ in 0..row_count {
        let Some(pid) = parent else { break };
        let Some((next, live, subreaper)) = ancestor(pid) else { break };
        if live && subreaper {
            return Some(pid);
        }
        parent = next;
    }
    init
}

/// What a row's new parent is still owed (`ProcessManager::mark_adopted`), the
/// least first.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Adopted {
    /// Nothing.
    #[default]
    Settled,
    /// A wake: a thread may be asleep in a wait that finds this row only now.
    Unseen,
    /// The end of this process: only the parent that is gone was told of it, or it came
    /// as the last other process of its PID namespace was reaped.
    Untold,
    /// The same, and the parent declined zombies then. It is
    /// reaped with the word of its end, and no wait finds it until then.
    Declined,
}

/// How far the end of a PID namespace has come, which its first process's end is
/// (pid_namespaces(7)): "the kernel terminates all of the processes in the namespace
/// via a SIGKILL signal", and the first one is waited for once they have been reaped.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Members {
    /// The first process runs, or there is nobody to send it to.
    #[default]
    Free,
    /// They are still to be sent SIGKILL (`ProcessManager::take_namespace_end`).
    Doomed,
}

/// Process state
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessState {
    /// Process is being created
    Creating,
    /// Process is ready to run
    Ready,
    /// Process is currently running
    Running,
    /// Process is blocked waiting for something
    Blocked,
    /// Process has terminated
    Terminated(i32), // exit code
}

/// A stop or continue a parent has not yet collected with `waitpid`
/// (`WUNTRACED`, `WCONTINUED`) or `waitid` (`WSTOPPED`, `WCONTINUED`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobReport {
    /// Stopped by the default action of this signal.
    Stopped(u32),
    /// Continued by SIGCONT.
    Continued,
}

/// Job-control state of one row. `stopped` is kept on every row of a thread
/// group, since each row's thread is held on its own; `report` and
/// `report_owed` live on the group's leader, the row its parent waits for.
/// Serialized by the process-manager lock.
#[derive(Debug, Clone, Copy, Default)]
pub struct JobControl {
    /// The signal that stopped the process, while it is stopped.
    pub stopped: Option<u32>,
    /// The latest stop or continue, until a wait reports it.
    pub report: Option<JobReport>,
    /// The stop has been taken but a thread of the group may still be running
    /// in user mode on another CPU; the parent is told once none is.
    pub report_owed: bool,
    /// This row's thread was blocked by the stop on its way to user mode, and
    /// SIGCONT makes it ready again. A thread stopped while it waits in a
    /// syscall is not parked: that wait goes on, and the thread is held at the
    /// syscall's return.
    pub parked: bool,
    /// An exit left this row's process group, the one named, orphaned with a
    /// stopped member, and the group has not yet been sent SIGHUP and
    /// SIGCONT. Each member of the group carries the mark, so a member that
    /// exits or changes group before the signals are sent leaves it on the
    /// others (`ProcessManager::take_orphaned_group`, E1-13b). Only a member
    /// carries it: a row removed, reaped into a tombstone or moved to another
    /// group gives up its mark, and when it was the last to carry it the
    /// members then in the group are marked
    /// (`ProcessManager::hand_on_orphan_hangup`).
    pub orphan_hangup: Option<ProcessId>,
    /// This row's exit has looked for the groups it orphans
    /// (`ProcessManager::mark_groups_orphaned_by_exit`), which it does once.
    pub orphans_sought: bool,
}

/// Where the row sits in the reap/tombstone lifetime.
///
/// P6a deviation **D-1**: `RowState` is a *derived accessor* over the facts the
/// row already carries — `state`, `reaped` — and never a stored field. A second
/// stored copy of "has this row terminated" would be a second authority, and
/// `Process::is_terminated()` (which `ProcessManager::any_live_root_matches`
/// relies on to keep the two-event join from deadlocking against RootProof) is
/// itself derived from this accessor, so the two cannot disagree. It also keeps
/// the join off `OPAQUE_THREAD_STATE_STORES`: there is no `row.state = computed`
/// store for a raw write to launder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowState {
    /// The row has not terminated.
    Live,
    /// Terminated, not yet reaped: `waitpid` must still be able to collect it.
    Zombie,
    /// Terminated and reaped: invisible to every live-process query.
    Tombstone,
}

/// Phase-2 exit-obligation state. The PM lock is the sole serializer for
/// every transition; later teardown phases extend this exact shape rather
/// than upgrading a boolean in place.
#[derive(Clone, Copy)]
pub(crate) enum ExitObligationState {
    Absent,
    Pending,
    Claimed { claimer: u64, fence: ExitClaimFence },
    Completed,
}

#[derive(Clone, Copy)]
pub(crate) struct ExitClaimFence {
    #[cfg(target_arch = "aarch64")]
    retirement: crate::task::scheduler::RetirementFence,
}

impl ExitClaimFence {
    fn capture() -> Self {
        Self {
            #[cfg(target_arch = "aarch64")]
            retirement: crate::task::scheduler::retirement_grace_target(),
        }
    }
}

/// P2's durable notification seed: SIGCHLD is a class-A obligation completed
/// with its PM-owned effect, while Report uses T1/T2/T3 around the unchanged
/// `btrt::on_process_exit` effect outside PM. T4 intentionally does not exist.
pub(crate) struct ExitNotificationObligations {
    pub(crate) sigchld: ExitObligationState,
    report: ExitObligationState,
}

impl ExitNotificationObligations {
    const fn new() -> Self {
        Self {
            sigchld: ExitObligationState::Absent,
            report: ExitObligationState::Absent,
        }
    }

    /// T1: create each obligation exactly once, on the first exit commit.
    pub(crate) fn seed(&mut self) {
        if matches!(self.sigchld, ExitObligationState::Absent) {
            self.sigchld = ExitObligationState::Pending;
        }
        if matches!(self.report, ExitObligationState::Absent) {
            self.report = ExitObligationState::Pending;
        }
    }

    /// Class-A T2.3: the caller performs the SIGCHLD effect in the same PM
    /// acquisition before marking the obligation complete.
    pub(crate) fn complete_sigchld(&mut self) {
        if matches!(self.sigchld, ExitObligationState::Pending) {
            self.sigchld = ExitObligationState::Completed;
        }
    }

    /// T2: claim the report effect under PM. Exactly one competing exit path
    /// can observe Pending and become the sole redeemer.
    pub(crate) fn claim_report(&mut self, claimer: u64) -> bool {
        if !matches!(self.report, ExitObligationState::Pending) {
            return false;
        }
        self.report = ExitObligationState::Claimed {
            claimer,
            fence: ExitClaimFence::capture(),
        };
        true
    }

    /// T3: only the path that claimed the report may complete it, under a
    /// fresh PM acquisition after the effect ran outside PM.
    pub(crate) fn complete_report(&mut self, claimer: u64) {
        match self.report {
            ExitObligationState::Claimed {
                claimer: owner,
                fence,
            } if owner == claimer => {
                #[cfg(target_arch = "aarch64")]
                let _claim_fence = fence.retirement;
                #[cfg(not(target_arch = "aarch64"))]
                let _claim_fence = fence;
                self.report = ExitObligationState::Completed;
            }
            ExitObligationState::Claimed { .. } => {
                crate::trace_count!(crate::tracing::providers::teardown::LEDGER_CLAIM_MISMATCH);
            }
            _ => {}
        }
    }
}

/// A process's name copied onto the stack for a log line, for paths that
/// cannot be refused memory (an exit, E1-13b): cloning the row's `String`
/// allocates. A name longer than `LogName::CAPACITY` bytes is cut at the last
/// character boundary that fits.
#[derive(Clone, Copy)]
pub struct LogName {
    bytes: [u8; LogName::CAPACITY],
    len: usize,
}

impl LogName {
    pub const CAPACITY: usize = 64;

    pub fn of(name: &str) -> Self {
        let mut len = name.len().min(Self::CAPACITY);
        while !name.is_char_boundary(len) {
            len -= 1;
        }
        let mut bytes = [0; Self::CAPACITY];
        bytes[..len].copy_from_slice(&name.as_bytes()[..len]);
        Self { bytes, len }
    }
}

impl core::fmt::Display for LogName {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(core::str::from_utf8(&self.bytes[..self.len]).unwrap_or(""))
    }
}

/// Retirement receipts outstanding, summed over the rows: the sum that
/// `ProcessManager::outstanding_retirement_receipts` takes under PM, kept as
/// one count so `/proc/breenix/reclaim` reads it without PM or a census. It
/// moves only beside a row's `retirement_receipts` and when a row still
/// counting receipts is dropped, so it equals that sum over the `Process` values
/// in existence. A settle stores after the drain freed the receipt's frames
/// (Release), so a reader that loads 0 (Acquire) sees them freed.
static RETIREMENT_RECEIPTS_OUTSTANDING: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);

/// Retirement receipts not yet settled, summed over the rows (`reclaim outstanding`).
pub(crate) fn retirement_receipts_outstanding() -> u64 {
    RETIREMENT_RECEIPTS_OUTSTANDING.load(core::sync::atomic::Ordering::Acquire)
}

/// What exec put at the top of a new stack: the argument strings, the
/// environment's after them, and below both the auxiliary vector.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct StartArea {
    /// The address of the first argument.
    pub strings: u64,
    /// The bytes of the arguments, and of the environment, each with its NUL.
    pub args: u64,
    pub env: u64,
    /// The address of the auxiliary vector, which ends with AT_NULL below `strings`.
    pub auxv: u64,
}

/// A process represents a running program and an address-space owner.
pub struct Process {
    pub reaper: ReaperState,
    pub limits: alloc::sync::Arc<super::limits::Limits>,
    /// Unique process identifier
    #[allow(dead_code)]
    pub id: ProcessId,

    /// Forked and has not exec'd since. Such a child carries its parent's
    /// name; exit accounting still tells it apart.
    pub forked_without_exec: bool,

    /// Process group ID (for job control)
    /// By default, a process's pgid equals its pid when created
    pub pgid: ProcessId,

    /// Session ID (for session management)
    /// A session is a collection of process groups, typically associated with
    /// a controlling terminal. Initially set to pid on process creation.
    pub sid: ProcessId,

    /// Controlling terminal of the process's session, held on every row of a
    /// thread group. Fork and clone copy it with the session (`ctty::inherit`).
    pub ctty: Option<crate::tty::ctty::TtyId>,

    /// User and group IDs and supplementary groups.
    pub cred: super::credentials::ProcessCredentials,
    /// Nice value, -20 (most favoured) to 19. Reported and inherited; the
    /// scheduler does not yet weigh it.
    pub nice: i8,
    /// proc_pid_oom_score_adj(5), which `memory::oom` weighs. The rows of a
    /// thread group hold one value, and fork copies it.
    pub oom_score_adj: crate::fs::procfs::oom_score_adj::Adj,
    /// The execution domain, personality(2) (`process::persona`). The rows of
    /// a thread group hold one value; fork, clone, and spawn copy it, and exec
    /// keeps it.
    pub persona: u32,
    /// The login-session tag (`docs/users/login.md`), 0 without one. Only root
    /// sets it; fork, clone, and spawn copy it, exec and setsid keep it, and
    /// the rows of a thread group hold one value. Root can signal each
    /// process that holds a tag in one call (`syscall::prctl`).
    pub login_tag: u64,
    /// One row per thread, including CLONE_THREAD. A value of 0 follows nice.
    /// K19 reports this value without weighting block requests yet.
    pub ioprio: u16,
    /// CPU time charged by this process's threads and by the children it has
    /// waited for, shared by a thread group.
    pub cpu: alloc::sync::Arc<crate::task::thread::CpuAccount>,
    /// Current working directory, shared by the threads of a process. Its
    /// pathname is derived from the directory.
    pub cwd: crate::fs::namei::SharedWorkingDir,
    /// The mount, UTS, and IPC namespaces, of the row alone: threads can be in
    /// different ones. Fork, clone, and spawn copy them, and exec keeps them.
    pub namespaces: super::namespaces::Namespaces,
    /// The PID namespace the row is in, for good.
    pub pid_ns: super::pid_ns::PidNs,
    /// What names its process there after its end, and None in the first one.
    pub names: Option<alloc::sync::Arc<super::pid_ns::Names>>,
    /// Of the first process of a created PID namespace: what its end does to the others.
    pub members: Members,

    /// Process name (for debugging)
    pub name: String,

    /// The name of the row's task, as /proc and prctl(2) show it.
    pub comm: super::comm::Comm,

    /// The file the process runs, shared across fork, replaced only on exec
    /// commit, and released at the exit. None for an image that is in no file.
    pub exe: Option<alloc::sync::Arc<crate::fs::vfs::exec::Executable>>,

    /// The arguments of the program's exec, each ending in a NUL byte, as
    /// /proc/[pid]/cmdline reports them. Shared across fork and replaced on
    /// exec commit; None for an image the kernel loaded without arguments.
    pub cmdline: Option<alloc::sync::Arc<alloc::vec::Vec<u8>>>,

    /// Where exec wrote what the program starts with in the process's memory.
    /// /proc/[pid]/cmdline reads the arguments from there, so a program that
    /// rewrites its argv shows the new bytes.
    pub cmdline_area: Option<StartArea>,

    /// Milliseconds after boot at which the process was created. Exec keeps it.
    pub start_ms: u64,

    /// Current state
    pub state: ProcessState,

    /// Entry point address
    pub entry_point: VirtAddr,

    /// Main thread of the process
    pub main_thread: Option<Thread>,

    /// Additional threads (for future multi-threading support)
    #[allow(dead_code)]
    pub threads: Vec<u64>, // Thread IDs

    /// Parent process ID (if any)
    pub parent: Option<ProcessId>,

    /// Child processes
    pub children: ChildList,

    /// Exit code (if terminated)
    pub exit_code: Option<i32>,

    /// The reap half of the two-event join: `(reaper, status)`, written exactly
    /// once by `claim_reap` under the process-manager lock. Deliberately private
    /// — the only writer is the join's own claim, so no raw field store can
    /// launder a row into a tombstone.
    reaped: Option<(ProcessId, i32)>,

    /// The retirement half of the two-event join, latched exactly once when this
    /// row's last outstanding retirement obligation ends. Private for the same
    /// reason `reaped` is.
    retired: bool,

    /// Retirement receipts created for this row and not yet settled.
    ///
    /// P6a condition **C4**: `retired` is a per-row latch but retirement is a
    /// per-*receipt* event, and the 1:1 mapping holds only incidentally today.
    /// Counting the outstanding receipts keys the latch on this row's own
    /// obligations: a second receipt naming the same row leaves the count at one
    /// after the first `record_reclaim`, so the join refuses to remove the row
    /// while an obligation is still outstanding. Fail-closed — a counted
    /// tombstone beats freeing a row out from under a live receipt.
    retirement_receipts: u32,

    /// Durable P2 notification state, serialized exclusively by the PM lock.
    pub(crate) exit_notifications: ExitNotificationObligations,

    /// The address space this row runs on, shared with its CLONE_VM siblings
    /// (`memory::address_space`). The row's reference is for teardown and
    /// /proc; its thread holds its own. Empty once the row's exit released it.
    pub address_space: Option<alloc::sync::Arc<crate::memory::address_space::AddressSpace>>,

    /// Signal handling state (pending, blocked, handlers)
    pub signals: SignalState,

    /// File descriptor table for this process
    pub fd_table: FdTable,

    /// Blocking FIFO opens of this row's thread that hold a reader or writer
    /// reference but no descriptor yet. `exit_process_and_retire` gives them
    /// back, since a SIGKILL does not return the parked opener through its
    /// open. See `PendingFifoOpen`.
    pub pending_fifo_opens: Vec<crate::ipc::fifo::PendingFifoOpen>,

    /// The status the whole process is ending with, once something has ended
    /// it: exit_group, a signal that is fatal to it, or an exec by another of
    /// its threads. The first to end it sets it (`claim_kill_locked`,
    /// `mark_group_peer`). A row's death by the SIGKILL that follows reports
    /// this status (`signal_death_exit_code`), and until then the row makes
    /// no thread or child and changes no credentials.
    pub group_end_status: Option<i32>,

    /// Another thread of this row's process is exec'ing and killed this row
    /// so that it can run its new image (`terminate_peers_for_exec`). The
    /// row's death, whatever ends it, does not end the rest of its thread
    /// group as a fatal signal's otherwise does
    /// (`terminate_thread_group_peers`): that thread lives on as the process.
    pub killed_by_exec: bool,
    /// Room on the reclaim queue for this row's exit, reserved by its creation
    /// before the row was published (fork, clone, spawn, process creation;
    /// E1-13c) and carried by the exit's receipt (`defer_process_resources`),
    /// so the exit queues the receipt without growing the queue. Only the
    /// boot fixtures that fork under PROCESS_MANAGER publish a row without one.
    pub(crate) exit_reclaim_room: Option<crate::task::process_task::ReclaimRoom>,
    /// The row has its exec PID, but scheduler ownership has not caught up.
    /// PM serializes this flag with kill claiming; such kills stay pending.
    pub(crate) exec_owner_pending: bool,

    /// Interval timers for setitimer/getitimer (ITIMER_REAL, ITIMER_VIRTUAL, ITIMER_PROF)
    pub itimers: alloc::sync::Arc<crate::signal::IntervalTimers>,

    /// Thread group ID for futex keying. Threads created with CLONE_VM share
    /// the same thread_group_id so futexes at the same virtual address map to
    /// the same wait queue. None means use self.id.as_u64().
    pub thread_group_id: Option<u64>,

    /// The program image this row runs: a new value at each exec
    /// (`next_exec_id`), 0 until the first. A message queue notification
    /// registered under one image is not signalled to the next.
    pub exec_id: u64,

    /// The POSIX record-lock owner this row belongs to. Every row of a thread
    /// group shares one; a new process gets its own, whose id is its PID.
    pub lock_owner: alloc::sync::Arc<crate::fs::locks::LockOwner>,

    /// Address to write 0 to and futex-wake when this thread exits (CLONE_CHILD_CLEARTID).
    pub clear_child_tid: Option<u64>,

    /// set_robust_list(2): the head of the thread's list of the robust futexes
    /// it holds, which its end lets go of (`syscall::thread_end`).
    pub robust_list: Option<u64>,

    /// The signal that the parent gets when this process ends, which clone(2)
    /// chooses, 0 for none (`sends_sigchld`).
    pub exit_signal: u8,

    /// What this process and those that share its signal dispositions without
    /// being of its thread group (CLONE_SIGHAND without CLONE_THREAD) hold.
    pub shared_handlers: Option<alloc::sync::Arc<()>>,

    /// This row is a thread of a vfork child still on its parent's memory: the
    /// parent waits until each such row's exec or end lets go of this.
    pub vfork: Option<super::vfork::Hold>,

    /// Set by exit, under PROCESS_MANAGER, before the thread's
    /// clear_child_tid word is cleared: the row is leaving, so its children
    /// go to another thread of its process (`reparent_children_to_init`).
    pub exit_started: bool,

    /// Old page tables from previous exec() calls, pending deferred cleanup.
    /// These cannot be freed immediately during exec because CR3 may still point
    /// to the old table when a timer interrupt fires. They are drained at the
    /// start of the next exec (by which point CR3 has definitely switched) or
    /// when the process exits.
    pub pending_old_page_tables: Vec<Box<ProcessPageTable>>,

    /// Whether this process has taken over the display (called take_over_display syscall)
    pub has_display_ownership: bool,

    /// Accumulated CPU ticks for this process (for top display)
    pub cpu_ticks: u64,

    /// Job-control stop state and the stop or continue not yet waited for.
    pub job: JobControl,

    /// The process has run a successful exec since its fork, so its parent
    /// may no longer change its process group (setpgid's EACCES).
    pub has_exec: bool,

    /// `terminate` ended this row while another row still ran on its address
    /// space, so it kept its frames. The row's exit hook leaves the space to
    /// those rows, or releases it once it is the last (#1321).
    pub address_space_release_deferred: bool,

    /// The signal of the row's end was queued to its parent (`ProcessManager::signal_end`).
    pub end_signalled: bool,
    /// What the row's parent is still owed (`ProcessManager::take_adopted`).
    pub adopted: Adopted,

    /// Who traces this row's thread, and the stop it is in (`process::ptrace`).
    pub trace: Option<Box<super::ptrace::Trace<ProcessId>>>,
}

/// The `exec_id` of the next program image an exec installs.
static NEXT_EXEC_ID: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);

/// The `Process::cmdline` of an exec with `argv`: each argument followed by
/// a NUL byte. Fallible: exec has already bounded the arguments' total size.
pub fn cmdline_of(argv: &[&[u8]]) -> Result<alloc::sync::Arc<alloc::vec::Vec<u8>>, &'static str> {
    let len = argv.iter().map(|arg| arg.len() + 1).sum();
    let mut cmdline = alloc::vec::Vec::new();
    cmdline.try_reserve_exact(len).map_err(|_| "exec allocation failed")?;
    for arg in argv {
        cmdline.extend_from_slice(arg);
        cmdline.push(0);
    }
    alloc::sync::Arc::try_new(cmdline).map_err(|_| "exec allocation failed")
}

/// A new `Process::exec_id`, for an exec under PROCESS_MANAGER.
pub fn next_exec_id() -> u64 {
    NEXT_EXEC_ID.fetch_add(1, core::sync::atomic::Ordering::Relaxed)
}

impl Drop for Process {
    /// A row removed unconditionally (`remove_process`: the creation-failure
    /// retire and the boot-time teardown oracles) may still count receipts;
    /// they leave the total with it, as they leave the manager's sum.
    fn drop(&mut self) {
        RETIREMENT_RECEIPTS_OUTSTANDING.fetch_sub(
            u64::from(self.retirement_receipts),
            core::sync::atomic::Ordering::Release,
        );
    }
}

/// The allocated state a new row starts with, made before the row so that a
/// fork child's is made once, from its parent's.
struct Start {
    reaper: ReaperState,
    limits: alloc::sync::Arc<super::limits::Limits>,
    cred: super::credentials::ProcessCredentials,
    cwd: crate::fs::namei::SharedWorkingDir,
    signals: SignalState,
}

impl Process {
    /// Whether a job-control stop keeps this row's thread from user mode. A
    /// traced thread's tracer says when it goes on.
    pub fn held_by_stop(&self) -> bool {
        self.job.stopped.is_some() && !self.signals.is_traced()
    }

    /// After a change to `trace`: the thread's waits end and it looks at its
    /// row before it returns to user mode, while it owes its tracer a stop, and
    /// looks at each system call while the tracer watches them.
    pub fn note_trace(&mut self) {
        let trace = self.trace.as_deref();
        let owes = trace.is_some_and(|trace| trace.owes_stop());
        let step = trace.is_some_and(|trace| trace.step);
        self.signals.thread.debug.set_step(step);
        let steps = self.signals.thread.debug.stepped();
        self.signals.thread.entry.set_traced(trace.is_some_and(|trace| trace.watches_calls()), steps);
        self.signals.set_owes(owes);
        if trace.is_some_and(|trace| trace.leave || trace.stepped.is_some()) {
            self.signals.thread.return_work.store(true, core::sync::atomic::Ordering::Release);
        }
    }

    /// Trace this row's thread with `fresh`: from now on its tracer, and not a
    /// stop of its process, keeps it from user mode. The box comes back, for
    /// the caller to drop once PROCESS_MANAGER is released, when the row still
    /// has one, from a tracer that let the thread go in a stop. A thread that a
    /// stop has parked stays so until the caller unblocks it (`job.parked`).
    pub fn begin_tracing(&mut self, fresh: Box<super::ptrace::Trace<ProcessId>>) -> Option<Box<super::ptrace::Trace<ProcessId>>> {
        let spare = match self.trace.as_mut() {
            Some(old) => {
                old.attach_again(&fresh);
                Some(fresh)
            }
            None => {
                self.trace = Some(fresh);
                None
            }
        };
        self.signals.set_traced(true);
        if self.job.stopped.is_some() {
            if let Some(trace) = self.trace.as_mut() {
                trace.process_stopped();
            }
            self.signals.thread.mirror.set_job_stopped(false);
        }
        self.note_trace();
        spare
    }

    /// Something that its tracer asked to hear of happened in this row's
    /// thread, which tells it at the end of its system call.
    pub fn note_event(&mut self, event: u32, message: u64) {
        if let Some(trace) = self.trace.as_mut().filter(|trace| !trace.gone && trace.wants(event)) {
            trace.event = Some((event, message));
            self.note_trace();
        }
    }

    /// The row has executed a program: its tracer hears of that by the event,
    /// or, when it attached and did not ask for that, by a SIGTRAP.
    pub fn note_traced_exec(&mut self) {
        use super::ptrace::event;
        use crate::signal::constants::{SIGTRAP, SI_USER};
        use crate::signal::origin::Origin;
        let own = self.id.as_u64();
        let Some(trace) = self.trace.as_mut().filter(|trace| !trace.gone) else { return };
        let former = trace.former.take().unwrap_or(own);
        let trap = !trace.seized && !trace.wants(event::EXEC);
        self.note_event(event::EXEC, former);
        // The new program is not watched (ptrace(2) leaves this open; Linux 7.0).
        self.signals.thread.debug.clear_slots();
        self.note_trace();
        if trap {
            let from = Origin::From { code: SI_USER, process: self.id, user: self.cred.uid, word: 0 };
            self.signals.generate(SIGTRAP, from.read_by(self), false);
        }
    }

    /// Create a new process: the boot and test form of `try_new`, which stops
    /// the kernel when a refusal leaves it no process to create.
    pub fn new(id: ProcessId, name: String, entry_point: VirtAddr) -> Self {
        Self::try_with_fd_table(id, name, entry_point, FdTable::new()).expect("boot: process row")
    }

    /// Create a new process with `fd_table`, refused before the row is
    /// published when its shared state cannot be allocated (E1-13).
    pub fn try_new(
        id: ProcessId,
        name: String,
        entry_point: VirtAddr,
        fd_table: FdTable,
    ) -> Result<Self, alloc::alloc::AllocError> {
        Self::try_with_fd_table(id, name, entry_point, fd_table)
    }

    fn try_with_fd_table(
        id: ProcessId,
        name: String,
        entry_point: VirtAddr,
        fd_table: FdTable,
    ) -> Result<Self, alloc::alloc::AllocError> {
        Self::try_starting_with(id, name, entry_point, fd_table, Start {
            reaper: ReaperState::try_new_process()?,
            limits: super::limits::Limits::try_new()?,
            cred: super::credentials::ProcessCredentials::try_root()?,
            // Default working directory is root
            cwd: crate::fs::namei::SharedWorkingDir::try_new()?,
            signals: SignalState::try_new()?,
        })
    }

    fn try_starting_with(
        id: ProcessId,
        name: String,
        entry_point: VirtAddr,
        fd_table: FdTable,
        start: Start,
    ) -> Result<Self, alloc::alloc::AllocError> {
        Ok(Process {
            reaper: start.reaper,
            limits: start.limits,
            id,
            // A process the kernel creates starts in init's process group and
            // session, which init (PID 1) leads, rather than leading its own:
            // like a child of init, it may then create its own group or session.
            // fork, spawn and clone give a child its parent's instead.
            pgid: ProcessId(super::RESERVED_INIT_PID),
            sid: ProcessId(super::RESERVED_INIT_PID),
            ctty: Some(crate::tty::ctty::TtyId::CONSOLE),
            cred: start.cred,
            nice: 0,
            oom_score_adj: crate::fs::procfs::oom_score_adj::Adj { value: 0, floor: 0 },
            persona: super::persona::PER_LINUX,
            login_tag: 0,
            ioprio: 0,
            cpu: alloc::sync::Arc::try_new(crate::task::thread::CpuAccount::new(id.as_u64()))?,
            cwd: start.cwd,
            namespaces: super::namespaces::Namespaces::default(),
            pid_ns: super::pid_ns::PidNs::FIRST,
            names: None,
            members: Members::Free,
            comm: super::comm::Comm::of_program(name.as_bytes()),
            name,
            forked_without_exec: false,
            exe: None,
            cmdline: None,
            cmdline_area: None,
            start_ms: crate::time::uptime_ms(),
            state: ProcessState::Creating,
            entry_point,
            main_thread: None,
            threads: Vec::new(),
            parent: None,
            children: ChildList::new(),
            exit_code: None,
            reaped: None,
            retired: false,
            retirement_receipts: 0,
            exit_notifications: ExitNotificationObligations::new(),
            address_space: None,
            signals: start.signals,
            fd_table,
            pending_fifo_opens: Vec::new(),
            group_end_status: None,
            itimers: alloc::sync::Arc::try_new(crate::signal::IntervalTimers::default())?,
            thread_group_id: None,
            exec_id: 0,
            lock_owner: crate::fs::locks::LockOwner::try_new(id.as_u64())?,
            clear_child_tid: None,
            robust_list: None,
            exit_signal: crate::signal::constants::SIGCHLD as u8,
            shared_handlers: None,
            vfork: None,
            exit_started: false,
            killed_by_exec: false,
            end_signalled: false,
            exit_reclaim_room: None,
            exec_owner_pending: false,
            pending_old_page_tables: Vec::new(),
            has_display_ownership: false,
            cpu_ticks: 0,
            job: JobControl::default(),
            has_exec: false,
            address_space_release_deferred: false,
            adopted: Adopted::Settled,
            trace: None,
        })
    }

    /// Create a fork child without inheriting the parent's subreaper setting,
    /// refused as `try_new` is. The child gets its copy of the parent's limits
    /// here, before its address space's mapping is built with them (#3375
    /// review); a CLONE_VM child shares the parent's instead (`sys_clone_thread`).
    /// `signals` is made from the parent's, with nothing pending
    /// (`SignalState::try_fork`).
    pub fn try_fork_child(
        id: ProcessId,
        name: String,
        entry_point: VirtAddr,
        parent: &Self,
        fd_table: FdTable,
        cwd: crate::fs::namei::SharedWorkingDir,
        signals: SignalState,
    ) -> Result<Self, alloc::alloc::AllocError> {
        let mut child = Self::try_starting_with(id, name, entry_point, fd_table, Start {
            reaper: parent.reaper.try_fork_child()?,
            limits: parent.limits.try_inherit()?,
            cred: parent.cred.clone(),
            cwd,
            signals,
        })?;
        child.ioprio = parent.ioprio;
        // Each fork and clone of the parent carries its execution domain and
        // login-session tag: a session's processes cannot leave the tag by
        // forking.
        child.persona = parent.persona;
        child.comm = parent.comm;
        child.login_tag = parent.login_tag;
        child.namespaces = parent.namespaces.clone();
        child.forked_without_exec = true;
        Ok(child)
    }

    /// The row's number in a PID namespace of its own, and 0 in the first one.
    fn ns_number(&self) -> u64 {
        if self.pid_ns.is_first() { 0 } else { self.pid_ns.number(self.id) }
    }

    /// The process, for what is kept of it.
    pub fn named(&self) -> super::pid_ns::Named {
        super::pid_ns::Named::new(self.thread_group(), self.names.clone())
    }

    /// The thread group's ID: its leader's row.
    pub fn thread_group(&self) -> ProcessId {
        self.thread_group_id.map_or(self.id, ProcessId::new)
    }

    /// Set the execution domain, and the flag in it that new mappings read.
    pub fn set_persona(&mut self, persona: u32) {
        self.persona = persona;
        let reads_execute = persona & super::persona::READ_IMPLIES_EXEC != 0;
        self.signals.thread.read_implies_exec.store(reads_execute, core::sync::atomic::Ordering::Relaxed);
    }

    /// The execution domain of the program that an exec or a spawn starts here.
    /// `set_id` is whether its file has an ID to give, which no_new_privs withholds.
    pub fn start_persona(&mut self, set_id: bool) {
        self.set_persona(super::persona::after_exec(self.persona, set_id && !self.cred.no_new_privs));
    }

    /// Name the row after the program it now runs.
    pub fn set_program_name(&mut self, name: String) {
        self.comm = super::comm::Comm::of_program(name.as_bytes());
        self.name = name;
    }

    /// Commit the image-lifetime flags. Process reaper state survives exec.
    pub fn note_exec(&mut self) {
        self.forked_without_exec = false;
        self.has_exec = true;
        self.vfork = None;
        self.exit_signal = crate::signal::constants::SIGCHLD as u8;
        self.shared_handlers = None;
    }

    /// Set the main thread for this process
    pub fn set_main_thread(&mut self, mut thread: Thread) {
        thread.resource_limits = Some(self.limits.clone());
        thread.cpu_account = Some(self.cpu.clone());
        thread.ns_number = self.ns_number();
        self.signals.thread.usage.set_nice(self.nice);
        thread.signals = self.signals.thread.clone();
        crate::task::scheduler::publish_rank(&thread);
        thread.signal_timers = Some(self.itimers.clone());
        // Before the thread first runs (E2.8): only its own exec replaces it.
        thread.address_space = self.address_space.clone();
        self.main_thread = Some(thread);
        self.state = ProcessState::Ready;
    }

    /// Attach the main thread while the row is still `Creating`. The row is only
    /// marked `Ready` once it has been published into the manager, so no runnable
    /// thread can ever refer to a row that does not yet exist.
    pub fn attach_main_thread_unpublished(&mut self, mut thread: Thread) {
        thread.resource_limits = Some(self.limits.clone());
        thread.cpu_account = Some(self.cpu.clone());
        thread.ns_number = self.ns_number();
        self.signals.thread.usage.set_nice(self.nice);
        thread.signals = self.signals.thread.clone();
        crate::task::scheduler::publish_rank(&thread);
        thread.signal_timers = Some(self.itimers.clone());
        // Before the thread first runs (E2.8): only its own exec replaces it.
        thread.address_space = self.address_space.clone();
        self.main_thread = Some(thread);
    }

    /// A row may acquire a new CLONE_VM group member only while it is live. A
    /// `Creating` row has not finished publication (both exits from `Creating` -
    /// `set_main_thread` and `set_ready` - write `Ready`), and a `Terminated` row is
    /// already leaving; neither may gain a member behind the publisher's back.
    pub fn admits_clone(&self) -> bool {
        match self.state {
            ProcessState::Creating => false,
            ProcessState::Ready | ProcessState::Running | ProcessState::Blocked => true,
            ProcessState::Terminated(_) => false,
        }
    }

    /// A row whose publication has not completed must never have its address space
    /// armed. Cheap field read: no lock, no allocation, no formatting, safe to call
    /// from the dispatch path.
    pub fn is_unpublished(&self) -> bool {
        match self.state {
            ProcessState::Creating => true,
            ProcessState::Ready => false,
            ProcessState::Running => false,
            ProcessState::Blocked => false,
            ProcessState::Terminated(_) => false,
        }
    }

    /// Publish this row's identity as a signal sender and target to its
    /// thread's signal mirror (`SignalMirror::identity`), which `kill` reads
    /// without PROCESS_MANAGER (#1650). PM held: called wherever a row joins
    /// the process table and wherever its credentials, session, process group
    /// or thread group change.
    pub fn publish_identity(&self) {
        #[cfg(target_arch = "aarch64")]
        self.signals.thread.lockup_name.publish(&self.name);
        if !self.cred.user_ns.is_first() || !self.pid_ns.is_first() {
            self.signals.thread.mirror.withhold_identity();
            return;
        }
        let id = self.id.as_u64();
        self.signals.thread.mirror.set_identity(&crate::signal::types::Identity {
            uid: self.cred.uid.number(),
            euid: self.cred.euid.number(),
            capabilities: self.cred.capabilities.effective(),
            suid: self.cred.suid.number(),
            sid: self.sid.as_u64() as u32,
            tgid: self.thread_group_id.unwrap_or(id) as u32,
            pgid: self.pgid.as_u64() as u32,
        });
    }

    /// Publish this row's descriptor table to its thread's signal state
    /// (`ThreadSignals::fd_table`), which read and write use without
    /// PROCESS_MANAGER (#1650). PM held: called wherever a row joins the
    /// process table and wherever its table is replaced.
    pub fn publish_fd_table(&self) {
        *self.signals.thread.fd_table.lock() = Some(self.fd_table.downgrade());
    }

    /// Mark process as running
    pub fn set_running(&mut self) {
        self.state = ProcessState::Running;
    }

    /// Mark process as blocked
    pub fn set_blocked(&mut self) {
        self.state = ProcessState::Blocked;
    }

    /// Mark process as ready
    pub fn set_ready(&mut self) {
        self.state = ProcessState::Ready;
    }

    #[cfg(feature = "boot_tests")]
    pub fn force_unpublished_for_test(&mut self) {
        self.state = ProcessState::Creating;
    }

    /// Terminate the process
    ///
    /// This sets the process state to Terminated and closes all file descriptors
    /// to properly release resources (e.g., decrement pipe reader/writer counts).
    /// Also cleans up Copy-on-Write frame references to avoid memory leaks.
    /// CRITICAL: Also marks the main thread as Terminated so the scheduler
    /// doesn't keep scheduling this thread after process termination.
    ///
    /// NOTE: This method does FD cleanup and CoW cleanup inline, which means
    /// it acquires pipe locks, scheduler locks, and frame metadata locks.
    /// For `handle_thread_exit`, use `terminate_minimal()` + deferred cleanup
    /// to reduce PM lock hold time on ARM64 SMP.
    pub fn terminate(&mut self, exit_code: i32) {
        // Guard against double-terminate: if the process is already terminated,
        // skip all cleanup to prevent double-decrementing COW page refcounts
        // (which would free pages still mapped by other processes).
        if matches!(self.state, ProcessState::Terminated(_)) {
            return;
        }

        // Another live row runs on this row's address space: its frames stay
        // until the last row leaves it (`AddressSpace::leave_row`).
        let address_space_shared = self.address_space.as_ref().is_some_and(|space| space.rows() > 1);

        // Close all file descriptors before setting state to Terminated
        // This ensures pipe counts are properly decremented so readers get EOF
        self.close_all_fds();
        self.leave_record_locks();

        // Clean up Copy-on-Write frame references
        // This decrements refcounts for all pages and deallocates frames that are no longer shared
        if address_space_shared {
            self.address_space_release_deferred = true;
        } else {
            self.cleanup_cow_frames();
        }

        self.cpu.finished.add(crate::task::usage::thread(&self.signals.thread));
        self.state = ProcessState::Terminated(exit_code);
        self.note_ended();
        // After `note_ended`, which the parent looks for on each CPU.
        self.vfork = None;
        self.exit_code = Some(exit_code);
        // An exited row's queued realtime signals are never delivered.
        self.signals.release_queued();
        // A POSIX timer signal due for this thread and not yet queued goes
        // to another thread of the process.
        self.itimers.posix.release_due(&self.signals.thread);
        // Record at the terminated-state transition so fault and signal deaths
        // count too. The guard above makes this exactly once per process. This
        // is safe under PROCESS_MANAGER: record_exit allocates/logs nothing and
        // takes only its leaf spin mutex; that mutex never nests PROCESS_MANAGER.
        crate::task::exit_tally::record_exit(&self.name, self.forked_child_pid(), exit_code);

        // CRITICAL FIX: Mark the main thread as terminated so the scheduler
        // doesn't keep putting it back in the ready queue. The scheduler checks
        // thread state (not process state) when deciding whether to re-queue a thread.
        // Without this, a process terminated by signal would have its thread keep
        // getting scheduled forever in an infinite loop.
        if let Some(ref mut thread) = self.main_thread {
            thread.set_copy_terminated();
        }
    }

    /// Its thread has ended: what a PIDFD_THREAD descriptor of it tells, the first
    /// thread's by the number that is the process's too.
    fn note_ended(&self) {
        self.signals.thread.row_ended.store(true, core::sync::atomic::Ordering::Release);
        if !self.is_non_leader_thread() {
            self.cpu.set_first_ended(true);
        }
    }

    /// This process's pid while it is a forked child that has not exec'd.
    fn forked_child_pid(&self) -> Option<u64> {
        self.forked_without_exec.then_some(self.id.as_u64())
    }

    /// Minimal terminate: mark process and thread as terminated without cleanup.
    ///
    /// Used by `handle_thread_exit` to mark the process as terminated under PM lock,
    /// then perform FD closure and CoW cleanup OUTSIDE the PM lock. This prevents
    /// a system-wide hang on ARM64 SMP where logging, pipe wakeups, and scheduler
    /// calls inside close_all_fds create lock ordering violations with the serial
    /// output lock and framebuffer lock while all CPUs have interrupts disabled.
    pub fn terminate_minimal(&mut self, exit_code: i32) {
        if matches!(self.state, ProcessState::Terminated(_)) {
            return;
        }
        self.leave_record_locks();
        self.cpu.finished.add(crate::task::usage::thread(&self.signals.thread));
        self.state = ProcessState::Terminated(exit_code);
        self.note_ended();
        // After `note_ended`, which the parent looks for on each CPU.
        self.vfork = None;
        self.exit_code = Some(exit_code);
        // An exited row's queued realtime signals are never delivered.
        self.signals.release_queued();
        // A POSIX timer signal due for this thread and not yet queued goes
        // to another thread of the process.
        self.itimers.posix.release_due(&self.signals.thread);
        // Record at the terminated-state transition so fault and signal deaths
        // count too. The guard above makes this exactly once per process. This
        // is safe under PROCESS_MANAGER: record_exit allocates/logs nothing and
        // takes only its leaf spin mutex; that mutex never nests PROCESS_MANAGER.
        crate::task::exit_tally::record_exit(&self.name, self.forked_child_pid(), exit_code);
        if let Some(ref mut thread) = self.main_thread {
            thread.set_copy_terminated();
        }
    }

    /// Take the record of `tid`'s blocked open of `entry` out of this row.
    /// `None` means the row's exit already gave its reference back.
    pub fn take_pending_fifo_open(
        &mut self,
        tid: u64,
        entry: &alloc::sync::Arc<spin::Mutex<crate::ipc::fifo::FifoEntry>>,
    ) -> Option<crate::ipc::fifo::PendingFifoOpen> {
        let index = self
            .pending_fifo_opens
            .iter()
            .position(|open| open.tid == tid && alloc::sync::Arc::ptr_eq(&open.entry, entry))?;
        Some(self.pending_fifo_opens.swap_remove(index))
    }

    /// This row is terminating (POSIX fcntl record locks). A thread killed
    /// while waiting for a lock gives up its wait, and the group's last row
    /// releases the group's locks. Called once, from the terminated-state
    /// transition; under PROCESS_MANAGER the lock table wakes waiters through
    /// the deferred path.
    fn leave_record_locks(&self) {
        if let Some(ref thread) = self.main_thread {
            crate::fs::locks::release_thread(thread.id);
        }
        self.lock_owner.leave();
    }

    /// Extract all file descriptor entries for deferred cleanup outside PM lock.
    ///
    /// Returns the FD entries without closing them — the caller is responsible
    /// for pipe close_read/close_write, PTY refcounting, etc.
    pub fn take_fd_entries(&mut self) -> crate::ipc::fd::TakenFds {
        // Another thread still holds this descriptor table (CLONE_FILES): this
        // row lets go of it and closes nothing.
        if self.fd_table.is_shared() {
            self.fd_table = crate::ipc::fd::FdTable::closed();
            self.publish_fd_table();
        }
        let entries = self.fd_table.take_all();
        for entry in entries.descriptors() {
            if let crate::ipc::FdKind::Ipc(object) = &entry.kind {
                object.on_close(crate::ipc::object::close_owner(self.id, self.thread_group_id));
            }
        }
        if crate::process::process_manager_held_on_current_cpu() {
            crate::tracing::providers::teardown::FD_CLOSES_UNDER_PM.add(entries.descriptors().count() as u64);
        }
        entries
    }

    /// Close all file descriptors in this process
    ///
    /// This properly decrements pipe reader/writer counts, ensuring that
    /// when all writers close, readers get EOF instead of EAGAIN.
    ///
    /// CRITICAL: No logging in this function — it runs under PM lock where
    /// log calls create lock ordering violations (PM → SERIAL → framebuffer).
    #[cfg(target_arch = "x86_64")]
    fn close_all_fds(&mut self) {
        // Another thread still holds this descriptor table (CLONE_FILES): this
        // row lets go of it and closes nothing.
        if self.fd_table.is_shared() {
            self.fd_table = crate::ipc::fd::FdTable::closed();
            self.publish_fd_table();
            return;
        }
        use crate::ipc::FdKind;

        for fd in 0..crate::ipc::MAX_FDS {
            if let Ok(fd_entry) = self.fd_table.close(fd as i32) {
                if crate::process::process_manager_held_on_current_cpu() {
                    crate::trace_count!(crate::tracing::providers::teardown::FD_CLOSES_UNDER_PM);
                }
                match fd_entry.kind {
                    FdKind::Ipc(object) => object.on_close(crate::ipc::object::close_owner(self.id, self.thread_group_id)),
                    FdKind::PipeRead(buffer) => {
                        // #919/P-2: deliver the reader-closed notification now,
                        // via the PM-safe deferred path. Process::terminate()
                        // has 4 identified callers; reading each call site
                        // shows 4 of 4 hold PM at this point --
                        // context_switch.rs:1400, manager.rs's
                        // exit_process_locked, and both
                        // signal/delivery.rs default-action arms -- so a
                        // direct notify_all() would risk acquiring SCHEDULER
                        // (Level 1) while PM (Level 2) is held, which this
                        // file's "Lock Ordering Discipline" note
                        // (scheduler.rs) forbids. deliver_deferred() instead
                        // buffers the wake lock-free; the buffer's own mutex
                        // is released before delivery (temporary drops at the
                        // `let` statement's semicolon).
                        let notifications = buffer.lock().close_read();
                        notifications.deliver_deferred();
                    }
                    FdKind::PipeWrite(buffer) => {
                        // #919/P-2: close_write() itself has no new-writer
                        // notification to deliver (writers, not readers,
                        // closed); its legacy read-waiter EOF wake is
                        // unaffected and stays inline.
                        let _should_notify = buffer.lock().close_write();
                    }
                    FdKind::PtyMaster(pair) => crate::tty::pty::close_master_ref(&pair),
                    FdKind::PtySlave(pair) => crate::tty::pty::close_slave_ref(&pair),
                    FdKind::FifoRead(_, buffer, entry) => {
                        crate::ipc::fifo::close_fifo_read(&entry);
                        // #919/P-2: deliver via the PM-safe deferred path
                        // (see the PipeRead arm above).
                        let notifications = buffer.lock().close_read();
                        notifications.deliver_deferred();
                    }
                    FdKind::FifoReadWrite(_, buffer, entry) => {
                        crate::ipc::fifo::close_fifo_read(&entry);
                        crate::ipc::fifo::close_fifo_write(&entry);
                        let read = buffer.lock().close_read();
                        read.deliver_deferred();
                        let _should_notify = buffer.lock().close_write();
                    }
                    FdKind::FifoWrite(_, buffer, entry) => {
                        crate::ipc::fifo::close_fifo_write(&entry);
                        // #919/P-2: no new-writer notification here either;
                        // see the PipeWrite arm above.
                        let _should_notify = buffer.lock().close_write();
                    }
                    _ => {} // StdIo, RegularFile, Directory, Device, etc. — no action needed
                }
            }
        }
    }

    /// Close all file descriptors in this process (ARM64)
    ///
    /// CRITICAL: No logging in this function — it runs under PM lock where
    /// log calls create lock ordering violations (PM → SERIAL → framebuffer).
    #[cfg(not(target_arch = "x86_64"))]
    fn close_all_fds(&mut self) {
        // Another thread still holds this descriptor table (CLONE_FILES): this
        // row lets go of it and closes nothing.
        if self.fd_table.is_shared() {
            self.fd_table = crate::ipc::fd::FdTable::closed();
            self.publish_fd_table();
            return;
        }
        use crate::ipc::FdKind;

        for fd in 0..crate::ipc::MAX_FDS {
            if let Ok(fd_entry) = self.fd_table.close(fd as i32) {
                if crate::process::process_manager_held_on_current_cpu() {
                    crate::trace_count!(crate::tracing::providers::teardown::FD_CLOSES_UNDER_PM);
                }
                match fd_entry.kind {
                    FdKind::Ipc(object) => object.on_close(crate::ipc::object::close_owner(self.id, self.thread_group_id)),
                    FdKind::PipeRead(buffer) => {
                        // #919/P-2: deliver the reader-closed notification now,
                        // via the PM-safe deferred path. Process::terminate()
                        // has 4 identified callers; reading each call site
                        // shows 4 of 4 hold PM at this point --
                        // context_switch.rs:1400, manager.rs's
                        // exit_process_locked, and both
                        // signal/delivery.rs default-action arms -- so a
                        // direct notify_all() would risk acquiring SCHEDULER
                        // (Level 1) while PM (Level 2) is held, which this
                        // file's "Lock Ordering Discipline" note
                        // (scheduler.rs) forbids. deliver_deferred() instead
                        // buffers the wake lock-free; the buffer's own mutex
                        // is released before delivery (temporary drops at the
                        // `let` statement's semicolon).
                        let notifications = buffer.lock().close_read();
                        notifications.deliver_deferred();
                    }
                    FdKind::PipeWrite(buffer) => {
                        // #919/P-2: close_write() itself has no new-writer
                        // notification to deliver (writers, not readers,
                        // closed); its legacy read-waiter EOF wake is
                        // unaffected and stays inline.
                        let _should_notify = buffer.lock().close_write();
                    }
                    FdKind::PtyMaster(pair) => crate::tty::pty::close_master_ref(&pair),
                    FdKind::PtySlave(pair) => crate::tty::pty::close_slave_ref(&pair),
                    FdKind::FifoRead(_, buffer, entry) => {
                        crate::ipc::fifo::close_fifo_read(&entry);
                        // #919/P-2: deliver via the PM-safe deferred path
                        // (see the PipeRead arm above).
                        let notifications = buffer.lock().close_read();
                        notifications.deliver_deferred();
                    }
                    FdKind::FifoReadWrite(_, buffer, entry) => {
                        crate::ipc::fifo::close_fifo_read(&entry);
                        crate::ipc::fifo::close_fifo_write(&entry);
                        let read = buffer.lock().close_read();
                        read.deliver_deferred();
                        let _should_notify = buffer.lock().close_write();
                    }
                    FdKind::FifoWrite(_, buffer, entry) => {
                        crate::ipc::fifo::close_fifo_write(&entry);
                        // #919/P-2: no new-writer notification here either;
                        // see the PipeWrite arm above.
                        let _should_notify = buffer.lock().close_write();
                    }
                    _ => {} // StdIo, RegularFile, Directory, Device, etc. — no action needed
                }
            }
        }
    }

    /// Clean up Copy-on-Write frame references when process exits
    ///
    /// Walks all user pages in the process's page table and decrements their
    /// reference counts. Frames that are no longer shared (refcount reaches 0)
    /// are returned to the frame allocator for reuse.
    pub(crate) fn cleanup_cow_frames(&mut self) {
        // The page-table lock under PROCESS_MANAGER, in the order the
        // address space allows (`memory::address_space_core`).
        if let Some(space) = self.address_space.as_ref() {
            if let Some(page_table) = space.tables().table.as_mut() {
                page_table.release_mapped_leaves();
            }
        }
    }

    /// Retire pending superseded address spaces within a shared per-frame budget.
    /// Incomplete tables stay pending so a later pass can resume their custody
    /// release once the old hardware root is no longer live.
    pub(crate) fn drain_old_page_tables_bounded(&mut self, budget: &mut u32) -> bool {
        while *budget > 0 {
            let Some(old_page_table) = self.pending_old_page_tables.last_mut() else {
                return true;
            };
            if old_page_table.cleanup_for_exec(self.id.as_u64(), budget)
                != crate::memory::process_memory::RetireProgress::Complete
            {
                return false;
            }
            self.pending_old_page_tables.pop();
        }
        self.pending_old_page_tables.is_empty()
    }

    pub fn drain_old_page_tables(&mut self) {
        let mut budget = crate::memory::process_memory::RETIRE_FRAME_BUDGET;
        let _ = self.drain_old_page_tables_bounded(&mut budget);
    }

    /// The row's lifetime state. **The single authority** for P6a: every other
    /// predicate on this file derives from it rather than re-reading `state`.
    pub fn row_state(&self) -> RowState {
        match self.state {
            ProcessState::Creating
            | ProcessState::Ready
            | ProcessState::Running
            | ProcessState::Blocked => RowState::Live,
            ProcessState::Terminated(_) => match self.reaped {
                None => RowState::Zombie,
                Some(_) => RowState::Tombstone,
            },
        }
    }

    /// Check if process is terminated.
    ///
    /// Derived from `row_state()`, and **a tombstone is terminated**: the
    /// `!is_terminated()` filter in `any_live_root_matches` is what keeps a
    /// reaped-but-unretired row from blocking its own retirement. Inverting this
    /// reintroduces the retire-waits-for-row / row-waits-for-retire cycle.
    pub fn is_terminated(&self) -> bool {
        matches!(self.row_state(), RowState::Zombie | RowState::Tombstone)
    }

    /// A reaped row. Live-process queries must not see it.
    pub fn is_tombstone(&self) -> bool {
        matches!(self.row_state(), RowState::Tombstone)
    }

    /// A row `clone(CLONE_THREAD)` made for a thread of another row's
    /// process. It is no process's child: it raises no SIGCHLD, no wait can
    /// report it, and it is reaped as it exits.
    pub fn is_non_leader_thread(&self) -> bool {
        self.thread_group_id.is_some_and(|group| group != self.id.as_u64())
    }

    /// Whether its end is told as wait(2)'s ordinary child's is.
    pub fn sends_sigchld(&self) -> bool {
        u32::from(self.exit_signal) == crate::signal::constants::SIGCHLD
    }

    /// Reap arm of the two-event join: record `(reaper, status)` exactly once.
    ///
    /// Returns `true` only for the caller that installed the claim. That return
    /// is the arbiter for P6a condition **C3**: two concurrent waiters both pass
    /// the scan, and the loser must return `ECHILD` and copy no status rather
    /// than reporting a reap it did not perform.
    ///
    /// Refused on a row that has not terminated, so no live row can be
    /// tombstoned by an out-of-order claim.
    pub(crate) fn claim_reap(&mut self, reaper: ProcessId, status: i32) -> bool {
        if self.reaped.is_some() || !self.is_terminated() {
            return false;
        }
        self.reaped = Some((reaper, status));
        self.signals.thread.row_reaped.store(true, core::sync::atomic::Ordering::Release);
        true
    }

    /// Record that a retirement receipt now names this row. Called by the exit
    /// path that defers the row's resources, which is the sole production
    /// producer of a receipt.
    pub(crate) fn note_receipt_created(&mut self) {
        let counted = self.retirement_receipts.saturating_add(1);
        RETIREMENT_RECEIPTS_OUTSTANDING.fetch_add(
            u64::from(counted - self.retirement_receipts),
            core::sync::atomic::Ordering::Release,
        );
        self.retirement_receipts = counted;
    }

    /// Resources still owed by this row, including receipts a drain has removed
    /// from its queue but has not finished reclaiming.
    pub(crate) fn outstanding_retirement_receipts(&self) -> u32 {
        self.retirement_receipts
    }

    /// Settle one outstanding retirement receipt for this row, latching
    /// `retired` when the last one is gone.
    ///
    /// Returns `true` only for the call that latched. Refused on a row that has
    /// not terminated, so a receipt naming a still-live row cannot latch it.
    ///
    /// **The arm is keyed on a COUNT, not on a receipt identity** — review
    /// finding F4, stated here rather than left for a reader to discover. A
    /// settle that names a row with no counted receipt saturates at zero and
    /// then latches, so the fail-closed property holds only while every producer
    /// of a receipt counts one. In production it does: `defer_process_resources`
    /// is the sole producer, it holds `&mut Process` and calls
    /// `note_receipt_created`, and the aarch64 `defer_remaining_tables`
    /// route goes through it. `boot_test_reclaim` builds reclaims directly and
    /// is deliberately uncounted, which is safe only because every row it names
    /// is removed by the unconditional destructor rather than by the join. What
    /// guards the gap is structural, exactly as condition C4 asks: the
    /// `RECLAIM_ENQUEUE_CALLS` census makes any new receipt producer a `+` row
    /// rather than a silent early removal.
    /// claim-lint:ok: this existing receipt contract is exercised for the
    /// ARM exit branch by tests/arm_exit_deferral_test.py (1 receipt, 0 on repeat).
    pub(crate) fn settle_retirement_receipt(&mut self) -> bool {
        let counted = self.retirement_receipts.saturating_sub(1);
        RETIREMENT_RECEIPTS_OUTSTANDING.fetch_sub(
            u64::from(self.retirement_receipts - counted),
            core::sync::atomic::Ordering::Release,
        );
        self.retirement_receipts = counted;
        self.latch_retired_if_settled()
    }

    /// Record that this row's resources ended without ever producing a receipt
    /// (P6a condition **C2**: the no-tables and
    /// `already_terminated` exit arms). The latch is still refused while a
    /// receipt from an earlier exit of the same row is outstanding.
    pub(crate) fn note_resources_absent(&mut self) {
        let _ = self.latch_retired_if_settled();
    }

    fn latch_retired_if_settled(&mut self) -> bool {
        if self.retired || self.retirement_receipts != 0 || !self.is_terminated() {
            return false;
        }
        self.retired = true;
        true
    }

    /// The reap half of the join, for the join's own removal predicate.
    pub(crate) fn is_reaped(&self) -> bool {
        self.reaped.is_some()
    }

    /// The retirement half of the join.
    pub(crate) fn is_retired(&self) -> bool {
        self.retired
    }

    /// The ledger half of the join's removal condition: every obligation in this
    /// row's exit ledger is `Completed` or `Absent`.
    ///
    /// **Vacuously true in P6a, deliberately and by construction.** The ledger
    /// carries only `Sigchld` and `Report`, and DESIGN's own P2 exemption is the
    /// reason: both are discharged no later than the zombie transition, and a
    /// parent cannot reap a row that has not reached zombie, so neither can
    /// outlive the reap. `Resources` — the obligation that can outlive a reap,
    /// and the reason P6a exists — does not become row-resident until P6b, which
    /// is the phase that makes this term live. Evaluating today's two
    /// obligations here instead would let a row that never reached
    /// `handle_thread_exit` stall its own removal forever, which is a stranding
    /// this phase must not introduce.
    pub(crate) fn ledger_settled(&self) -> bool {
        true
    }

    /// Add a child process
    #[allow(dead_code)]
    pub fn add_child(&mut self, child_id: ProcessId) {
        self.children.push_reserved(child_id);
    }

    /// Room for one more child, its list node, taken before the child is
    /// published so that `add_child` does not allocate (E1-13, E1-13b).
    pub fn reserve_child(&mut self) -> Result<(), &'static str> {
        self.children.try_reserve_one().map_err(|_| "out of memory")
    }

    /// Remove a child process
    #[allow(dead_code)]
    pub fn remove_child(&mut self, child_id: ProcessId) {
        self.children.retain(|&id| id != child_id);
    }

    /// Get the process ID
    #[allow(dead_code)]
    pub fn pid(&self) -> ProcessId {
        self.id
    }

    /// The status a row that has already terminated reports, changed to
    /// `exit_code`: a thread-group leader that ended with its own exit while
    /// the rest of its group ran on reports the status the process later died
    /// with (exit_group or a fatal signal). Does nothing to a live row, which
    /// terminates only through `terminate` and `terminate_minimal`.
    pub fn restate_exit_status(&mut self, exit_code: i32) {
        if let ProcessState::Terminated(status) = &mut self.state {
            *status = exit_code;
            self.exit_code = Some(exit_code);
        }
    }

    /// Run `f` on the page table of the address space this row runs on, under
    /// its page-table lock, which PROCESS_MANAGER may hold (E2.8). No result
    /// when the row has no address space or the space no table.
    pub fn with_page_table<R>(&self, f: impl FnOnce(&mut ProcessPageTable) -> R) -> Option<R> {
        let space = self.address_space.as_ref()?;
        let mut tables = space.tables();
        tables.table.as_deref_mut().map(f)
    }

    /// The page-table root this row runs on: its address space's, shared by
    /// its CLONE_VM siblings.
    pub fn cr3_value(&self) -> Option<u64> {
        self.address_space.as_ref().map(|space| space.root()).filter(|&root| root != 0)
    }
}
