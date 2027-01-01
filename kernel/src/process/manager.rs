//! Process manager - handles process lifecycle and scheduling

use alloc::boxed::Box;
use super::{child_list::ChildList, rows::{RowRoom, Rows}};
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

// Import paging types from appropriate source
#[cfg(target_arch = "x86_64")]
use x86_64::VirtAddr;

#[cfg(not(target_arch = "x86_64"))]
use crate::memory::arch_stub::VirtAddr;

use super::{Process, ProcessId};
use super::pid_ns::PidNs;
use super::process::{select_child_reaper, Adopted, Members};
#[cfg(target_arch = "x86_64")]
use crate::elf;
use crate::exec_elf::ExecPlan;
use crate::memory::process_memory::ProcessPageTable;
use crate::task::thread::Thread;

/// The process ID reserved for init. Never handed out by ordinary allocation.
pub const RESERVED_INIT_PID: u64 = 1;
/// The first process ID ordinary and test allocation may hand out.
pub const FIRST_ORDINARY_PID: u64 = 2;

/// Proof that an init row exists off the run queue with a provisional PID. Constructed
/// only by the init constructors below and consumed only by `designate_init`; the ticket
/// owns the row's main thread, so the thread cannot reach a run queue before designation.
pub struct InitDesignationTicket {
    provisional_pid: ProcessId,
    main_thread: Box<Thread>,
}

impl InitDesignationTicket {
    pub fn provisional_pid(&self) -> ProcessId {
        self.provisional_pid
    }
}

/// Proof that designation succeeded. The only way to obtain the init thread for publication.
pub struct InitPublication {
    pid: ProcessId,
    main_thread: Box<Thread>,
}

impl InitPublication {
    pub fn pid(&self) -> ProcessId {
        self.pid
    }
}

/// The two keyed-lookup predicates of the P6a reap/tombstone lifetime, as an
/// extension trait on the row map itself.
///
/// They are methods on the map rather than on `ProcessManager` on purpose: a
/// `&mut self` accessor would borrow the whole manager and force every call site
/// that also touches `current_pid` to be restructured, which is exactly the
/// kind of collateral a "no behaviour change" migration must not carry. Borrowing stays field-scoped, so the migration is a spelling change.
///
/// `live_row`/`live_row_mut` are the migration target for every keyed lookup:
/// **tombstone-blind, zombie-VISIBLE**. Keying on `is_tombstone()` rather than on
/// liveness is load-bearing — `waitpid`'s own scan and the repeat-exit detector
/// both have to keep seeing `Terminated` rows, and a liveness predicate would
/// make every child unreapable.
///
/// `row_including_tombstones_mut` is the deliberately-named tombstone-VISIBLE
/// accessor. Its call sites are the two-event join's own writers and nothing
/// else; `tests/teardown_structure.rs` pins them by census shape.
trait ProcessRowMap {
    fn live_row(&self, pid: &ProcessId) -> Option<&Process>;
    fn live_row_mut(&mut self, pid: &ProcessId) -> Option<&mut Process>;
    fn row_including_tombstones_mut(&mut self, pid: &ProcessId) -> Option<&mut Process>;
    fn reaper_ancestor(&self, pid: &ProcessId, within: &PidNs) -> Option<(Option<ProcessId>, bool, bool)>;
}

impl ProcessRowMap for Rows<ProcessId, Process> {
    fn live_row(&self, pid: &ProcessId) -> Option<&Process> {
        self.get(pid).filter(|row| !row.is_tombstone())
    }

    fn live_row_mut(&mut self, pid: &ProcessId) -> Option<&mut Process> {
        self.get_mut(pid).filter(|row| !row.is_tombstone())
    }

    fn row_including_tombstones_mut(&mut self, pid: &ProcessId) -> Option<&mut Process> {
        self.get_mut(pid)
    }

    /// Retained rows preserve ancestry. A zombie or tombstone cannot adopt, and
    /// nor can a process outside the PID namespace `within`.
    fn reaper_ancestor(&self, pid: &ProcessId, within: &PidNs) -> Option<(Option<ProcessId>, bool, bool)> {
        self.get(pid).filter(|row| row.pid_ns == *within).map(|row| (
            row.parent,
            !row.is_terminated() && !row.exit_started,
            row.reaper.is_subreaper(),
        ))
    }
}

/// What telling a process's parent that it has ended leaves to do once
/// PROCESS_MANAGER is released (`ProcessManager::report_exit`): wake
/// these threads, and drop a leader row the parent reaped (condition C8).
/// Done by `process_task::wake_group_parent`.
pub(crate) struct GroupExited {
    pub(crate) signal_wake: Option<u64>,
    pub(crate) waiters: Option<ChildWaiters>,
    pub(crate) reaped: Option<Process>,
}

/// Why a trace ends (`ProcessManager::end_trace`).
pub(crate) enum TraceEnd {
    /// The tracer detaches, takes the end of a tracee that is no child of its
    /// own, or has ended itself. A tracee in a stop goes on with this signal,
    /// sent by this process and user.
    LetGo(u32, (u32, u32)),
    /// The caller reaps the row in the same hold.
    Reaped,
    /// The tracee, not its process's first thread, executes a program and goes
    /// on under the process's number: nobody can wait for its own any more. The
    /// trace goes on with it.
    Renumbered,
}

/// What the end of a trace leaves to do once PROCESS_MANAGER is released
/// (`TraceEnded::settle` in `syscall::ptrace`).
#[must_use]
pub(crate) struct TraceEnded {
    pub(crate) pid: ProcessId,
    pub(crate) trace: Option<Box<super::ptrace::Trace<ProcessId>>>,
    /// The tracee's thread, when it runs on without a tracer.
    pub(crate) thread: Option<u64>,
    /// The threads of the tracer's process, and of the parent's.
    pub(crate) waiters: [Option<ChildWaiters>; 2],
    /// A thread of the tracer that takes the signal of the tracee's end.
    pub(crate) signal_wake: Option<u64>,
    /// The parent hears of an end that its tracer was to hear of first.
    pub(crate) told: Option<GroupExited>,
}

/// The threads of a process to wake for a change of one of its children: its
/// exit, stop, or continue, or that another thread has reaped it. A child
/// belongs to the whole process (POSIX wait), so any thread may be waiting for
/// it. Whoever makes the change names them in the same PROCESS_MANAGER hold,
/// without allocating, and wakes them once it is released
/// (`process_task::wake_child_waiters`); a thread that starts to wait later
/// sees the change itself. So when a child is reaped before its exit has named
/// the waiters, the reap wakes them. A process with more threads than fit is
/// named in turns, each after the last row of the one before.
#[derive(Clone, Copy)]
pub(crate) struct ChildWaiters {
    group: u64,
    threads: [u64; Self::ROOM],
    count: usize,
    last: ProcessId,
}

impl ChildWaiters {
    const ROOM: usize = 8;

    pub(crate) fn threads(&self) -> &[u64] {
        &self.threads[..self.count]
    }

    /// Whether there may be more threads than these.
    pub(crate) fn full(&self) -> bool {
        self.count == Self::ROOM
    }
}

/// Outcome of the two-event join's reap arm.
pub(crate) enum ReapOutcome {
    /// This caller installed the reap claim, so it owns the status it read. The
    /// payload carries the row when the join completed on this arm, for the
    /// caller to drop after releasing PM.
    Claimed(Option<Process>),
    /// The row was gone, or another waiter had already claimed it. The caller
    /// reaped nothing and must not report a status.
    Refused,
}

pub(crate) struct PreparedExecImage {
    new_page_table: crate::memory::process_memory::UnpublishedPageTable,
    loaded_elf: crate::elf::LoadedElf,
    exec_vmas: crate::memory::vma_index::VmaIndex,
    program_name: Option<String>,
    exe: Option<alloc::sync::Arc<crate::fs::vfs::exec::Executable>>,
    cmdline: alloc::sync::Arc<Vec<u8>>,
    /// What lies at the top of the new stack.
    cmdline_area: super::process::StartArea,
    user_stack_size: usize,
    stack_top: VirtAddr,
    stack_bottom: VirtAddr,
    initial_rsp: u64,
    #[cfg(target_arch = "aarch64")]
    initial_tpidr_el0: VirtAddr,
    /// What the image's set-ID bits confer, and the credentials the stack's
    /// auxiliary vector reports; the commit refuses if they no longer hold.
    image: super::credentials::ExecIdentity,
    cred: super::credentials::ProcessCredentials,
}

/// The name of a program that the kernel itself starts, which is its first
/// argument: no exec gave it a pathname.
fn first_argument<'a>(argv: &[&'a [u8]]) -> &'a [u8] {
    let first = argv.first().copied().unwrap_or_default();
    first.strip_suffix(b"\0").unwrap_or(first)
}

/// The environment of init and of the test programs the kernel starts itself.
/// A process started with fork, exec, or spawn gets its environment from its parent.
const FIRST_ENVIRONMENT: [&[u8]; 5] = [
    b"PATH=/bin:/sbin:/usr/local/cbin\0",
    b"HOME=/home\0",
    b"TERM=breenix\0",
    b"USER=root\0",
    b"SHELL=/bin/bsh\0",
];

/// What a spawned child takes from its parent, prepared before the child is
/// built so the row has it when it is inserted (E1-13).
pub(crate) struct SpawnInherit {
    exe: Option<alloc::sync::Arc<crate::fs::vfs::exec::Executable>>,
    parent: ProcessId,
    pgid: ProcessId,
    cwd: crate::fs::namei::SharedWorkingDir,
    namespaces: super::namespaces::Namespaces,
    nice: i8,
    oom_score_adj: crate::fs::procfs::oom_score_adj::Adj,
    persona: u32,
    login_tag: u64,
    ioprio: u16,
    seccomp: super::seccomp::EntryHook,
    limits: alloc::sync::Arc<super::limits::Limits>,
}

/// The numbers that a child about to be made has in the PID namespaces it starts in.
/// They are given back unless its row joins the table (`keep`).
pub(crate) struct Numbered(Option<(PidNs, ProcessId)>);

impl Numbered {
    pub(crate) fn keep(mut self) {
        self.0 = None;
    }
}

impl Drop for Numbered {
    fn drop(&mut self) {
        if let Some((pids, child)) = self.0.take() {
            pids.leave(child);
        }
    }
}

/// Process manager handles all processes in the system
pub struct ProcessManager {
    /// All processes indexed by PID
    processes: Rows<ProcessId, Process>,

    /// Currently running process
    current_pid: Option<ProcessId>,

    /// Next available PID
    next_pid: AtomicU64,

    /// The numbers from `next_pid` on that clone3's set_tid has given
    /// (`choose_pid`).
    chosen_pids: Vec<u64>,

    /// The children that set_tid is being asked for, whose numbers in PID namespaces are
    /// given (`choose_numbers`) and which have no row yet.
    forming: Vec<ProcessId>,

    /// The process row currently designated as init.
    designated_init: Option<ProcessId>,

    /// Next available process base address (for virtual address allocation)
    #[allow(dead_code)]
    next_process_base: VirtAddr,
}

/// A fork between `ProcessManager::begin_fork` and `finish_fork`: what it took
/// from its parent under PROCESS_MANAGER, and its claim on the parent's
/// address space, held while `copy` runs without the lock.
pub(crate) struct ForkCopy {
    parent_pid: ProcessId,
    child_pid: ProcessId,
    /// In the box it keeps as a row.
    child_process: Box<Process>,
    /// The child's mapping metadata, which `copy` fills from the parent's.
    child_mapping: Option<crate::memory::address_space::Mapping>,
    /// The child's user stack bounds, the parent's at the copy.
    child_stack: (u64, u64),
    child_page_table: crate::memory::process_memory::UnpublishedPageTable,
    /// The address space the caller runs in (E2.8). `copy` holds its mapping
    /// lock exclusive and its page-table lock: no fault installs into it, no
    /// mapping call changes it and no revocation edits it meanwhile.
    parent_space: alloc::sync::Arc<crate::memory::address_space::AddressSpace>,
    claim: crate::memory::fork_copy::CopyClaim,
    /// The child's share of the parent's SEM_UNDO adjustments (CLONE_SYSVSEM).
    undo: SharedUndo,
    /// What the clone asks of the row that the copy is for.
    asked: Asked,
}

/// What a fork's clone asks of the child at its publication
/// (`syscall::clone::ForkClone`).
struct Asked {
    /// CLONE_CHILD_SETTID: where the child's memory gets its thread ID.
    child_set_tid: Option<u64>,
    clear_handlers: bool,
    beside: bool,
    /// Its numbers in PID namespaces are given (`choose_numbers`).
    entered: bool,
    event: Option<u32>,
    pidfd: Option<crate::syscall::pidfd::Placed>,
}

/// A fork child's share of its parent's SEM_UNDO adjustments, given back when
/// the child is never published. A published child gives it back as it exits.
pub(crate) struct SharedUndo(Option<(crate::ipc::namespace::Ipc, ProcessId)>);

impl SharedUndo {
    /// The child was published: its exit now gives the share back.
    fn keep(mut self) {
        self.0 = None;
    }
}

impl Drop for SharedUndo {
    fn drop(&mut self) {
        if let Some((ipc, child)) = self.0.take() {
            crate::ipc::sysv::unshare_undo(&ipc, child);
        }
    }
}

/// A fork child's address space until its row is inserted: the table, still
/// in unpublished custody, and its file bindings.
pub(crate) struct ForkChildMemory {
    page_table: crate::memory::process_memory::UnpublishedPageTable,
    mapping: Option<crate::memory::address_space::Mapping>,
    stack: (u64, u64),
    asked: Asked,
}

/// A fork that published no child: its child table and file bindings, and its
/// row if it got as far as building one. The caller drops it after it
/// releases PROCESS_MANAGER, since releasing the leaves of a large child table
/// walks the whole table.
pub(crate) struct AbandonedFork {
    _memory: ForkChildMemory,
    _child_process: Option<Box<Process>>,
}

impl ForkCopy {
    /// Give the child its own bindings of the parent's file mappings and its
    /// copy of the parent's mapping metadata, share the parent's pages with
    /// the child, write-protecting the parent's writable private ones, then
    /// give the claim on the parent's address space up (`CopyClaim::end_copy`).
    ///
    /// Called without PROCESS_MANAGER, with interrupts enabled and preemption
    /// disabled, as `CopyClaim::take` requires. The parent's mapping lock is
    /// taken exclusive and its page-table lock for the whole copy (E2.8): a
    /// parent thread that faults meanwhile refaults until the copy ends, and
    /// a revocation of the parent's file pages waits for it.
    pub(crate) fn copy(&mut self) -> Result<(), &'static str> {
        let parent_space = self.parent_space.clone();
        let parent = parent_space.change(false);
        // Copying from here until before the locks are released: no other
        // CPU's reader or writer of the parent's tables sees this, since each
        // holds the page-table lock (docs/plans/fork-claim-20261208.md).
        self.claim.begin_copy();
        let copied = (|| {
            #[cfg(target_arch = "aarch64")]
            let mut lap = super::stage::Lap::start();
            let vmas = crate::memory::file_map::fork_vmas(
                &parent.mapping.vmas,
                self.child_pid,
                &self.child_page_table,
            )?;
            let skip = crate::memory::file_map::dontcopy_ranges(&parent.mapping.vmas)?;
            let table = parent.tables.table.as_deref().ok_or("Parent process has no page table")?;
            #[cfg(target_arch = "aarch64")]
            lap.lap(super::stage::COPY_VMAS);
            let shared =
                super::fork::setup_cow_pages_with_vmas(table, &mut self.child_page_table, &vmas, &skip)?;
            #[cfg(target_arch = "aarch64")]
            lap.lap(super::stage::COPY_PAGES);
            // The pages shared, for the profiling instrument's fork.pages.
            #[cfg(target_arch = "aarch64")]
            super::stage::work_add(super::stage::FORK_PAGES, shared as u64);
            #[cfg(not(target_arch = "aarch64"))]
            let _ = shared;
            // The child starts with the parent's heap, mmap state, memory
            // usage and stack bounds: its table shares the parent's pages,
            // grown stack pages included.
            let mut mapping = crate::memory::address_space::Mapping::new(
                self.child_process.limits.clone(),
                self.child_pid.as_u64(),
            );
            mapping.vmas = vmas;
            mapping.heap_start = parent.mapping.heap_start;
            mapping.heap_end = parent.mapping.heap_end;
            #[cfg(target_arch = "aarch64")]
            {
                mapping.signal_return = parent.mapping.signal_return;
            }
            mapping.mmap_hint = parent.mapping.mmap_hint;
            mapping.bottom_up = parent.mapping.bottom_up;
            mapping.segments = parent.mapping.segments.clone();
            mapping.image_size = parent.mapping.image_size;
            mapping.image_data_size = parent.mapping.image_data_size;
            self.child_mapping = Some(mapping);
            self.child_stack = (parent.tables.stack_bottom, parent.tables.stack_top);
            Ok(())
        })();
        self.claim.finish_copy();
        drop(parent);
        self.claim.end_copy();
        copied
    }
}

/// The error an exec commit returns while another thread of its process still
/// runs (`ProcessManager::exec_blocked_by_group`). The exec system calls end
/// those threads and wait for them before they commit
/// (`syscall::exec::kill_other_threads`, `wait_for_other_threads`), and on
/// this error they wait again.
pub(crate) const EXEC_GROUP_RUNNING: &str = "exec waits for the other threads of its process";

/// The error an exec commit returns when a CLONE_FILES sharer outside the
/// process grew the descriptor table after `prepare_exec_room` sized room
/// for it, and the extra room was refused. The other threads have been
/// ended by then, so exec ends the process (`syscall::exec_point`).
pub(crate) const EXEC_PAST_POINT_OF_NO_RETURN: &str = "exec room refused past its point of no return";

/// What an exec commit takes that can be refused, made before the other
/// threads of the process are ended (`ProcessManager::prepare_exec_room`,
/// DEV-98(2)). The commit takes its parts; the room itself is dropped after
/// PROCESS_MANAGER is released.
pub(crate) struct ExecRoom {
    prepared: Option<PreparedExecImage>,
    /// The FD_CLOEXEC descriptors the commit takes out, closed when the room
    /// drops or by the caller after `take_closes`.
    closes: crate::ipc::fd::DeferredFdCloses,
    held: Option<HeldExecRoom>,
    /// The program the commit replaced: its last holder lets go of the file,
    /// which must not happen under PROCESS_MANAGER.
    retired_exe: Option<alloc::sync::Arc<crate::fs::vfs::exec::Executable>>,
}

impl ExecRoom {
    /// The descriptors a committed exec closed, for the caller to close as
    /// its last step, outside PROCESS_MANAGER.
    pub(crate) fn take_closes(&mut self) -> crate::ipc::fd::DeferredFdCloses {
        core::mem::take(&mut self.closes)
    }

    /// Exchange the room's closes with `closes`: before a commit, so the
    /// commit adds to the closes a boot-test oracle carries across several
    /// execs, and after it, to hand them back. The room's own empty closes
    /// go back into the room, so no closes are dropped under the oracle's
    /// PROCESS_MANAGER hold. The carried closes first take room for as many
    /// closes as the room holds, which the commit fills without growing
    /// (`FdTable::close_cloexec`); a refusal leaves the descriptors past it
    /// in the table, as the exec system calls' leftovers are.
    #[cfg(feature = "boot_tests")]
    pub(crate) fn swap_closes(&mut self, closes: &mut crate::ipc::fd::DeferredFdCloses) {
        let _ = closes.try_reserve(self.closes.room());
        core::mem::swap(&mut self.closes, closes);
    }
}

struct HeldExecRoom {
    null_stdio: crate::ipc::fd::NullStdio,
    /// The new address space's allocation (`memory::address_space::reserve`).
    space: crate::memory::address_space::SpaceSlot,
    descriptors: crate::ipc::fd::ExecFdRoom,
    /// The entry the wait for the ended threads registers in.
    waiter: crate::syscall::exec::OtherThreadsWaitRoom,
}

impl ProcessManager {
    /// Make the room `pid`'s exec commit takes (`hold_exec_room`), before the
    /// exec system call ends the other threads of its process, taking
    /// PROCESS_MANAGER for it. A refusal returns ENOMEM with no thread ended,
    /// and the image is dropped after PROCESS_MANAGER is released.
    pub(crate) fn prepare_exec_room(pid: ProcessId, prepared: PreparedExecImage) -> Result<ExecRoom, u64> {
        let mut closes = crate::ipc::fd::DeferredFdCloses::default();
        let held = crate::process::with_process_manager(|manager| manager.hold_exec_room(pid, &prepared, &mut closes))
            .unwrap_or(Err("exec allocation failed"))
            .map_err(crate::syscall::exec::manager_errno)?;
        Ok(ExecRoom { prepared: Some(prepared), closes, held: Some(held), retired_exe: None })
    }

    /// `prepare_exec_room` for a caller that holds PROCESS_MANAGER (the
    /// boot-test exec oracles), where a refusal drops the image.
    #[cfg(feature = "boot_tests")]
    pub(crate) fn prepare_exec_room_locked(
        &mut self,
        pid: ProcessId,
        prepared: PreparedExecImage,
    ) -> Result<ExecRoom, &'static str> {
        let mut closes = crate::ipc::fd::DeferredFdCloses::default();
        let held = self.hold_exec_room(pid, &prepared, &mut closes)?;
        Ok(ExecRoom { prepared: Some(prepared), closes, held: Some(held), retired_exe: None })
    }

    /// The room an exec commit takes that can be refused (E1-13, #3371 review
    /// Major 8, DEV-98(2)): the image's `NullStdio`, the old root's entry, the
    /// descriptor-table unshare and the deferred-close room (in `closes`) sized
    /// from the table now, and the new address space's allocation (E2.8). The
    /// old root's entry stays with the row, which only exec's commit pushes to and which keeps its capacity when
    /// `exec_take_over_group` rekeys it.
    fn hold_exec_room(
        &mut self,
        pid: ProcessId,
        prepared: &PreparedExecImage,
        closes: &mut crate::ipc::fd::DeferredFdCloses,
    ) -> Result<HeldExecRoom, &'static str> {
        const NO_MEMORY: &str = "exec allocation failed";
        // The commit checks the credentials again and refuses if they
        // changed, so the image's decide whether it needs these.
        let null_stdio = if prepared.cred.secure() {
            crate::ipc::fd::NullStdio::try_new().map_err(|_| NO_MEMORY)?
        } else {
            crate::ipc::fd::NullStdio::none()
        };
        // The commit retires at most one table, its own old one: a row that
        // leaves a shared space takes no other row's roots (E2.8,
        // `hand_off_address_space`).
        let row = self.processes.live_row_mut(&pid).ok_or("Process not found")?;
        row.pending_old_page_tables.try_reserve(1).map_err(|_| NO_MEMORY)?;
        let descriptors = crate::ipc::fd::ExecFdRoom::try_prepare(&row.fd_table).map_err(|_| NO_MEMORY)?;
        closes.try_reserve(row.fd_table.cloexec_fd_count())?;
        let space = crate::memory::address_space::reserve().map_err(|_| NO_MEMORY)?;
        let waiter = crate::syscall::exec::reserve_other_threads_wait().map_err(|_| NO_MEMORY)?;
        Ok(HeldExecRoom { null_stdio, space, descriptors, waiter })
    }

    /// Check `pid`'s exec room again at its point of no return, under the
    /// PROCESS_MANAGER hold that marks the other threads of its process
    /// (`syscall::exec::kill_other_threads`, #3371 second review Majors 3
    /// and 4). The credentials an exec of the image gives must still be
    /// the ones its image was prepared with (EAGAIN), and the descriptor
    /// room grows to the table as it is now (ENOMEM). An error ends no
    /// thread. After the kill, a marked thread's set*id is refused, so only
    /// an outside CLONE_FS sharer's exit changes the credentials, which
    /// `exec_credentials_hold` accepts; and only a CLONE_FILES sharer
    /// outside the process adds to the table, because an addition by a
    /// marked thread is refused (`ipc::fd::refuse_marked_installer`).
    pub(crate) fn recheck_exec_room(&mut self, pid: ProcessId, room: &mut ExecRoom) -> Result<(), u64> {
        const ESRCH: u64 = crate::syscall::errno::ESRCH as u64;
        const EAGAIN: u64 = crate::syscall::errno::EAGAIN as u64;
        const ENOMEM: u64 = crate::syscall::errno::ENOMEM as u64;
        let prepared = room.prepared.as_ref().ok_or(ESRCH)?;
        if !self.exec_credentials_hold(pid, prepared, false).ok_or(ESRCH)? {
            return Err(EAGAIN);
        }
        let held = room.held.as_mut().ok_or(ESRCH)?;
        let row = self.processes.live_row(&pid).ok_or(ESRCH)?;
        held.descriptors.cover(&row.fd_table).map_err(|_| ENOMEM)?;
        room.closes.cover(row.fd_table.cloexec_fd_count()).map_err(|_| ENOMEM)?;
        Ok(())
    }

    /// Whether `prepared`'s credentials are the ones an exec of its image by
    /// `pid` gives now (`credentials_after_exec`). Past the kill
    /// (`past_kill`), the answer an exec gives with the file-system context
    /// still shared is accepted too: the kill checked the credentials
    /// strictly, and since then only an outside CLONE_FS sharer's exit can
    /// change them, which removes the reason the prepared answer kept the
    /// caller's identity; committing that answer is what an exec a moment
    /// earlier gave. A missing row gives no answer (ESRCH to the caller).
    fn exec_credentials_hold(&self, pid: ProcessId, prepared: &PreparedExecImage, past_kill: bool) -> Option<bool> {
        if self.credentials_after_exec(pid, prepared.image).ok()? == prepared.cred {
            return Some(true);
        }
        Some(past_kill && self.processes.live_row(&pid)?.cred.after_exec(prepared.image, true) == prepared.cred)
    }

    /// Whether an exec by `pid` must wait before it can run its new image as
    /// the process (POSIX exec, S2): another row of its thread group has not
    /// terminated, or `pid` is a thread of another row's process and that
    /// row, the leader's, still holds resources it has not given back
    /// (`Process::is_retired`), or still traces (`syscall::ptrace::release_one`);
    /// `exec_take_over_group` replaces the leader's
    /// row only once its retirement has settled. A row that shares the
    /// address space without sharing the thread group (CLONE_VM only, vfork)
    /// does not make an exec wait: the exec gives the caller a new address
    /// space and leaves the old one to the rows still on it.
    pub(crate) fn exec_waits_for_group(&self, pid: ProcessId) -> bool {
        let Some(row) = self.processes.live_row(&pid) else {
            return false;
        };
        if self.group_has_other_live_rows(pid) {
            return true;
        }
        row.is_non_leader_thread()
            && row
                .thread_group_id
                .and_then(|group| self.processes.live_row(&ProcessId::new(group)))
                .is_some_and(|leader| !leader.is_retired() || self.tracees(leader.id, true).next().is_some())
    }

    /// Whether an exec by `pid` cannot commit yet: another thread of its
    /// process still runs (`exec_waits_for_group`), or `pid` has not taken
    /// over its process's row (`exec_take_over_group`). The exec system calls
    /// do both first (`syscall::exec::wait_for_other_threads`); this keeps a
    /// commit from retiring an address space another thread runs on.
    fn exec_blocked_by_group(&self, pid: ProcessId) -> bool {
        self.exec_waits_for_group(pid)
            || self.processes.live_row(&pid).is_some_and(Process::is_non_leader_thread)
    }

    /// POSIX exec by a thread other than its process's first one (S2): the
    /// process's other threads have ended (`exec_waits_for_group`), so the
    /// calling row becomes the process. It takes the process ID (its thread
    /// group's ID), the parent, the start time and the job-control report
    /// from the leader's row, which leaves the table unreported, and its
    /// children are told their parent's new ID. The thread keeps its signal
    /// mask and pending signals, as POSIX requires. The scheduler goes on
    /// knowing it by its ID, and programs know it by its row's number, which
    /// is now the process's (`Thread::number`, execve(2)).
    ///
    /// Returns the process ID the row now has, and, for once PROCESS_MANAGER is
    /// released, the leader's row for the caller to drop (condition C8) and the
    /// traces that ended for the caller to settle; the
    /// caller then gives the thread's scheduler copy its new owner
    /// (`scheduler::adopt_exec_owner`). When `pid` is not a thread of another
    /// row's process, or that process still runs another thread, there is no
    /// takeover and no row changes.
    #[must_use]
    pub(crate) fn exec_take_over_group(
        &mut self,
        pid: ProcessId,
    ) -> Option<(ProcessId, Option<Process>, [Option<TraceEnded>; 2])> {
        let row = self.processes.live_row(&pid)?;
        if !row.is_non_leader_thread() || self.exec_waits_for_group(pid) {
            return None;
        }
        let leader = ProcessId::new(row.thread_group_id?);
        // Whoever waits for either thread by its number finds neither.
        let traces = [self.end_trace(leader, TraceEnd::Reaped), self.end_trace(pid, TraceEnd::Renumbered)];
        // The leader's row has terminated and retired, so the reap completes
        // the join and removes it. It credits no CPU time: the leader's
        // account is the process's, which the calling row goes on charging.
        let status = self
            .processes
            .live_row(&leader)
            .map(|leader_row| leader_row.exit_code.unwrap_or(0));
        let mut evicted = match status {
            Some(status) => match self.reap_row(leader, leader, status) {
                ReapOutcome::Claimed(evicted) => evicted,
                ReapOutcome::Refused => return None,
            },
            None => None,
        };
        // Exec cannot fail here, so the row goes back in its own box.
        let mut row = self.processes.take(&pid)?;
        if let Some(leader_row) = evicted.as_mut() {
            row.parent = leader_row.parent;
            row.start_ms = leader_row.start_ms;
            row.job.report = leader_row.job.report;
            row.job.report_owed = leader_row.job.report_owed;
            // The leader's children move by relinking their list nodes,
            // which needs no memory past exec's point of no return (E1-13b).
            row.children.append(&mut leader_row.children);
        }
        row.exec_owner_pending = true;
        // Nobody has the number that the row had (`syscall::pidfd`).
        row.signals.thread.row_reaped.store(true, core::sync::atomic::Ordering::Release);
        row.id = leader;
        row.thread_group_id = None;
        row.cpu.set_first_ended(false);
        if let Some(thread) = row.main_thread.as_mut() {
            thread.owner_pid = Some(leader.as_u64());
            if thread.ns_number != 0 {
                thread.ns_number = row.pid_ns.number(leader);
            }
        }
        for child in row.children.iter() {
            if let Some(child_row) = self.processes.live_row_mut(child) {
                child_row.parent = Some(leader);
            }
        }
        // What it traces goes on being traced by it.
        if super::ptrace::any() {
            let traces = self.processes.values_mut().filter_map(|other| other.trace.as_mut());
            for trace in traces.filter(|trace| trace.tracer.thread == pid) {
                trace.tracer.thread = leader;
            }
        }
        crate::ipc::sysv::rename_undo(&row.namespaces.ipc(), pid, leader);
        row.publish_identity();
        self.processes.put(leader, row);
        if self.current_pid == Some(pid) {
            self.current_pid = Some(leader);
        }
        Some((leader, evicted, traces))
    }

    #[cfg(target_arch = "aarch64")]
    fn map_initial_arm64_tls(
        page_table: &mut ProcessPageTable,
        tls_base: VirtAddr,
    ) -> Result<VirtAddr, &'static str> {
        use crate::memory::arch_stub::{Page, PageTableFlags, Size4KiB};

        const TLS_PAGE_SIZE: usize = 4096;
        const TLS_TP_OFFSET: u64 = 0x800;

        let tls_page = Page::<Size4KiB>::containing_address(tls_base);
        let frame = crate::memory::frame_allocator::allocate_frame()
            .ok_or("Failed to allocate frame for ARM64 TLS")?;

        let phys_offset = crate::memory::physical_memory_offset();
        let kernel_virt = phys_offset + frame.start_address().as_u64();
        unsafe {
            core::ptr::write_bytes(kernel_virt.as_mut_ptr::<u8>(), 0, TLS_PAGE_SIZE);
        }

        if let Err(error) = page_table.map_page(
            tls_page,
            frame,
            PageTableFlags::PRESENT | PageTableFlags::WRITABLE | PageTableFlags::USER_ACCESSIBLE,
        ) {
            let _ = crate::memory::frame_allocator::deallocate_leaf_frame(frame);
            return Err(error);
        }

        Ok(VirtAddr::new(
            tls_page.start_address().as_u64() + TLS_TP_OFFSET,
        ))
    }

    /// Create a new process manager
    pub fn new() -> Self {
        ProcessManager {
            processes: Rows::new(),
            current_pid: None,
            // PID 0 is the kernel and PID 1 is reserved for init.
            next_pid: AtomicU64::new(FIRST_ORDINARY_PID),
            chosen_pids: Vec::new(),
            forming: Vec::new(),
            designated_init: None,
            // Start process virtual addresses at USERSPACE_BASE, with 16MB spacing
            next_process_base: VirtAddr::new(crate::memory::layout::USERSPACE_BASE),
        }
    }

    /// PID allocation consults no row: `next_pid` is a bare monotonic counter and
    /// **PID reuse does not exist on this tree**. There is therefore no keyed
    /// lookup on the allocation path for the tombstone predicate to gate, and
    /// DESIGN's "PID reuse is delayed until the tombstone is removed" describes a
    /// mechanism the tree does not have. Declared, not silently skipped (C6).
    ///
    /// A number that clone3's set_tid chose ahead of the counter is passed over.
    fn allocate_ordinary_pid(&self) -> ProcessId {
        let raw = loop {
            let raw = self.next_pid.fetch_add(1, Ordering::SeqCst);
            if !self.chosen_pids.contains(&raw) {
                break raw;
            }
        };
        crate::tracing::providers::teardown::record_ordinary_pid_allocation(raw, RESERVED_INIT_PID);
        ProcessId::new(raw)
    }

    /// Take `number` for a child that is about to be made (clone3's set_tid).
    /// EEXIST for one that the counter has passed or that was chosen before,
    /// though its process may be gone: a number is given once in a boot.
    pub(crate) fn choose_pid(&mut self, number: u64) -> Result<ProcessId, u64> {
        let next = self.next_pid.load(Ordering::SeqCst);
        if number < next || self.chosen_pids.contains(&number) {
            return Err(crate::syscall::errno::EEXIST as u64);
        }
        self.chosen_pids.retain(|&chosen| chosen >= next);
        self.chosen_pids.try_reserve(1).map_err(|_| crate::syscall::errno::ENOMEM as u64)?;
        self.chosen_pids.push(number);
        Ok(ProcessId::new(number))
    }

    /// No child was made with `number`: another may choose it.
    pub(crate) fn release_pid(&mut self, number: ProcessId) {
        self.chosen_pids.retain(|&chosen| chosen != number.as_u64());
    }

    /// Take set_tid's `numbers`, the innermost first, in `pids` and in those above it
    /// for a child that is about to be made. `settle_numbers` follows.
    pub(crate) fn choose_numbers(&mut self, pids: &PidNs, numbers: &[u32]) -> Result<ProcessId, u64> {
        let level = pids.level() as usize;
        self.forming.try_reserve(1).map_err(|_| crate::syscall::errno::ENOMEM as u64)?;
        let child = match numbers.get(level) {
            Some(&number) => self.choose_pid(u64::from(number))?,
            None => self.allocate_ordinary_pid(),
        };
        let given = pids.enter(child, &numbers[..numbers.len().min(level)], &|process| self.goes_by(process));
        match given {
            Ok(()) => {
                self.forming.push(child);
                Ok(child)
            }
            Err(errno) => {
                self.release_pid(child);
                Err(errno as u64)
            }
        }
    }

    /// The child of `choose_numbers` was made, or it was not, and others may choose its
    /// numbers.
    pub(crate) fn settle_numbers(&mut self, pids: &PidNs, child: ProcessId, made: bool) {
        self.forming.retain(|&forming| forming != child);
        if !made {
            self.release_pid(child);
            pids.leave(child);
        }
    }

    /// Whether anything goes by the number of `process`: a row, a process group, a
    /// session, or a child that is being made.
    pub(crate) fn goes_by(&self, process: ProcessId) -> bool {
        self.processes.live_row(&process).is_some()
            || self.forming.contains(&process)
            || self.processes.values().any(|row| !row.is_tombstone() && (row.pgid == process || row.sid == process))
    }

    /// Put `child`, a new process whose row is not in the table yet, in the PID
    /// namespace that its creator's children start in, and count its CPU time
    /// there. `entered` is for one whose numbers set_tid chose, before PROCESS_MANAGER was
    /// taken for the child: the first process can have ended since, whose end ends those
    /// that are in the table then, so the namespace is asked again.
    pub(crate) fn start_in_namespaces(&self, child: &mut Process, entered: bool) -> Result<Numbered, &'static str> {
        let pids = child.namespaces.children.clone();
        let mut numbered = Numbered(None);
        if !pids.is_first() {
            if !pids.is_open() {
                return Err("no process number");
            }
            if !entered {
                pids.enter(child.id, &[], &|process| self.goes_by(process)).map_err(|_| "no process number")?;
                numbered = Numbered(Some((pids.clone(), child.id)));
            }
            child.cpu = alloc::sync::Arc::try_new(crate::task::thread::CpuAccount::new_in(child.id.as_u64(), pids.clone()))
                .map_err(|_| "process allocation failed")?;
            child.signals.set_first_of_namespace(pids.init() == Some(child.id));
            child.names = pids.names(child.id).map_err(|_| "process allocation failed")?;
            child.pid_ns = pids;
        }
        if !child.cred.user_ns.is_first() {
            child.cpu.enter_user_ns();
        }
        Ok(numbered)
    }

    /// The same for a new thread, which is in its process's namespace, and shares its
    /// account.
    pub(crate) fn number_thread(&self, thread: &mut Process, creator: &Process, entered: bool) -> Result<Numbered, &'static str> {
        thread.pid_ns = creator.pid_ns.clone();
        thread.names = creator.names.clone();
        thread.signals.set_first_of_namespace(creator.signals.is_first_of_namespace());
        if !thread.pid_ns.is_open() {
            return Err("no process number");
        }
        if thread.pid_ns.is_first() || entered {
            return Ok(Numbered(None));
        }
        thread.pid_ns.enter(thread.id, &[], &|process| self.goes_by(process)).map_err(|_| "no process number")?;
        Ok(Numbered(Some((thread.pid_ns.clone(), thread.id))))
    }

    /// The parent of a child that `creator` makes: itself, or with CLONE_PARENT
    /// (`beside`) the parent of its process, to which the child's end then sends
    /// the signal that the process's own would. None for init, which has none.
    pub(crate) fn child_parent(&self, creator: ProcessId, beside: bool) -> Option<(ProcessId, Option<u8>)> {
        if !beside {
            return Some((creator, None));
        }
        let leader = ProcessId::new(self.thread_group_of(creator)?);
        let row = self.get_process(leader)?;
        if self.designated_init == Some(leader) || !row.pid_ns.is_first() && row.pid_ns.init() == Some(leader) {
            return None;
        }
        Some((row.parent?, Some(row.exit_signal)))
    }

    /// The signal of `child`'s end to `parent`: the one that clone(2) was given.
    pub(crate) fn queue_end_signal(
        &mut self,
        parent: ProcessId,
        child: ProcessId,
        info: crate::signal::origin::Origin,
    ) -> Option<u64> {
        let signal = self.get_process(child).map(|row| u32::from(row.exit_signal))?;
        if !(1..=crate::signal::constants::NSIG).contains(&signal) {
            return None;
        }
        self.queue_process_signal(parent, signal, info)
    }

    /// Take the just-built row at `provisional_pid` off the publication path and return the
    /// ticket that must be redeemed before it can run. The row must exist. The ticket returned
    /// here is validated at designation, not here.
    pub fn hold_init_publication(
        &mut self,
        provisional_pid: ProcessId,
    ) -> Result<InitDesignationTicket, &'static str> {
        // The failure path retires the row through `remove_process`, never with a raw
        // `self.processes.remove`: only `remove_process` clears `designated_init` when the row
        // being removed is the designated one and bumps ROW_REMOVAL_EPOCH for a parked reclaimer.
        // A raw removal here would leave `designated_init` naming a row that no longer exists.
        let main_thread = self
            .processes
            .live_row_mut(&provisional_pid)
            .and_then(|process| process.main_thread.as_mut())
            // Init is published once, at boot: a refusal stops the boot (plan 7.4).
            .map(|main_thread| Box::try_new(main_thread.publish_to_scheduler()).expect("boot: init thread box"));
        let Some(main_thread) = main_thread else {
            // A failed initial publication owns only its freshly-created stdio
            // descriptors; no pipe/FIFO close notification can be produced here.
            drop(self.remove_process(provisional_pid));
            return Err("init row has no main thread");
        };

        Ok(InitDesignationTicket {
            provisional_pid,
            main_thread,
        })
    }

    /// The single authority on which row is init.
    pub fn designated_init(&self) -> Option<ProcessId> {
        self.designated_init
    }

    /// Redeem a held-publication ticket. Production designation is validated == the reserved
    /// init PID and refuses otherwise. Refusal consumes the ticket and leaves the row in place
    /// for the caller to tear down; it never sets the authority.
    pub fn designate_init(
        &mut self,
        ticket: InitDesignationTicket,
    ) -> Result<InitPublication, &'static str> {
        let InitDesignationTicket {
            provisional_pid: pid,
            main_thread,
        } = ticket;

        if pid.as_u64() != RESERVED_INIT_PID {
            crate::tracing::providers::teardown::record_init_designation(false);
            return Err("init designation PID is not reserved");
        }
        if self
            .processes
            .live_row(&pid)
            .map(|process| process.is_terminated())
            .unwrap_or(true)
        {
            crate::tracing::providers::teardown::record_init_designation(false);
            return Err("init designation row is missing or terminated");
        }
        if self.designated_init.is_some() {
            crate::tracing::providers::teardown::record_init_designation(false);
            return Err("init is already designated");
        }

        self.designated_init = Some(pid);
        crate::tracing::providers::teardown::record_init_designation(true);
        Ok(InitPublication { pid, main_thread })
    }

    /// Publish the designated init row. Returns its main thread for the arch's terminal step
    /// (aarch64 hands it to `scheduler::spawn_as_current`).
    pub fn publish_init(&mut self, publication: InitPublication) -> Box<Thread> {
        crate::tracing::providers::teardown::record_init_publication();
        publication.main_thread
    }

    /// Reparent `children`, the children of `exiting`, within its thread
    /// group, then to the nearest live subreaper ancestor in its PID namespace, else to
    /// the first process of that (`first_of`): each child's `parent` names the row
    /// that adopts it, which is
    /// returned. Without one, the children keep their parent and no adopter
    /// is returned. The adopter's list gains them in `settle_exit_children`,
    /// after the exit has asked which groups it left orphaned.
    pub fn reparent_children_to_init(
        &mut self,
        exiting: ProcessId,
        children: &ChildList,
    ) -> Option<ProcessId> {
        if children.is_empty() {
            return None;
        }

        // A thread's children stay in its process while any sibling survives.
        if let Some(survivor) = self.surviving_thread(exiting) {
            for child in children.iter() {
                if *child == survivor { continue; }
                if let Some(row) = self.processes.live_row_mut(child) {
                    row.parent = Some(survivor);
                }
            }
            return Some(survivor);
        }

        let pids = self.processes.live_row(&exiting).map(|row| row.pid_ns.clone()).unwrap_or_default();
        let reaper = select_child_reaper(
            self.parent_of_process(exiting),
            self.first_of(&pids).filter(|first| *first != exiting),
            self.processes.len(),
            |pid| {
                let (parent, live, subreaper) = self.processes.reaper_ancestor(&pid, &pids)?;
                // A thread may be on its way out while its process, the subreaper, runs on.
                let survivor = if subreaper && !live { self.surviving_thread(pid) } else { None };
                Some((survivor.or_else(|| self.parent_of_process(pid)).or(parent), live, subreaper))
            },
        );
        let Some(reaper) = reaper else {
            crate::tracing::providers::teardown::record_init_reparent(children.len(), false);
            return None;
        };

        for child in children.iter() {
            if let Some(process) = self.processes.live_row_mut(child) {
                process.parent = Some(reaper);
            }
        }
        crate::tracing::providers::teardown::record_init_reparent(children.len(), true);
        Some(reaper)
    }

    /// Who adopts the orphans of `pids`: designated init, or the first process of a
    /// created namespace, even one that is ending, which waits for them all.
    fn first_of(&self, pids: &PidNs) -> Option<ProcessId> {
        if pids.is_first() {
            return self.designated_init;
        }
        let first = pids.init()?;
        let row = self.processes.live_row(&first)?;
        let runs = !row.is_terminated() && !row.exit_started;
        Some(if runs { first } else { self.surviving_thread(first).unwrap_or(first) })
    }

    /// Whether `pid` leads the first process of a created PID namespace in which
    /// another process has a row, though it may have ended: until each has been
    /// reaped, the first is not waited for. So no row outlives the parent that it
    /// names, whoever keeps it: the first process itself, a parent outside, or a tracer.
    fn first_has_members(&self, pid: ProcessId) -> bool {
        PidNs::any() && self.processes.live_row(&pid).is_some_and(|first| {
            !first.pid_ns.is_first() && first.pid_ns.init() == Some(pid) && {
                let member = |row: &&Process| row.pid_ns.is_within(&first.pid_ns) && row.thread_group() != pid;
                self.processes.values().filter(|row| !row.is_tombstone()).any(|row| member(&row))
            }
        })
    }

    /// Whether `pid` is the first process of a created PID namespace and has ended:
    /// what it adopted, or made, is reaped as it ends.
    fn is_ended_first(&self, pid: ProcessId) -> bool {
        PidNs::any() && self.processes.live_row(&pid).is_some_and(|row| {
            row.is_terminated() && !row.pid_ns.is_first() && row.pid_ns.init() == Some(pid) && row.pid_ns.ended()
        })
    }

    /// `exiting` has terminated. If it was the last thread of the first process of a
    /// created PID namespace, no process is made there any more, and those that are
    /// there end too.
    fn end_namespace(&mut self, exiting: ProcessId) {
        let Some(row) = self.processes.live_row(&exiting) else { return };
        let first = row.thread_group();
        if row.pid_ns.is_first() || row.pid_ns.init() != Some(first) || self.group_has_other_live_rows(exiting) {
            return;
        }
        if !row.pid_ns.end() {
            return;
        }
        let members = self.first_has_members(first);
        for row in self.processes.values_mut().filter(|row| !row.is_tombstone()) {
            if row.id == first && members {
                row.members = Members::Doomed;
            } else if row.parent == Some(first) && row.is_terminated() && !row.is_non_leader_thread() && row.cpu.exited() {
                row.adopted = Adopted::Declined;
            }
        }
    }

    /// A created PID namespace whose first process has ended and whose others are to be
    /// sent SIGKILL, once.
    pub(crate) fn take_namespace_end(&mut self) -> Option<PidNs> {
        if !PidNs::any() {
            return None;
        }
        let row = self.processes.values_mut().find(|row| row.members == Members::Doomed && !row.is_tombstone())?;
        row.members = Members::Free;
        Some(row.pid_ns.clone())
    }

    /// Publish the end of the process that `leader` leads, if it has come: its first
    /// thread has ended, none of its others runs, and of a PID namespace whose first
    /// process it is every other process has been reaped. Whoever takes away the last
    /// of these calls this in the same hold of PROCESS_MANAGER, which decides all that a
    /// wait and a pidfd are told of it from then on (`CpuAccount::exited`), and whether
    /// the parent wants it as a zombie at all. For one that is traced, that is decided
    /// as the trace ends (`end_told_late`). Whether it ended here, which is once.
    fn publish_end(&mut self, leader: ProcessId) -> bool {
        let over = self.processes.live_row(&leader).is_some_and(|row| {
            // Each thread lowers the count as it ends, whoever takes its row after.
            row.is_terminated() && !row.is_non_leader_thread() && !row.cpu.exited() && row.lock_owner.live_rows() == 0
        });
        if !over || self.first_has_members(leader) {
            return false;
        }
        if !self.has_tracer(leader) {
            self.decide_zombie(leader);
        }
        if let Some(row) = self.processes.live_row(&leader) {
            row.cpu.mark_exited();
        }
        let _ = self.signal_tracer(leader);
        crate::syscall::pidfd::ended_or_reaped();
        true
    }

    /// A thread of the process that `leader` leads has ended. If the process has with it
    /// (`publish_end`), tell its parent: what is left to do without PROCESS_MANAGER.
    pub(crate) fn process_ended(&mut self, leader: ProcessId) -> Option<GroupExited> {
        self.publish_end(leader).then(|| self.report_exit(leader))
    }

    /// A row of `pids` has been reaped. It may have been the last that the first process
    /// of that namespace, or of one around it, had to wait for. At most one ends here:
    /// its own row holds the next one. Its parent is told by `take_adopted`, or by
    /// the wait that comes first.
    fn publish_end_of_first(&mut self, pids: &PidNs) {
        for pids in core::iter::successors(Some(pids), |pids| pids.parent()).take_while(|pids| !pids.is_first()) {
            let Some(first) = pids.init().filter(|&first| self.publish_end(first)) else { continue };
            if !self.held_for_tracer(first) {
                let _ = self.signal_end(first);
                if let Some(row) = self.processes.live_row_mut(&first) {
                    row.adopted = row.adopted.max(Adopted::Untold);
                }
            }
        }
    }

    /// Queue the signal of `child`'s end to its parent, once, and name the thread to wake
    /// for it. The hold of PROCESS_MANAGER that shows an end to a wait and a pidfd queues
    /// its signals, the parent's here and a tracer's in `signal_tracer`. The wake may
    /// come later: whoever makes it asks here again.
    fn signal_end(&mut self, child: ProcessId) -> Option<u64> {
        let row = self.processes.live_row_mut(&child)?;
        let parent = row.parent?;
        if core::mem::replace(&mut row.end_signalled, true) {
            let signal = u32::from(row.exit_signal);
            return self.signal_wake(parent, signal);
        }
        let info = crate::signal::delivery::child_exit_info(row);
        self.queue_end_signal(parent, child, info)
    }

    /// The same for the tracer of `pid`'s row, if it has ended and the tracer has not been
    /// woken for that yet: SIGCHLD to the thread that traces. A tracer that is the parent
    /// gets the parent's.
    pub(crate) fn signal_tracer(&mut self, pid: ProcessId) -> Option<u64> {
        if !super::ptrace::any() || !self.held_for_tracer(pid) || self.leader_waits_for_group(pid) {
            return None;
        }
        let row = self.processes.live_row_mut(&pid).filter(|row| row.is_terminated())?;
        let info = crate::signal::delivery::child_exit_info(row);
        let trace = row.trace.as_mut().filter(|trace| !trace.end_told)?;
        let tracer = trace.tracer.thread;
        let queued = core::mem::replace(&mut trace.end_signalled, true);
        if !self.get_process(tracer).is_some_and(|tracer| !tracer.is_terminated()) {
            return None;
        }
        if queued {
            return self.signal_wake(tracer, crate::signal::constants::SIGCHLD);
        }
        self.queue_process_signal(tracer, crate::signal::constants::SIGCHLD, info)
    }

    /// Nobody waits for `child`, a process that has ended, if its parent declines zombies
    /// now: no wait finds it any more, and it is reaped with the word of its end.
    fn decide_zombie(&mut self, child: ProcessId) {
        let declined = self.processes.live_row(&child).is_some_and(|row| {
            row.parent.is_some_and(|parent| {
                row.sends_sigchld() && self.declines_zombies(parent) || self.is_ended_first(parent)
            })
        });
        if let Some(row) = self.processes.live_row_mut(&child).filter(|_| declined) {
            row.adopted = Adopted::Declined;
        }
    }

    /// Another thread of `pid`'s process, one that has not begun to exit.
    fn surviving_thread(&self, pid: ProcessId) -> Option<ProcessId> {
        self.thread_group_peer_ids(pid)
            .find(|peer| self.processes.live_row(peer).is_some_and(|row| !row.exit_started))
    }

    /// The parent of the process that `pid` is a thread of: its first thread's.
    /// The row of another thread names the thread that made it, which may be
    /// reaped by now.
    fn parent_of_process(&self, pid: ProcessId) -> Option<ProcessId> {
        let leader = ProcessId::new(self.thread_group_of(pid)?);
        self.processes.live_row(&leader).or_else(|| self.processes.live_row(&pid))?.parent
    }

    /// An exit's bookkeeping for `exiting`'s children, which cannot fail and
    /// makes no allocation (E1-13b). With `reparent`, the children are given to
    /// the row `reparent_children_to_init` chooses; then the process groups
    /// the exit leaves orphaned with a stopped member are marked
    /// (`mark_groups_orphaned_by_exit`), and the adopter's list takes the
    /// children's nodes as they are (`ChildList::append`). Children no row
    /// adopts stay on `exiting`'s list. Children that asked for a signal at the
    /// end of their parent are marked too (`mark_parent_ended`), and so are those
    /// that the adopter has to hear of (`mark_adopted`).
    /// Returns whether a group or a child was marked: the caller then sends the
    /// signals outside PROCESS_MANAGER (`syscall::signal::signal_survivors`).
    pub fn settle_exit_children(&mut self, exiting: ProcessId, reparent: bool) -> bool {
        let mut children = self
            .processes
            .live_row_mut(&exiting)
            .map(|row| core::mem::take(&mut row.children))
            .unwrap_or_default();
        let numbered = self.processes.live_row(&exiting).is_some_and(|row| !row.pid_ns.is_first());
        let bereaved = reparent && self.mark_parent_ended(exiting, &children);
        let adopter = if reparent { self.reparent_children_to_init(exiting, &children) } else { None };
        let orphaned = self.mark_groups_orphaned_by_exit(exiting, &children);
        let mut adopted = false;
        if let Some(adopter) = adopter {
            adopted = self.mark_adopted(exiting, adopter, &children);
            children.retain(|child| *child != adopter);
            if let Some(row) = self.processes.live_row_mut(&adopter) {
                row.children.append(&mut children);
            }
        }
        if let Some(row) = self.processes.live_row_mut(&exiting) {
            row.children.append(&mut children);
        }
        if numbered {
            self.end_namespace(exiting);
        }
        // A tracer is told of the exit, and what the exiting thread traces is
        // let go, in the same steps (`syscall::ptrace::release_one`).
        orphaned || bereaved || adopted || numbered || super::ptrace::any()
    }

    /// Whether `caller` may trace `target`, or look into its memory: the
    /// access mode checks of ptrace(2). This is the one function that decides,
    /// for ptrace, process_vm_readv, process_vm_writev, and what /proc keeps
    /// to a process's owner. The answer holds for as long as the caller holds
    /// PROCESS_MANAGER: credentials, tracers, and exits change only under it.
    pub fn may_access(&self, caller: ProcessId, target: ProcessId, access: super::ptrace::Access) -> bool {
        use super::ptrace::Access;
        let (Some(from), Some(to)) = (self.get_process(caller), self.get_process(target)) else {
            return false;
        };
        let privileged = from.cred.may_trace(&to.cred);
        let open = match access {
            // It asked for this itself: only rights that the tracer lacks
            // stand against it.
            Access::Accept => {
                privileged || to.cred.capabilities.permitted() & !from.cred.capabilities.permitted() == 0
            }
            Access::Attach | Access::Look => from.cred.may_inspect(&to.cred),
        };
        super::ptrace::may(
            access,
            super::ptrace::Target {
                own: self.thread_group_of(caller) == self.thread_group_of(target),
                open,
                ended: to.is_terminated() || to.group_end_status.is_some(),
                traced: to.trace.as_ref().is_some_and(|trace| !trace.gone),
            },
        )
    }

    /// `tracer` as the tracer of `target`, if `may_access` allows it: EPERM
    /// otherwise.
    pub(crate) fn tracer_of(
        &self,
        tracer: Option<ProcessId>,
        target: ProcessId,
        access: super::ptrace::Access,
    ) -> Result<super::ptrace::Tracer<ProcessId>, u64> {
        const EPERM: u64 = crate::syscall::errno::EPERM as u64;
        let thread = tracer.ok_or(EPERM)?;
        let row = self.get_process(thread).filter(|row| !row.is_terminated()).ok_or(EPERM)?;
        if !self.may_access(thread, target, access) {
            return Err(EPERM);
        }
        Ok(super::ptrace::Tracer {
            process: ProcessId::new(row.thread_group_id.unwrap_or(thread.as_u64())),
            thread,
            capable: self.get_process(target).is_some_and(|to| row.cred.may_trace(&to.cred)),
        })
    }

    /// Whether the process of `tracer` traces `pid`'s thread.
    pub fn traces(&self, tracer: ProcessId, pid: ProcessId) -> bool {
        self.get_process(pid).and_then(|row| row.trace.as_ref()).is_some_and(|trace| {
            !trace.gone && Some(trace.tracer.process.as_u64()) == self.thread_group_of(tracer)
        })
    }

    /// Whether `pid`'s row is traced. It is until `end_trace` says otherwise:
    /// after the end of the tracer's thread, whose process may still wait, until
    /// `syscall::ptrace::release_one` has come to it.
    fn has_tracer(&self, pid: ProcessId) -> bool {
        self.get_process(pid).and_then(|row| row.trace.as_ref()).is_some_and(|trace| !trace.gone)
    }

    /// End the trace of `pid`'s row, if it has one. Nothing else ends a trace,
    /// whatever the cause, and no traced row is reaped before: so whoever may
    /// wait for the tracee, any thread of the tracer's process or of the
    /// parent's, is woken each time, looks again, and gets a status or ECHILD. A
    /// tracee in a stop keeps the ended trace (`Trace::gone`) until it has taken
    /// its answer.
    pub(crate) fn end_trace(&mut self, pid: ProcessId, end: TraceEnd) -> Option<TraceEnded> {
        let signal_wake = if matches!(end, TraceEnd::LetGo(..)) { self.signal_tracer(pid) } else { None };
        let row = self.processes.live_row_mut(&pid)?;
        let ended = row.is_terminated();
        let trace = row.trace.as_deref_mut().filter(|trace| !trace.gone)?;
        let tracer = trace.tracer.process;
        let (mut taken, mut thread, mut late) = (None, None, false);
        match end {
            TraceEnd::Renumbered => trace.former = Some(pid.as_u64()),
            TraceEnd::LetGo(signal, from) if !ended => {
                if trace.let_go(signal, from) {
                    taken = row.trace.take();
                }
                row.signals.set_traced(false);
                row.signals.thread.debug.clear_slots();
                // Stopped with its process again, as its other threads are.
                row.signals.thread.mirror.set_job_stopped(row.job.stopped.is_some());
                row.note_trace();
                thread = row.main_thread.as_ref().map(|thread| thread.id);
            }
            TraceEnd::LetGo(..) | TraceEnd::Reaped => {
                taken = row.trace.take();
                late = matches!(end, TraceEnd::LetGo(..));
            }
        }
        let parent = self.parent_of_process(pid);
        let waiters = [Some(tracer), parent].map(|of| of.and_then(|of| self.child_waiters(of)));
        let told = if late { self.end_told_late(pid, tracer) } else { None };
        Some(TraceEnded { pid, trace: taken, thread, waiters, signal_wake, told })
    }

    /// Whether the end of `pid`'s row is for its tracer to hear first: nobody
    /// else reaps it, and its parent is told once the tracer has waited for it
    /// (ptrace(2), "Death under ptrace"). A process that its parent traces ends
    /// as any child does.
    pub(crate) fn held_for_tracer(&self, pid: ProcessId) -> bool {
        self.has_tracer(pid)
            && self.get_process(pid).is_some_and(|row| {
                row.is_non_leader_thread() || !row.parent.is_some_and(|parent| self.traces(parent, pid))
            })
    }

    /// Whether `pid` is a child of `caller`'s process, of whichever of its
    /// threads: what `wait_children` lists.
    pub(crate) fn is_child_of(&self, pid: ProcessId, caller: ProcessId) -> bool {
        let group = self.thread_group_of(caller);
        let parent = self.get_process(pid).filter(|row| !row.is_non_leader_thread()).and_then(|row| row.parent);
        group.is_some() && parent.and_then(|parent| self.thread_group_of(parent)) == group
            || self.wait_children(caller, false).is_ok_and(|mut children| children.any(|child| child == pid))
    }

    /// The end of a traced thread that its tracer has not been told of, and what
    /// telling leaves to do without PROCESS_MANAGER. Each is told once.
    pub(crate) fn take_traced_end(&mut self) -> Option<(ProcessId, GroupExited)> {
        let pid = self.processes.iter().find_map(|(&pid, row)| {
            let untold = row.trace.as_ref().is_some_and(|trace| !trace.gone && !trace.end_told);
            (untold && !row.is_tombstone() && row.is_terminated() && !self.leader_waits_for_group(pid)).then_some(pid)
        })?;
        let signal_wake = self.signal_tracer(pid);
        let trace = self.get_process_mut(pid)?.trace.as_mut()?;
        trace.end_told = true;
        let tracer = trace.tracer.process;
        let waiters = self.child_waiters(tracer);
        Some((pid, GroupExited { signal_wake, waiters, reaped: None }))
    }

    /// `pid`'s row has ended, and its tracer, a thread of `tracer`, has waited
    /// for it or let it go: tell the parent that was not told yet, and reap what
    /// nobody waits for, a thread or a child that its parent declines.
    fn end_told_late(&mut self, pid: ProcessId, tracer: ProcessId) -> Option<GroupExited> {
        let row = self.get_process(pid)?;
        let own_child = row.parent.and_then(|parent| self.thread_group_of(parent)) == Some(tracer.as_u64());
        let thread = row.is_non_leader_thread();
        if !thread {
            if self.leader_waits_for_group(pid) {
                return None;
            }
            self.decide_zombie(pid);
        }
        if thread || own_child {
            return Some(GroupExited { signal_wake: None, waiters: None, reaped: self.reap_if_unwaited(pid) });
        }
        Some(self.report_exit(pid))
    }

    /// A traced thread whose tracer has ended, and the options of its trace.
    pub(crate) fn abandoned_tracee(&self) -> Option<(ProcessId, u32)> {
        self.processes.iter().find_map(|(&pid, row)| {
            let trace = row.trace.as_ref().filter(|trace| !trace.gone && !row.is_tombstone())?;
            let live = self.get_process(trace.tracer.thread).is_some_and(|tracer| !tracer.is_terminated());
            (!live).then_some((pid, trace.options))
        })
    }

    /// The threads that `pid`'s process traces, or `pid` alone with `own_only`.
    pub(crate) fn tracees(&self, pid: ProcessId, own_only: bool) -> impl Iterator<Item = &Process> + '_ {
        let group = self.thread_group_of(pid);
        // No row is looked at while nobody is traced.
        let rows = super::ptrace::any().then(|| self.processes.values());
        rows.into_iter().flatten().filter(move |row| {
            !row.is_tombstone()
                && row.trace.as_ref().is_some_and(|trace| {
                    !trace.gone
                        && Some(trace.tracer.process.as_u64()) == group
                        && (!own_only || trace.tracer.thread == pid)
                })
        })
    }

    /// Mark each of `children`, the children of `exiting`, that asked for a signal at
    /// the end of its parent (PR_SET_PDEATHSIG(2const)), and return whether one did.
    /// The parent is the thread that made the child, or the one that adopted it
    /// later, so it can end before its process does.
    fn mark_parent_ended(&self, exiting: ProcessId, children: &ChildList) -> bool {
        let Some(gone) = self.processes.live_row(&exiting) else { return false };
        let pid = gone.thread_group();
        let mut marked = false;
        for child in children.iter() {
            let Some(row) = self.processes.live_row(child) else { continue };
            // A thread's row is on the list of the thread that made it.
            if row.reaper.death_signal() == 0 || row.reaper.same_process(&gone.reaper) {
                continue;
            }
            // A process runs on after its first thread, whose row stays on the list.
            if !row.is_terminated() || self.thread_group_peer_ids(*child).next().is_some() {
                row.reaper.parent_ended(pid, gone.cred.uid);
                marked = true;
            }
        }
        marked
    }

    /// Mark each of `children` that has something to report as `adopter` takes it over
    /// from `exiting`, and return whether one has. A thread of `adopter`'s process may
    /// be asleep in a wait that finds the child only now: always when the adopter is
    /// another process, and with __WNOTHREAD also when it is another thread of the
    /// same one. Another process was not told of a child's end either, and one that
    /// declines zombies does so here, before any of its threads can look.
    fn mark_adopted(&mut self, exiting: ProcessId, adopter: ProcessId, children: &ChildList) -> bool {
        let ended = if self.thread_group_of(adopter) == self.thread_group_of(exiting) {
            Adopted::Unseen
        } else if self.declines_zombies(adopter) {
            Adopted::Declined
        } else {
            Adopted::Untold
        };
        let same_process = ended == Adopted::Unseen;
        let mut marked = false;
        for child in children.iter() {
            let Some(row) = self.processes.live_row_mut(child) else { continue };
            // To another process than the one it was made for its end is
            // that of any child, and has a signal of its own.
            if !same_process && !row.is_non_leader_thread() {
                row.exit_signal = crate::signal::constants::SIGCHLD as u8;
                row.end_signalled = false;
            }
            let Some(row) = self.processes.live_row(child) else { continue };
            let owed = if row.is_non_leader_thread() {
                continue;
            } else if row.is_terminated() && !self.leader_waits_for_group(*child) {
                ended
            } else if row.job.report.is_some() {
                Adopted::Unseen
            } else {
                continue;
            };
            if let Some(row) = self.processes.live_row_mut(child) {
                // What an earlier adopter was still owed, this one is.
                row.adopted = row.adopted.max(owed);
                marked = true;
            }
        }
        marked
    }

    /// Give the new parent of the next child that `mark_adopted` marked what it is
    /// owed, and return the child and what is left to do without PROCESS_MANAGER
    /// (`process_task::wake_group_parent`). A child that is reaped by now needs no
    /// word. Each step settles a child and makes no allocation (E1-13b).
    pub(crate) fn take_adopted(&mut self) -> Option<(ProcessId, GroupExited)> {
        let (child, owed, parent) = self.processes.iter().find_map(|(&pid, row)| {
            (row.adopted != Adopted::Settled && !row.is_tombstone()).then_some((pid, row.adopted, row.parent))
        })?;
        if owed != Adopted::Unseen {
            return Some((child, self.report_exit(child)));
        }
        if let Some(row) = self.processes.live_row_mut(&child) {
            row.adopted = Adopted::Settled;
        }
        let waiters = parent.and_then(|parent| self.child_waiters(parent));
        Some((child, GroupExited { signal_wake: None, waiters, reaped: None }))
    }

    /// The next signal owed by `mark_parent_ended`, once: the process, the signal, and
    /// the ended parent's process and real user IDs.
    pub fn take_parent_death(&self) -> Option<(ProcessId, super::process::ParentDeath)> {
        self.processes.iter().filter(|(_, row)| !row.is_terminated()).find_map(|(pid, row)| {
            Some((row.thread_group_id.map_or(*pid, ProcessId::new), row.reaper.take_parent_death()?))
        })
    }

    /// Create a new process from an ELF binary
    /// Note: Uses x86_64-specific ELF loader
    #[cfg(target_arch = "x86_64")]
    pub fn create_process(
        &mut self,
        name: String,
        elf_data: &[u8],
        room: crate::task::process_task::ReclaimRoom,
    ) -> Result<ProcessId, &'static str> {
        let pid = self.allocate_ordinary_pid();
        self.build_process_at(pid, name, elf_data, room)?;
        Ok(pid)
    }

    #[cfg(target_arch = "x86_64")]
    fn build_process_at(
        &mut self,
        pid: ProcessId,
        name: String,
        elf_data: &[u8],
        room: crate::task::process_task::ReclaimRoom,
    ) -> Result<(), &'static str> {
        crate::serial_println!(
            "manager.create_process: ENTRY - name='{}', elf_size={}",
            name,
            elf_data.len()
        );

        // Generate a new PID
        crate::serial_println!("manager.create_process: Generating PID");
        crate::serial_println!("manager.create_process: Generated PID {}", pid.as_u64());

        // Create a new page table for this process
        crate::serial_println!("manager.create_process: Creating ProcessPageTable");
        let mut page_table = crate::memory::process_memory::UnpublishedPageTable::new(
            crate::memory::process_memory::ProcessPageTable::new().map_err(|e| {
                log::error!(
                    "Failed to create process page table for PID {}: {}",
                    pid.as_u64(),
                    e
                );
                crate::serial_println!(
                    "manager.create_process: ProcessPageTable creation failed: {}",
                    e
                );
                "Failed to create process page table"
            })?,
            pid.as_u64(),
        )?;
        crate::serial_println!("manager.create_process: ProcessPageTable created");

        // Load the ELF binary into the process's page table
        // Use the standard userspace base address for all processes
        crate::serial_println!("manager.create_process: Loading ELF into page table");
        let loaded_elf = elf::load_elf_into_page_table(elf_data, page_table.as_mut())?;
        crate::serial_println!(
            "manager.create_process: ELF loaded, entry={:#x}",
            loaded_elf.entry_point.as_u64()
        );

        // CRITICAL FIX: Re-map kernel low-half after ELF loading
        // The ELF loader may have created new page tables that don't preserve kernel mappings
        // We need to explicitly ensure the kernel code/data remains mapped
        // Note: This is x86_64-specific due to kernel memory layout differences
        #[cfg(target_arch = "x86_64")]
        {
            use x86_64::structures::paging::{Page, PageTableFlags, PhysFrame, Size4KiB};
            use x86_64::VirtAddr;

            log::info!("Restoring kernel mappings after ELF load...");
            crate::serial_println!("manager.create_process: Restoring kernel mappings");

            // CRITICAL: The kernel is running from the direct physical memory mapping,
            // NOT from the low identity-mapped region!
            // We need to preserve the direct mapping where the kernel actually executes.
            //
            // Based on RIP=0x10000068f65, the kernel is in the 0x100000xxxxx range
            // which is the direct physical memory mapping starting at PHYS_MEM_OFFSET
            //
            // Actually, let's just ensure the kernel's actual physical addresses are mapped
            // Map kernel code/data region: 0x100000 - 0x300000 (2MB physical)
            let kernel_start = 0x100000u64;
            let kernel_end = 0x300000u64;

            for addr in (kernel_start..kernel_end).step_by(0x1000) {
                let page = Page::<Size4KiB>::containing_address(VirtAddr::new(addr));
                let frame = PhysFrame::<Size4KiB>::containing_address(x86_64::PhysAddr::new(addr));

                // Check if already mapped correctly
                if let Some(existing_frame) = page_table.translate_page(VirtAddr::new(addr)) {
                    if existing_frame.as_u64() == addr {
                        continue; // Already mapped correctly
                    }
                }

                // Map with kernel-only access (no USER_ACCESSIBLE)
                let flags = if addr < 0x200000 {
                    // Text section - read-only, executable
                    PageTableFlags::PRESENT | PageTableFlags::GLOBAL
                } else {
                    // Data/BSS sections - read-write
                    PageTableFlags::PRESENT | PageTableFlags::WRITABLE | PageTableFlags::GLOBAL
                };

                if let Err(e) = page_table.map_page(page, frame, flags) {
                    log::error!("Failed to restore kernel mapping at {:#x}: {}", addr, e);
                    return Err("Failed to restore kernel mappings");
                }
            }

            // The kernel's GDT/IDT/TSS/per-CPU structures need no per-process
            // mapping: they live in the master kernel PML4[2] subtree that
            // ProcessPageTable::new() inherits verbatim, and the CPU reads them
            // in Ring 0 with supervisor privilege. The remap this replaced used
            // stale addresses, mapped them onto a nonexistent physical frame,
            // and - because PML4[2] is shared - would have written those PTEs
            // into the kernel's own page tables while recording the table frames
            // it allocated there as this process's retirable custody.

            log::info!("✓ Kernel low-half mappings restored");
            crate::serial_println!("manager.create_process: Kernel mappings restored");

            // Verify the mapping actually worked
            let kernel_test_addr = VirtAddr::new(0x100000);
            match page_table.translate_page(kernel_test_addr) {
                Some(phys_addr) => {
                    log::info!(
                        "✓✓ VERIFIED: Kernel at {:#x} -> {:#x} after restoration",
                        kernel_test_addr.as_u64(),
                        phys_addr.as_u64()
                    );
                }
                None => {
                    log::error!("✗✗ CRITICAL: Kernel still not mapped after restoration!");
                    return Err("Kernel restoration failed!");
                }
            }
        }

        // Create the process
        crate::serial_println!("manager.create_process: Creating Process struct");
        let mut process = Process::new(pid, name.clone(), loaded_elf.entry_point);
        // The exit's room on the reclaim queue, held from before publication (E1-13c).
        process.exit_reclaim_room = Some(room);
        let mut space = crate::memory::address_space::Building::new(
            crate::memory::address_space::Mapping::new(process.limits.clone(), pid.as_u64()),
            Some(page_table.publish()),
            pid.as_u64(),
        );
        // Unpublished-construction ownership boundary (issue 588). From here
        // until the row insert below, every error exit drops this guard, which
        // releases the address space through the same never-installed path exec
        // already uses.
        // claim-lint:ok: planning/green-program/process/588-UNPUBLISHED-CONSTRUCTION-2026-09-07.md (#588)
        let mut unpublished =
            crate::process::unpublished::UnpublishedProcess::new(process, pid.as_u64());
        let process = unpublished.as_mut();

        // Initialize heap tracking - heap starts at end of loaded segments (page aligned)
        let heap_base = loaded_elf.segments_end;
        space.mapping.segments = Some(loaded_elf.segments.clone());
        space.mapping.image_size = loaded_elf.image_size;
        space.mapping.image_data_size = loaded_elf.data_size;
        space.mapping.heap_start = heap_base;
        space.mapping.heap_end = heap_base;
        crate::serial_println!(
            "manager.create_process: Process struct created, heap_start={:#x}",
            heap_base
        );

        // The user stack, where exec puts it: pages the process page table
        // owns, returned with its other leaves.
        use crate::memory::layout::{USER_STACK_REGION_START, USER_STACK_SIZE};
        let stack_top = VirtAddr::new(USER_STACK_REGION_START + USER_STACK_SIZE as u64);
        space.tables.stack_top = stack_top.as_u64();
        space.tables.stack_bottom = stack_top.as_u64() - USER_STACK_SIZE as u64;

        crate::serial_println!(
            "manager.create_process: Mapping user stack into process page table"
        );
        if let Some(ref mut page_table) = space.tables.table {
            let stack_bottom = stack_top - USER_STACK_SIZE as u64;
            crate::memory::process_memory::map_new_user_stack(page_table, stack_bottom.as_u64()..stack_top.as_u64())
                .map_err(|e| {
                    log::error!("Failed to map user stack to process page table: {}", e);
                    "Failed to map user stack in process page table"
                })?;
            crate::serial_println!("manager.create_process: User stack mapped successfully");
        } else {
            return Err("Process page table not available for stack mapping");
        }

        // No arguments or environment, but the runtime still needs the ELF
        // auxiliary vector to discover program headers and initialize TLS.
        let initial_rsp = Self::setup_argv_on_stack(
            space.tables.table
                .as_ref()
                .ok_or("Process page table not available for argv setup")?,
            stack_top.as_u64(),
            process.name.as_bytes(),
            &[],
            &[],
            ExecPlan::static_image(
                loaded_elf.phdr_vaddr,
                loaded_elf.phnum,
                loaded_elf.phentsize,
                loaded_elf.entry_point.as_u64(),
            ),
            &process.cred,
        )?;

        // Create the main thread
        crate::serial_println!("manager.create_process: Creating main thread");
        let thread =
            self.create_main_thread_with_sp(&mut *process, stack_top, VirtAddr::new(initial_rsp))?;
        crate::serial_println!("manager.create_process: Main thread created");
        // The address space, before the thread that runs on it (E2.8).
        process.address_space = Some(space.finish()?);
        process.set_main_thread(thread);
        crate::serial_println!("manager.create_process: Main thread set on process");

        // Insert into process table
        crate::serial_println!("manager.create_process: Inserting process into process table");
        log::info!("Created process {} (PID {})", name, pid.as_u64());
        crate::serial_println!(
            "manager.create_process: SUCCESS - returning PID {}",
            pid.as_u64()
        );
        let row = self.reserve_row()?;
        crate::task::exit_tally::record_start();

        self.processes.insert(row, pid, unpublished.commit());
        Ok(())
    }

    #[cfg(target_arch = "x86_64")]
    pub fn create_init_process_at(
        &mut self,
        provisional_pid: ProcessId,
        name: String,
        elf_data: &[u8],
        room: crate::task::process_task::ReclaimRoom,
    ) -> Result<InitDesignationTicket, &'static str> {
        self.build_process_at(provisional_pid, name, elf_data, room)?;
        self.hold_init_publication(provisional_pid)
    }

    #[cfg(target_arch = "x86_64")]
    pub fn create_init_process(
        &mut self,
        name: String,
        elf_data: &[u8],
        room: crate::task::process_task::ReclaimRoom,
    ) -> Result<InitDesignationTicket, &'static str> {
        self.create_init_process_at(ProcessId::new(RESERVED_INIT_PID), name, elf_data, room)
    }

    /// Create a new process from an ELF binary with argc/argv support (x86_64 version).
    ///
    /// #713: x86 had no argv-carrying process-creation entry point before this — only
    /// `create_process`/`build_process_at` (no argv) existed. This is assembled from
    /// `build_process_at`'s page-table/ELF-load block plus `exec_process_with_argv`'s
    /// `setup_argv_on_stack` call. Its stack is exec's: zeroed pages at exec's fixed
    /// address that the process page table owns (`map_new_user_stack`), so the
    /// table's leaf release returns them (#583) and no per-process address range
    /// is consumed.
    #[cfg(target_arch = "x86_64")]
    pub fn create_process_with_argv<'a>(
        &mut self,
        name: String,
        image: impl Into<crate::exec_elf::ProcessImage<'a>>,
        argv: &[&[u8]],
        cred: &super::credentials::ProcessCredentials,
        parent_pid: Option<ProcessId>,
        room: crate::task::process_task::ReclaimRoom,
    ) -> Result<ProcessId, &'static str> {
        let pid = self.allocate_ordinary_pid();
        self.build_process_with_argv_at(pid, name, image.into(), first_argument(argv), argv, &FIRST_ENVIRONMENT, cred, parent_pid, None, room)?;
        Ok(pid)
    }

    #[cfg(target_arch = "x86_64")]
    fn build_process_with_argv_at(
        &mut self,
        pid: ProcessId,
        name: String,
        image: crate::exec_elf::ProcessImage<'_>,
        path: &[u8],
        argv: &[&[u8]],
        envp: &[&[u8]],
        cred: &super::credentials::ProcessCredentials,
        parent_pid: Option<ProcessId>,
        inherit: Option<SpawnInherit>,
        room: crate::task::process_task::ReclaimRoom,
    ) -> Result<Option<Thread>, &'static str> {
        // --- Page table + ELF load (build_process_at's block) ---
        // A filesystem image arrives already read into its own table.
        let (mut page_table, loaded_elf, image_vmas) = match image.into_loaded(pid.as_u64()) {
            crate::exec_elf::Loaded::Mapped(page_table, loaded_elf, vmas) => {
                (page_table, loaded_elf, vmas)
            }
            crate::exec_elf::Loaded::Bytes(elf_data) => {
                let mut page_table = crate::memory::process_memory::UnpublishedPageTable::new(
                    crate::memory::process_memory::ProcessPageTable::new().map_err(|e| {
                        log::error!(
                            "create_process_with_argv: Failed to create process page table for PID {}: {}",
                            pid.as_u64(),
                            e
                        );
                        "Failed to create process page table"
                    })?,
                    pid.as_u64(),
                )?;
                let loaded_elf = elf::load_elf_into_page_table(&elf_data, page_table.as_mut())?;
                (page_table, loaded_elf, crate::memory::vma_index::VmaIndex::new())
            }
        };

        // Restore kernel low-half mappings after ELF load. Same fixup
        // build_process_at applies, and for the same reason: the ELF loader may
        // have created page tables that don't preserve the kernel's own mappings.
        {
            use x86_64::structures::paging::{Page, PageTableFlags, PhysFrame, Size4KiB};
            use x86_64::VirtAddr;

            let kernel_start = 0x100000u64;
            let kernel_end = 0x300000u64;

            for addr in (kernel_start..kernel_end).step_by(0x1000) {
                let page = Page::<Size4KiB>::containing_address(VirtAddr::new(addr));
                let frame = PhysFrame::<Size4KiB>::containing_address(x86_64::PhysAddr::new(addr));

                if let Some(existing_frame) = page_table.translate_page(VirtAddr::new(addr)) {
                    if existing_frame.as_u64() == addr {
                        continue;
                    }
                }

                let flags = if addr < 0x200000 {
                    PageTableFlags::PRESENT | PageTableFlags::GLOBAL
                } else {
                    PageTableFlags::PRESENT | PageTableFlags::WRITABLE | PageTableFlags::GLOBAL
                };

                if let Err(e) = page_table.map_page(page, frame, flags) {
                    log::error!(
                        "create_process_with_argv: Failed to restore kernel mapping at {:#x}: {}",
                        addr,
                        e
                    );
                    return Err("Failed to restore kernel mappings");
                }
            }

            if page_table.translate_page(VirtAddr::new(0x100000)).is_none() {
                log::error!("create_process_with_argv: Kernel still not mapped after restoration!");
                return Err("Kernel restoration failed!");
            }
        }

        let row_name = crate::task::fallible::try_string(&name).map_err(|_| "process allocation failed")?;
        // A spawned child starts on its parent's descriptors 0, 1 and 2, and
        // init, with no parent, on the console's (DEV-138, #3420 review).
        let parent_fds = match inherit.as_ref() {
            Some(inherit) => Some(&self.processes.live_row(&inherit.parent).ok_or("Parent process not found")?.fd_table),
            None => None,
        };
        let fds = crate::ipc::fd::FdTable::try_for_new_program(parent_fds).map_err(|_| "process allocation failed")?;
        let mut process = Process::try_new(pid, row_name, loaded_elf.entry_point, fds)
            .map_err(|_| "process allocation failed")?;
        // The exit's room on the reclaim queue, held from before publication (E1-13c).
        process.exit_reclaim_room = Some(room);
        process.cmdline = Some(super::process::cmdline_of(argv)?);
        if let Some(parent_pid) = parent_pid {
            crate::tty::ctty::inherit(
                &mut process,
                self.processes.live_row(&parent_pid).ok_or("Parent process not found")?,
            );
        }
        process.cred = cred.clone();
        // A spawned child's inherited limits, before its mapping is built:
        // the space enforces the limits the row reports (#3375 review).
        let mut numbered = Numbered(None);
        if let Some(inherit) = inherit.as_ref() {
            process.limits = inherit.limits.clone();
            process.namespaces = inherit.namespaces.clone();
            numbered = self.start_in_namespaces(&mut process, false)?;
        }
        let mut space = crate::memory::address_space::Building::new(
            crate::memory::address_space::Mapping::new(process.limits.clone(), pid.as_u64()),
            Some(page_table.publish()),
            pid.as_u64(),
        );
        space.mapping.start_image(image_vmas, inherit.as_ref().map_or(0, |inherit| inherit.persona));
        // Unpublished-construction ownership boundary (issue 588). From here
        // until the row insert below, every error exit drops this guard, which
        // releases the address space through the same never-installed path exec
        // already uses.
        // claim-lint:ok: planning/green-program/process/588-UNPUBLISHED-CONSTRUCTION-2026-09-07.md (#588)
        let mut unpublished =
            crate::process::unpublished::UnpublishedProcess::new(process, pid.as_u64());
        let process = unpublished.as_mut();

        let heap_base = loaded_elf.segments_end;
        space.mapping.segments = Some(loaded_elf.segments.clone());
        space.mapping.image_size = loaded_elf.image_size;
        space.mapping.image_data_size = loaded_elf.data_size;
        space.mapping.heap_start = heap_base;
        space.mapping.heap_end = heap_base;

        // --- Stack: where exec puts it, pages the process page table owns ---
        // The stack holds the argument list and the environment, as exec's
        // does (`exec::stack_size`).
        let user_stack_size = crate::syscall::exec::stack_size(path, argv, envp)?;
        use crate::memory::layout::{USER_STACK_REGION_START, USER_STACK_SIZE};
        let stack_top = VirtAddr::new(USER_STACK_REGION_START + USER_STACK_SIZE as u64);
        let stack_bottom = stack_top - user_stack_size as u64;
        space.tables.stack_top = stack_top.as_u64();
        space.tables.stack_bottom = stack_bottom.as_u64();

        if let Some(ref mut page_table) = space.tables.table {
            crate::memory::process_memory::map_new_user_stack(page_table, stack_bottom.as_u64()..stack_top.as_u64())
                .map_err(|e| {
                    log::error!(
                        "create_process_with_argv: Failed to map user stack to process page table: {}",
                        e
                    );
                    "Failed to map user stack in process page table"
                })?;
        } else {
            return Err("Process page table not available for stack mapping");
        }

        // --- argv/envp/auxv (exec_process_with_argv's setup_argv_on_stack call) ---
        let initial_rsp = if let Some(ref page_table) = space.tables.table {
            Self::setup_argv_on_stack(
                page_table,
                stack_top.as_u64(),
                path,
                argv,
                envp,
                ExecPlan::static_image(
                    loaded_elf.phdr_vaddr,
                    loaded_elf.phnum,
                    loaded_elf.phentsize,
                    loaded_elf.entry_point.as_u64(),
                ),
                &process.cred,
            )?
        } else {
            return Err("Process page table not available for argv setup");
        };
        process.cmdline_area = Some(Self::start_area(stack_top.as_u64(), path, argv, envp, initial_rsp));

        // Main thread with the argv-adjusted SP (pointing at argc), not
        // create_main_thread's hardcoded stack_top-16 (precheck C3 — x86 had no
        // SP-carrying thread creator before this).
        let mut thread =
            self.create_main_thread_with_sp(&mut *process, stack_top, VirtAddr::new(initial_rsp))?;
        thread.stack_bottom = stack_bottom;
        // The address space, before the thread that runs on it (E2.8).
        process.address_space = Some(space.finish()?);
        process.set_main_thread(thread);

        log::info!(
            "create_process_with_argv: Created process {} (PID {}) with argc={}",
            name,
            pid.as_u64(),
            argv.len()
        );
        let row = self.reserve_row()?;
        let copy = Self::finish_build(unpublished.as_mut(), inherit)?;
        crate::task::exit_tally::record_start();
        self.processes.insert(row, pid, unpublished.commit());
        numbered.keep();
        Ok(copy)
    }

    /// The last steps of a build that can be refused, before the row is
    /// inserted: a spawned child takes what it inherits (`inherit`) and the
    /// scheduler's copy of its main thread is made (E1-13). Its limits were
    /// taken before its mapping was built, which shares them.
    fn finish_build(
        process: &mut Process,
        inherit: Option<SpawnInherit>,
    ) -> Result<Option<Thread>, &'static str> {
        let copy = match inherit {
            None => None,
            Some(inherit) => {
                process.exe = inherit.exe;
                process.parent = Some(inherit.parent);
                process.pgid = inherit.pgid;
                process.cwd = inherit.cwd;
                process.nice = inherit.nice;
                process.oom_score_adj = inherit.oom_score_adj;
                process.persona = inherit.persona;
                process.start_persona(false);
                process.login_tag = inherit.login_tag;
                process.ioprio = inherit.ioprio;
                process.signals.thread.usage.set_nice(process.nice);
                process.signals.thread.entry.start_with(inherit.seccomp);
                process
                    .fd_table
                    .set_limit(process.limits.get(crate::process::limits::NOFILE).soft);
                let limits = process.limits.clone();
                let thread = process.main_thread.as_mut().ok_or("spawned row has no main thread")?;
                thread.resource_limits = Some(limits);
                Some(thread.try_publish_to_scheduler().map_err(|_| "spawn allocation failed")?)
            }
        };
        Ok(copy)
    }

    /// Spawn a new process from an ELF binary, inheriting parent attributes
    /// (x86_64 version).
    ///
    /// #713: mirrors aarch64's `spawn_process` — the parent-attribute capture and
    /// child-relationship wiring below are arch-neutral logic, ported verbatim; only
    /// the callee, `create_process_with_argv`, needed a genuinely new x86 body.
    ///
    /// Deliberately does NOT touch TTY foreground pgrp the way
    /// `creation::create_user_process` does (precheck C10) — a shell spawning a
    /// child must not steal its own keyboard focus.
    #[cfg(target_arch = "x86_64")]
    pub fn spawn_process<'a>(
        &mut self,
        parent_pid: ProcessId,
        name: String,
        image: impl Into<crate::exec_elf::ProcessImage<'a>>,
        path: &[u8],
        argv: &[&[u8]],
        envp: &[&[u8]],
        exe: Option<alloc::sync::Arc<crate::fs::vfs::exec::Executable>>,
        room: crate::task::process_task::ReclaimRoom,
    ) -> Result<(ProcessId, Thread), &'static str> {
        // Capture parent attributes before creating the child.
        if !crate::process::limits::fork_allowed(self, parent_pid) {
            return Err("Process limit exceeded");
        }
        let (inherit, cred) = {
            let parent = self
                .processes
                .live_row(&parent_pid)
                .ok_or("Parent process not found")?;
            // A parent whose group is dying (a group exit, or a SIGKILL that
            // found it inside this call) starts no process, as a fork refuses
            // (`end_fork_copy`): a group or login-session kill that already
            // passed it would miss the child.
            if parent.group_end_status.is_some() {
                return Err("Parent process is exiting");
            }
            let inherit = SpawnInherit {
                exe,
                parent: parent_pid,
                pgid: parent.pgid,
                cwd: parent.cwd.try_copy().map_err(|_| "spawn allocation failed")?,
                namespaces: parent.namespaces.clone(),
                nice: parent.nice,
                oom_score_adj: parent.oom_score_adj,
                persona: parent.persona,
                login_tag: parent.login_tag,
                ioprio: parent.ioprio,
                seccomp: parent.signals.thread.entry.for_child(),
                limits: parent.limits.try_inherit().map_err(|_| "spawn allocation failed")?,
            };
            (inherit, parent.cred.clone())
        };
        // Room in the parent's children, so that the steps after the row insert
        // do not allocate (E1-13).
        self.processes
            .live_row_mut(&parent_pid)
            .ok_or("Parent process not found")?
            .reserve_child()?;
        // Its parent's tracer sees it start as the child of a fork.
        let trace = self
            .processes
            .live_row(&parent_pid)
            .and_then(|parent| parent.trace.as_ref()?.for_child(super::ptrace::event::FORK))
            .transpose()
            .map_err(|_| "spawn allocation failed")?;
        let child_pid = self.allocate_ordinary_pid();
        let thread = self
            .build_process_with_argv_at(child_pid, name, image.into(), path, argv, envp, &cred, Some(parent_pid), Some(inherit), room)?
            .ok_or("spawned row has no main thread")?;
        if let Some((child, trace)) = self.processes.live_row_mut(&child_pid).zip(trace) {
            Self::start_traced(child, trace);
        }
        if let Some(parent) = self.processes.live_row_mut(&parent_pid) {
            parent.add_child(child_pid);
            parent.note_event(super::ptrace::event::FORK, child_pid.as_u64());
        }

        Ok((child_pid, thread))
    }

    /// Create a new process from an ELF binary (ARM64 version)
    ///
    /// This is simpler than the x86_64 version because:
    /// - ARM64 uses TTBR1 for kernel mappings automatically (no kernel mapping restoration needed)
    /// - Uses ARM64-specific ELF loader
    /// - Uses ARM64-specific ProcessPageTable
    #[cfg(target_arch = "aarch64")]
    pub fn create_process(
        &mut self,
        name: String,
        elf_data: &[u8],
        room: crate::task::process_task::ReclaimRoom,
    ) -> Result<ProcessId, &'static str> {
        crate::serial_println!(
            "manager.create_process [ARM64]: ENTRY - name='{}', elf_size={}",
            name,
            elf_data.len()
        );

        // Generate a new PID
        let pid = self.allocate_ordinary_pid();
        crate::serial_println!(
            "manager.create_process [ARM64]: Generated PID {}",
            pid.as_u64()
        );

        // Create a new page table for this process
        // On ARM64, this creates a TTBR0 page table for userspace only
        // Kernel mappings are handled automatically via TTBR1
        crate::serial_println!("manager.create_process [ARM64]: Creating ProcessPageTable");
        let mut page_table = crate::memory::process_memory::UnpublishedPageTable::new(
            crate::memory::process_memory::ProcessPageTable::new().map_err(|e| {
                log::error!(
                    "ARM64: Failed to create process page table for PID {}: {}",
                    pid.as_u64(),
                    e
                );
                crate::serial_println!(
                    "manager.create_process [ARM64]: ProcessPageTable creation failed: {}",
                    e
                );
                "Failed to create process page table"
            })?,
            pid.as_u64(),
        )?;
        crate::serial_println!("manager.create_process [ARM64]: ProcessPageTable created");

        // Load the ELF binary into the process's page table
        // Use the ARM64-specific ELF loader
        crate::serial_println!("manager.create_process [ARM64]: Loading ELF into page table");
        let loaded_elf = crate::arch_impl::aarch64::elf::load_elf_into_page_table(
            elf_data,
            page_table.as_mut(),
        )?;
        crate::serial_println!(
            "manager.create_process [ARM64]: ELF loaded, entry={:#x}",
            loaded_elf.entry_point
        );

        // NOTE: On ARM64, we skip kernel mapping restoration because:
        // - TTBR1_EL1 always holds kernel mappings (upper half addresses: 0xFFFF...)
        // - TTBR0_EL1 holds userspace mappings (lower half addresses: 0x0000...)
        // - The hardware automatically selects the correct translation table based on address
        // This is a key simplification compared to x86_64 where CR3 holds all mappings

        // Create the process
        crate::serial_println!("manager.create_process [ARM64]: Creating Process struct");
        let entry_point = VirtAddr::new(loaded_elf.entry_point);
        let mut process = Process::new(pid, name.clone(), entry_point);
        // The exit's room on the reclaim queue, held from before publication (E1-13c).
        process.exit_reclaim_room = Some(room);
        let mut space = crate::memory::address_space::Building::new(
            crate::memory::address_space::Mapping::new(process.limits.clone(), pid.as_u64()),
            Some(page_table.publish()),
            pid.as_u64(),
        );
        // Unpublished-construction ownership boundary (issue 588). From here
        // until the row insert below, every error exit drops this guard, which
        // releases the address space through the same never-installed path exec
        // already uses.
        // claim-lint:ok: planning/green-program/process/588-UNPUBLISHED-CONSTRUCTION-2026-09-07.md (#588)
        let mut unpublished =
            crate::process::unpublished::UnpublishedProcess::new(process, pid.as_u64());
        let process = unpublished.as_mut();

        // Initialize heap tracking - heap starts at end of loaded segments (page aligned)
        let heap_base = loaded_elf.segments_end;
        space.mapping.segments = Some(loaded_elf.segments.clone());
        space.mapping.image_size = loaded_elf.image_size;
        space.mapping.image_data_size = loaded_elf.data_size;
        space.mapping.heap_start = heap_base;
        space.mapping.heap_end = heap_base;
        crate::serial_println!(
            "manager.create_process [ARM64]: Process struct created, heap_start={:#x}",
            heap_base
        );

        // The user stack, below USER_STACK_REGION_START as exec puts it: pages
        // the process page table owns, returned with its other leaves.
        use crate::arch_impl::aarch64::constants::USER_STACK_REGION_START;

        const USER_STACK_SIZE: usize = 64 * 1024; // 64KB stack
        let user_stack_top = USER_STACK_REGION_START;
        let user_stack_bottom = user_stack_top - USER_STACK_SIZE as u64;

        crate::serial_println!(
            "manager.create_process [ARM64]: User stack will be at {:#x}-{:#x}",
            user_stack_bottom,
            user_stack_top
        );

        space.tables.stack_top = user_stack_top;
        space.tables.stack_bottom = user_stack_bottom;

        let initial_tpidr_el0 = if let Some(ref mut page_table) = space.tables.table {
            crate::memory::process_memory::map_new_user_stack(
                page_table,
                user_stack_bottom..user_stack_top,
            )
            .map_err(|e| {
                crate::serial_println!(
                    "manager.create_process [ARM64]: user stack mapping FAILED: {}",
                    e
                );
                log::error!(
                    "ARM64: Failed to map user stack to process page table: {}",
                    e
                );
                "Failed to map user stack in process page table"
            })?;
            crate::serial_println!(
                "manager.create_process [ARM64]: User stack mapped successfully"
            );

            Self::map_initial_arm64_tls(page_table, VirtAddr::new(user_stack_top))?
        } else {
            return Err("Process page table not available for stack mapping");
        };

        // No arguments or environment, but the runtime still needs the ELF
        // auxiliary vector to discover program headers and initialize TLS.
        let initial_sp = VirtAddr::new(Self::setup_argv_on_stack(
            space.tables.table
                .as_ref()
                .ok_or("Process page table unavailable")?,
            user_stack_top,
            process.name.as_bytes(),
            &[],
            &[],
            ExecPlan::static_image(
                loaded_elf.phdr_vaddr,
                loaded_elf.phnum,
                loaded_elf.phentsize,
                loaded_elf.entry_point,
            ),
            &process.cred,
        )?);

        // Create the main thread with USERSPACE stack top
        crate::serial_println!("manager.create_process [ARM64]: Creating main thread");
        let user_stack_top_vaddr = VirtAddr::new(user_stack_top);
        let thread = self.create_main_thread_with_sp(
            &mut *process,
            user_stack_top_vaddr,
            initial_sp,
            initial_tpidr_el0,
        )?;
        crate::serial_println!("manager.create_process [ARM64]: Main thread created");
        // The address space, before the thread that runs on it (E2.8).
        process.address_space = Some(space.finish()?);
        process.set_main_thread(thread);
        crate::serial_println!("manager.create_process [ARM64]: Main thread set on process");

        let row = self.reserve_row()?;

        // Insert into process table
        crate::serial_println!(
            "manager.create_process [ARM64]: Inserting process into process table"
        );
        crate::task::exit_tally::record_start();
        self.processes.insert(row, pid, unpublished.commit());

        log::info!("ARM64: Created process {} (PID {})", name, pid.as_u64());
        crate::serial_println!(
            "manager.create_process [ARM64]: SUCCESS - returning PID {}",
            pid.as_u64()
        );

        Ok(pid)
    }

    /// Create a new process from an ELF binary with argc/argv support (ARM64 version)
    ///
    /// This is like `create_process` but also sets up argc/argv on the stack.
    ///
    /// Stack layout at _start (from high to low addresses):
    /// - argv strings (null-terminated)
    /// - padding for 16-byte alignment
    /// - NULL (end of argv pointers)
    /// - argv[n-1] pointer
    /// - ...
    /// - argv[0] pointer
    /// - argc           <- SP points here
    ///
    /// Parameters:
    /// - name: Process name
    /// - elf_data: The ELF binary data
    /// - argv: Array of argument strings (argv[0] is typically the program name)
    ///
    /// Returns: ProcessId on success
    #[cfg(target_arch = "aarch64")]
    pub fn create_process_with_argv<'a>(
        &mut self,
        name: String,
        image: impl Into<crate::exec_elf::ProcessImage<'a>>,
        argv: &[&[u8]],
        cred: &super::credentials::ProcessCredentials,
        parent_pid: Option<ProcessId>,
        room: crate::task::process_task::ReclaimRoom,
    ) -> Result<ProcessId, &'static str> {
        let pid = self.allocate_ordinary_pid();
        self.build_process_with_argv_at(pid, name, image.into(), first_argument(argv), argv, &FIRST_ENVIRONMENT, cred, parent_pid, None, room)?;
        Ok(pid)
    }

    #[cfg(target_arch = "aarch64")]
    fn build_process_with_argv_at(
        &mut self,
        pid: ProcessId,
        name: String,
        image: crate::exec_elf::ProcessImage<'_>,
        path: &[u8],
        argv: &[&[u8]],
        envp: &[&[u8]],
        cred: &super::credentials::ProcessCredentials,
        parent_pid: Option<ProcessId>,
        inherit: Option<SpawnInherit>,
        room: crate::task::process_task::ReclaimRoom,
    ) -> Result<Option<Thread>, &'static str> {
        crate::diag_println!(
            "manager.create_process_with_argv [ARM64]: ENTRY - name='{}', elf_size={}, argc={}",
            name,
            image.len(),
            argv.len()
        );

        // Report the PID selected by the caller.
        crate::diag_println!(
            "manager.create_process_with_argv [ARM64]: Generated PID {}",
            pid.as_u64()
        );

        // Create a new page table for this process and load the ELF into it.
        // A filesystem image arrives already read into its own table.
        crate::diag_println!(
            "manager.create_process_with_argv [ARM64]: Creating ProcessPageTable"
        );
        let (page_table, loaded_elf, image_vmas) = match image.into_loaded(pid.as_u64()) {
            crate::exec_elf::Loaded::Mapped(page_table, loaded_elf, vmas) => {
                (page_table, loaded_elf, vmas)
            }
            crate::exec_elf::Loaded::Bytes(elf_data) => {
                let mut page_table = crate::memory::process_memory::UnpublishedPageTable::new(
                    crate::memory::process_memory::ProcessPageTable::new().map_err(|e| {
                        log::error!(
                            "ARM64: Failed to create process page table for PID {}: {}",
                            pid.as_u64(),
                            e
                        );
                        "Failed to create process page table"
                    })?,
                    pid.as_u64(),
                )?;
                let loaded_elf = crate::arch_impl::aarch64::elf::load_elf_into_page_table(
                    &elf_data,
                    page_table.as_mut(),
                )?;
                (page_table, loaded_elf, crate::memory::vma_index::VmaIndex::new())
            }
        };
        crate::diag_println!(
            "manager.create_process_with_argv [ARM64]: ELF loaded, entry={:#x}",
            loaded_elf.entry_point
        );

        // Create the process
        let entry_point = VirtAddr::new(loaded_elf.entry_point);
        // The runtime constructor and name copy, refused before the row is
        // published (E1-13), as x86-64's build does.
        let row_name = crate::task::fallible::try_string(&name).map_err(|_| "process allocation failed")?;
        // A spawned child starts on its parent's descriptors 0, 1 and 2, and
        // init, with no parent, on the console's (DEV-138, #3420 review).
        let parent_fds = match inherit.as_ref() {
            Some(inherit) => Some(&self.processes.live_row(&inherit.parent).ok_or("Parent process not found")?.fd_table),
            None => None,
        };
        let fds = crate::ipc::fd::FdTable::try_for_new_program(parent_fds).map_err(|_| "process allocation failed")?;
        let mut process = Process::try_new(pid, row_name, entry_point, fds)
            .map_err(|_| "process allocation failed")?;
        // The exit's room on the reclaim queue, held from before publication (E1-13c).
        process.exit_reclaim_room = Some(room);
        process.cmdline = Some(super::process::cmdline_of(argv)?);
        if let Some(parent_pid) = parent_pid {
            crate::tty::ctty::inherit(
                &mut process,
                self.processes.live_row(&parent_pid).ok_or("Parent process not found")?,
            );
        }
        process.cred = cred.clone();
        // A spawned child's inherited limits, before its mapping is built:
        // the space enforces the limits the row reports (#3375 review).
        let mut numbered = Numbered(None);
        if let Some(inherit) = inherit.as_ref() {
            process.limits = inherit.limits.clone();
            process.namespaces = inherit.namespaces.clone();
            numbered = self.start_in_namespaces(&mut process, false)?;
        }
        let mut space = crate::memory::address_space::Building::new(
            crate::memory::address_space::Mapping::new(process.limits.clone(), pid.as_u64()),
            Some(page_table.publish()),
            pid.as_u64(),
        );
        space.mapping.start_image(image_vmas, inherit.as_ref().map_or(0, |inherit| inherit.persona));
        // Unpublished-construction ownership boundary (issue 588). From here
        // until the row insert below, every error exit drops this guard, which
        // releases the address space through the same never-installed path exec
        // already uses.
        // claim-lint:ok: planning/green-program/process/588-UNPUBLISHED-CONSTRUCTION-2026-09-07.md (#588)
        let mut unpublished =
            crate::process::unpublished::UnpublishedProcess::new(process, pid.as_u64());
        let process = unpublished.as_mut();

        // Initialize heap tracking
        let heap_base = loaded_elf.segments_end;
        space.mapping.segments = Some(loaded_elf.segments.clone());
        space.mapping.image_size = loaded_elf.image_size;
        space.mapping.image_data_size = loaded_elf.data_size;
        space.mapping.heap_start = heap_base;
        space.mapping.heap_end = heap_base;

        // The user stack, below USER_STACK_REGION_START as exec puts it: pages
        // the process page table owns, returned with its other leaves.
        use crate::arch_impl::aarch64::constants::USER_STACK_REGION_START;

        // The stack holds the argument list and the environment, as exec's
        // does (`exec::stack_size`).
        let user_stack_size = crate::syscall::exec::stack_size(path, argv, envp)?;

        // Calculate userspace stack addresses
        let user_stack_top = USER_STACK_REGION_START;
        let user_stack_bottom = user_stack_top - user_stack_size as u64;

        crate::diag_println!(
            "manager.create_process_with_argv [ARM64]: User stack will be at {:#x}-{:#x}",
            user_stack_bottom,
            user_stack_top
        );

        space.tables.stack_top = user_stack_top;
        space.tables.stack_bottom = user_stack_bottom;

        let initial_tpidr_el0 = if let Some(ref mut page_table) = space.tables.table {
            crate::memory::process_memory::map_new_user_stack(
                page_table,
                user_stack_bottom..user_stack_top,
            )
            .map_err(|e| {
                log::error!(
                    "ARM64: Failed to map user stack to process page table: {}",
                    e
                );
                "Failed to map user stack in process page table"
            })?;

            Self::map_initial_arm64_tls(page_table, VirtAddr::new(user_stack_top))?
        } else {
            return Err("Process page table not available for stack mapping");
        };

        // Set up argc/argv/envp/auxv on the stack.
        // The stack is now mapped, so we can write to it via physical addresses
        let initial_sp = if let Some(ref page_table) = space.tables.table {
            Self::setup_argv_on_stack(
                page_table,
                user_stack_top,
                path,
                argv,
                envp,
                ExecPlan::static_image(
                    loaded_elf.phdr_vaddr,
                    loaded_elf.phnum,
                    loaded_elf.phentsize,
                    loaded_elf.entry_point,
                ),
                &process.cred,
            )?
        } else {
            return Err("Process page table not available for argv setup");
        };
        process.cmdline_area = Some(Self::start_area(user_stack_top, path, argv, envp, initial_sp));

        crate::diag_println!(
            "manager.create_process_with_argv [ARM64]: argc/argv set up on stack, SP={:#x}",
            initial_sp
        );

        // Create the main thread with the adjusted stack pointer (pointing to argc)
        let mut thread = self.create_main_thread_with_sp(
            &mut *process,
            VirtAddr::new(user_stack_top),
            VirtAddr::new(initial_sp),
            initial_tpidr_el0,
        )?;
        thread.stack_bottom = VirtAddr::new(user_stack_bottom);
        // The address space, before the thread that runs on it (E2.8).
        process.address_space = Some(space.finish()?);
        process.set_main_thread(thread);

        log::info!(
            "ARM64: Created process {} (PID {}) with argc={}",
            name,
            pid.as_u64(),
            argv.len()
        );
        crate::diag_println!(
            "manager.create_process_with_argv [ARM64]: SUCCESS - returning PID {}",
            pid.as_u64()
        );
        let row = self.reserve_row()?;
        let copy = Self::finish_build(unpublished.as_mut(), inherit)?;
        crate::task::exit_tally::record_start();
        self.processes.insert(row, pid, unpublished.commit());
        numbered.keep();
        Ok(copy)
    }

    /// `exe` is the file init was read from, which `/proc/1/exe` names; None
    /// for an image that is in no file. argv[0] is passed to init as given.
    pub fn create_init_process_with_argv_at<'a>(
        &mut self,
        provisional_pid: ProcessId,
        name: String,
        exe: Option<alloc::sync::Arc<crate::fs::vfs::exec::Executable>>,
        image: impl Into<crate::exec_elf::ProcessImage<'a>>,
        argv: &[&[u8]],
        room: crate::task::process_task::ReclaimRoom,
    ) -> Result<InitDesignationTicket, &'static str> {
        self.build_process_with_argv_at(
            provisional_pid,
            name,
            image.into(),
            first_argument(argv),
            argv,
            &FIRST_ENVIRONMENT,
            &super::credentials::ProcessCredentials::root(),
            None,
            None,
            room,
        )?;
        self.processes.live_row_mut(&provisional_pid)
            .ok_or("init process missing")?.exe = exe;
        self.hold_init_publication(provisional_pid)
    }

    pub fn create_init_process_with_argv<'a>(
        &mut self,
        name: String,
        exe: Option<alloc::sync::Arc<crate::fs::vfs::exec::Executable>>,
        image: impl Into<crate::exec_elf::ProcessImage<'a>>,
        argv: &[&[u8]],
        room: crate::task::process_task::ReclaimRoom,
    ) -> Result<InitDesignationTicket, &'static str> {
        self.create_init_process_with_argv_at(
            ProcessId::new(RESERVED_INIT_PID),
            name,
            exe,
            image,
            argv,
            room,
        )
    }

    /// Spawn a new process from an ELF binary, inheriting parent attributes.
    ///
    /// Unlike fork+exec, this creates a fresh process without copying the
    /// parent's page table. This avoids issues with MAP_SHARED GPU pages
    /// being incorrectly refcounted during fork's CoW setup.
    ///
    /// The child inherits the parent's process group, session, and cwd.
    #[cfg(target_arch = "aarch64")]
    pub fn spawn_process<'a>(
        &mut self,
        parent_pid: ProcessId,
        name: String,
        image: impl Into<crate::exec_elf::ProcessImage<'a>>,
        path: &[u8],
        argv: &[&[u8]],
        envp: &[&[u8]],
        exe: Option<alloc::sync::Arc<crate::fs::vfs::exec::Executable>>,
        room: crate::task::process_task::ReclaimRoom,
    ) -> Result<(ProcessId, Thread), &'static str> {
        // Capture parent attributes before creating child
        if !crate::process::limits::fork_allowed(self, parent_pid) {
            return Err("Process limit exceeded");
        }
        let (inherit, cred) = {
            let parent = self
                .processes
                .live_row(&parent_pid)
                .ok_or("Parent process not found")?;
            // A parent whose group is dying (a group exit, or a SIGKILL that
            // found it inside this call) starts no process, as a fork refuses
            // (`end_fork_copy`): a group or login-session kill that already
            // passed it would miss the child.
            if parent.group_end_status.is_some() {
                return Err("Parent process is exiting");
            }
            let inherit = SpawnInherit {
                exe,
                parent: parent_pid,
                pgid: parent.pgid,
                cwd: parent.cwd.try_copy().map_err(|_| "spawn allocation failed")?,
                namespaces: parent.namespaces.clone(),
                nice: parent.nice,
                oom_score_adj: parent.oom_score_adj,
                persona: parent.persona,
                login_tag: parent.login_tag,
                ioprio: parent.ioprio,
                seccomp: parent.signals.thread.entry.for_child(),
                limits: parent.limits.try_inherit().map_err(|_| "spawn allocation failed")?,
            };
            (inherit, parent.cred.clone())
        };
        // Room in the parent's children, so that the steps after the row insert
        // do not allocate (E1-13).
        self.processes
            .live_row_mut(&parent_pid)
            .ok_or("Parent process not found")?
            .reserve_child()?;
        // Its parent's tracer sees it start as the child of a fork.
        let trace = self
            .processes
            .live_row(&parent_pid)
            .and_then(|parent| parent.trace.as_ref()?.for_child(super::ptrace::event::FORK))
            .transpose()
            .map_err(|_| "spawn allocation failed")?;
        let child_pid = self.allocate_ordinary_pid();
        let thread = self
            .build_process_with_argv_at(child_pid, name, image.into(), path, argv, envp, &cred, Some(parent_pid), Some(inherit), room)?
            .ok_or("spawned row has no main thread")?;
        if let Some((child, trace)) = self.processes.live_row_mut(&child_pid).zip(trace) {
            Self::start_traced(child, trace);
        }
        if let Some(parent) = self.processes.live_row_mut(&parent_pid) {
            parent.add_child(child_pid);
            parent.note_event(super::ptrace::event::FORK, child_pid.as_u64());
        }

        crate::diag_println!(
            "[spawn] Created child PID {} for parent PID {}",
            child_pid.as_u64(),
            parent_pid.as_u64()
        );

        Ok((child_pid, thread))
    }

    /// Create the main thread for a process with a specific initial SP (x86_64
    /// version).
    ///
    /// The caller prepares argc/argv/envp/auxv and supplies the stack pointer
    /// at argc; this mirrors aarch64's `create_main_thread_with_sp`.
    #[cfg(target_arch = "x86_64")]
    fn create_main_thread_with_sp(
        &mut self,
        process: &mut Process,
        stack_top: VirtAddr,
        initial_sp: VirtAddr,
    ) -> Result<Thread, &'static str> {
        let fpu = crate::arch_impl::x86_64::fpu::FpuState::allocate(true)?;
        let thread_id = process.id.as_u64();

        let actual_tls_block = VirtAddr::new(0x10000 + thread_id * 0x1000);
        // Dispatch needs the registration (`switch_tls`): a refusal fails
        // the build before the row is published (E1-13).
        crate::tls::register_thread_tls(thread_id, actual_tls_block)?;

        const USER_STACK_SIZE: usize = 64 * 1024;
        let stack_bottom = stack_top - USER_STACK_SIZE as u64;

        let kernel_stack = crate::memory::kernel_stack::allocate_kernel_stack().map_err(|e| {
            log::error!("Failed to allocate kernel stack: {}", e);
            "Failed to allocate kernel stack for thread"
        })?;
        let kernel_stack_top = kernel_stack.top();

        debug_assert!(
            initial_sp.as_u64() & 0xF == 0,
            "initial_sp must be 16-byte aligned"
        );
        let context = crate::task::thread::CpuContext::new(
            process.entry_point,
            initial_sp,
            crate::task::thread::ThreadPrivilege::User,
        );

        let thread = Thread {
            id: thread_id,
            wake: None,
            park: crate::task::park::ParkState::new(),
            name: crate::task::fallible::try_string(&process.name).map_err(|_| "thread allocation failed")?,
            state: crate::task::thread::ThreadState::Ready,
            context,
            stack_top,
            stack_bottom,
            kernel_stack_top: Some(kernel_stack_top),
            kernel_stack_allocation: Some(kernel_stack),
            #[cfg(target_arch = "x86_64")]
            fpu: Some(fpu),
            #[cfg(target_arch = "aarch64")]
            fpsimd: crate::signal::FpsimdContext::initial(),
            tls_block: actual_tls_block,
            sched: crate::task::thread::SchedPolicy::DEFAULT,
            time_slice: 10,
            entry_point: None,
            privilege: crate::task::thread::ThreadPrivilege::User,
            has_started: false,
            blocked_in_syscall: false,
            uninterruptible_io: false,
            saved_by_inline_schedule: false,
            inline_schedule_spsr: 0,
            inline_schedule_prev_elr: 0,
            inline_schedule_caller_lr: 0,
            inline_schedule_saved_sp: 0,
            saved_userspace_context: None,
            wake_time_ns: None,
            realtime_sleep: false,
            timer_pop: None,
            run_start_ticks: 0,
            cpu_ticks_total: 0,
            resource_limits: None,
            cpu_account: None,
            signals: crate::task::fallible::try_arc(crate::signal::ThreadSignals::with_mask(0))
                .map_err(|_| "thread allocation failed")?,
            signal_timers: None,
            address_space: None,
            owner_pid: Some(process.id.as_u64()),
            ns_number: 0,
            cached_ttbr0: 0,
            wait_loop_iters: core::sync::atomic::AtomicU64::new(0),
            kill_custody: core::sync::atomic::AtomicU64::new(0),
            futex_group: core::sync::atomic::AtomicU64::new(0),
            cpu_affinity: None,
        };

        Ok(thread)
    }

    /// Create the main thread for a process with a specific initial SP (ARM64 version)
    ///
    /// This is used when argc/argv has been set up on the stack, so the initial SP
    /// needs to point to argc rather than the top of the stack.
    ///
    /// Parameters:
    /// - process: The process to create the thread for
    /// - stack_top: The top of the stack region (highest address)
    /// - initial_sp: The initial SP value (pointing to argc on the stack)
    #[cfg(target_arch = "aarch64")]
    fn create_main_thread_with_sp(
        &mut self,
        process: &mut Process,
        stack_top: VirtAddr,
        initial_sp: VirtAddr,
        initial_tpidr_el0: VirtAddr,
    ) -> Result<Thread, &'static str> {
        let thread_id = process.id.as_u64();

        // Calculate stack bottom (stack grows down)
        const USER_STACK_SIZE: usize = 64 * 1024;
        let stack_bottom = VirtAddr::new(stack_top.as_u64() - USER_STACK_SIZE as u64);

        // Allocate a kernel stack for exception handling
        let kernel_stack = crate::memory::kernel_stack::allocate_kernel_stack().map_err(|e| {
            log::error!("ARM64: Failed to allocate kernel stack: {}", e);
            "Failed to allocate kernel stack for thread"
        })?;
        let kernel_stack_top = kernel_stack.top();

        log::debug!(
            "ARM64: Allocated kernel stack at {:#x}",
            kernel_stack_top.as_u64()
        );

        // Set up initial context for userspace
        // Use the provided initial_sp which points to argc on the stack
        // setup_argv_on_stack() already ensures 16-byte alignment (ARM64 ABI requirement)
        debug_assert!(
            initial_sp.as_u64() & 0xF == 0,
            "initial_sp must be 16-byte aligned"
        );
        let mut context = crate::task::thread::CpuContext::new(
            process.entry_point,
            initial_sp,
            crate::task::thread::ThreadPrivilege::User,
        );
        context.tpidr_el0 = initial_tpidr_el0.as_u64();

        let thread = Thread {
            id: thread_id,
            wake: None,
            park: crate::task::park::ParkState::new(),
            name: crate::task::fallible::try_string(&process.name).map_err(|_| "thread allocation failed")?,
            state: crate::task::thread::ThreadState::Ready,
            context,
            stack_top,
            stack_bottom,
            kernel_stack_top: Some(kernel_stack_top),
            kernel_stack_allocation: Some(kernel_stack),
            #[cfg(target_arch = "aarch64")]
            fpsimd: crate::signal::FpsimdContext::initial(),
            tls_block: initial_tpidr_el0,
            wait_site: crate::task::thread::WaitSite::default(),
            lockup_progress: Default::default(),
            io_park_epoch: AtomicU64::new(0),
            sched: crate::task::thread::SchedPolicy::DEFAULT,
            time_slice: 10,
            entry_point: None,
            privilege: crate::task::thread::ThreadPrivilege::User,
            has_started: false,
            blocked_in_syscall: false,
            uninterruptible_io: false,
            saved_by_inline_schedule: false,
            inline_schedule_spsr: 0,
            inline_schedule_prev_elr: 0,
            inline_schedule_caller_lr: 0,
            inline_schedule_saved_sp: 0,
            saved_userspace_context: None,
            wake_time_ns: None,
            realtime_sleep: false,
            timer_pop: None,
            run_start_ticks: 0,
            cpu_ticks_total: 0,
            resource_limits: None,
            cpu_account: None,
            signals: crate::task::fallible::try_arc(crate::signal::ThreadSignals::with_mask(0))
                .map_err(|_| "thread allocation failed")?,
            signal_timers: None,
            address_space: None,
            owner_pid: Some(process.id.as_u64()),
            ns_number: 0,
            cached_ttbr0: 0,
            wait_loop_iters: core::sync::atomic::AtomicU64::new(0),
            kill_custody: core::sync::atomic::AtomicU64::new(0),
            futex_group: core::sync::atomic::AtomicU64::new(0),
            cpu_affinity: None,
        };

        Ok(thread)
    }

    #[cfg(all(feature = "boot_tests", target_arch = "x86_64"))]
    pub(crate) fn create_main_thread_for_ownership_stress(
        &mut self,
        process: &mut Process,
        stack_top: VirtAddr,
    ) -> Result<Thread, &'static str> {
        self.create_main_thread_with_sp(process, stack_top, VirtAddr::new(stack_top.as_u64() - 48))
    }

    #[cfg(all(feature = "boot_tests", target_arch = "aarch64"))]
    pub(crate) fn create_main_thread_for_ownership_stress(
        &mut self,
        process: &mut Process,
        stack_top: VirtAddr,
        initial_tpidr_el0: VirtAddr,
    ) -> Result<Thread, &'static str> {
        self.create_main_thread_with_sp(process, stack_top, VirtAddr::new(stack_top.as_u64() - 48), initial_tpidr_el0)
    }

    #[cfg(all(feature = "boot_tests", target_arch = "aarch64"))]
    pub(crate) fn create_main_thread_with_sp_for_ownership_stress(
        &mut self,
        process: &mut Process,
        stack_top: VirtAddr,
        initial_sp: VirtAddr,
        initial_tpidr_el0: VirtAddr,
    ) -> Result<Thread, &'static str> {
        self.create_main_thread_with_sp(process, stack_top, initial_sp, initial_tpidr_el0)
    }

    /// Get the current process ID
    #[allow(dead_code)]
    pub fn current_pid(&self) -> Option<ProcessId> {
        self.current_pid
    }

    /// Set the current process ID (for direct execution)
    #[allow(dead_code)]
    pub fn set_current_pid(&mut self, pid: ProcessId) {
        self.current_pid = Some(pid);

        // Update process state
        if let Some(process) = self.processes.live_row_mut(&pid) {
            process.set_running();
        }
    }

    /// Allocate a new process ID
    pub fn allocate_pid(&self) -> ProcessId {
        self.allocate_ordinary_pid()
    }

    /// Clone admission (tranche-2 P3 / DESIGN AC-7). The parent row's lifecycle is
    /// examined inside the same process-manager transaction that publishes the
    /// child, so no snapshot of it is ever carried across a guard drop. A missing
    /// parent refuses for the same reason a dying one does.
    pub fn admit_clone_into(&self, parent_pid: ProcessId) -> bool {
        let admitted = self
            .processes
            .live_row(&parent_pid)
            .map(Process::admits_clone)
            .unwrap_or(false);
        crate::tracing::providers::teardown::record_clone_admission(admitted);
        admitted
    }

    /// Room for a new process's row, before anything is published.
    pub(crate) fn reserve_row(&mut self) -> Result<RowRoom<Process>, &'static str> {
        self.processes.reserve().map_err(|_| "process allocation failed")
    }

    /// Give back the room a peak of processes left in the table. A place reserved in it is used
    /// in the same hold of PROCESS_MANAGER, so none is outstanding.
    pub(crate) fn release_spare(&mut self) -> bool {
        self.processes.release_spare()
    }

    /// Insert a fully-constructed process into the manager
    pub(crate) fn insert_process(&mut self, room: RowRoom<Process>, pid: ProcessId, process: Process) {
        crate::task::exit_tally::record_start();
        process.publish_identity();
        process.publish_fd_table();
        self.processes.insert(room, pid, process);
    }

    /// `insert_process`, for a boot test's own process.
    #[cfg(feature = "boot_tests")]
    pub(crate) fn insert_test_process(&mut self, pid: ProcessId, process: Process) {
        let room = self.reserve_row().expect("test: process row");
        self.insert_process(room, pid, process);
    }

    /// Reap arm of the two-event join: record that `reaper` collected `status`
    /// for `pid`, then complete the join if retirement already landed.
    ///
    /// Tombstone-VISIBLE by construction: the row it claims is the one it is
    /// turning into a tombstone, and a second reaper of the same row must see the
    /// existing claim rather than a `None` from a blind lookup.
    ///
    /// **P6a condition C3.** The claim is the arbiter for concurrent waiters, and
    /// it is performed in this PM acquisition *before* the caller copies any
    /// status to userspace. Exactly one caller gets `Claimed`; every other one
    /// gets `Refused` and must return `ECHILD` without copying.
    ///
    /// **P6a condition C8.** The removed row is handed back rather than dropped
    /// here, so the caller runs the `Process` destructor after releasing the (on
    /// aarch64, DAIF-masked) PM guard.
    #[must_use]
    pub(crate) fn reap_row(
        &mut self,
        pid: ProcessId,
        reaper: ProcessId,
        status: i32,
    ) -> ReapOutcome {
        let Some(row) = self.processes.row_including_tombstones_mut(&pid) else {
            return ReapOutcome::Refused;
        };
        if !row.claim_reap(reaper, status) {
            return ReapOutcome::Refused;
        }
        // A tombstone is no member of its process group: an orphan mark the
        // row carried is handed on below.
        let left_group = row.job.orphan_hangup.take();
        row.cred.leave();
        let pids = row.pid_ns.clone();
        // The reaped child's CPU time, and that of the children it reaped, is
        // now the reaper's children's time. A thread's row shares its group's
        // account, so only a group leader's reap carries the account.
        let leader = row.thread_group_id.map_or(true, |group| group == pid.as_u64());
        // A waiter has reaped the process (an exec's eviction of its own
        // leader reaps with itself as reaper, and the process goes on).
        if leader && reaper != pid {
            row.cpu.mark_reaped();
        }
        let child_ticks = if leader { row.cpu.ticks() + row.cpu.children_ticks() } else { 0 };
        let (child_user, child_system) = if leader {
            let ((user, system), (c_user, c_system)) = (row.cpu.split_ns(), row.cpu.children_split_ns());
            (user.saturating_add(c_user), system.saturating_add(c_system))
        } else {
            (0, 0)
        };
        let mut usage = row.cpu.finished.read();
        usage.merge(row.cpu.waited.read());
        if let Some(reaper_row) = self.processes.live_row(&reaper) {
            if leader {
                reaper_row.cpu.waited.add(usage);
            }
            reaper_row.cpu.add_children(child_ticks);
            reaper_row.cpu.add_children_ns(child_user, child_system);
        }
        if let Some(pgid) = left_group {
            self.hand_on_orphan_hangup(pgid);
        }
        crate::trace_count!(crate::tracing::providers::teardown::TOMBSTONE_RESIDENT);
        let evicted = self.remove_row_joined(pid);
        if evicted.is_some() {
            crate::trace_count!(crate::tracing::providers::teardown::TOMBSTONE_JOIN_REAP_SECOND);
        }
        // Here, so that no path that reaps, an adopter's included, can leave it out.
        crate::syscall::pidfd::ended_or_reaped();
        self.publish_end_of_first(&pids);
        ReapOutcome::Claimed(evicted)
    }

    /// The credentials process `pid` has after it executes an image that
    /// confers `image` (`ProcessCredentials::after_exec`): ESRCH without a
    /// live row, and EPERM for a program that would lack capabilities of its file
    /// (`Capabilities::may_exec`). The other threads of its own process end before the image
    /// runs, so only another process counts as sharing its file-system context
    /// (CLONE_FS). That is looked for only when there is an identity to
    /// withhold.
    pub(crate) fn credentials_after_exec(
        &self,
        pid: ProcessId,
        image: super::credentials::ExecIdentity,
    ) -> Result<super::credentials::ProcessCredentials, i32> {
        let caller = self.processes.live_row(&pid).ok_or(crate::syscall::errno::ESRCH)?;
        if !caller.cred.capabilities.may_exec(image.capabilities) {
            return Err(crate::syscall::errno::EPERM);
        }
        let group = caller.thread_group_id.unwrap_or(pid.as_u64());
        let shared_fs = image.any()
            && self.iter_processes().any(|(other, row)| {
                !row.is_terminated()
                    && row.thread_group_id.unwrap_or(other.as_u64()) != group
                    && row.cwd.same_as(&caller.cwd)
            });
        // Nor does it get rights that its tracer lacked when it attached: it
        // could be made to use them (execve(2)).
        let traced = caller.trace.as_ref().is_some_and(|trace| !trace.gone && !trace.tracer.capable);
        Ok(caller.cred.after_exec(image, shared_fs || traced))
    }

    /// Whether another live row, a thread or a process, shares `pid`'s root
    /// and working directory through `CLONE_FS`.
    pub(crate) fn shares_working_dir(&self, pid: ProcessId) -> bool {
        self.processes.live_row(&pid).is_some_and(|process| {
            self.iter_processes()
                .any(|(other, row)| other != pid && !row.is_terminated() && row.cwd.same_as(&process.cwd))
        })
    }

    /// Retirement arm of the two-event join: settle one of `pid`'s outstanding
    /// retirement receipts, then complete the join if the reap already landed.
    ///
    /// Tombstone-VISIBLE: by the time a receipt retires, the row may already have
    /// been reaped, and a blind lookup would silently drop the latch. `Process`
    /// refuses the latch on a row that has not terminated and while any other
    /// receipt naming the row is still outstanding (condition C4), so a foreign
    /// receipt cannot free the row out from under a live obligation.
    ///
    /// Returns the removed row for the caller to drop outside PM (condition C8).
    #[must_use]
    pub(crate) fn retire_row(&mut self, pid: ProcessId) -> Option<Process> {
        let row = self.processes.row_including_tombstones_mut(&pid)?;
        if !row.settle_retirement_receipt() {
            return None;
        }
        let evicted = self.remove_row_joined(pid);
        if evicted.is_some() {
            crate::trace_count!(crate::tracing::providers::teardown::TOMBSTONE_JOIN_RETIRE_SECOND);
        }
        evicted
    }

    /// The two-event join's removal, and the only conditional path into the row
    /// destructor. Reached from `reap_row` and `retire_row` and from nowhere
    /// else: `tests/teardown_structure.rs` pins that by census shape.
    ///
    /// Removes the row only when every term of the retention rule holds — the
    /// row was reaped, its retirement obligations have all ended, and its exit
    /// ledger is settled. Otherwise the row stays resident as a tombstone and the
    /// other arm removes it when it lands.
    #[must_use]
    fn remove_row_joined(&mut self, pid: ProcessId) -> Option<Process> {
        let row = self.processes.row_including_tombstones_mut(&pid)?;
        if !(row.is_reaped() && row.is_retired() && row.ledger_settled()) {
            return None;
        }
        let evicted = self.take_row_unconditionally(pid);
        if evicted.is_some() {
            crate::trace_count!(crate::tracing::providers::teardown::TOMBSTONE_REMOVED);
            crate::trace_count_add!(
                crate::tracing::providers::teardown::TOMBSTONE_RESIDENT,
                u64::MAX
            );
        }
        evicted
    }

    /// Unconditional row extraction; the caller destroys the row after PM unlock.
    ///
    /// The sole clearer of `designated_init` and the sole bumper of
    /// `ROW_REMOVAL_EPOCH`, for rows that were never reaped and will never be
    /// retired: the creation-failure retire in `hold_init_publication`, the
    /// `p1_row_epoch_gate` harness, and the in-kernel teardown oracles. Live
    /// reaps do **not** come here — they go through the join.
    #[must_use]
    pub fn remove_process(&mut self, pid: ProcessId) -> Option<Process> {
        self.take_row_unconditionally(pid)
    }

    /// The single raw removal of a row from the process-row map, plus the two
    /// PM-owned effects that must accompany it. Both entry points above delegate
    /// here, so `PROCESS_ROW_MAP_MUTATIONS`, `DESIGNATED_INIT_WRITES` and
    /// `ROW_REMOVAL_EPOCH_BUMPS` keep exactly one row each.
    ///
    /// Returns the row so a caller in a masked window can drop it later.
    #[must_use]
    fn take_row_unconditionally(&mut self, pid: ProcessId) -> Option<Process> {
        let row = self.processes.remove(&pid)?;
        if let Some(pgid) = row.job.orphan_hangup {
            self.hand_on_orphan_hangup(pgid);
        }
        // Publishing the row counted a start (exit_tally::record_start beside
        // each insert into the map). A terminated row recorded its exit in
        // terminate or terminate_minimal; a row removed live reaches neither.
        if !row.is_terminated() {
            crate::task::exit_tally::withdraw_start();
        }
        if self.designated_init == Some(pid) {
            self.designated_init = None;
            crate::tracing::providers::teardown::record_init_designation_retired();
        }
        crate::task::process_task::note_process_row_removed();
        Some(row)
    }

    /// Rows that have been reaped and are waiting on the other join arm. The
    /// tombstone-VISIBLE census reader that cross-checks the `TOMBSTONE_RESIDENT`
    /// gauge against the map itself.
    ///
    /// Boot-test only, and deliberately so: in production the gauge *is* the
    /// reader — it is registered in the teardown provider's inventory and read
    /// through it — and a row-walking census on the production path would be a
    /// second authority for the same fact.
    #[cfg(feature = "boot_tests")]
    pub(crate) fn tombstone_row_count(&self) -> usize {
        self.processes
            .values()
            .filter(|row| row.is_tombstone())
            .count()
    }

    /// Get a reference to a process
    #[allow(dead_code)]
    pub fn get_process(&self, pid: ProcessId) -> Option<&Process> {
        self.processes.live_row(&pid)
    }

    /// Get a mutable reference to a process
    #[allow(dead_code)]
    pub fn get_process_mut(&mut self, pid: ProcessId) -> Option<&mut Process> {
        self.processes.live_row_mut(&pid)
    }

    /// Locked half of process exit. The sole caller is
    /// `process::exit_process_and_retire`, which tells the parent if the process has
    /// ended (`process_ended`), drops PM before enqueueing the
    /// returned receipt, and sends those that this exit left behind their
    /// signals when the second result is true (`settle_exit_children`).
    pub(crate) fn exit_process_locked(
        &mut self,
        pid: ProcessId,
        exit_code: i32,
    ) -> (Option<super::RetirementReceipt>, bool) {
        let already_terminated = match self.processes.live_row(&pid) {
            Some(process) => process.is_terminated(),
            None => return (None, false),
        };
        crate::tracing::providers::teardown::record_exit_request(already_terminated);
        // The rest of the thread group may still run on this row's address
        // space: it moves to one of them before this exit releases it (#1321).
        self.hand_off_address_space(pid);

        let mut receipt = None;
        if let Some(process) = self.processes.live_row_mut(&pid) {
            if !already_terminated {
                process.exit_notifications.seed();
            }

            // `terminate` left this row's address space for its exit because
            // the group still ran on it; nothing has walked it.
            let deferred_release =
                already_terminated && core::mem::take(&mut process.address_space_release_deferred);
            if already_terminated && !deferred_release {
                // Preserve the single-CoW-decref invariant: external terminate()
                // already released these leaves, and the table's released mark
                // keeps the receipt's walk from releasing them again. Its tables
                // retire through the receipt; file bindings go with the table.
                receipt = crate::task::process_task::defer_remaining_tables(process)
                    .map(super::RetirementReceipt::from_reclaim);
                // P6a condition C2, path (b): a row holding no tables (its first
                // exit took them) gets no receipt here, so no `record_reclaim`
                // arrives for this arm. The latch is still refused while a receipt from this row's
                // first exit is outstanding, so a repeat exit cannot retire a row
                // whose resources are still in flight.
                if receipt.is_none() {
                    process.note_resources_absent();
                }
            } else {
                // Fault exits always defer: the two-epoch grace covers both a
                // peer's pre-shadow-stamp dispatch window and hardware root lag.
                // A peer's own fault shadow-clear window remains the same parked
                // structural issue as normal-exit deferral.
                let reclaim = crate::task::process_task::defer_process_resources(process);
                receipt = Some(super::RetirementReceipt::from_reclaim(reclaim));

                // Keep termination after release/deferral. Once page_table is None,
                // cleanup_cow_frames() cannot repeat the CoW walk; restoring the old
                // order would walk the same CoW mappings twice.
                process.terminate(exit_code);
            }

            // If this was the current process, clear it
            if self.current_pid == Some(pid) {
                self.current_pid = None;
            }

        }

        // The children go to their reaper, and the groups this exit orphans
        // are marked, asked once per row whichever exit path gets here first.
        let orphaned = self.settle_exit_children(pid, true);

        // Class-A SIGCHLD obligation: `process_ended` performs the PM-owned effect in this
        // same acquisition, now or as the last thread ends. Repeat exit paths do neither.
        if let Some(process) = self.processes.live_row_mut(&pid) {
            process.exit_notifications.complete_sigchld();
        }

        (receipt, orphaned)
    }

    /// NOFILE is shared by CLONE_VM siblings even when their FD tables differ.
    pub fn set_group_fd_limit(
        &mut self,
        limits: &alloc::sync::Arc<super::limits::Limits>,
        soft: u64,
    ) {
        for (_, process) in self.processes.iter_mut() {
            if alloc::sync::Arc::ptr_eq(&process.limits, limits) {
                process.fd_table.set_limit(soft);
            }
        }
    }

    /// Get all process IDs.
    ///
    /// Tombstone-blind, like every other live-process query: once a row is
    /// reaped it is no longer a process anyone may enumerate.
    #[allow(dead_code)]
    /// The test programs' and self-tests' form: their callers have no error
    /// return, so a refused list stops the kernel, as before E1-13.
    pub fn all_pids(&self) -> Vec<ProcessId> {
        let mut pids = Vec::new();
        pids.try_reserve_exact(self.processes.len()).expect("test: process list");
        for (pid, row) in self.processes.iter() {
            if !row.is_tombstone() {
                crate::task::fallible::push_reserved(&mut pids, *pid);
            }
        }
        pids
    }

    /// Get process count. Tombstone-blind.
    #[allow(dead_code)]
    pub fn process_count(&self) -> usize {
        self.processes
            .values()
            .filter(|row| !row.is_tombstone())
            .count()
    }

    /// Receipts whose resources have not retired, including reaped tombstones.
    /// Queue lengths alone omit receipts temporarily owned by the drain and
    /// receipts created under PM before their publisher can enqueue them.
    pub(crate) fn outstanding_retirement_receipts(&self) -> u64 {
        self.processes.values()
            .map(|row| u64::from(row.outstanding_retirement_receipts()))
            .sum()
    }

    /// Iterate over all processes (for diagnostics). Tombstone-blind.
    pub fn iter_processes(&self) -> impl Iterator<Item = (ProcessId, &Process)> {
        self.processes
            .iter()
            .filter(|(_, row)| !row.is_tombstone())
            .map(|(pid, p)| (*pid, p))
    }

    /// The processes from `pid` on, in the order of their IDs. Tombstone-blind.
    pub fn processes_from(&self, pid: ProcessId) -> impl Iterator<Item = (ProcessId, &Process)> {
        self.processes
            .range(pid..)
            .filter(|(_, row)| !row.is_tombstone())
            .map(|(pid, p)| (*pid, p))
    }

    /// The highest process ID in the table.
    pub fn last_pid(&self) -> Option<ProcessId> {
        self.processes.last_key_value().map(|(pid, _)| *pid)
    }

    /// Iterate mutably over all processes. Tombstone-blind.
    pub fn iter_processes_mut(&mut self) -> impl Iterator<Item = (ProcessId, &mut Process)> {
        self.processes
            .iter_mut()
            .filter(|(_, row)| !row.is_tombstone())
            .map(|(pid, p)| (*pid, p))
    }

    /// Whether process group `pgid` is orphaned (POSIX.1-2024, "Orphaned
    /// Process Group"): no member has a parent in another group of its session,
    /// which could continue the group once it stopped. Only a process still
    /// running counts, as the member or as its parent.
    pub fn process_group_is_orphaned(&self, pgid: ProcessId) -> bool {
        !self
            .processes
            .values()
            .any(|row| row.pgid == pgid && !row.is_terminated() && self.has_job_parent(row))
    }

    /// Whether the parent of `row`'s process keeps `row`'s group from being
    /// orphaned: it runs, in the same session and in another group. The parent
    /// is the one of the row that leads the thread group. Designated init only
    /// adopts processes and continues no job, so it is not such a parent, in
    /// whatever session it runs.
    fn has_job_parent(&self, row: &Process) -> bool {
        let leader = row.thread_group_id.map_or(row.id, ProcessId::new);
        self.processes
            .live_row(&leader)
            .and_then(|leader| self.processes.live_row(&leader.parent?))
            .is_some_and(|parent| {
                !parent.is_terminated()
                    && self.designated_init != Some(parent.thread_group_id.map_or(parent.id, ProcessId::new))
                    && parent.sid == row.sid
                    && parent.pgid != row.pgid
            })
    }

    /// Mark each process group the exit of `exiting` has orphaned and that has
    /// a stopped member, which POSIX _exit then sends SIGHUP and SIGCONT
    /// (`take_orphaned_group`), and return whether there is one. `exiting` has
    /// terminated, and `children`, which were its children, have their new
    /// parent. More than one exit path can come here for one row, and only
    /// the first looks. The rows are walked in place, and most exits find no
    /// stopped process and walk them once. Nothing is allocated (E1-13b).
    pub fn mark_groups_orphaned_by_exit(
        &mut self,
        exiting: ProcessId,
        children: &ChildList,
    ) -> bool {
        match self.processes.live_row_mut(&exiting) {
            Some(row) if !row.job.orphans_sought => row.job.orphans_sought = true,
            _ => return false,
        }
        let mut marked = false;
        loop {
            let orphaned = self
                .processes
                .values()
                .filter(|row| {
                    row.job.stopped.is_some() && row.job.orphan_hangup.is_none() && !row.is_terminated()
                })
                .map(|row| row.pgid)
                .find(|&pgid| {
                    self.exit_cut_job_parent(exiting, children, pgid) && self.process_group_is_orphaned(pgid)
                });
            let Some(pgid) = orphaned else {
                return marked;
            };
            // The stopped member found above is marked here, so the loop ends.
            self.mark_orphan_hangup(pgid);
            marked = true;
        }
    }

    /// Whether group `pgid` had, until `exiting` ended, a member and a parent
    /// that kept it from being orphaned (`has_job_parent`), of which `exiting`
    /// was one: the member, or the parent of one of `children`. A group that
    /// had none was orphaned before this exit.
    fn exit_cut_job_parent(&self, exiting: ProcessId, children: &ChildList, pgid: ProcessId) -> bool {
        let Some(gone) = self.processes.live_row(&exiting) else {
            return false;
        };
        if gone.pgid == pgid {
            return self.has_job_parent(gone);
        }
        children.iter().filter_map(|child| self.processes.live_row(child)).any(|child| {
            child.pgid == pgid && child.sid == gone.sid && self.group_rows(child.id.as_u64()).next().is_some()
        })
    }

    /// Mark the members of group `pgid` as owed SIGHUP and SIGCONT. A
    /// tombstone is no member.
    fn mark_orphan_hangup(&mut self, pgid: ProcessId) {
        for row in self.processes.values_mut().filter(|row| row.pgid == pgid && !row.is_tombstone()) {
            row.job.orphan_hangup = Some(pgid);
        }
    }

    /// Keep group `pgid`'s pending SIGHUP and SIGCONT when a row carrying its
    /// mark has stopped being a member (its row was removed, reaped into a
    /// tombstone, or moved to another group): if no row still carries it, mark
    /// the members now in the group. Rows join a marked group unmarked (a fork
    /// publishes the child as built), so without this the members the exit
    /// found could each go before `take_orphaned_group` while a later member
    /// lives on. A tombstone is no member, so a group whose last member has
    /// gone keeps no mark, and a new group that later takes its number is not
    /// sent its signals. Only members carry a mark, and only their own group's,
    /// so marking a group leaves another group's mark in place.
    /// A scan with no allocation, run only when a marked row leaves.
    fn hand_on_orphan_hangup(&mut self, pgid: ProcessId) {
        if self.processes.values().any(|row| row.job.orphan_hangup == Some(pgid)) {
            return;
        }
        self.mark_orphan_hangup(pgid);
    }

    /// Move the rows of process `group` (its thread group) into process group
    /// `pgid`, and into session `sid` when one is given: setpgid and setsid.
    /// A row leaving a group leaves an orphan mark it carried with the rows
    /// still in that group (`hand_on_orphan_hangup`), so the mark keeps naming
    /// its carrier's own group.
    pub fn set_process_group(&mut self, group: u64, pgid: ProcessId, sid: Option<ProcessId>) {
        let mut left = None;
        for (_, row) in self.iter_processes_mut() {
            if row.thread_group_id.unwrap_or(row.id.as_u64()) != group {
                continue;
            }
            if let Some(mark) = row.job.orphan_hangup.take() {
                left = Some(mark);
            }
            row.pgid = pgid;
            if let Some(sid) = sid {
                row.sid = sid;
            }
            row.publish_identity();
        }
        if let Some(mark) = left {
            self.hand_on_orphan_hangup(mark);
        }
    }

    /// The next process group an exit marked as orphaned
    /// (`mark_groups_orphaned_by_exit`), its marks cleared, for the caller to
    /// send SIGHUP and SIGCONT once PROCESS_MANAGER is released. Each step
    /// clears at least one mark and makes no allocation, so a caller that
    /// takes groups until no mark is left signals each marked group once.
    pub fn take_orphaned_group(&mut self) -> Option<ProcessId> {
        let pgid = self.processes.values().find_map(|row| row.job.orphan_hangup)?;
        for row in self.processes.values_mut().filter(|row| row.job.orphan_hangup == Some(pgid)) {
            row.job.orphan_hangup = None;
        }
        Some(pgid)
    }

    /// Reap `child`, which has terminated, at once when no wait will: it is a
    /// thread of another row's process (`Process::is_non_leader_thread`), or
    /// its parent declined it (`decide_zombie`, `mark_adopted`). One that is
    /// traced has a tracer to wait for it, whatever that does with SIGCHLD. Returns the
    /// row when the join removed it, for the caller to drop after releasing PM
    /// (condition C8).
    #[must_use]
    pub(crate) fn reap_if_unwaited(&mut self, child: ProcessId) -> Option<Process> {
        let row = self.processes.live_row(&child)?;
        if !row.is_terminated() || self.leader_waits_for_group(child) || self.has_tracer(child) {
            return None;
        }
        let status = row.exit_code.unwrap_or(0);
        let reaper = match row.thread_group_id.filter(|_| row.is_non_leader_thread()) {
            // The leader's row stands as reaper; a thread's reap carries no
            // CPU time (`reap_row`), so it is credited to nobody.
            Some(group) => ProcessId::new(group),
            None => {
                let parent_pid = row.parent.filter(|_| row.adopted == Adopted::Declined)?;
                self.processes.live_row_mut(&parent_pid)?.children.retain(|&id| id != child);
                parent_pid
            }
        };
        match self.reap_row(child, reaper, status) {
            ReapOutcome::Claimed(evicted) => evicted,
            ReapOutcome::Refused => None,
        }
    }

    /// Whether `pid` has SIGCHLD ignored or set with SA_NOCLDWAIT: its children do
    /// not become zombies.
    fn declines_zombies(&self, pid: ProcessId) -> bool {
        self.is_ended_first(pid) || self.processes.live_row(&pid).is_some_and(|row| {
            let action = row.signals.get_handler(crate::signal::constants::SIGCHLD);
            action.is_ignore() || action.flags & crate::signal::constants::SA_NOCLDWAIT != 0
        })
    }

    /// The thread group `pid` belongs to: the pid of the row that leads it.
    pub fn thread_group_of(&self, pid: ProcessId) -> Option<u64> {
        self.processes
            .live_row(&pid)
            .map(|row| row.thread_group_id.unwrap_or(pid.as_u64()))
    }

    /// Move the process's pending signals that thread `tid` does not block to its
    /// row, from the rows of threads that block them, each signal's instances kept
    /// in the order they were generated. Thread-directed instances never move. PM
    /// serializes the transfer.
    pub fn route_pending_signals_to(&mut self, tid: u64) {
        let Some((pid, target)) = self.find_process_by_thread(tid) else {
            return;
        };
        if target.killed_by_exec { return; }
        let group = target.thread_group_id.unwrap_or(pid.as_u64());
        let mut eligible = !target.signals.blocked();
        // Scheduler expiries may have parked their process-directed bit
        // on a blocking thread before this one unblocked it.
        for row in self.group_rows_mut(group) {
            row.signals.collect_timer_signals(&row.itimers);
        }
        loop {
            let source = self.group_rows(group).find_map(|p| {
                let bits = p.signals.process_pending & eligible & p.signals.blocked();
                (p.id != pid && bits != 0).then(|| (p.id, bits.trailing_zeros() + 1))
            });
            let Some((source, sig)) = source else {
                break;
            };
            if !self.move_process_signal(source, pid, sig) {
                eligible &= !crate::signal::constants::sig_mask(sig);
            }
        }
    }

    /// Move the oldest `sig` pending for the process from row `from` to row `to`.
    /// False when `to` has no memory for one that is queued, which then stays where
    /// it is; a standard signal needs none.
    fn move_process_signal(&mut self, from: ProcessId, to: ProcessId, sig: u32) -> bool {
        let queued = self.get_process(from).is_some_and(|row| row.signals.moves_queued(sig));
        if queued && !self.get_process_mut(to).is_some_and(|row| row.signals.reserve_instance()) {
            return false;
        }
        let moved = self.get_process_mut(from).and_then(|row| row.signals.take_process_directed(sig));
        match (moved, self.get_process_mut(to)) {
            (Some(moved), Some(row)) => {
                row.signals.accept_moved(moved, sig);
                true
            }
            _ => false,
        }
    }

    /// Bring standard signal `sig` to row `to`, when another row of the process keeps
    /// one that was sent to the process: it is pending for a process once, and that
    /// one stands for one that is sent now.
    pub(crate) fn gather_process_signal(&mut self, to: ProcessId, sig: u32) {
        let Some(group) = self.thread_group_of(to) else { return };
        for row in self.group_rows_mut(group) {
            row.signals.collect_timer_signals(&row.itimers);
        }
        let bit = crate::signal::constants::sig_mask(sig);
        while !crate::signal::types::is_realtime(sig) {
            let other = |row: &&Process| row.id != to && row.signals.process_pending & bit != 0;
            let Some(from) = self.group_rows(group).find(other).map(|row| row.id) else { return };
            if !self.move_process_signal(from, to, sig) {
                return;
            }
        }
    }

    /// Take the signal of `set` whose turn is first for thread `tid`, for
    /// sigtimedwait(2) and signalfd(2): one sent to the thread, else one sent to its
    /// process, whichever row keeps that, and whatever other threads wait for.
    pub fn take_signal(&mut self, tid: u64, set: u64) -> Option<(u32, crate::signal::SigInfo)> {
        let (pid, target) = self.find_process_by_thread(tid)?;
        let (group, dying) = (target.thread_group_id.unwrap_or(pid.as_u64()), target.killed_by_exec);
        for row in self.group_rows_mut(group) {
            row.signals.collect_timer_signals(&row.itimers);
        }
        let own = self.get_process(pid)?.signals.thread_pending() & set;
        if own != 0 {
            return self.get_process_mut(pid)?.signals.take_first(own);
        }
        // What exec's last thread is to have is not for one that exec ends.
        let rows = self.group_rows(group).filter(|_| !dying);
        let first = rows.filter_map(|row| Some((row.signals.first_of_process(set)?, row.id)));
        let ((_, sig), source) = first.min_by_key(|((turn, _), _)| *turn)?;
        self.gather_process_signal(source, sig);
        Some((sig, self.get_process_mut(source)?.signals.take_of_process(sig)?))
    }

    /// Choose one accepting thread for any process-directed signal source.
    pub fn signal_recipient(&self, pid: ProcessId, sig: u32) -> ProcessId {
        let Some(group) = self.thread_group_of(pid) else { return pid; };
        let survivor = || self.group_rows(group).find(|p| !p.killed_by_exec).map(|p| p.id).unwrap_or(pid);
        self.group_rows(group).find(|p| {
            !p.killed_by_exec
                && p.signals.thread.accepts() & crate::signal::constants::sig_mask(sig) != 0
                && p.main_thread.is_some()
        }).map(|p| p.id).unwrap_or_else(survivor)
    }

    /// A thread of the process that waits to be told of `sig`, for a signalfd
    /// (`ThreadSignals::told`), to wake besides the one that takes the signal. It
    /// wakes the others in turn (`signalfd::pass_on`).
    pub fn signal_told(&self, pid: ProcessId, sig: u32) -> Option<u64> {
        if !crate::signal::types::any_waits_to_be_told() {
            return None;
        }
        self.group_rows(self.thread_group_of(pid)?)
            .find(|row| row.signals.thread.told() & crate::signal::constants::sig_mask(sig) != 0)
            .and_then(|row| Some(row.main_thread.as_ref()?.id))
    }

    /// Queue a process signal and return the thread for the caller to wake after
    /// releasing PM: one that waits to be told of the signal, which then wakes the
    /// thread that is to take it (`signalfd::pass_on`), or else that thread. The
    /// manager never acquires the scheduler.
    pub fn queue_process_signal(&mut self, pid: ProcessId, sig: u32, origin: crate::signal::origin::Origin) -> Option<u64> {
        let recipient = self.signal_recipient(pid, sig);
        self.gather_process_signal(recipient, sig);
        let row = self.get_process_mut(recipient)?;
        let info = origin.read_by(row);
        row.signals.generate(sig, info, true);
        self.wake_of(pid, recipient, sig)
    }

    /// The thread to wake for `sig`, which was queued to `pid`'s process before, if it
    /// is still pending: what `queue_process_signal` returned then.
    fn signal_wake(&self, pid: ProcessId, sig: u32) -> Option<u64> {
        let recipient = self.signal_recipient(pid, sig);
        let row = self.get_process(recipient)?;
        (row.signals.pending() & crate::signal::constants::sig_mask(sig) != 0).then(|| self.wake_of(pid, recipient, sig))?
    }

    fn wake_of(&self, pid: ProcessId, recipient: ProcessId, sig: u32) -> Option<u64> {
        let told = self.signal_told(pid, sig);
        let row = self.get_process(recipient)?;
        if row.held_by_stop() {
            return None;
        }
        let pending = row.signals.process_pending & crate::signal::constants::sig_mask(sig) != 0;
        let taken = row.signals.has_deliverable_signals()
            || row.signals.pending() & row.signals.thread.wait_set.load(core::sync::atomic::Ordering::Acquire) != 0;
        told.filter(|_| pending).or_else(|| row.main_thread.as_ref().filter(|_| taken).map(|thread| thread.id))
    }

    /// The live, unterminated rows of thread group `group`, the leader's
    /// included. Walks the table in place, so it allocates nothing.
    pub fn group_rows(&self, group: u64) -> impl Iterator<Item = &Process> {
        self.processes.values().filter(move |row| {
            !row.is_tombstone()
                && !row.is_terminated()
                && row.thread_group_id.unwrap_or(row.id.as_u64()) == group
        })
    }

    /// `group_rows`, mutable.
    pub fn group_rows_mut(&mut self, group: u64) -> impl Iterator<Item = &mut Process> {
        self.processes.values_mut().filter(move |row| {
            !row.is_tombstone()
                && !row.is_terminated()
                && row.thread_group_id.unwrap_or(row.id.as_u64()) == group
        })
    }

    /// Copy the dispositions delivery reset in one row (SA_RESETHAND, or a
    /// forced fault signal) to the other rows of its thread group, so that the
    /// process has one disposition again (#1231). Called before every release
    /// of the process manager; with no reset recorded it costs one load.
    /// Walks the table in place and allocates nothing.
    pub(crate) fn finish_group_resets(&mut self) {
        use crate::signal::types::{SignalAction, GROUP_RESETS_PENDING};
        use core::sync::atomic::Ordering;
        // Set and cleared with the process manager held.
        if !GROUP_RESETS_PENDING.load(Ordering::Relaxed) {
            return;
        }
        GROUP_RESETS_PENDING.store(false, Ordering::Relaxed);
        loop {
            let Some((pid, group, resets)) = self.processes.values_mut().find_map(|row| {
                let resets = row.signals.take_group_resets();
                (resets != 0).then(|| {
                    (
                        row.id,
                        row.thread_group_id.unwrap_or(row.id.as_u64()),
                        resets,
                    )
                })
            }) else {
                return;
            };
            debug_assert!(self.get_process(pid).is_some_and(|row| row.thread_group_id.unwrap_or(pid.as_u64()) == group));
            self.for_each_handler_row_mut(pid, |row| {
                for bit in (0..64).filter(|bit| row.id != pid && resets & (1 << bit) != 0) {
                    row.signals.set_handler(bit + 1, SignalAction::default());
                }
            });
        }
    }

    /// The threads of `parent`'s process to wake for a change of its child.
    pub(crate) fn child_waiters(&self, parent: ProcessId) -> Option<ChildWaiters> {
        self.child_waiters_after(self.thread_group_of(parent)?, None, None)
    }

    /// The other threads of `reaper`'s process, to wake when `reaper` has
    /// reaped a child: what each waits for may no longer exist (ECHILD).
    pub(crate) fn child_waiters_beside(&self, reaper: ProcessId) -> Option<ChildWaiters> {
        self.child_waiters_after(self.thread_group_of(reaper)?, None, Some(reaper))
    }

    /// The threads that follow `waiters`, which was full. The reaper that
    /// `child_waiters_beside` left out may be among them: it is not waiting,
    /// so waking it does nothing.
    pub(crate) fn more_child_waiters(&self, waiters: &ChildWaiters) -> Option<ChildWaiters> {
        self.child_waiters_after(waiters.group, Some(waiters.last), None)
    }

    fn child_waiters_after(
        &self,
        group: u64,
        after: Option<ProcessId>,
        except: Option<ProcessId>,
    ) -> Option<ChildWaiters> {
        let mut waiters = ChildWaiters { group, threads: [0; ChildWaiters::ROOM], count: 0, last: ProcessId::new(group) };
        let rows = self
            .group_rows(group)
            .filter(|row| after.map_or(true, |after| row.id > after) && except != Some(row.id));
        for (row, thread) in rows.filter_map(|row| Some((row, row.main_thread.as_ref()?))).take(ChildWaiters::ROOM) {
            waiters.threads[waiters.count] = thread.id;
            waiters.count += 1;
            waiters.last = row.id;
        }
        (waiters.count != 0).then_some(waiters)
    }

    /// Children wait may collect across all rows in its POSIX thread group,
    /// including an exited leader whose children still belong to the group. No
    /// list is made of them: a wait has no error for a lack of memory.
    pub(crate) fn wait_children(
        &self,
        pid: ProcessId,
        own_only: bool,
    ) -> Result<impl Iterator<Item = ProcessId> + '_, u64> {
        let caller = self.processes.live_row(&pid).ok_or(crate::syscall::errno::ECHILD as u64)?;
        let group = caller.thread_group_id.unwrap_or(pid.as_u64());
        let owners = self.processes.iter().filter(move |(&owner, row)| {
            owner == pid || (!own_only && row.thread_group_id.unwrap_or(owner.as_u64()) == group)
        });
        Ok(owners.flat_map(|(_, row)| row.children.iter().copied()))
    }

    /// Apply `mark` to each other live row of `pid`'s thread group, in place,
    /// and return the group: the group kill's first step, in the hold that
    /// marks each peer before any is killed (E1-13b). It returns no group,
    /// and marks no row, when `pid` has no row.
    pub fn mark_group_peers_for_exit(&mut self, pid: ProcessId, mut mark: impl FnMut(&mut Process)) -> Option<u64> {
        let group = self.thread_group_of(pid)?;
        for row in self.group_rows_mut(group).filter(|row| row.id != pid) {
            mark(row);
        }
        Some(group)
    }

    /// One step of the group kill's walk over the process table (E1-13b):
    /// the first live row of thread group `group` other than `pid` whose PID
    /// is above `after` and that `mark` accepts once it has marked it. The
    /// walk takes PROCESS_MANAGER for each step and builds no list, so an exit
    /// cannot be refused memory. PIDs are not reused (`allocate_ordinary_pid`
    /// takes them from a counter), so a row created during the walk has a PID
    /// above the rows visited and is met; a row that has exited or been
    /// reaped by the time the walk reaches its PID is passed over; and no row
    /// is met twice, since each step starts after the last one's PID. One that
    /// clone3 gave a number far above (`choose_pid`) can hide no later row: by
    /// then every row of the group is marked, and a marked row makes none.
    pub fn next_group_peer_to_end(
        &mut self,
        pid: ProcessId,
        group: u64,
        after: Option<ProcessId>,
        mut mark: impl FnMut(&mut Process) -> bool,
    ) -> Option<ProcessId> {
        use core::ops::Bound;
        let mut after = after;
        loop {
            let start = after.map_or(Bound::Unbounded, Bound::Excluded);
            let peer = self
                .processes
                .range((start, Bound::Unbounded))
                .find(|(&peer, row)| {
                    peer != pid
                        && !row.is_tombstone()
                        && !row.is_terminated()
                        && row.thread_group_id.unwrap_or(peer.as_u64()) == group
                })
                .map(|(&peer, _)| peer)?;
            if self.processes.live_row_mut(&peer).is_some_and(&mut mark) {
                return Some(peer);
            }
            after = Some(peer);
        }
    }

    /// The other live rows of `pid`'s thread group, collected for exec's
    /// peer kill, refused when the list cannot be allocated: rows created by
    /// `clone` with `CLONE_VM` share a group id (`thread_group_id`, or the
    /// leader's own pid), and together they are one POSIX process.
    pub fn try_thread_group_peers(&self, pid: ProcessId) -> Result<Vec<ProcessId>, crate::task::fallible::NoMemory> {
        let count = self.thread_group_peer_ids(pid).count();
        crate::task::fallible::try_collect(self.thread_group_peer_ids(pid), count)
    }

    /// `try_thread_group_peers`, walked in place rather than collected.
    pub fn thread_group_peer_ids(&self, pid: ProcessId) -> impl Iterator<Item = ProcessId> + '_ {
        let group = self
            .processes
            .live_row(&pid)
            .map(|process| process.thread_group_id.unwrap_or(pid.as_u64()));
        self.processes
            .iter()
            .filter(move |(&peer, row)| {
                group.is_some_and(|group| {
                    peer != pid
                        && !row.is_terminated()
                        && row.thread_group_id.unwrap_or(peer.as_u64()) == group
                })
            })
            .map(|(&peer, _)| peer)
    }

    /// Apply `f` to `pid`'s live row and to its live thread-group peers'
    /// rows, without collecting them (E1-13).
    pub fn for_each_group_row_mut(&mut self, pid: ProcessId, mut f: impl FnMut(&mut Process)) {
        let Some(process) = self.processes.live_row(&pid) else {
            return;
        };
        let group = process.thread_group_id.unwrap_or(pid.as_u64());
        for (&row_pid, row) in self.processes.iter_mut() {
            let member = row_pid == pid
                || (!row.is_terminated() && row.thread_group_id.unwrap_or(row_pid.as_u64()) == group);
            if member && !row.is_tombstone() {
                f(row);
            }
        }
    }

    /// Call `f` on each live row that has `pid`'s signal dispositions: those of
    /// its process, and of each process that shares them by CLONE_SIGHAND.
    pub fn for_each_handler_row_mut(&mut self, pid: ProcessId, mut f: impl FnMut(&mut Process)) {
        self.for_each_group_row_mut(pid, &mut f);
        let Some(row) = self.processes.live_row(&pid) else {
            return;
        };
        let Some(shared) = row.shared_handlers.clone() else {
            return;
        };
        let group = row.thread_group_id.unwrap_or(pid.as_u64());
        for (&row_pid, row) in self.processes.iter_mut() {
            let same = row.shared_handlers.as_ref().is_some_and(|own| alloc::sync::Arc::ptr_eq(own, &shared));
            if same && !row.is_tombstone() && !row.is_terminated() && row.thread_group_id.unwrap_or(row_pid.as_u64()) != group {
                f(row);
            }
        }
    }

    /// Whether `pid` leads a process whose end has not been published
    /// (`publish_end`). It is not reported, nor is it reaped, until its last thread
    /// has ended: the process is still running (POSIX: a process terminates when its
    /// last thread does). Nor is the first process of a PID namespace until the others
    /// have been reaped.
    pub fn leader_waits_for_group(&self, pid: ProcessId) -> bool {
        self.processes.live_row(&pid).is_some_and(|row| !row.is_non_leader_thread() && !row.cpu.exited())
    }

    /// Whether a row of `pid`'s thread group other than `pid` has not
    /// terminated.
    pub fn group_has_other_live_rows(&self, pid: ProcessId) -> bool {
        let Some(process) = self.processes.live_row(&pid) else {
            return false;
        };
        let group = process.thread_group_id.unwrap_or(pid.as_u64());
        self.processes.iter().any(|(&peer, row)| {
            peer != pid
                && !row.is_terminated()
                && row.thread_group_id.unwrap_or(peer.as_u64()) == group
        })
    }

    /// Tell the parent of `child`, a process that has ended: SIGCHLD, a wake for
    /// each of its threads that waits, and the reap when it declines zombies.
    pub(crate) fn report_exit(&mut self, child: ProcessId) -> GroupExited {
        if self.held_for_tracer(child) {
            // It is told once the tracer has waited (`end_told_late`).
            if let Some(row) = self.processes.live_row_mut(&child) {
                row.adopted = Adopted::Settled;
            }
            return GroupExited { signal_wake: None, waiters: None, reaped: None };
        }
        let parent = self.processes.live_row(&child).and_then(|row| row.parent);
        let signal_wake = self.signal_end(child);
        let waiters = parent.and_then(|parent| self.child_waiters(parent));
        let reaped = self.reap_if_unwaited(child);
        if let Some(row) = self.processes.live_row_mut(&child) {
            row.adopted = Adopted::Settled;
        }
        GroupExited {
            signal_wake,
            waiters,
            reaped,
        }
    }

/// A thread group's address space lives as long as any of its rows does
    /// (#1321). `pid` is ending: when another row still runs on its address
    /// space (`AddressSpace::rows`), this row leaves it to them and is left
    /// with no table to release. Returns whether it left a shared space.
    ///
    /// Called under PROCESS_MANAGER from each exit path before it releases a
    /// row's address space. Rows join and leave a space only under this lock,
    /// so the count is exact here.
    pub(crate) fn hand_off_address_space(&mut self, pid: ProcessId) -> bool {
        let Some(row) = self.processes.live_row_mut(&pid) else {
            return false;
        };
        if !row.address_space.as_ref().is_some_and(|space| space.rows() > 1) {
            return false;
        }
        let space = row.address_space.take().expect("checked above");
        row.cpu.leave_space(&space);
        let last = space.leave_row();
        debug_assert!(!last, "a shared address space kept its other rows");
        row.address_space_release_deferred = false;
        // The rows that keep the space hold their own references.
        drop(space);
        true
    }


    /// Find a process by its main thread ID.
    ///
    /// Tombstone-blind like every other live-process query: a reaped row is a
    /// stale handle and must not answer a thread lookup.
    pub fn find_process_by_thread(&self, thread_id: u64) -> Option<(ProcessId, &Process)> {
        // The running thread already carries its owning row. Repeated syscall
        // lookups must not scan every process (including retained tombstones).
        // Read only immutable identity while this CPU cannot switch threads;
        // validate the row, since non-current and construction-time lookups
        // still use the general search below.
        let owner = crate::arch_without_interrupts(|| {
            #[cfg(target_arch = "x86_64")]
            let ptr = {
                use crate::arch_impl::PerCpuOps;
                crate::arch_impl::x86_64::percpu::X86PerCpu::current_thread_ptr()
            };
            #[cfg(target_arch = "aarch64")]
            let ptr = crate::per_cpu_aarch64::current_thread_ptr();
            let ptr = ptr as *const crate::task::thread::Thread;
            if ptr.is_null() {
                None
            } else {
                // SAFETY: the current thread remains owned by this CPU until
                // interrupts are restored. Its id does not change, and its
                // owner_pid changes only in its own exec
                // (`scheduler::adopt_exec_owner`), not while it reads it here.
                unsafe { ((*ptr).id == thread_id).then_some((*ptr).owner_pid).flatten() }
            }
        });
        if let Some(pid) = owner.map(ProcessId::new) {
            if let Some(process) = self.get_process(pid) {
                if process.main_thread.as_ref().map(|t| t.id) == Some(thread_id) {
                    return Some((pid, process));
                }
            }
        }
        self.processes
            .iter()
            .find(|(_, process)| {
                !process.is_tombstone()
                    && process.main_thread.as_ref().map(|t| t.id) == Some(thread_id)
            })
            .map(|(pid, process)| (*pid, process))
    }

    /// The thread that the kernel knows by `number` (`Thread::number`): the
    /// scheduler's ID of it, and its row. A row's number is its thread's.
    pub fn find_thread_numbered(&self, number: ProcessId) -> Option<(u64, &Process)> {
        let row = self.get_process(number)?;
        Some((row.main_thread.as_ref()?.id, row))
    }

    /// Find a process by its main thread ID (mutable)
    pub fn find_process_by_thread_mut(
        &mut self,
        thread_id: u64,
    ) -> Option<(ProcessId, &mut Process)> {
        let pid = self.find_process_by_thread(thread_id).map(|(pid, _)| pid)?;
        self.get_process_mut(pid).map(|process| (pid, process))
    }









    /// Debug print all processes
    pub fn debug_processes(&self) {
        log::info!("=== Process List ===");
        for (pid, process) in self.processes.iter() {
            log::info!(
                "  PID {}: {} - {:?}",
                pid.as_u64(),
                process.name,
                process.state
            );
        }
        log::info!("Current PID: {:?}", self.current_pid);
    }

    /// Get all processes (for contract testing). Tombstone-blind: signal
    /// delivery, the pty pgid scan and the contract runner all read this, and a
    /// reaped row is not a process any of them may act on.
    #[allow(dead_code)]
    /// The self-tests' form, as `all_pids`.
    pub fn all_processes(&self) -> Vec<&Process> {
        let mut rows = Vec::new();
        rows.try_reserve_exact(self.processes.len()).expect("test: process list");
        for row in self.processes.values() {
            if !row.is_tombstone() {
                crate::task::fallible::push_reserved(&mut rows, row);
            }
        }
        rows
    }

    /// Fork a process - create a child process that's a copy of the parent
    /// Note: Fork requires architecture-specific register manipulation
    #[cfg(target_arch = "x86_64")]
    pub fn fork_process(&mut self, parent_pid: ProcessId) -> Result<ProcessId, &'static str> {
        self.fork_process_with_context(parent_pid, None)
    }

    /// The child address space of a fork made inside one PROCESS_MANAGER
    /// section (the in-kernel fork fixtures): its bindings, copied tables and
    /// mapping metadata. That section may not wait for the parent's mapping
    /// lock (E2.8), so it only tries it, and a busy lock fails the fork.
    #[cfg(target_arch = "x86_64")]
    fn fixture_fork_memory(
        &self,
        parent_pid: ProcessId,
        child_pid: ProcessId,
        child_page_table: Box<ProcessPageTable>,
    ) -> Result<ForkChildMemory, &'static str> {
        let parent = self.processes.live_row(&parent_pid).ok_or("Parent process not found")?;
        let space = parent.address_space.clone().ok_or("Parent process has no page table")?;
        use crate::memory::process_memory::UnpublishedPageTable;
        let mut child_page_table = UnpublishedPageTable::from_box(
            child_page_table,
            parent_pid.as_u64(),
        );
        let parent_mapping = space.try_write().ok_or("Parent address space busy")?;
        let mut tables = space.tables();
        let vmas = crate::memory::file_map::fork_vmas(&parent_mapping.vmas, child_pid, &child_page_table)?;
        let skip = crate::memory::file_map::dontcopy_ranges(&parent_mapping.vmas)?;
        let table = tables.table.as_deref_mut().ok_or("Parent process has no page table")?;
        super::fork::setup_cow_pages_with_vmas(table, &mut child_page_table, &vmas, &skip)?;
        let mut mapping = crate::memory::address_space::Mapping::new(parent.limits.clone(), child_pid.as_u64());
        mapping.vmas = vmas;
        mapping.heap_start = parent_mapping.heap_start;
        mapping.heap_end = parent_mapping.heap_end;
        #[cfg(target_arch = "aarch64")]
        {
            mapping.signal_return = parent_mapping.signal_return;
        }
        mapping.mmap_hint = parent_mapping.mmap_hint;
        mapping.bottom_up = parent_mapping.bottom_up;
        mapping.segments = parent_mapping.segments.clone();
        mapping.image_size = parent_mapping.image_size;
        mapping.image_data_size = parent_mapping.image_data_size;
        Ok(ForkChildMemory {
            page_table: child_page_table,
            mapping: Some(mapping),
            stack: (tables.stack_bottom, tables.stack_top),
            asked: Asked {
                child_set_tid: None,
                clear_handlers: false,
                beside: false,
                entered: false,
                event: Some(super::ptrace::event::FORK),
                pidfd: None,
            },
        })
    }

    /// Fork a process with a pre-allocated page table
    /// This version accepts a page table created outside the lock to avoid deadlock
    /// Note: Fork requires architecture-specific register manipulation
    #[cfg(target_arch = "x86_64")]
    pub fn fork_process_with_page_table(
        &mut self,
        parent_pid: ProcessId,
        userspace_rsp: Option<u64>,
        return_rip: Option<u64>,
        child_page_table: Box<ProcessPageTable>,
    ) -> Result<ProcessId, &'static str> {
        // Get the parent process info we need (including page table for memory copying)
        let (
            parent_name,
            parent_entry_point,
            parent_pgid,
            parent_cwd,
            parent_fpu,
        ) = {
            let parent = self
                .processes
                .live_row(&parent_pid)
                .ok_or("Parent process not found")?;

            let _parent_thread = parent
                .main_thread
                .as_ref()
                .ok_or("Parent process has no main thread")?;

            // Clone what we need to avoid borrow issues
            (
                crate::task::fallible::try_string(&parent.name).map_err(|_| "fork allocation failed")?,
                parent.entry_point,
                parent.pgid,
                parent.cwd.try_copy().map_err(|_| "fork allocation failed")?,
                if _parent_thread.privilege == crate::task::thread::ThreadPrivilege::User {
                    Some(crate::arch_impl::x86_64::fpu::FpuState::inherit(_parent_thread.id, _parent_thread.fpu.as_ref())?)
                } else {
                    None
                },
            )
        };

        // Allocate a new PID for the child
        let child_pid = self.allocate_ordinary_pid();

        log::info!(
            "Forking process {} '{}' -> child PID {}",
            parent_pid.as_u64(),
            parent_name,
            child_pid.as_u64()
        );

        // The child runs the parent's program, under its name.
        let child_name = crate::syscall::exec::copy_string(&parent_name)
            .map_err(|_| "fork allocation failed")?;

        // Create the child process with the same entry point
        let parent_row = self.processes.live_row(&parent_pid).ok_or("Parent process not found")?;
        let child_signals = parent_row.signals.try_fork().map_err(|_| "fork allocation failed")?;
        let mut child_process = Process::try_fork_child(
            child_pid, crate::task::fallible::try_string(&child_name).map_err(|_| "fork allocation failed")?, parent_entry_point, parent_row,
            crate::ipc::fd::FdTable::closed(), parent_cwd, child_signals,
        ).map_err(|_| "fork allocation failed")?;
        child_process.exe = parent_row.exe.clone();
        child_process.cmdline = parent_row.cmdline.clone();
        child_process.cmdline_area = parent_row.cmdline_area;
        child_process.parent = Some(parent_pid);
        // POSIX: Child inherits parent's process group, session, and working directory
        child_process.pgid = parent_pgid;
        crate::tty::ctty::inherit(
            &mut child_process,
            self.processes.live_row(&parent_pid).ok_or("Parent process not found")?,
        );

        // COPY-ON-WRITE FORK: Share pages between parent and child
        // This is independent of the loader profile. The boot_tests-only
        // retirement cohorts supply their own parent and child page tables.

        {
            let mut memory = Some(self.fixture_fork_memory(parent_pid, child_pid, child_page_table)?);

            // Continue with the rest of the fork logic...
            let child_process = Box::try_new(child_process).map_err(|_| "fork allocation failed")?;
            self.complete_fork(
                parent_pid,
                child_pid,
                parent_fpu,
                userspace_rsp,
                return_rip,
                None, // No parent context - will use parent_thread.context
                child_process,
                &mut memory,
                false,
            )
            .map(|(pid, _)| pid)
        }
    }

    /// Start a fork of `parent_pid`: take what the child needs from the
    /// parent's row, give the child its own bindings of the parent's file
    /// mappings in `child_page_table`, and claim the parent's address space
    /// for the copy (`memory::fork_copy`). PROCESS_MANAGER held.
    ///
    /// The copy itself (`ForkCopy::copy`) runs without the lock, and
    /// `finish_fork` publishes the child under it again. Until then the claim
    /// keeps every other change off the parent's tables. Nothing a fork
    /// gathers here is logged, as on every PROCESS_MANAGER section of fork.
    pub(crate) fn begin_fork(
        &mut self,
        parent_pid: ProcessId,
        child_page_table: crate::memory::process_memory::UnpublishedPageTable,
        clone: &crate::syscall::clone::ForkClone,
        room: Option<crate::task::process_task::ReclaimRoom>,
    ) -> Result<ForkCopy, &'static str> {
        crate::tracing::providers::process::trace_fork_entry(parent_pid.as_u64() as u32);

        let parent_space = {
            let parent = self
                .processes
                .live_row(&parent_pid)
                .ok_or("Parent process not found")?;
            if parent.main_thread.is_none() {
                return Err("Parent process has no main thread");
            }
            // A CLONE_VM caller shares its address space with other rows;
            // the copy reaches it through the caller's own reference.
            parent.address_space.clone().ok_or("Parent process has no page table")?
        };

        // Allocate a new PID for the child
        let child_pid = clone.number.unwrap_or_else(|| self.allocate_ordinary_pid());
        let parent = self
            .processes
            .live_row(&parent_pid)
            .ok_or("Parent process not found")?;

        // The child starts at the parent's entry point, in the parent's
        // process group, session and working directory (POSIX), with the
        // parent's heap, mmap state, memory usage and stack bounds: its table
        // shares the parent's pages, grown stack pages included.
        //
        // A fork-style clone can share the working directories (CLONE_FS)
        // and the descriptor table (CLONE_FILES) instead of copying them.
        // Without CLONE_FILES the row gets its own table as the fork ends
        // (`prepare_fork_fds`), and has no descriptors until then.
        let child_fds = if clone.share_files {
            parent.fd_table.share()
        } else {
            crate::ipc::fd::FdTable::closed()
        };
        let child_cwd = if clone.share_fs {
            parent.cwd.share()
        } else {
            parent.cwd.try_copy().map_err(|_| "fork allocation failed")?
        };
        let mut child_process = Process::try_fork_child(
            child_pid,
            crate::syscall::exec::copy_string(&parent.name).map_err(|_| "fork allocation failed")?,
            parent.entry_point,
            parent,
            child_fds,
            child_cwd,
            parent.signals.try_fork().map_err(|_| "fork allocation failed")?,
        ).and_then(Box::try_new).map_err(|_| "fork allocation failed")?;
        // The exit's room on the reclaim queue, held from before publication
        // (E1-13c). The boot fixtures that fork under PROCESS_MANAGER give it no
        // room, because the queue's lock is not taken under that hold.
        child_process.exit_reclaim_room = room;
        child_process.exe = parent.exe.clone();
        child_process.cmdline = parent.cmdline.clone();
        child_process.cmdline_area = parent.cmdline_area;
        child_process.parent = Some(parent_pid);
        child_process.pgid = parent.pgid;
        crate::tty::ctty::inherit(&mut child_process, parent);
        if let Some(fresh) = &clone.namespaces {
            child_process.enter(fresh);
        }
        child_process.clear_child_tid = clone.child_clear_tid;
        child_process.exit_signal = clone.exit_signal;
        child_process.vfork = clone.vfork.clone();

        let root = parent_space.root();
        let child_space = child_page_table.address_space();
        let undo = if clone.share_undo {
            let ipc = parent.namespaces.ipc();
            crate::ipc::sysv::share_undo(&ipc, parent_pid, child_pid).map_err(|_| "fork allocation failed")?;
            SharedUndo(Some((ipc, child_pid)))
        } else {
            SharedUndo(None)
        };
        Ok(ForkCopy {
            parent_pid,
            child_pid,
            child_process,
            child_mapping: None,
            child_stack: (0, 0),
            child_page_table,
            parent_space,
            claim: crate::memory::fork_copy::CopyClaim::take(root, child_space),
            undo,
            asked: Asked {
                child_set_tid: clone.child_set_tid,
                clear_handlers: clone.clear_handlers,
                beside: clone.beside,
                entered: clone.entered,
                event: clone.event,
                pidfd: clone.pidfd.clone(),
            },
        })
    }

    /// End a fork's copy under PROCESS_MANAGER: if the copy succeeded and the
    /// parent is not being killed, hand back the child row and its address
    /// space, still unpublished, ready to complete. A failed or abandoned
    /// fork's child table, bindings and row go to `abandoned`. The claim, whose
    /// copy has ended (`ForkCopy::copy`), goes back to the caller to drop once
    /// the child is published or abandoned.
    fn end_fork_copy(
        &mut self,
        fork: ForkCopy,
        copied: Result<(), &'static str>,
        abandoned: &mut Option<AbandonedFork>,
    ) -> (
        crate::memory::fork_copy::CopyClaim,
        Result<(ProcessId, ProcessId, Box<Process>, ForkChildMemory), &'static str>,
    ) {
        let ForkCopy {
            parent_pid,
            child_pid,
            child_process,
            child_mapping,
            child_stack,
            child_page_table,
            claim,
            asked,
            ..
        } = fork;
        let memory = ForkChildMemory {
            page_table: child_page_table,
            mapping: child_mapping,
            stack: child_stack,
            asked,
        };
        let refusal = match (copied, self.processes.live_row(&parent_pid)) {
            (Err(error), _) => Some(error),
            (Ok(()), None) => Some("Parent process not found"),
            (Ok(()), Some(parent)) if parent.group_end_status.is_some() => {
                Some("Parent process is exiting")
            }
            (Ok(()), Some(_)) => None,
        };
        if let Some(error) = refusal {
            *abandoned = Some(AbandonedFork {
                _memory: memory,
                _child_process: Some(child_process),
            });
            return (claim, Err(error));
        }
        (
            claim,
            Ok((parent_pid, child_pid, child_process, memory)),
        )
    }

    /// Give a fork's child address space, still unpublished, to `abandoned`
    /// when completing the child failed before its row took the table.
    fn abandon_unpublished(
        memory: Option<ForkChildMemory>,
        abandoned: &mut Option<AbandonedFork>,
    ) {
        if let Some(memory) = memory {
            *abandoned = Some(AbandonedFork {
                _memory: memory,
                _child_process: None,
            });
        }
    }

    /// CLONE_CHILD_SETTID: store the child's thread ID in its own address
    /// space while that is still unpublished, so a copy-on-write frame the
    /// store cannot get fails the fork with ENOMEM before the child exists
    /// (E1-13). A word that the table does not store to is stored to once the
    /// child is made, if the child could (`ForkClone::store_results`): its page
    /// may be absent, and faulting it in may wait.
    fn store_child_set_tid(
        memory: &mut Option<ForkChildMemory>,
        tid: u64,
        child_pid: ProcessId,
    ) -> Result<(), &'static str> {
        let Some(memory) = memory.as_mut() else {
            return Ok(());
        };
        let Some(addr) = memory.asked.child_set_tid else {
            return Ok(());
        };
        memory
            .page_table
            .as_mut()
            .try_store_user_u32(addr, tid as u32, child_pid.as_u64())
            .map(|_| ())
    }

    /// Publish a fork child's address space in its row, just before the row
    /// is inserted. The fixtures that publish the table themselves pass none.
    ///
    /// The space enforces the row's own limits, which getrlimit reports
    /// (#3375 review), whichever limits the copy built its mapping with.
    fn publish_child_memory(
        child_process: &mut Process,
        memory: &mut Option<ForkChildMemory>,
        slot: crate::memory::address_space::SpaceSlot,
    ) {
        if let Some(memory) = memory.take() {
            let pid = child_process.id.as_u64();
            let mut mapping = memory.mapping.unwrap_or_else(|| {
                crate::memory::address_space::Mapping::new(child_process.limits.clone(), pid)
            });
            mapping.limits = child_process.limits.clone();
            let mut space = crate::memory::address_space::Building::new(mapping, Some(memory.page_table.publish()), pid);
            (space.tables.stack_bottom, space.tables.stack_top) = memory.stack;
            child_process.address_space = Some(space.finish_into(slot));
            // The thread runs on it from its first dispatch (E2.8).
            if let Some(thread) = child_process.main_thread.as_mut() {
                thread.address_space = child_process.address_space.clone();
            }
        }
    }

    /// Finish a fork whose copy has run (`begin_fork`, `ForkCopy::copy`),
    /// using the ACTUAL parent register state from the syscall frame, not the
    /// stale values from the last context switch. PROCESS_MANAGER held.
    ///
    /// NOTE: No logging in this function's own body — it runs under the PM
    /// lock (#745 precheck C9): a line holds that lock, and so every other
    /// fork, for as long as the port takes to write it. It cannot deadlock.
    /// Each lock on the way to the port is only tried, or held with interrupts
    /// masked, so its holder is not preempted. Use tracing events instead
    /// (mirrors the ARM64 `finish_fork`'s own identical invariant below).
    /// claim-lint:ok: scope and residue both stated below and filed as #756.
    ///
    /// This is a property of the FUNCTION, not of the whole PM-held region:
    /// `complete_fork` below reaches
    /// `memory::kernel_stack::allocate_kernel_stack`, which still emits two
    /// `log::debug!` lines (#756). That call is shared with
    /// `complete_fork_aarch64` and with every `create_user_process` on both
    /// arches, so it is neither new here nor an x86-only divergence; it is
    /// filed, not silently tolerated. #745 review round 2 (B2) is why this
    /// says "in this function's own body" and not "in this region".
    /// claim-lint:ok: the call-site census behind "every create_user_process"
    /// is enumerated in #756.
    #[cfg(target_arch = "x86_64")]
    pub(crate) fn finish_fork(
        &mut self,
        fork: ForkCopy,
        copied: Result<(), &'static str>,
        parent_context: crate::task::thread::CpuContext,
        abandoned: &mut Option<AbandonedFork>,
    ) -> Result<(ProcessId, Thread), &'static str> {
        let (pid, copy) = self.finish_fork_with(fork, copied, parent_context, abandoned, true)?;
        Ok((pid, copy.ok_or("fork child has no main thread")?))
    }

    /// `finish_fork`, making the scheduler's copy of the child's main thread
    /// only when `scheduler_copy` is set: the fixtures that publish the row's
    /// thread themselves pass false.
    #[cfg(target_arch = "x86_64")]
    fn finish_fork_with(
        &mut self,
        mut fork: ForkCopy,
        copied: Result<(), &'static str>,
        parent_context: crate::task::thread::CpuContext,
        abandoned: &mut Option<AbandonedFork>,
        scheduler_copy: bool,
    ) -> Result<(ProcessId, Option<Thread>), &'static str> {
        let undo = core::mem::replace(&mut fork.undo, SharedUndo(None));
        let (_claim, ended) = self.end_fork_copy(fork, copied, abandoned);
        let (parent_pid, child_pid, child_process, memory) = ended?;
        let mut memory = Some(memory);
        let parent_thread = self.processes.live_row(&parent_pid).and_then(|parent| parent.main_thread.as_ref());
        let parent_fpu = match parent_thread {
            Some(thread) if thread.privilege == crate::task::thread::ThreadPrivilege::User => {
                crate::arch_impl::x86_64::fpu::FpuState::inherit(thread.id, None).map(Some)
            }
            _ => Ok(None),
        };
        let completed = parent_fpu.and_then(|child_fpu| self.complete_fork(
            parent_pid,
            child_pid,
            child_fpu,
            Some(parent_context.rsp),
            Some(parent_context.rip),
            Some(parent_context),
            child_process,
            &mut memory,
            scheduler_copy,
        ));
        Self::abandon_unpublished(memory, abandoned);
        if completed.is_ok() {
            undo.keep();
        }
        completed
    }

    /// Finish a fork whose copy has run (`begin_fork`, `ForkCopy::copy`), on
    /// ARM64, with the ACTUAL parent register state from the exception frame.
    /// PROCESS_MANAGER held.
    #[cfg(target_arch = "aarch64")]
    pub(crate) fn finish_fork(
        &mut self,
        fork: ForkCopy,
        copied: Result<(), &'static str>,
        parent_context: crate::task::thread::CpuContext,
        abandoned: &mut Option<AbandonedFork>,
    ) -> Result<(ProcessId, Thread), &'static str> {
        let (pid, copy) = self.finish_fork_with(fork, copied, parent_context, abandoned, true)?;
        Ok((pid, copy.ok_or("fork child has no main thread")?))
    }

    /// `finish_fork`, making the scheduler's copy of the child's main thread
    /// only when `scheduler_copy` is set: the fixtures that publish the row's
    /// thread themselves pass false.
    #[cfg(target_arch = "aarch64")]
    fn finish_fork_with(
        &mut self,
        mut fork: ForkCopy,
        copied: Result<(), &'static str>,
        parent_context: crate::task::thread::CpuContext,
        abandoned: &mut Option<AbandonedFork>,
        scheduler_copy: bool,
    ) -> Result<(ProcessId, Option<Thread>), &'static str> {
        // NOTE: No logging in this function — it runs under PM lock which disables
        // interrupts on ARM64, and a line keeps both for as long as the port takes to
        // write it. Use tracing events instead.
        let undo = core::mem::replace(&mut fork.undo, SharedUndo(None));
        let (_claim, ended) = self.end_fork_copy(fork, copied, abandoned);
        let (parent_pid, child_pid, child_process, memory) = ended?;
        let mut memory = Some(memory);
        let completed = self.complete_fork_aarch64(
            parent_pid,
            child_pid,
            parent_context,
            child_process,
            &mut memory,
            scheduler_copy,
        );
        Self::abandon_unpublished(memory, abandoned);
        if completed.is_ok() {
            undo.keep();
        }
        completed
    }

    /// Complete the fork operation for ARM64 after page table is created
    ///
    /// ARM64 key differences from x86_64:
    /// - SP_EL0 holds user stack pointer (not RSP)
    /// - ELR_EL1 holds return address (not RIP)
    /// - X0 is the return value register (not RAX)
    /// - 16-byte stack alignment required
    #[cfg(target_arch = "aarch64")]
    fn complete_fork_aarch64(
        &mut self,
        parent_pid: ProcessId,
        child_pid: ProcessId,
        parent_context: crate::task::thread::CpuContext,
        mut child_process: Box<Process>,
        memory: &mut Option<ForkChildMemory>,
        scheduler_copy: bool,
    ) -> Result<(ProcessId, Option<Thread>), &'static str> {
        let mut lap = super::stage::Lap::start();
        // The child's address space allocation, before anything is published.
        let space_slot = crate::memory::address_space::reserve()?;
        use crate::memory::arch_stub::VirtAddr;

        // NOTE: No logging in this function — runs under PM lock (interrupts disabled
        // on ARM64, for as long as a line takes to write).

        // Room for the child's row and in the parent's children, before the
        // parent's table is borrowed for the copy below (E1-13).
        self.processes.reserve_place().map_err(|_| "process allocation failed")?;
        let beside = memory.as_ref().is_some_and(|memory| memory.asked.beside);
        let (child_parent, end_signal) = self.child_parent(parent_pid, beside)
            .ok_or("Parent process not found during state copy")?;
        self.processes
            .live_row_mut(&child_parent)
            .ok_or("Parent process not found during state copy")?
            .reserve_child()?;
        child_process.parent = Some(child_parent);
        child_process.exit_signal = end_signal.unwrap_or(child_process.exit_signal);
        let entered = memory.as_ref().is_some_and(|memory| memory.asked.entered);
        let numbered = self.start_in_namespaces(&mut child_process, entered)?;
        let parent = self.processes.live_row(&parent_pid)
            .ok_or("Parent process not found during state copy")?;
        let parent_thread = parent.main_thread.as_ref().ok_or("Parent process has no main thread")?;
        let private_fds = Self::prepare_fork_fds(parent, &child_process)?;
        lap.lap(super::stage::FIN_FDS);

        let child_stack_top = parent_thread.stack_top;
        crate::tracing::providers::process::trace_stack_map(child_pid.as_u64() as u32);

        let child_thread_id = child_pid.as_u64();

        // Allocate a TLS block for this thread ID
        let child_tls_block = VirtAddr::new(0x10000 + child_thread_id * 0x1000);

        // Allocate a kernel stack for the child thread
        let (child_kernel_stack_top, child_kernel_stack_allocation) =
            if parent_thread.privilege == crate::task::thread::ThreadPrivilege::User {
                let kernel_stack = crate::memory::kernel_stack::allocate_kernel_stack()
                    .map_err(|_e| "Failed to allocate kernel stack for child thread")?;
                let kernel_stack_top = kernel_stack.top();

                (kernel_stack_top, Some(kernel_stack))
            } else {
                (
                    parent_thread
                        .kernel_stack_top
                        .unwrap_or(parent_thread.stack_top),
                    None,
                )
            };
        lap.lap(super::stage::FIN_KSTACK);

        // Create the child's main thread
        fn dummy_entry() {}

        let mut child_thread = Thread::new(
            crate::task::fallible::try_format(format_args!("{}_main", child_process.name)).map_err(|_| "fork allocation failed")?,
            dummy_entry,
            child_stack_top,
            parent_thread.stack_bottom,
            child_tls_block,
            parent_thread.privilege,
        )?;

        // Set the ID, kernel stack, and owner PID
        child_thread.id = child_thread_id;
        child_thread.kernel_stack_top = Some(child_kernel_stack_top);
        child_thread.kernel_stack_allocation = child_kernel_stack_allocation;
        child_thread.owner_pid = Some(child_pid.as_u64());

        child_thread.context = parent_context.clone();
        // The child resumes the parent's code with the parent's FP/SIMD
        // registers, which this CPU holds for the parent during its fork.
        child_thread.fpsimd = crate::arch_impl::aarch64::fpsimd::capture();

        // CRITICAL: Fork returns 0 to child. The parent_context captured x0 at
        // SVC entry time, which is undefined (ARM64 syscall0 uses lateout("x0")).
        // Without this, the child sees a random x0 and doesn't enter the child branch.
        child_thread.context.x0 = 0;

        // CRITICAL: Set has_started=true for forked children
        child_thread.has_started = true;

        // ROOT FIX (launcher-spawn EC=0x0/EC=0xe crash,
        // planning/aarch64-launcher-spawn-crash/ROOT_CAUSE.md): explicitly
        // (re-)establish the child's kernel-resume invariant rather than
        // relying implicitly on Thread::new's defaults. The child must NEVER
        // be eligible for the ret-based inline-schedule resume path
        // (aarch64_resume_kernel_thread) on its first dispatch — it has no
        // suspended schedule_from_kernel() call to resume into, and treating
        // its freshly-reused kernel stack as if it did is exactly the
        // stale-frame hazard this crash traces back to. Thread::new already
        // defaults these to false/0 (verified), but they are set again here,
        // AFTER the `context = parent_context.clone()` above and BEFORE first
        // dispatch, so the invariant holds regardless of future changes to
        // either constructor.
        child_thread.saved_by_inline_schedule = false;
        child_thread.inline_schedule_spsr = 0;
        child_thread.inline_schedule_prev_elr = 0;
        child_thread.inline_schedule_caller_lr = 0;
        child_thread.inline_schedule_saved_sp = 0;

        // CoW fork: Child uses the same stack virtual addresses as the parent.
        // The stack pages are CoW-shared, so the child's SP = parent's SP.
        // No stack copy needed - CoW will handle it on first write.
        child_thread.context.sp_el0 = parent_context.sp_el0;

        // A child starts with its parent's CPU affinity.
        child_thread.cpu_affinity = crate::task::thread::CpuPin::for_child(parent_thread.cpu_affinity);

        // Set the kernel stack pointer to the TOP of the child's (freshly
        // scrubbed, see kernel_stack.rs) kernel stack. This is a clean,
        // context-authoritative frame top, not a mid-stack resume point —
        // first dispatch for this thread is always the userspace ERET path
        // (dispatch_thread_locked, has_started=true -> restore_userspace_context_inline),
        // never the ret-based kernel resume path.
        child_thread.context.sp = child_kernel_stack_top.as_u64();

        // CRUCIAL: Set the child's return value to 0 in X0
        // On ARM64, X0 is the return value register (like RAX on x86_64)
        // The child process must receive 0 from fork(), while the parent gets child_pid
        child_thread.context.x0 = 0;

        // Set the child process's main thread (also transitions Creating → Ready)
        child_process.set_main_thread(child_thread);
        lap.lap(super::stage::FIN_THREAD);

        super::fork::copy_process_state(parent, &mut child_process)?;
        Self::apply_asked(parent, &mut child_process, memory.as_ref())?;
        let own_number = child_process.main_thread.as_ref().map_or(child_thread_id, Thread::own_number);
        Self::store_child_set_tid(memory, own_number, child_pid)?;
        let mut copy = Self::fork_scheduler_copy(&mut child_process, scheduler_copy)?;
        // The descriptor references are taken last: the steps after this
        // cannot be refused, so a refusal above does not drop them under PM
        // (#813, E1-13; tools/kmem-host-tests/tests/e1_13_lifecycle.rs).
        if let Some(table) = private_fds {
            child_process.fd_table = table.publish();
        }
        self.publish_fork_child(parent_pid, child_pid, &mut child_process, memory, space_slot, copy.as_mut());
        self.processes.put(child_pid, child_process);
        numbered.keep();

        // Lock-free trace: fork exit with child PID
        crate::tracing::providers::process::trace_fork_exit(child_pid.as_u64() as u32);
        lap.lap(super::stage::FIN_PUBLISH);

        Ok((child_pid, copy))
    }

    /// Complete the fork operation after page table is created
    /// If `parent_context_override` is provided, it will be used for the child's context
    /// instead of the stale values from `parent_thread.context`.
    /// Note: Uses architecture-specific register names
    ///
    /// NOTE: No logging in this function's own body — it runs under the PM
    /// lock (#745 precheck C9, mirrors `complete_fork_aarch64`'s own
    /// identical invariant above, and its reason). Use tracing events instead.
    /// claim-lint:ok: scope and residue both stated below and filed as #756.
    ///
    /// Two disclosures about the REGION, which the body's own cleanliness
    /// does not cover (#745 review round 2, B2):
    /// - `allocate_kernel_stack()` below still emits two `log::debug!` lines
    ///   (#756). `complete_fork_aarch64` makes the same call under its own
    ///   (interrupt-masked) PM lock, and so does every
    ///   `create_user_process`/`create_process_with_argv` on both arches, so
    ///   this is pre-existing and arch-symmetric, not a fork-specific or
    ///   x86-specific hazard.
    ///   claim-lint:ok: the six call sites are enumerated in #756.
    /// - TLS registration, which DID mask interrupts and log here, is no
    ///   longer done in this function at all: `crate::tls::register_thread_tls`
    ///   is now called by `sys_fork_with_parent_context` after it drops the PM
    ///   guard (precheck C10 was the only x86-only divergence in this window,
    ///   and it is closed by construction rather than by documentation).
    #[cfg(target_arch = "x86_64")]
    fn complete_fork(
        &mut self,
        parent_pid: ProcessId,
        child_pid: ProcessId,
        child_fpu: Option<crate::arch_impl::x86_64::fpu::FpuState>,
        userspace_rsp: Option<u64>,
        return_rip: Option<u64>,
        parent_context_override: Option<crate::task::thread::CpuContext>,
        mut child_process: Box<Process>,
        memory: &mut Option<ForkChildMemory>,
        scheduler_copy: bool,
    ) -> Result<(ProcessId, Option<Thread>), &'static str> {
        // The child's address space allocation, before anything is published.
        let space_slot = crate::memory::address_space::reserve()?;
        // Room for the child's row and in the parent's children, before the
        // parent's table is borrowed for the copy below (E1-13).
        self.processes.reserve_place().map_err(|_| "process allocation failed")?;
        let beside = memory.as_ref().is_some_and(|memory| memory.asked.beside);
        let (child_parent, end_signal) = self.child_parent(parent_pid, beside)
            .ok_or("Parent process not found during state copy")?;
        self.processes
            .live_row_mut(&child_parent)
            .ok_or("Parent process not found during state copy")?
            .reserve_child()?;
        child_process.parent = Some(child_parent);
        child_process.exit_signal = end_signal.unwrap_or(child_process.exit_signal);
        let entered = memory.as_ref().is_some_and(|memory| memory.asked.entered);
        let numbered = self.start_in_namespaces(&mut child_process, entered)?;
        let parent = self.processes.live_row(&parent_pid)
            .ok_or("Parent process not found during state copy")?;
        let parent_thread = parent.main_thread.as_ref().ok_or("Parent process has no main thread")?;
        let private_fds = Self::prepare_fork_fds(parent, &child_process)?;

        // CoW fork: The child's stack pages are already shared via setup_cow_pages().
        // We use the parent's stack virtual addresses directly. When the child writes
        // to the stack, the CoW page fault handler will allocate private copies.
        let child_stack_top = parent_thread.stack_top;
        crate::tracing::providers::process::trace_stack_map(child_pid.as_u64() as u32);

        // For now, use a dummy TLS address - the Thread constructor will allocate proper TLS
        // In the future, we should properly copy parent's TLS data
        let _dummy_tls = VirtAddr::new(0);

        let child_thread_id = child_pid.as_u64();

        // Allocate a TLS block for this thread ID. Registering it with the
        // TLS manager is deliberately NOT done here: `register_thread_tls`
        // masks interrupts, takes a second global lock and logs, and doing
        // that under the PM lock was the one property of this window that
        // `complete_fork_aarch64` genuinely did not share (#745 precheck
        // C9/C10, review round 2 B2). The caller
        // (`syscall::handlers::sys_fork_with_parent_context`) performs the
        // registration after it drops the PM guard and before it hands the
        // child to `scheduler::spawn_front`, which is the first moment the
        // child can be dispatched and therefore the first moment
        // `context_switch`'s `switch_tls` can need it. Its room is reserved
        // here, before the child is published, so that registration does not
        // allocate; the reservation takes the TLS lock but does not log (E1-13).
        let tls_reservation = crate::tls::reserve_thread_tls(child_thread_id)?;
        let child_tls_block = VirtAddr::new(0x10000 + child_thread_id * 0x1000);

        // Allocate a kernel stack for the child thread (userspace threads need kernel stacks)
        let (child_kernel_stack_top, child_kernel_stack_allocation) =
            if parent_thread.privilege == crate::task::thread::ThreadPrivilege::User {
                // Use the new global kernel stack allocator
                let kernel_stack = crate::memory::kernel_stack::allocate_kernel_stack()
                    .map_err(|_e| "Failed to allocate kernel stack for child thread")?;
                let kernel_stack_top = kernel_stack.top();

                (Some(kernel_stack_top), Some(kernel_stack))
            } else {
                // Kernel threads don't need separate kernel stacks
                (
                    Some(
                        parent_thread
                            .kernel_stack_top
                            .unwrap_or(parent_thread.stack_top),
                    ),
                    None,
                )
            };

        // Create the child's main thread
        // The child thread starts with the same state as the parent, but with:
        // - New thread ID (same as PID for main thread)
        // - RSP pointing to the new stack
        // - RDI set to 0 (to indicate child process in fork return)
        // Create a dummy entry function - we'll set the real entry point via context
        fn dummy_entry() {}

        let mut child_thread = Thread::new_prepared(
            crate::task::fallible::try_format(format_args!("{}_main", child_process.name)).map_err(|_| "fork allocation failed")?,
            dummy_entry,
            child_stack_top,
            parent_thread.stack_bottom,
            child_tls_block,
            parent_thread.privilege,
            child_fpu,
        )?;

        // Set the ID, kernel stack, and owning process separately.
        child_thread.id = child_thread_id;
        child_thread.kernel_stack_top = child_kernel_stack_top;
        child_thread.kernel_stack_allocation = child_kernel_stack_allocation;
        child_thread.owner_pid = Some(child_pid.as_u64());

        // Copy parent's thread context
        // CRITICAL: Use parent_context_override if provided - this contains the ACTUAL
        // register values from the syscall frame, not the stale values from last context switch
        child_thread.context = match parent_context_override {
            Some(ctx) => ctx,
            None => parent_thread.context.clone(),
        };

        // CRITICAL: Set has_started=true for forked children so they use the
        // restore_userspace_context path which preserves the cloned register values
        // instead of the first-run path which zeros all registers.
        child_thread.has_started = true;

        // Crucial: Set the child's return value to 0
        // In x86_64, system call return values go in RAX
        child_thread.context.rax = 0;

        // CoW fork: Child uses the same stack virtual addresses as the parent.
        // The stack pages are CoW-shared, so the child's RSP = parent's RSP.
        // No stack copy needed - CoW will handle it on first write.
        let child_rsp = userspace_rsp.unwrap_or(parent_thread.context.rsp);
        child_thread.context.rsp = child_rsp;
        // A child starts with its parent's CPU affinity.
        child_thread.cpu_affinity = crate::task::thread::CpuPin::for_child(parent_thread.cpu_affinity);

        // Update child's instruction pointer to return to the instruction after fork syscall.
        // The return RIP comes from RCX which was saved by the syscall instruction; if it is
        // absent, keep the parent's RIP (fallback for sys_fork without frame).
        if let Some(rip) = return_rip {
            child_thread.context.rip = rip;
        }

        // Set the child process's main thread (also transitions Creating → Ready)
        child_process.set_main_thread(child_thread);

        child_process.exe = parent.exe.clone();
        child_process.cmdline = parent.cmdline.clone();
        child_process.cmdline_area = parent.cmdline_area;
        super::fork::copy_process_state(parent, &mut child_process)?;
        Self::apply_asked(parent, &mut child_process, memory.as_ref())?;
        let own_number = child_process.main_thread.as_ref().map_or(child_thread_id, Thread::own_number);
        Self::store_child_set_tid(memory, own_number, child_pid)?;
        let mut copy = Self::fork_scheduler_copy(&mut child_process, scheduler_copy)?;
        // The descriptor references are taken last: the steps after this
        // cannot be refused, so a refusal above does not drop them under PM
        // (#813, E1-13; tools/kmem-host-tests/tests/e1_13_lifecycle.rs).
        if let Some(table) = private_fds {
            child_process.fd_table = table.publish();
        }
        self.publish_fork_child(parent_pid, child_pid, &mut child_process, memory, space_slot, copy.as_mut());
        self.processes.put(child_pid, child_process);
        numbered.keep();
        tls_reservation.publish();

        // Lock-free trace: fork exit with child PID
        crate::tracing::providers::process::trace_fork_exit(child_pid.as_u64() as u32);

        Ok((child_pid, copy))
    }

    /// The scheduler's copy of a fork child's main thread, made before the
    /// row is published when `scheduler_copy` is set (E1-13).
    fn fork_scheduler_copy(
        child_process: &mut Process,
        scheduler_copy: bool,
    ) -> Result<Option<Thread>, &'static str> {
        match (scheduler_copy, child_process.main_thread.as_mut()) {
            (true, Some(thread)) => thread
                .try_publish_to_scheduler()
                .map(Some)
                .map_err(|_| "fork allocation failed"),
            (true, None) => Err("fork child has no main thread"),
            (false, _) => Ok(None),
        }
    }

    /// Ready a completed fork child for its row insert, whose room in its
    /// parent's children list was reserved and whose scheduler copy was made
    /// before (E1-13): these steps cannot be refused. The child's address space
    /// is published in its row only now: a failure before this leaves the
    /// table in unpublished custody, released after the PM unlock. The
    /// scheduler's copy (`scheduler_copy`) was cloned before the space
    /// existed, so it takes its reference here too: the thread finds its
    /// space from its first fault (E2.8).
    fn publish_fork_child(
        &mut self,
        parent_pid: ProcessId,
        child_pid: ProcessId,
        child_process: &mut Process,
        memory: &mut Option<ForkChildMemory>,
        slot: crate::memory::address_space::SpaceSlot,
        scheduler_copy: Option<&mut Thread>,
    ) {
        if let Some(parent) = child_process.parent.and_then(|parent| self.processes.live_row_mut(&parent)) {
            parent.add_child(child_pid);
        }
        let asked = memory.as_ref().map(|memory| &memory.asked);
        // Of a vfork its tracer hears before the wait (`syscall::clone::create`).
        let event = asked.map_or(Some(super::ptrace::event::FORK), |asked| asked.event);
        if let Some(event) = event.filter(|&event| event != super::ptrace::event::VFORK) {
            if let Some(parent) = self.processes.live_row_mut(&parent_pid) {
                parent.note_event(event, child_pid.as_u64());
            }
        }
        if let Some(pidfd) = asked.and_then(|asked| asked.pidfd.as_ref()) {
            pidfd.file.name(child_process);
        }
        Self::publish_child_memory(child_process, memory, slot);
        if let Some(thread) = scheduler_copy {
            thread.address_space = child_process.address_space.clone();
        }
        child_process.publish_identity();
        child_process.publish_fd_table();
        crate::task::exit_tally::record_start();
    }

    /// Give a fork's child, whose signal state is the parent's by now, what the
    /// clone asks of it, and its tracer.
    fn apply_asked(parent: &Process, child: &mut Process, memory: Option<&ForkChildMemory>) -> Result<(), &'static str> {
        let asked = memory.map(|memory| &memory.asked);
        if asked.is_some_and(|asked| asked.clear_handlers) {
            child.signals.reset_caught();
        }
        match asked.map_or(Some(super::ptrace::event::FORK), |asked| asked.event) {
            Some(event) => Self::trace_child(parent, child, event),
            None => Ok(()),
        }
    }

    /// Trace `child`, a thread that `creator`'s makes, when the creator's
    /// tracer asked for `event`: before its row is published, so that it stops
    /// before it runs anything (ptrace(2), PTRACE_O_TRACEFORK).
    pub(crate) fn trace_child(creator: &Process, child: &mut Process, event: u32) -> Result<(), &'static str> {
        let Some(fresh) = creator.trace.as_ref().and_then(|trace| trace.for_child(event)) else {
            return Ok(());
        };
        let fresh = fresh.map_err(|_| "fork allocation failed")?;
        Self::start_traced(child, fresh);
        Ok(())
    }

    /// `trace_child`, for a trace that is made already: a thread of a tracer
    /// that seized its creator starts with a trap, and one of a tracer that
    /// attached with a SIGSTOP.
    fn start_traced(child: &mut Process, mut fresh: Box<super::ptrace::Trace<ProcessId>>) {
        let seized = fresh.seized;
        fresh.asked = seized;
        let _ = child.begin_tracing(fresh);
        if !seized {
            let info = crate::signal::SigInfo::sender(crate::signal::constants::SI_USER, 0, 0);
            child.signals.generate(crate::signal::constants::SIGSTOP, info, false);
        }
    }

    /// Prepare a private fork table before allocating the child's thread.
    fn prepare_fork_fds<'a>(
        parent: &'a Process,
        child: &Process,
    ) -> Result<Option<crate::ipc::fd::PreparedFdTable<'a>>, &'static str> {
        if child.fd_table.is_same_table(&parent.fd_table) {
            return Ok(None);
        }
        parent.fd_table.prepare_copy(true).map(Some)
            .map_err(|_| "fork allocation failed")
    }

    /// Fork a process with optional userspace context override
    /// NOTE: This method creates the page table while holding the lock, which can cause deadlock
    /// Consider using fork_process_with_page_table instead
    /// Note: Fork requires architecture-specific register manipulation
    #[cfg(target_arch = "x86_64")]
    pub fn fork_process_with_context(
        &mut self,
        parent_pid: ProcessId,
        userspace_rsp: Option<u64>,
    ) -> Result<ProcessId, &'static str> {
        // Get the parent process
        let parent = self
            .processes
            .live_row(&parent_pid)
            .ok_or("Parent process not found")?;

        // Get parent's main thread for context cloning
        // Clone to avoid borrow issues when we need mutable access to parent later
        let parent_thread = parent
            .main_thread
            .as_ref()
            .ok_or("Parent process has no main thread")?;
        #[cfg(target_arch = "x86_64")]
        let fpu = if parent_thread.privilege == crate::task::thread::ThreadPrivilege::User {
            crate::arch_impl::x86_64::fpu::FpuState::inherit(parent_thread.id, parent_thread.fpu.as_ref())?
        } else {
            crate::arch_impl::x86_64::fpu::FpuState::allocate(false)?
        };
        let parent_thread = parent_thread.try_clone().map_err(|_| "fork allocation failed")?;

        // Allocate a new PID for the child
        let child_pid = self.allocate_ordinary_pid();

        log::info!(
            "Forking process {} '{}' -> child PID {}",
            parent_pid.as_u64(),
            parent.name,
            child_pid.as_u64()
        );

        // The child runs the parent's program, under its name.
        let child_name = crate::syscall::exec::copy_string(&parent.name)
            .map_err(|_| "fork allocation failed")?;

        // Capture parent's pgid, sid, and cwd before borrowing page_table
        let parent_pgid = parent.pgid;
        let parent_cwd = parent.cwd.try_copy().map_err(|_| "fork allocation failed")?;

        // Create the child process with the same entry point
        let child_fds = parent.fd_table.prepare_copy(true)
            .map_err(|_| "fork allocation failed")?.publish();
        let child_signals = parent.signals.try_fork().map_err(|_| "fork allocation failed")?;
        let mut child_process = Process::try_fork_child(
            child_pid, crate::task::fallible::try_string(&child_name).map_err(|_| "fork allocation failed")?, parent.entry_point, parent,
            child_fds, parent_cwd, child_signals,
        ).map_err(|_| "fork allocation failed")?;
        child_process.exe = parent.exe.clone();
        child_process.cmdline = parent.cmdline.clone();
        child_process.cmdline_area = parent.cmdline_area;
        child_process.parent = Some(parent_pid);
        // POSIX: Child inherits parent's process group, session, and working directory
        child_process.pgid = parent_pgid;
        crate::tty::ctty::inherit(&mut child_process, parent);

        // Extract parent heap/mmap bounds and memory usage before we drop the parent borrow

        // Verify parent has a page table
        if parent.address_space.is_none() {
            return Err("Parent process has no page table");
        }

        // Create a new page table for the child process
        log::debug!("fork_process: About to create child page table");
        let child_page_table_result = crate::memory::process_memory::ProcessPageTable::new();
        log::debug!("fork_process: ProcessPageTable::new() returned");
        let child_page_table = Box::try_new(
            child_page_table_result.map_err(|_| "Failed to create child page table")?,
        )
        .map_err(|_| "fork allocation failed")?;
        log::debug!("fork_process: Child page table created successfully");

        // COPY-ON-WRITE FORK: Share pages between parent and child
        {
            let mut memory = Some(self.fixture_fork_memory(parent_pid, child_pid, child_page_table)?);
            let slot = crate::memory::address_space::reserve()?;
            Self::publish_child_memory(&mut child_process, &mut memory, slot);

            log::info!(
                "Created page table for child process {}",
                child_pid.as_u64()
            );
        }

        {
            // CoW fork: The child's stack pages are already shared via setup_cow_pages().
            // We use the parent's stack virtual addresses directly.
            let child_stack_top = parent_thread.stack_top;

            let child_thread_id = child_pid.as_u64();

            // Allocate a TLS block for this thread ID
            let child_tls_block = VirtAddr::new(0x10000 + child_thread_id * 0x1000);

            // Allocate a kernel stack for the child thread (userspace threads need kernel stacks)
            let (child_kernel_stack_top, child_kernel_stack_allocation) =
                if parent_thread.privilege == crate::task::thread::ThreadPrivilege::User {
                    let kernel_stack = crate::memory::kernel_stack::allocate_kernel_stack()
                        .map_err(|e| {
                            log::error!("Failed to allocate kernel stack for child: {}", e);
                            "Failed to allocate kernel stack for child thread"
                        })?;
                    let kernel_stack_top = kernel_stack.top();

                    (Some(kernel_stack_top), Some(kernel_stack))
                } else {
                    // Move kernel-stack ownership without changing which threads have a kernel stack.
                    (None, None)
                };

            // Create the child thread manually to use specific ID
            let mut child_thread = Thread {
                id: child_thread_id,
                wake: None,
                park: crate::task::park::ParkState::new(),
                name: child_name,
                state: crate::task::thread::ThreadState::Ready,
                #[cfg(target_arch = "aarch64")]
                wait_site: crate::task::thread::WaitSite::default(),
                #[cfg(target_arch = "aarch64")]
                lockup_progress: Default::default(),
                #[cfg(target_arch = "aarch64")]
                io_park_epoch: AtomicU64::new(0),
                context: parent_thread.context.clone(), // Will be modified below
                stack_top: child_stack_top,
                stack_bottom: parent_thread.stack_bottom,
                kernel_stack_top: child_kernel_stack_top,
                kernel_stack_allocation: child_kernel_stack_allocation,
                #[cfg(target_arch = "x86_64")]
                fpu: Some(fpu),
                #[cfg(target_arch = "aarch64")]
                fpsimd: crate::arch_impl::aarch64::fpsimd::capture(),
                tls_block: child_tls_block,
                sched: parent_thread.sched,
                time_slice: parent_thread.time_slice,
                entry_point: None,
                privilege: parent_thread.privilege,
                has_started: true,
                blocked_in_syscall: false,
                uninterruptible_io: false,
                saved_by_inline_schedule: false,
                inline_schedule_spsr: 0,
                inline_schedule_prev_elr: 0,
                inline_schedule_caller_lr: 0,
                inline_schedule_saved_sp: 0,
                saved_userspace_context: None,
                wake_time_ns: None,
                realtime_sleep: false,
                timer_pop: None,
                run_start_ticks: 0,
                cpu_ticks_total: 0,
                resource_limits: None,
                cpu_account: None,
                signals: crate::task::fallible::try_arc(crate::signal::ThreadSignals::with_mask(0))
                    .map_err(|_| "fork allocation failed")?,
                signal_timers: None,
                address_space: None,
                owner_pid: Some(child_pid.as_u64()),
                ns_number: 0,
                cached_ttbr0: parent_thread.cached_ttbr0,
                wait_loop_iters: core::sync::atomic::AtomicU64::new(0),
                kill_custody: core::sync::atomic::AtomicU64::new(0),
                futex_group: core::sync::atomic::AtomicU64::new(0),
                // A per-CPU worker's or hold pen's pin is not inherited: a
                // `per_cpu_worker` pin is a claim about servicing one CPU's
                // per-CPU state and a child services none of it; a hold-pen pin
                // says the parent is parked in a staging pen the child was
                // never put in. A CPU affinity sched_setaffinity set is, on
                // both child-creation paths (`CpuPin::for_child`).
                cpu_affinity: crate::task::thread::CpuPin::for_child(parent_thread.cpu_affinity),
            };

            // CoW fork: Child uses the same stack virtual addresses as the parent.
            // The stack pages are CoW-shared, so the child's RSP = parent's RSP.
            let child_rsp = userspace_rsp.unwrap_or(parent_thread.context.rsp);
            child_thread.context.rsp = child_rsp;
            log::info!(
                "fork: CoW stack - child_rsp={:#x} (same VA as parent)",
                child_rsp
            );

            // IMPORTANT: Set RAX to 0 for the child (fork return value)
            child_thread.context.rax = 0;

            // The parent's user stack bounds came with the child's address
            // space (`fixture_fork_memory`).

            // Copy all other process state (fd_table, signals, verify pgid/sid)
            {
                let parent = self
                    .processes
                    .live_row(&parent_pid)
                    .ok_or("Parent process not found during state copy")?;
                child_process.exe = parent.exe.clone();
                child_process.cmdline = parent.cmdline.clone();
                child_process.cmdline_area = parent.cmdline_area;
                super::fork::copy_process_state(parent, &mut child_process)?;
            }

            // Set the child thread as the main thread of the child process
            child_process.set_main_thread(child_thread);

            // Room for the row and in the parent's children first, so the steps
            // after this do not allocate (E1-13).
            let row = self.reserve_row()?;
            self.processes
                .live_row_mut(&parent_pid)
                .ok_or("Parent process not found")?
                .reserve_child()?;
            // Dispatch needs the TLS entry. Register only once the other
            // fallible steps are done: an unpublished child has no reclaim.
            crate::tls::register_thread_tls(child_thread_id, child_tls_block)?;
            if let Some(parent) = self.processes.live_row_mut(&parent_pid) {
                parent.add_child(child_pid);
            }

            // Add the child process to the process table
            child_process.publish_identity();
            child_process.publish_fd_table();
            crate::task::exit_tally::record_start();
            self.processes.insert(row, child_pid, child_process);

            log::info!(
                "Fork complete: parent {} -> child {}",
                parent_pid.as_u64(),
                child_pid.as_u64()
            );

            // Return the child PID to the parent
            Ok(child_pid)
        }
    }

    /// Replace a process's address space with a new program (exec)
    ///
    /// This implements the exec() family of system calls. Unlike fork(), which creates
    /// a new process, exec() replaces the current process's address space with a new
    /// program while keeping the same PID.
    ///
    /// The `program_name` parameter is optional - if provided, it updates the process name
    /// to match the new program. This is critical because fork() uses the process name to
    /// reload the binary from disk.
    /// Note: Exec requires architecture-specific register manipulation
    #[cfg(target_arch = "x86_64")]
    pub fn exec_process(
        &mut self,
        pid: ProcessId,
        elf_data: &[u8],
        program_name: Option<&str>,
        closes: &mut crate::ipc::fd::DeferredFdCloses,
    ) -> Result<u64, &'static str> {
        let closing_capacity = self.processes.live_row(&pid).ok_or("Process not found")?.fd_table.open_fd_count();
        closes.try_reserve(closing_capacity)?;
        // Room for the old page table and the ready-queue entry that
        // publication adds, which has no error return (E1-13).
        self.processes
            .live_row_mut(&pid)
            .ok_or("Process not found")?
            .pending_old_page_tables
            .try_reserve(1)
            .map_err(|_| "exec allocation failed")?;
        // The new name is copied before anything changes (E1-13).
        let new_name = match program_name {
            Some(name) => Some(crate::task::fallible::try_string(name).map_err(|_| "exec allocation failed")?),
            None => None,
        };
        log::debug!(
            "exec_process: Replacing process {} with new program",
            pid.as_u64()
        );

        // CRITICAL OS-STANDARD CHECK: Is this the current process?
        let is_current_process = self.current_pid == Some(pid);
        if is_current_process {
            log::info!("exec_process: Executing on current process - special handling required");
        }

        // For now, assume non-current processes are not actively running
        let is_scheduled = false;

        // Get thread ID before dropping the mutable borrow (needed for later updates).
        // NOTE: We deliberately do NOT take the old page table here. Taking it early caused
        // a use-after-free on exec failure: if any subsequent operation fails, the Err return
        // would drop the old Box<ProcessPageTable>, freeing physical memory while CR3 still
        // points to it. The old page table is taken later, after all fallible ops succeed.
        let thread_id = self
            .processes
            .live_row(&pid)
            .ok_or("Process not found")?
            .main_thread
            .as_ref()
            .ok_or("Process has no main thread")?
            .id;

        {
            let process = self
                .processes
                .live_row_mut(&pid)
                .ok_or("Process not found")?;
            // Drain any pending old page tables from previous exec() calls.
            // By this point, CR3 has definitely switched away from any old tables.
            process.drain_old_page_tables();
        }

        log::debug!(
            "exec_process: Preserving thread ID {} for process {}",
            thread_id,
            pid.as_u64()
        );

        // Load the new ELF program properly
        log::info!(
            "exec_process: Loading new ELF program ({} bytes)",
            elf_data.len()
        );

        // Create a new page table for the new program
        log::info!("exec_process: Creating new page table...");
        let mut new_page_table = crate::memory::process_memory::UnpublishedPageTable::new(
            crate::memory::process_memory::ProcessPageTable::new()
                .map_err(|_| "Failed to create new page table for exec")?,
            pid.as_u64(),
        )?;
        log::info!("exec_process: New page table created successfully");

        // Unmap the old program's pages in common userspace ranges
        // This is necessary because entry 0 contains both kernel and user mappings
        // Typical userspace code location: USERSPACE_BASE + 1MB range
        if let Err(e) = new_page_table.unmap_user_pages(
            crate::memory::layout::USERSPACE_BASE..crate::memory::layout::USERSPACE_BASE + 0x100000,
        ) {
            log::warn!("Failed to unmap old user code pages: {}", e);
        }

        // Also unmap any pages in the BSS/data area (just after code)
        if let Err(e) =
            new_page_table.unmap_user_pages(0x10001000..0x10010000)
        {
            log::warn!("Failed to unmap old user data pages: {}", e);
        }

        // CRITICAL: Unmap the stack region before mapping new stack pages
        // The stack is at 0x7FFF_FF00_0000 - 0x7FFF_FF01_0000 (PML4 entry 255)
        // This region may have inherited mappings from the parent process
        {
            const STACK_SIZE: usize = 64 * 1024; // 64KB stack
            const STACK_TOP: u64 = 0x7FFF_FF01_0000;
            if let Err(e) = new_page_table.unmap_user_pages(STACK_TOP - STACK_SIZE as u64..STACK_TOP) {
                log::warn!("Failed to unmap old stack pages: {}", e);
            }
        }

        log::info!("exec_process: Cleared potential user mappings from new page table");

        // Load the ELF binary into the new page table
        log::debug!("exec_process: Loading ELF into new page table...");
        let loaded_elf = crate::elf::load_elf_into_page_table(elf_data, new_page_table.as_mut())?;
        let new_entry_point = loaded_elf.entry_point.as_u64();
        log::debug!(
            "exec_process: ELF loaded successfully, entry point: {:#x}",
            new_entry_point
        );

        // CRITICAL FIX: Allocate and map stack directly into the new process page table
        // We need to manually allocate stack pages and map them into the new page table,
        // not the current kernel page table
        const USER_STACK_SIZE: usize = 64 * 1024; // 64KB stack
                                                  // Use address in valid USER_STACK_REGION (0x7FFF_FF00_0000 - 0x8000_0000_0000)
        const USER_STACK_TOP: u64 = 0x7FFF_FF01_0000;

        // Calculate stack range
        let stack_bottom = VirtAddr::new(USER_STACK_TOP - USER_STACK_SIZE as u64);
        let stack_top = VirtAddr::new(USER_STACK_TOP);
        let _guard_page = VirtAddr::new(USER_STACK_TOP - USER_STACK_SIZE as u64 - 0x1000);

        // Map zeroed stack pages into the NEW process page table
        log::info!(
            "exec_process: Stack range: {:#x} - {:#x}",
            stack_bottom.as_u64(),
            stack_top.as_u64()
        );
        crate::memory::process_memory::map_new_user_stack(
            new_page_table.as_mut(),
            stack_bottom.as_u64()..stack_top.as_u64(),
        )?;

        // The no-argument exec path needs the same startup ABI as argv exec,
        // including the program headers used by the runtime to initialize TLS.
        let initial_rsp = Self::setup_argv_on_stack(
            &new_page_table,
            USER_STACK_TOP,
            program_name.unwrap_or_default().as_bytes(),
            &[],
            &[],
            ExecPlan::static_image(
                loaded_elf.phdr_vaddr,
                loaded_elf.phnum,
                loaded_elf.phentsize,
                new_entry_point,
            ),
            &self.processes.live_row(&pid).ok_or("Process not found")?.cred,
        )?;

        // Re-borrow the process for the remaining updates.
        let space_slot = crate::memory::address_space::reserve()?;

        if self.exec_blocked_by_group(pid) {
            return Err(EXEC_GROUP_RUNNING);
        }

        // A CLONE_FILES peer keeps the old table. Allocate the private
        // table before transferring the old address space or closing fds.
        self.processes
            .live_row_mut(&pid)
            .ok_or("Process not found")?
            .fd_table
            .unshare()
            .map_err(|_| "exec allocation failed")?;

        // Preparation and reservations succeeded; publication below has no error return.
        let process = self
            .processes
            .live_row_mut(&pid)
            .expect("exec process validated before its unshare");
        // The new address space, built here and committed below (E2.8).
        let mut space = crate::memory::address_space::Building::new(
            crate::memory::address_space::Mapping::new(process.limits.clone(), pid.as_u64()),
            None,
            pid.as_u64(),
        );

        // Use our manually calculated stack top
        let new_stack_top = stack_top;

        log::info!(
            "exec_process: New entry point: {:#x}, new stack top: {:#x}",
            new_entry_point,
            new_stack_top
        );

        // Update the process with new program data
        // Update the process name to match the new program if provided
        // CRITICAL: The process name must match a binary on the test disk because
        // fork() uses the process name to reload the binary.
        // This kernel-internal API loads bytes rather than a filesystem path.
        // Do not retain the pathname of the image it replaces.
        process.exe = None;
        process.cmdline = None;
        process.cmdline_area = None;
        process.note_exec();
        if let Some(name) = new_name {
            log::debug!("exec_process: Updated process name to '{}'", name);
            process.set_program_name(name);
        }
        process.entry_point = loaded_elf.entry_point;

        // Reset heap bounds for the new program - heap starts after ELF segments
        let heap_base = loaded_elf.segments_end;
        process.cred.suid = process.cred.euid;
        process.cred.sgid = process.cred.egid;
        process.publish_identity();
        space.mapping.segments = Some(loaded_elf.segments.clone());
        space.mapping.image_size = loaded_elf.image_size;
        space.mapping.image_data_size = loaded_elf.data_size;
        space.mapping.heap_start = heap_base;
        space.mapping.heap_end = heap_base;

        // Reset signal handlers per POSIX: user-defined handlers become SIG_DFL,
        // SIG_IGN handlers are preserved
        process.signals.exec_reset();
        // exec deletes the caller's POSIX timers, and the signals they sent
        // that are still pending; interval timers survive.
        process.itimers.posix.clear();
        // The thread's exit-notification word belonged to the old image.
        process.clear_child_tid = None;
        process.signals.drop_timer_signals();
        // Reset mmap state for the new address space
        process.start_persona(false);
        space.mapping.start_image(crate::memory::vma_index::VmaIndex::new(), process.persona);
        space.tables.memory_locks.clear();
        process.publish_fd_table();
        // Close FD_CLOEXEC file descriptors per POSIX
        let ipc_close_pid = crate::ipc::object::close_owner(process.id, process.thread_group_id);
        process.fd_table.close_cloexec(ipc_close_pid, closes);
        closes.release_record_locks(process.lock_owner.id());
        log::debug!(
            "exec_process: Reset signal/heap/mmap for process {}, heap_start={:#x}",
            pid.as_u64(),
            heap_base
        );

        // Replace the page table with the new one containing the loaded program
        space.tables.table = Some(new_page_table.publish());
        // The row now owns a new address space: it borrows no other row's
        // root and keeps no share of the one it left, which the rows still
        // on it keep (`transfer_address_space` above). It leads its process:
        // it is its process's only thread (`exec_blocked_by_group`).
        process.thread_group_id = None;
        process.exec_id = super::process::next_exec_id();
        process.publish_identity();

        // Replace the stack
        space.tables.stack_top = USER_STACK_TOP;
        space.tables.stack_bottom = USER_STACK_TOP - USER_STACK_SIZE as u64;

        // The row leaves its old address space for the new one (E2.8). The
        // last row to leave it retires its table, with the old VMAs and their
        // file bindings moved into it (`AddressSpace::retire_tables`).
        let new_space = space.finish_into(space_slot);
        if let Some(old) = process.address_space.as_deref() {
            process.cpu.leave_space(old);
        }
        process.cpu.enter_new_space(&new_space);
        let old_page_table = process
            .address_space
            .replace(new_space.clone())
            .and_then(|old| if old.leave_row() { old.retire_tables() } else { None });
        if let Some(thread) = process.main_thread.as_mut() {
            thread.address_space = Some(new_space.clone());
        }

        // Update the main thread context for the new program
        if let Some(ref mut thread) = process.main_thread {
            // CRITICAL: Preserve the kernel stack - userspace threads need it for syscalls
            let preserved_kernel_stack_top = thread.kernel_stack_top;
            log::info!(
                "exec_process: Preserving kernel stack top: {:?}",
                preserved_kernel_stack_top
            );

            // Reset the CPU context for the new program
            thread.context.rip = new_entry_point;
            thread.context.rsp = initial_rsp;
            thread.context.rflags = 0x202; // Enable interrupts
            thread.stack_top = new_stack_top;
            thread.stack_bottom = stack_bottom;

            // CRITICAL: Restore the preserved kernel stack - exec() doesn't change kernel stack
            thread.kernel_stack_top = preserved_kernel_stack_top;

            // Clear all other registers for security
            thread.context.rax = 0;
            thread.context.rbx = 0;
            thread.context.rcx = 0;
            thread.context.rdx = 0;
            thread.context.rsi = 0;
            thread.context.rdi = 0;
            thread.context.rbp = 0;
            thread.context.r8 = 0;
            thread.context.r9 = 0;
            thread.context.r10 = 0;
            thread.context.r11 = 0;
            thread.context.r12 = 0;
            thread.context.r13 = 0;
            thread.context.r14 = 0;
            thread.context.r15 = 0;
            thread.context.user_fs_base = 0;
            thread.context.user_fs_base_set = false;

            // CRITICAL OS-STANDARD: Set proper segment selectors for userspace
            // These must match what the GDT defines
            thread.context.cs = 0x33; // User code segment (GDT index 6, ring 3)
            thread.context.ss = 0x2b; // User data segment (GDT index 5, ring 3)

            // A new address space: the futex key group is read again.
            thread.futex_group.store(0, core::sync::atomic::Ordering::Release);

            // Mark the thread as ready to run the new program
            thread.state = crate::task::thread::ThreadState::Ready;

            log::debug!(
                "exec_process: Updated thread {} context for new program",
                thread_id
            );
        }

        log::info!(
            "exec_process: Successfully replaced process {} address space",
            pid.as_u64()
        );

        // CRITICAL OS-STANDARD: Handle page table switching based on process state
        if is_current_process {
            // This is the current process - we're in a syscall from it
            // In a real OS, exec() on the current process requires:
            // 1. The page table switch MUST be deferred until interrupt return
            // 2. We CANNOT switch page tables while executing kernel code
            // 3. The syscall return path will handle the actual switch

            // Schedule the page table switch for when we return to userspace
            // FIXED: CR3 switching now happens in the scheduler during context switch
            // When we return from this syscall and the next timer interrupt fires,
            // the scheduler will switch to the new page table if needed

            log::info!("exec_process: Current process exec - page table will be used on next context switch");

            // DO NOT flush TLB here - let the interrupt return path handle it
            // Flushing TLB while still using the old page table mappings is dangerous
            // The assembly code will handle the TLB flush after the page table switch
        } else if is_scheduled {
            // Process is scheduled but not current - it will pick up the new page table
            // when it's next scheduled to run. The context switch code will handle it.
            log::info!("exec_process: Process {} is scheduled - new page table will be used on next schedule", pid.as_u64());
            // The scheduler will use the process's page table during context switch
        } else {
            // Process is not scheduled - it will use the new page table when it runs
            log::debug!(
                "exec_process: Process {} is not scheduled - new page table ready for when it runs",
                pid.as_u64()
            );
        }

        // Defer old page table cleanup: push onto the process's pending list.
        // We cannot free the old page table immediately because CR3 may still
        // reference it if a timer interrupt fires before the next context switch.
        // The old table will be cleaned up at the start of the next exec or
        // when the process exits.
        if let Some(old_pt) = old_page_table {
            log::debug!("exec_process: Deferring old page table cleanup");
            if let Some(process) = self.processes.live_row_mut(&pid) {
                crate::task::fallible::push_reserved(&mut process.pending_old_page_tables, old_pt);
            }
        }

        // CRITICAL OS-STANDARD: exec() should NEVER return to the calling process
        // The process has been completely replaced. In a real implementation:
        // - If exec() succeeds, it never returns (jumps to new program)
        // - If exec() fails, it returns an error to the original program
        // For now, we return the entry point for testing, but this violates POSIX
        if let Some(process) = self.processes.live_row_mut(&pid) {
            for old_pt in &mut process.pending_old_page_tables {
                old_pt.release_exec_file_vmas();
            }
        }

        Ok(new_entry_point)
    }

    /// Replace a process's address space with a new program (exec) with argv support
    ///
    /// This is the extended version of exec_process that sets up argc/argv on the stack.
    ///
    /// Stack layout at _start (from high to low addresses):
    /// - argv strings (null-terminated)
    /// - padding for 16-byte alignment
    /// - NULL (end of argv pointers)
    /// - argv[n-1] pointer
    /// - ...
    /// - argv[0] pointer
    /// - argc           <- RSP points here
    ///
    /// Parameters:
    /// - pid: Process ID to exec
    /// - elf_data: The ELF binary data
    /// - program_name: Optional name for the process
    /// - argv: Array of argument strings (argv[0] is typically the program name)
    ///
    /// Returns: (entry_point, stack_pointer) on success
    /// Note: Exec requires architecture-specific register manipulation
    /// Clear exec's new table of the ranges an old image used, before the new
    /// image is loaded into it, for in-memory and filesystem images alike.
    #[cfg(target_arch = "x86_64")]
    pub(crate) fn clear_exec_table(new_page_table: &mut ProcessPageTable) {
        // Unmap old pages
        if let Err(e) = new_page_table.unmap_user_pages(
            crate::memory::layout::USERSPACE_BASE..crate::memory::layout::USERSPACE_BASE + 0x100000,
        ) {
            log::warn!("Failed to unmap old user code pages: {}", e);
        }

        if let Err(e) =
            new_page_table.unmap_user_pages(0x10001000..0x10010000)
        {
            log::warn!("Failed to unmap old user data pages: {}", e);
        }

        // Unmap the stack region
        {
            const STACK_SIZE: usize = 64 * 1024;
            const STACK_TOP: u64 = 0x7FFF_FF01_0000;
            if let Err(e) = new_page_table.unmap_user_pages(STACK_TOP - STACK_SIZE as u64..STACK_TOP) {
                log::warn!("Failed to unmap old stack pages: {}", e);
            }
        }
    }

    /// Build an unpublished image with interrupts enabled and no manager guard.
    #[cfg(target_arch = "x86_64")]
    pub(crate) fn prepare_exec_image<'a>(
        pid: ProcessId,
        image_source: impl Into<crate::exec_elf::ProcessImage<'a>>,
        program_name: Option<&str>,
        exe: Option<alloc::sync::Arc<crate::fs::vfs::exec::Executable>>,
        path: &[u8],
        argv: &[&[u8]],
        envp: &[&[u8]],
        image: super::credentials::ExecIdentity,
        cred: super::credentials::ProcessCredentials,
    ) -> Result<PreparedExecImage, &'static str> {
        let image_source = image_source.into();
        let interpreter_plan = image_source.interpreter_plan();
        let mut user_stack_size = crate::syscall::exec::stack_size(path, argv, envp)?;
        if interpreter_plan.is_some() {
            // Reserve a page for the interpreter's extra auxiliary entries,
            // even when the static layout fills its last page.
            user_stack_size += 4096;
        }
        let cmdline = super::process::cmdline_of(argv)?;
        let program_name = program_name
            .map(crate::syscall::exec::copy_string)
            .transpose()
            .map_err(|_| "exec allocation failed")?;
        // Load the ELF binary into the new page table. A filesystem image
        // arrives already read into a table cleared by clear_exec_table.
        log::debug!("exec_process_with_argv: Loading ELF into new page table...");
        let (mut new_page_table, loaded_elf, exec_vmas) = match image_source.into_loaded(pid.as_u64()) {
            crate::exec_elf::Loaded::Mapped(new_page_table, loaded_elf, vmas) => (new_page_table, loaded_elf, vmas),
            crate::exec_elf::Loaded::Bytes(elf_data) => {
                // Reserve the Box before allocating a root, so ENOMEM cannot strand it.
                let mut table_storage =
                    crate::syscall::exec::try_box(core::mem::MaybeUninit::<ProcessPageTable>::uninit())?;
                table_storage.write(
                    ProcessPageTable::new().map_err(|_| "Failed to create new page table for exec")?,
                );
                // SAFETY: storage contains the initialized table and keeps the same layout.
                let table = unsafe { Box::from_raw(Box::into_raw(table_storage) as *mut ProcessPageTable) };
                let mut new_page_table =
                    crate::memory::process_memory::UnpublishedPageTable::from_box(table, pid.as_u64());
                Self::clear_exec_table(new_page_table.as_mut());
                let loaded_elf = crate::elf::load_elf_into_page_table(&elf_data, new_page_table.as_mut())?;
                (new_page_table, loaded_elf, crate::memory::vma_index::VmaIndex::new())
            }
        };
        let new_entry_point = loaded_elf.entry_point.as_u64();
        log::debug!(
            "exec_process_with_argv: ELF loaded successfully, entry point: {:#x}",
            new_entry_point
        );

        // Map stack pages into the NEW process page table
        const USER_STACK_TOP: u64 = 0x7FFF_FF01_0000;

        let stack_bottom = VirtAddr::new(USER_STACK_TOP - user_stack_size as u64);
        let stack_top = VirtAddr::new(USER_STACK_TOP);

        log::debug!("exec_process_with_argv: Mapping stack pages into new process page table");
        crate::memory::process_memory::map_new_user_stack(
            new_page_table.as_mut(),
            stack_bottom.as_u64()..stack_top.as_u64(),
        )?;

        // Set up argc/argv/envp/auxv on the stack following the AMD64 psABI.
        // We need to write to the new stack pages that we just mapped
        // Since the new page table is not active yet, we need to translate addresses
        // and write via the physical frames
        let initial_rsp = Self::setup_argv_on_stack(
            &new_page_table,
            USER_STACK_TOP,
            path,
            argv,
            envp,
            interpreter_plan.unwrap_or_else(|| ExecPlan::static_image(
                loaded_elf.phdr_vaddr,
                loaded_elf.phnum,
                loaded_elf.phentsize,
                loaded_elf.entry_point.as_u64(),
            )),
            &cred,
        )?;
        let cmdline_area = Self::start_area(USER_STACK_TOP, path, argv, envp, initial_rsp);

        log::debug!(
            "exec_process_with_argv: argc/argv set up on stack, RSP={:#x}",
            initial_rsp
        );

        Ok(PreparedExecImage {
            new_page_table,
            loaded_elf,
            exec_vmas,
            program_name,
            exe,
            cmdline,
            cmdline_area,
            user_stack_size,
            stack_top,
            stack_bottom,
            initial_rsp,
            #[cfg(target_arch = "aarch64")]
            initial_tpidr_el0,
            image,
            cred,
        })
    }

    #[cfg(target_arch = "x86_64")]
    pub(crate) fn exec_process_with_argv(
        &mut self,
        pid: ProcessId,
        room: &mut ExecRoom,
    ) -> Result<
        (
            u64,
            u64,
            crate::task::scheduler::ExecSchedCommit,
            Option<super::RetirementReceipt>,
        ),
        &'static str,
    > {
        let is_current_process = self.current_pid == Some(pid);
        if is_current_process {
            log::info!(
                "exec_process_with_argv: Executing on current process - special handling required"
            );
        }

        // For now, assume non-current processes are not actively running
        let is_scheduled = false;

        // Get thread ID before dropping the mutable borrow (needed for later updates).
        // NOTE: We deliberately do NOT take the old page table here. Taking it early caused
        // a use-after-free on exec failure: if any subsequent operation fails, the Err return
        // would drop the old Box<ProcessPageTable>, freeing physical memory while CR3 still
        // points to it. The old page table is taken later, after all fallible ops succeed.
        let thread_id = self
            .processes
            .live_row(&pid)
            .ok_or("Process not found")?
            .main_thread
            .as_ref()
            .ok_or("Process has no main thread")?
            .id;
        // The identity the new image runs with: the credentials its stack
        // reports, decided before it was built. The kill checked them under
        // the hold that marked the other threads (`recheck_exec_room`); a
        // change since is an outside CLONE_FS sharer's exit, which
        // `exec_credentials_hold` accepts. A refusal here, past the kill,
        // ends the process (`syscall::exec_point`).
        let (cred, set_id) = {
            let prepared = room.prepared.as_ref().expect("prepared exec image");
            if !self.exec_credentials_hold(pid, prepared, true).ok_or("Process not found")? {
                return Err("exec credentials changed while its image was prepared");
            }
            (prepared.cred.clone(), prepared.image.any())
        };

        if self.exec_blocked_by_group(pid) {
            return Err(EXEC_GROUP_RUNNING);
        }

        log::debug!(
            "exec_process_with_argv: Preserving thread ID {} for process {}",
            thread_id,
            pid.as_u64()
        );

        // The rest of what the commit takes was made before the other
        // threads were ended (`prepare_exec_room`), and checked against the
        // table at the kill (`recheck_exec_room`). A table shared outside the
        // process may have grown since (a marked thread of the process is
        // refused an addition, `ipc::fd::refuse_marked_installer`): growing the unshare
        // room to match is the commit's last refusal, and it ends the process
        // (DEV-98(2)).
        // The close room is not grown: descriptors past it are closed after
        // the commit (`syscall::exec::close_remaining_cloexec`).
        {
            let held = room.held.as_mut().expect("exec room held until its commit");
            let row = self.processes.live_row(&pid).ok_or("Process not found")?;
            held.descriptors.cover(&row.fd_table).map_err(|_| EXEC_PAST_POINT_OF_NO_RETURN)?;
        }
        let HeldExecRoom {
            // A program running with an identity its caller lacks starts
            // with descriptors 0 to 2 open (`NullStdio`).
            null_stdio,
            space: space_slot,
            descriptors,
            waiter,
        } = room.held.take().expect("exec room held until its commit");
        // The wait for the ended threads is over; its entry goes back.
        drop(waiter);

        // A CLONE_FILES peer keeps the old table. The private copy fills the
        // room, before the old address space is transferred or fds close.
        self.processes
            .live_row_mut(&pid)
            .expect("exec process validated before its room was checked")
            .fd_table
            .unshare_into(descriptors);

        let PreparedExecImage {
            new_page_table,
            loaded_elf,
            #[cfg(target_arch = "x86_64")]
            exec_vmas,
            program_name,
            exe,
            cmdline,
            cmdline_area,
            user_stack_size,
            stack_top,
            stack_bottom,
            initial_rsp,
            #[cfg(target_arch = "aarch64")]
            initial_tpidr_el0,
            ..
        } = room.prepared.take().expect("prepared exec image");
        #[cfg(target_arch = "x86_64")]
        let new_entry_point = loaded_elf.entry_point.as_u64();
        #[cfg(target_arch = "aarch64")]
        let new_entry_point = loaded_elf.entry_point;


        // Preparation and reservations succeeded; publication below has no error return.
        let process = self
            .processes
            .live_row_mut(&pid)
            .expect("exec process validated before preparing its image");
        process.drain_old_page_tables();
        // Preparation succeeded. Keep the old root deferred
        // until this CPU has adopted the new image; no error returns follow.
        // The new address space, built here and committed below (E2.8).
        let mut space = crate::memory::address_space::Building::new(
            crate::memory::address_space::Mapping::new(process.limits.clone(), pid.as_u64()),
            None,
            pid.as_u64(),
        );

        // Update the process with new program data
        if let Some(name) = program_name {
            log::debug!("exec_process_with_argv: Updated process name to '{}'", name);
            process.set_program_name(name);
        }
        room.retired_exe = core::mem::replace(&mut process.exe, exe);
        process.note_exec();
        process.cmdline = Some(cmdline);
        process.cmdline_area = Some(cmdline_area);
        process.entry_point = loaded_elf.entry_point;

        // Reset heap bounds for the new program
        let heap_base = loaded_elf.segments_end;
        space.mapping.segments = Some(loaded_elf.segments.clone());
        space.mapping.image_size = loaded_elf.image_size;
        space.mapping.image_data_size = loaded_elf.data_size;
        space.mapping.heap_start = heap_base;
        space.mapping.heap_end = heap_base;

        // Reset signal handlers and mmap state per POSIX
        process.signals.exec_reset();
        // exec deletes the caller's POSIX timers, and the signals they sent
        // that are still pending; interval timers survive.
        process.itimers.posix.clear();
        // The thread's exit-notification word belonged to the old image.
        process.clear_child_tid = None;
        process.signals.drop_timer_signals();
        process.start_persona(set_id);
        #[cfg(target_arch = "aarch64")]
        let exec_vmas = crate::memory::vma_index::VmaIndex::new();
        space.mapping.start_image(exec_vmas, process.persona);
        space.tables.memory_locks.clear();

        process.publish_fd_table();
        // Close FD_CLOEXEC file descriptors per POSIX
        let ipc_close_pid = crate::ipc::object::close_owner(process.id, process.thread_group_id);
        process.fd_table.close_cloexec(ipc_close_pid, &mut room.closes);
        process.fd_table.open_closed_stdio(null_stdio);
        room.closes.release_record_locks(process.lock_owner.id());

        // Replace the page table with the new one
        space.tables.table = Some(new_page_table.publish());
        // The row now owns a new address space: it borrows no other row's
        // root and keeps no share of the one it left, which the rows still
        // on it keep (`transfer_address_space` above). It leads its process:
        // it is its process's only thread (`exec_blocked_by_group`).
        process.thread_group_id = None;
        process.exec_id = super::process::next_exec_id();
        process.cred = cred;
        // PR_SET_PDEATHSIG(2const): cleared by a set-user-ID or set-group-ID program.
        if set_id {
            process.reaper.set_death_signal(0);
        }
        process.publish_identity();
        process.note_traced_exec();
        let new_cr3 = space.tables.table
            .as_ref()
            .expect("exec published its prepared page table")
            .level_4_frame()
            .start_address()
            .as_u64();
        space.tables.stack_top = stack_top.as_u64();
        space.tables.stack_bottom = stack_top.as_u64() - user_stack_size as u64;

        // The row leaves its old address space for the new one (E2.8). The
        // last row to leave it retires its table, with the old VMAs and their
        // file bindings moved into it (`AddressSpace::retire_tables`).
        let new_space = space.finish_into(space_slot);
        if let Some(old) = process.address_space.as_deref() {
            process.cpu.leave_space(old);
        }
        process.cpu.enter_new_space(&new_space);
        let old_page_table = process
            .address_space
            .replace(new_space.clone())
            .and_then(|old| if old.leave_row() { old.retire_tables() } else { None });
        if let Some(thread) = process.main_thread.as_mut() {
            thread.address_space = Some(new_space.clone());
        }
        if let Some(old_pt) = old_page_table {
            crate::task::fallible::push_reserved(&mut process.pending_old_page_tables, old_pt);
        }

        // Update the main thread context for the new program
        let thread = process
            .main_thread
            .as_mut()
            .expect("exec main thread validated before preparing its image");
        let preserved_kernel_stack_top = thread.kernel_stack_top;

        // Reset the CPU context for the new program
        thread.context.rip = new_entry_point;
        thread.context.rsp = initial_rsp; // Points to argc on stack
        thread.context.rflags = 0x202;
        thread.stack_top = stack_top;
        thread.stack_bottom = stack_bottom;
        thread.kernel_stack_top = preserved_kernel_stack_top;

        // Clear all other registers for security
        thread.context.rax = 0;
        thread.context.rbx = 0;
        thread.context.rcx = 0;
        thread.context.rdx = 0;
        thread.context.rsi = 0;
        thread.context.rdi = 0;
        thread.context.rbp = 0;
        thread.context.r8 = 0;
        thread.context.r9 = 0;
        thread.context.r10 = 0;
        thread.context.r11 = 0;
        thread.context.r12 = 0;
        thread.context.r13 = 0;
        thread.context.r14 = 0;
        thread.context.r15 = 0;

        thread.context.cs = 0x33;
        thread.context.ss = 0x2b;
        thread.context.user_fs_base = 0;
        thread.context.user_fs_base_set = false;
        thread.state = crate::task::thread::ThreadState::Ready;

        log::debug!(
            "exec_process_with_argv: Updated thread {} context for new program",
            thread_id
        );

        // #721 B1: snapshot the scheduler-side commit receipt from the exact fields
        // just written above (X4 — the receipt must not be recomputed separately
        // from what the syscall-frame patch uses). The caller applies this only
        // after releasing the process-manager lock, keeping SCHEDULER and
        // PROCESS_MANAGER un-nested (mirrors aarch64's exec_process_with_argv).
        let ctx = thread.context.clone();
        let st = thread.stack_top;
        let sb = thread.stack_bottom;
        let kst = thread.kernel_stack_top;
        let tls = thread.tls_block;
        let account = thread.cpu_account.clone();
        let timers = thread.signal_timers.clone();
        let sched_commit = crate::task::scheduler::ExecSchedCommit::new(
            thread_id, ctx, st, sb, kst, tls, new_cr3, account, timers, Some(new_space.clone()),
        );

        // Handle page table switching
        if is_current_process {
            log::info!("exec_process_with_argv: Current process exec - page table will be used on next context switch");
        } else if is_scheduled {
            log::info!("exec_process_with_argv: Process {} is scheduled - new page table will be used on next schedule", pid.as_u64());
        } else {
            log::debug!(
                "exec_process_with_argv: Process {} is not scheduled - new page table ready for when it runs",
                pid.as_u64()
            );
        }
        // (Old page table already deferred into pending_old_page_tables above, #721 M4.)

        // The roots this exec superseded retire through a receipt the caller
        // queues once PM is released, as an exit's do.
        let superseded = self.processes.live_row_mut(&pid).and_then(|process| {
            for old_pt in &mut process.pending_old_page_tables {
                old_pt.release_exec_file_vmas();
            }
            crate::task::process_task::defer_superseded_roots(process)
        });

        Ok((
            new_entry_point,
            initial_rsp,
            sched_commit,
            superseded.map(super::RetirementReceipt::from_reclaim),
        ))
    }

    /// Replace a process's address space with a new program (exec) with argv support (ARM64)
    ///
    /// Returns the entry point, stack pointer, a scheduler commit receipt, and the
    /// retirement receipt for the roots exec superseded on success. The caller must
    /// release the process-manager lock before applying the commit, so the scheduler
    /// and process-manager locks do not nest in either direction, and before
    /// queueing the retirement receipt.
    /// Clear exec's new table of the ranges an old image used, before the new
    /// image is loaded into it, for in-memory and filesystem images alike.
    #[cfg(target_arch = "aarch64")]
    pub(crate) fn clear_exec_table(new_page_table: &mut ProcessPageTable) {
        use crate::arch_impl::aarch64::constants::USER_STACK_REGION_START;

        if let Err(e) = new_page_table.unmap_user_pages(
            crate::memory::layout::USERSPACE_BASE..crate::memory::layout::USERSPACE_BASE + 0x100000,
        ) {
            log::warn!("ARM64: Failed to unmap old user code pages: {}", e);
        }

        if let Err(e) =
            new_page_table.unmap_user_pages(0x10001000..0x10010000)
        {
            log::warn!("ARM64: Failed to unmap old user data pages: {}", e);
        }

        let user_stack_top = USER_STACK_REGION_START;

        {
            const STACK_SIZE: usize = 64 * 1024;
            if let Err(e) = new_page_table.unmap_user_pages(user_stack_top - STACK_SIZE as u64..user_stack_top) {
                log::warn!("ARM64: Failed to unmap old stack pages: {}", e);
            }
        }
    }

    /// Build an unpublished image with interrupts enabled and no manager guard.
    #[cfg(target_arch = "aarch64")]
    pub(crate) fn prepare_exec_image<'a>(
        pid: ProcessId,
        image_source: impl Into<crate::exec_elf::ProcessImage<'a>>,
        program_name: Option<&str>,
        exe: Option<alloc::sync::Arc<crate::fs::vfs::exec::Executable>>,
        path: &[u8],
        argv: &[&[u8]],
        envp: &[&[u8]],
        image: super::credentials::ExecIdentity,
        cred: super::credentials::ProcessCredentials,
    ) -> Result<PreparedExecImage, &'static str> {
        #[cfg(target_arch = "aarch64")]
        use crate::arch_impl::aarch64::constants::USER_STACK_REGION_START;
        let image_source = image_source.into();
        let interpreter_plan = image_source.interpreter_plan();
        let mut user_stack_size = crate::syscall::exec::stack_size(path, argv, envp)?;
        if interpreter_plan.is_some() {
            // The static stack budget does not include the interpreter's auxv entries.
            user_stack_size += 4096;
        }
        let cmdline = super::process::cmdline_of(argv)?;
        let program_name = program_name
            .map(crate::syscall::exec::copy_string)
            .transpose()
            .map_err(|_| "exec allocation failed")?;
        let user_stack_top = USER_STACK_REGION_START;

        // A filesystem image arrives already read into a table cleared by
        // clear_exec_table.
        log::debug!("exec_process_with_argv [ARM64]: Loading ELF into new page table...");
        let (mut new_page_table, loaded_elf, exec_vmas) = match image_source.into_loaded(pid.as_u64()) {
            crate::exec_elf::Loaded::Mapped(new_page_table, loaded_elf, vmas) => (new_page_table, loaded_elf, vmas),
            crate::exec_elf::Loaded::Bytes(elf_data) => {
                // Reserve the Box before allocating a root, so ENOMEM cannot strand it.
                let mut table_storage =
                    crate::syscall::exec::try_box(core::mem::MaybeUninit::<ProcessPageTable>::uninit())?;
                table_storage.write(
                    ProcessPageTable::new().map_err(|_| "Failed to create new page table for exec")?,
                );
                // SAFETY: storage contains the initialized table and keeps the same layout.
                let table = unsafe { Box::from_raw(Box::into_raw(table_storage) as *mut ProcessPageTable) };
                let mut new_page_table =
                    crate::memory::process_memory::UnpublishedPageTable::from_box(table, pid.as_u64());
                Self::clear_exec_table(new_page_table.as_mut());
                let loaded_elf = crate::arch_impl::aarch64::elf::load_elf_into_page_table(
                    &elf_data,
                    new_page_table.as_mut(),
                )?;
                (new_page_table, loaded_elf, crate::memory::vma_index::VmaIndex::new())
            }
        };
        let new_entry_point = loaded_elf.entry_point;
        log::debug!(
            "exec_process_with_argv [ARM64]: ELF loaded successfully, entry point: {:#x}",
            new_entry_point
        );

        let stack_bottom = VirtAddr::new(user_stack_top - user_stack_size as u64);
        let stack_top = VirtAddr::new(user_stack_top);

        log::debug!(
            "exec_process_with_argv [ARM64]: Mapping stack pages into new process page table"
        );
        crate::memory::process_memory::map_new_user_stack(
            new_page_table.as_mut(),
            stack_bottom.as_u64()..stack_top.as_u64(),
        )?;
        let initial_tpidr_el0 = Self::map_initial_arm64_tls(new_page_table.as_mut(), stack_top)?;

        let initial_rsp = Self::setup_argv_on_stack(
            &new_page_table,
            user_stack_top,
            path,
            argv,
            envp,
            interpreter_plan.unwrap_or_else(|| ExecPlan::static_image(
                loaded_elf.phdr_vaddr,
                loaded_elf.phnum,
                loaded_elf.phentsize,
                loaded_elf.entry_point,
            )),
            &cred,
        )?;
        let cmdline_area = Self::start_area(user_stack_top, path, argv, envp, initial_rsp);

        log::debug!(
            "exec_process_with_argv [ARM64]: argc/argv set up on stack, SP_EL0={:#x}",
            initial_rsp
        );

        Ok(PreparedExecImage {
            new_page_table,
            loaded_elf,
            exec_vmas,
            program_name,
            exe,
            cmdline,
            cmdline_area,
            user_stack_size,
            stack_top,
            stack_bottom,
            initial_rsp,
            #[cfg(target_arch = "aarch64")]
            initial_tpidr_el0,
            image,
            cred,
        })
    }

    #[cfg(target_arch = "aarch64")]
    pub(crate) fn exec_process_with_argv(
        &mut self,
        pid: ProcessId,
        room: &mut ExecRoom,
    ) -> Result<
        (
            u64,
            u64,
            crate::task::scheduler::ExecSchedCommit,
            Option<super::RetirementReceipt>,
        ),
        &'static str,
    > {
        crate::tracing::providers::process::trace_exec_entry(pid.as_u64() as u32);
        let is_current_process = self.current_pid == Some(pid);
        if is_current_process {
            log::debug!(
                "exec_process_with_argv [ARM64]: Executing on current process - special handling required"
            );
        }

        let is_scheduled = false;

        // Get thread ID before dropping the mutable borrow (needed for later updates).
        // NOTE: We deliberately do NOT take the old page table here. Taking it early caused
        // a use-after-free on exec failure: if any subsequent operation fails, the Err return
        // would drop the old Box<ProcessPageTable>, freeing physical memory while TTBR0_EL1
        // still points to it. The old page table is taken later, after all fallible ops succeed.
        let thread_id = self
            .processes
            .live_row(&pid)
            .ok_or("Process not found")?
            .main_thread
            .as_ref()
            .ok_or("Process has no main thread")?
            .id;
        // The identity the new image runs with: the credentials its stack
        // reports, decided before it was built. The kill checked them under
        // the hold that marked the other threads (`recheck_exec_room`); a
        // change since is an outside CLONE_FS sharer's exit, which
        // `exec_credentials_hold` accepts. A refusal here, past the kill,
        // ends the process (`syscall::exec_point`).
        let (cred, set_id) = {
            let prepared = room.prepared.as_ref().expect("prepared exec image");
            if !self.exec_credentials_hold(pid, prepared, true).ok_or("Process not found")? {
                return Err("exec credentials changed while its image was prepared");
            }
            (prepared.cred.clone(), prepared.image.any())
        };

        if self.exec_blocked_by_group(pid) {
            return Err(EXEC_GROUP_RUNNING);
        }

        log::debug!(
            "exec_process_with_argv [ARM64]: Preserving thread ID {} for process {}",
            thread_id,
            pid.as_u64()
        );

        // The rest of what the commit takes was made before the other
        // threads were ended (`prepare_exec_room`), and checked against the
        // table at the kill (`recheck_exec_room`). A table shared outside the
        // process may have grown since (a marked thread of the process is
        // refused an addition, `ipc::fd::refuse_marked_installer`): growing the unshare
        // room to match is the commit's last refusal, and it ends the process
        // (DEV-98(2)).
        // The close room is not grown: descriptors past it are closed after
        // the commit (`syscall::exec::close_remaining_cloexec`).
        {
            let held = room.held.as_mut().expect("exec room held until its commit");
            let row = self.processes.live_row(&pid).ok_or("Process not found")?;
            held.descriptors.cover(&row.fd_table).map_err(|_| EXEC_PAST_POINT_OF_NO_RETURN)?;
        }
        let HeldExecRoom {
            // A program running with an identity its caller lacks starts
            // with descriptors 0 to 2 open (`NullStdio`).
            null_stdio,
            space: space_slot,
            descriptors,
            waiter,
        } = room.held.take().expect("exec room held until its commit");
        // The wait for the ended threads is over; its entry goes back.
        drop(waiter);

        // A CLONE_FILES peer keeps the old table. The private copy fills the
        // room, before the old address space is transferred or fds close.
        self.processes
            .live_row_mut(&pid)
            .expect("exec process validated before its room was checked")
            .fd_table
            .unshare_into(descriptors);

        let PreparedExecImage {
            new_page_table,
            loaded_elf,
            exec_vmas,
            program_name,
            exe,
            cmdline,
            cmdline_area,
            user_stack_size,
            stack_top,
            stack_bottom,
            initial_rsp,
            #[cfg(target_arch = "aarch64")]
            initial_tpidr_el0,
            ..
        } = room.prepared.take().expect("prepared exec image");
        #[cfg(target_arch = "x86_64")]
        let new_entry_point = loaded_elf.entry_point.as_u64();
        #[cfg(target_arch = "aarch64")]
        let new_entry_point = loaded_elf.entry_point;


        // Preparation and reservations succeeded; publication below has no error return.
        let process = self
            .processes
            .live_row_mut(&pid)
            .expect("exec process validated before preparing its image");
        process.drain_old_page_tables();
        // The new address space, built here and committed below (E2.8).
        let mut space = crate::memory::address_space::Building::new(
            crate::memory::address_space::Mapping::new(process.limits.clone(), pid.as_u64()),
            None,
            pid.as_u64(),
        );

        if let Some(name) = program_name {
            log::debug!(
                "exec_process_with_argv [ARM64]: Updated process name to '{}'",
                name
            );
            process.set_program_name(name);
        }
        room.retired_exe = core::mem::replace(&mut process.exe, exe);
        process.note_exec();
        process.cmdline = Some(cmdline);
        process.cmdline_area = Some(cmdline_area);
        process.entry_point = VirtAddr::new(new_entry_point);

        // Reset heap bounds for the new program
        let heap_base = loaded_elf.segments_end;
        space.mapping.segments = Some(loaded_elf.segments.clone());
        space.mapping.image_size = loaded_elf.image_size;
        space.mapping.image_data_size = loaded_elf.data_size;
        space.mapping.heap_start = heap_base;
        space.mapping.heap_end = heap_base;

        process.signals.exec_reset();
        // exec deletes the caller's POSIX timers, and the signals they sent
        // that are still pending; interval timers survive.
        process.itimers.posix.clear();
        // The thread's exit-notification word belonged to the old image.
        process.clear_child_tid = None;
        process.signals.drop_timer_signals();
        process.start_persona(set_id);
        space.mapping.start_image(exec_vmas, process.persona);
        space.tables.memory_locks.clear();

        process.publish_fd_table();
        // Close FD_CLOEXEC file descriptors per POSIX
        let ipc_close_pid = crate::ipc::object::close_owner(process.id, process.thread_group_id);
        process.fd_table.close_cloexec(ipc_close_pid, &mut room.closes);
        process.fd_table.open_closed_stdio(null_stdio);
        room.closes.release_record_locks(process.lock_owner.id());

        space.tables.table = Some(new_page_table.publish());
        // The row now owns a new address space: it borrows no other row's
        // root and keeps no share of the one it left, which the rows still
        // on it keep (`transfer_address_space` above). It leads its process:
        // it is its process's only thread (`exec_blocked_by_group`).
        process.thread_group_id = None;
        process.exec_id = super::process::next_exec_id();
        process.cred = cred;
        // PR_SET_PDEATHSIG(2const): cleared by a set-user-ID or set-group-ID program.
        if set_id {
            process.reaper.set_death_signal(0);
        }
        process.publish_identity();
        process.note_traced_exec();
        let new_ttbr0 = space.tables.table
            .as_ref()
            .expect("exec published its prepared page table")
            .level_4_frame()
            .start_address()
            .as_u64();
        space.tables.stack_top = stack_top.as_u64();
        space.tables.stack_bottom = stack_top.as_u64() - user_stack_size as u64;

        // The row leaves its old address space for the new one (E2.8). The
        // last row to leave it retires its table, with the old VMAs and their
        // file bindings moved into it (`AddressSpace::retire_tables`).
        let new_space = space.finish_into(space_slot);
        if let Some(old) = process.address_space.as_deref() {
            process.cpu.leave_space(old);
        }
        process.cpu.enter_new_space(&new_space);
        let old_page_table = process
            .address_space
            .replace(new_space.clone())
            .and_then(|old| if old.leave_row() { old.retire_tables() } else { None });
        if let Some(thread) = process.main_thread.as_mut() {
            thread.address_space = Some(new_space.clone());
        }

        let thread = process
            .main_thread
            .as_mut()
            .expect("exec main thread validated before preparing its image");
        let preserved_kernel_stack_top = thread.kernel_stack_top;

        let aligned_stack = initial_rsp & !0xF;
        thread.context.elr_el1 = new_entry_point;
        thread.context.sp_el0 = aligned_stack;
        thread.context.spsr_el1 = 0x0;
        thread.context.tpidr_el0 = initial_tpidr_el0.as_u64();

        thread.context.x0 = 0;
        thread.context.x19 = 0;
        thread.context.x20 = 0;
        thread.context.x21 = 0;
        thread.context.x22 = 0;
        thread.context.x23 = 0;
        thread.context.x24 = 0;
        thread.context.x25 = 0;
        thread.context.x26 = 0;
        thread.context.x27 = 0;
        thread.context.x28 = 0;
        thread.context.x29 = 0;
        thread.context.x30 = 0;

        thread.stack_top = stack_top;
        thread.stack_bottom = stack_bottom;
        thread.tls_block = initial_tpidr_el0;
        thread.kernel_stack_top = preserved_kernel_stack_top;
        thread.state = crate::task::thread::ThreadState::Ready;

        log::debug!(
            "exec_process_with_argv [ARM64]: Updated thread {} context for new program",
            thread_id
        );

        // CRITICAL: Snapshot the updated context for the scheduler's separate Thread copy.
        // The receipt is returned to the caller and committed only after the process-manager
        // lock is released, preventing the scheduler and process-manager locks from nesting.
        let ctx = thread.context.clone();
        let st = thread.stack_top;
        let sb = thread.stack_bottom;
        let kst = thread.kernel_stack_top;
        let tls = thread.tls_block;
        let account = thread.cpu_account.clone();
        let timers = thread.signal_timers.clone();
        let sched_commit = crate::task::scheduler::ExecSchedCommit::new(
            thread_id, ctx, st, sb, kst, tls, new_ttbr0, account, timers, Some(new_space.clone()),
        );

        if is_current_process {
            log::debug!(
                "exec_process_with_argv [ARM64]: Current process exec - page table will be used on next context switch"
            );
        } else if is_scheduled {
            log::debug!(
                "exec_process_with_argv [ARM64]: Process {} is scheduled - new page table will be used on next schedule",
                pid.as_u64()
            );
        } else {
            log::debug!(
                "exec_process_with_argv [ARM64]: Process {} is not scheduled - new page table ready for when it runs",
                pid.as_u64()
            );
        }

        // Defer old page table cleanup (see exec_process for rationale)
        if let Some(old_pt) = old_page_table {
            log::debug!("exec_process_with_argv [ARM64]: Deferring old page table cleanup");
            if let Some(process) = self.processes.live_row_mut(&pid) {
                crate::task::fallible::push_reserved(&mut process.pending_old_page_tables, old_pt);
            }
        }

        // The roots this exec superseded retire through a receipt the caller
        // queues once PM is released, as an exit's do.
        let superseded = self.processes.live_row_mut(&pid).and_then(|process| {
            for old_pt in &mut process.pending_old_page_tables {
                old_pt.release_exec_file_vmas();
            }
            crate::task::process_task::defer_superseded_roots(process)
        });

        Ok((
            new_entry_point,
            initial_rsp,
            sched_commit,
            superseded.map(super::RetirementReceipt::from_reclaim),
        ))
    }

    /// Replace a process's address space with a new program (exec) for ARM64
    ///
    /// This implements the exec() family of system calls on ARM64. Unlike fork(), which creates
    /// a new process, exec() replaces the current process's address space with a new
    /// program while keeping the same PID.
    ///
    /// The `program_name` parameter is optional - if provided, it updates the process name
    /// to match the new program. On success it also returns a scheduler commit receipt; the
    /// caller must release the process-manager lock before applying that receipt.
    ///
    /// ARM64-specific details:
    /// - Uses TTBR0_EL1 for userspace page tables (kernel is always in TTBR1)
    /// - ELR_EL1 holds the entry point (return PC)
    /// - SP_EL0 holds the user stack pointer
    /// - SPSR_EL1 = 0x0 for EL0t mode with interrupts enabled
    /// - X0-X30 are cleared for security
    #[cfg(target_arch = "aarch64")]
    pub fn exec_process(
        &mut self,
        pid: ProcessId,
        elf_data: &[u8],
        program_name: Option<&str>,
        closes: &mut crate::ipc::fd::DeferredFdCloses,
    ) -> Result<(u64, crate::task::scheduler::ExecSchedCommit), &'static str> {
        let closing_capacity = self.processes.live_row(&pid).ok_or("Process not found")?.fd_table.open_fd_count();
        closes.try_reserve(closing_capacity)?;
        // Room for the old page table and the ready-queue entry that
        // publication adds, which has no error return (E1-13).
        self.processes
            .live_row_mut(&pid)
            .ok_or("Process not found")?
            .pending_old_page_tables
            .try_reserve(1)
            .map_err(|_| "exec allocation failed")?;
        // The new name is copied before anything changes (E1-13).
        let new_name = match program_name {
            Some(name) => Some(crate::task::fallible::try_string(name).map_err(|_| "exec allocation failed")?),
            None => None,
        };
        use crate::arch_impl::aarch64::constants::USER_STACK_REGION_START;

        // Lock-free trace: exec entry
        crate::tracing::providers::process::trace_exec_entry(pid.as_u64() as u32);

        log::debug!(
            "exec_process [ARM64]: Replacing process {} with new program",
            pid.as_u64()
        );

        // CRITICAL OS-STANDARD CHECK: Is this the current process?
        let is_current_process = self.current_pid == Some(pid);
        if is_current_process {
            log::info!(
                "exec_process [ARM64]: Executing on current process - special handling required"
            );
        }

        // For now, assume non-current processes are not actively running
        let is_scheduled = false;

        // Keep the live table installed until every fallible construction step
        // has succeeded. A failed exec must leave TTBR0 custody unchanged.
        let thread_id = self
            .processes
            .live_row(&pid)
            .ok_or("Process not found")?
            .main_thread
            .as_ref()
            .ok_or("Process has no main thread")?
            .id;

        {
            let process = self
                .processes
                .live_row_mut(&pid)
                .ok_or("Process not found")?;
            process.drain_old_page_tables();
        }

        log::debug!(
            "exec_process [ARM64]: Preserving thread ID {} for process {}",
            thread_id,
            pid.as_u64()
        );

        // Create a new page table for the new program
        log::info!("exec_process [ARM64]: Creating new page table...");
        let mut new_page_table = crate::memory::process_memory::UnpublishedPageTable::new(
            crate::memory::process_memory::ProcessPageTable::new()
                .map_err(|_| "Failed to create new page table for exec")?,
            pid.as_u64(),
        )?;
        log::info!("exec_process [ARM64]: New page table created successfully");

        // Unmap the old program's pages in common userspace ranges
        if let Err(e) = new_page_table.unmap_user_pages(
            crate::memory::layout::USERSPACE_BASE..crate::memory::layout::USERSPACE_BASE + 0x100000,
        ) {
            log::warn!("ARM64: Failed to unmap old user code pages: {}", e);
        }

        // Also unmap any pages in the BSS/data area (just after code)
        if let Err(e) =
            new_page_table.unmap_user_pages(0x10001000..0x10010000)
        {
            log::warn!("ARM64: Failed to unmap old user data pages: {}", e);
        }

        // Unmap the stack region before mapping new stack pages
        let user_stack_top = USER_STACK_REGION_START;

        {
            const STACK_SIZE: usize = 64 * 1024; // 64KB stack
            if let Err(e) = new_page_table.unmap_user_pages(user_stack_top - STACK_SIZE as u64..user_stack_top) {
                log::warn!("ARM64: Failed to unmap old stack pages: {}", e);
            }
        }

        log::info!("exec_process [ARM64]: Cleared potential user mappings from new page table");

        // Load the ELF binary into the new page table using ARM64-specific loader
        log::debug!("exec_process [ARM64]: Loading ELF into new page table...");
        let loaded_elf = crate::arch_impl::aarch64::elf::load_elf_into_page_table(
            elf_data,
            new_page_table.as_mut(),
        )?;
        let new_entry_point = loaded_elf.entry_point;
        log::debug!(
            "exec_process [ARM64]: ELF loaded successfully, entry point: {:#x}",
            new_entry_point
        );

        // Allocate and map stack directly into the new process page table
        const USER_STACK_SIZE: usize = 64 * 1024; // 64KB stack

        // Calculate stack range
        let stack_bottom = VirtAddr::new(user_stack_top - USER_STACK_SIZE as u64);
        let stack_top = VirtAddr::new(user_stack_top);

        // Map zeroed stack pages into the NEW process page table
        log::info!(
            "exec_process [ARM64]: Stack range: {:#x} - {:#x}",
            stack_bottom.as_u64(),
            stack_top.as_u64()
        );
        crate::memory::process_memory::map_new_user_stack(
            new_page_table.as_mut(),
            stack_bottom.as_u64()..stack_top.as_u64(),
        )?;
        let initial_tpidr_el0 = Self::map_initial_arm64_tls(new_page_table.as_mut(), stack_top)?;

        log::info!(
            "exec_process [ARM64]: New entry point: {:#x}, new stack top: {:#x}",
            new_entry_point,
            stack_top.as_u64()
        );

        let space_slot = crate::memory::address_space::reserve()?;

        if self.exec_blocked_by_group(pid) {
            return Err(EXEC_GROUP_RUNNING);
        }

        // A CLONE_FILES peer keeps the old table. Allocate the private
        // table before transferring the old address space or closing fds.
        self.processes
            .live_row_mut(&pid)
            .ok_or("Process not found")?
            .fd_table
            .unshare()
            .map_err(|_| "exec allocation failed")?;

        // All fallible construction is complete; only now supersede the live
        // address space and transfer the unpublished table into the Process.
        let process = self
            .processes
            .live_row_mut(&pid)
            .expect("exec process validated before its unshare");
        // The new address space, built here and committed below (E2.8).
        let mut space = crate::memory::address_space::Building::new(
            crate::memory::address_space::Mapping::new(process.limits.clone(), pid.as_u64()),
            None,
            pid.as_u64(),
        );

        // Update the process with new program data
        // This kernel-internal API loads bytes rather than a filesystem path.
        // Do not retain the pathname of the image it replaces.
        process.exe = None;
        process.cmdline = None;
        process.cmdline_area = None;
        process.note_exec();
        if let Some(name) = new_name {
            log::debug!("exec_process [ARM64]: Updated process name to '{}'", name);
            process.set_program_name(name);
        }
        process.entry_point = VirtAddr::new(new_entry_point);

        // Reset heap bounds for the new program
        let heap_base = loaded_elf.segments_end;
        process.cred.suid = process.cred.euid;
        process.cred.sgid = process.cred.egid;
        process.publish_identity();
        space.mapping.segments = Some(loaded_elf.segments.clone());
        space.mapping.image_size = loaded_elf.image_size;
        space.mapping.image_data_size = loaded_elf.data_size;
        space.mapping.heap_start = heap_base;
        space.mapping.heap_end = heap_base;

        // Reset signal handlers and mmap state per POSIX
        process.signals.exec_reset();
        // exec deletes the caller's POSIX timers, and the signals they sent
        // that are still pending; interval timers survive.
        process.itimers.posix.clear();
        // The thread's exit-notification word belonged to the old image.
        process.clear_child_tid = None;
        process.signals.drop_timer_signals();
        process.start_persona(false);
        space.mapping.start_image(crate::memory::vma_index::VmaIndex::new(), process.persona);
        space.tables.memory_locks.clear();
        process.publish_fd_table();
        // Close FD_CLOEXEC file descriptors per POSIX
        let ipc_close_pid = crate::ipc::object::close_owner(process.id, process.thread_group_id);
        process.fd_table.close_cloexec(ipc_close_pid, closes);
        closes.release_record_locks(process.lock_owner.id());
        log::debug!(
            "exec_process [ARM64]: Reset signal/heap/mmap for process {}, heap_start={:#x}",
            pid.as_u64(),
            heap_base
        );

        // Replace the page table with the new one containing the loaded program
        space.tables.table = Some(new_page_table.publish());
        // The row now owns a new address space: it borrows no other row's
        // root and keeps no share of the one it left, which the rows still
        // on it keep (`transfer_address_space` above). It leads its process:
        // it is its process's only thread (`exec_blocked_by_group`).
        process.thread_group_id = None;
        process.exec_id = super::process::next_exec_id();
        process.publish_identity();
        let new_ttbr0 = space.tables.table
            .as_ref()
            .expect("exec [ARM64]: the table was published just above")
            .level_4_frame()
            .start_address()
            .as_u64();

        // Replace the stack
        space.tables.stack_top = user_stack_top;
        space.tables.stack_bottom = user_stack_top - USER_STACK_SIZE as u64;

        // The row leaves its old address space for the new one (E2.8). The
        // last row to leave it retires its table, with the old VMAs and their
        // file bindings moved into it (`AddressSpace::retire_tables`).
        let new_space = space.finish_into(space_slot);
        if let Some(old) = process.address_space.as_deref() {
            process.cpu.leave_space(old);
        }
        process.cpu.enter_new_space(&new_space);
        let old_page_table = process
            .address_space
            .replace(new_space.clone())
            .and_then(|old| if old.leave_row() { old.retire_tables() } else { None });
        if let Some(thread) = process.main_thread.as_mut() {
            thread.address_space = Some(new_space.clone());
        }

        // Update the main thread context for the new program (ARM64-specific)
        let thread = process
            .main_thread
            .as_mut()
            .ok_or("exec [ARM64]: process lost its main thread during update")?;
        // CRITICAL: Preserve the kernel stack - userspace threads need it for exceptions
        let preserved_kernel_stack_top = thread.kernel_stack_top;
        log::info!(
            "exec_process [ARM64]: Preserving kernel stack top: {:?}",
            preserved_kernel_stack_top
        );

        // Reset the CPU context for the new program (ARM64-specific registers)
        // SP must be 16-byte aligned on ARM64
        let aligned_stack = stack_top.as_u64() & !0xF;

        // Set ARM64-specific context fields
        thread.context.elr_el1 = new_entry_point; // Entry point (PC on return)
        thread.context.sp_el0 = aligned_stack; // User stack pointer
        thread.context.spsr_el1 = 0x0; // EL0t mode with interrupts enabled
        thread.context.tpidr_el0 = initial_tpidr_el0.as_u64();

        // Clear all general-purpose registers for security
        thread.context.x0 = 0;
        thread.context.x19 = 0;
        thread.context.x20 = 0;
        thread.context.x21 = 0;
        thread.context.x22 = 0;
        thread.context.x23 = 0;
        thread.context.x24 = 0;
        thread.context.x25 = 0;
        thread.context.x26 = 0;
        thread.context.x27 = 0;
        thread.context.x28 = 0;
        thread.context.x29 = 0; // Frame pointer
        thread.context.x30 = 0; // Link register

        thread.stack_top = stack_top;
        thread.stack_bottom = stack_bottom;
        thread.tls_block = initial_tpidr_el0;

        // Restore the preserved kernel stack
        thread.kernel_stack_top = preserved_kernel_stack_top;

        // Mark the thread as ready to run the new program
        thread.state = crate::task::thread::ThreadState::Ready;

        log::debug!(
            "exec_process [ARM64]: Updated thread {} context for new program",
            thread_id
        );

        // CRITICAL: Snapshot the updated context for the scheduler's separate Thread copy.
        // The receipt is returned to the caller and committed only after the process-manager
        // lock is released, preventing the scheduler and process-manager locks from nesting.
        let ctx = thread.context.clone();
        let st = thread.stack_top;
        let sb = thread.stack_bottom;
        let kst = thread.kernel_stack_top;
        let tls = thread.tls_block;
        let account = thread.cpu_account.clone();
        let timers = thread.signal_timers.clone();
        let sched_commit = crate::task::scheduler::ExecSchedCommit::new(
            thread_id, ctx, st, sb, kst, tls, new_ttbr0, account, timers, Some(new_space.clone()),
        );

        log::info!(
            "exec_process [ARM64]: Successfully replaced process {} address space",
            pid.as_u64()
        );

        // Handle page table switching based on process state
        if is_current_process {
            log::info!("exec_process [ARM64]: Current process exec - page table will be used on next context switch");
        } else if is_scheduled {
            log::info!(
                "exec_process [ARM64]: Process {} is scheduled - new page table will be used on next schedule",
                pid.as_u64()
            );
        } else {
            log::debug!(
                "exec_process [ARM64]: Process {} is not scheduled - new page table ready for when it runs",
                pid.as_u64()
            );
        }

        // Defer old page table cleanup (see exec_process x86_64 for rationale)
        if let Some(old_pt) = old_page_table {
            log::debug!("exec_process [ARM64]: Deferring old page table cleanup");
            if let Some(process) = self.processes.live_row_mut(&pid) {
                crate::task::fallible::push_reserved(&mut process.pending_old_page_tables, old_pt);
            }
        }

        // Lock-free trace: exec exit
        crate::tracing::providers::process::trace_exec_exit(pid.as_u64() as u32);

        if let Some(process) = self.processes.live_row_mut(&pid) {
            for old_pt in &mut process.pending_old_page_tables {
                old_pt.release_exec_file_vmas();
            }
        }

        Ok((new_entry_point, sched_commit))
    }

    /// Where `setup_argv_on_stack` writes the argument strings, NUL-separated
    /// and contiguous, for a stack whose top is `stack_top`: their start
    /// address and length, which /proc/[pid]/cmdline reads.
    fn argv_area(stack_top: u64, path: &[u8], argv: &[&[u8]], envp: &[&[u8]]) -> (u64, u64, u64) {
        let stored = |s: &&[u8]| if s.last() == Some(&0) { s.len() } else { s.len() + 1 };
        let args: usize = argv.iter().map(stored).sum();
        let total = args + envp.iter().map(stored).sum::<usize>();
        // Below the 16 AT_RANDOM bytes and the pathname, 8-byte aligned.
        (
            ((stack_top - 16) - (total + stored(&path)) as u64) & !7,
            args as u64,
            (total - args) as u64,
        )
    }

    /// `argv_area`, and the auxiliary vector that `setup_argv_on_stack` wrote
    /// above `initial_sp`: after argc, the pointers, and the NULL of each list.
    fn start_area(
        stack_top: u64, path: &[u8], argv: &[&[u8]], envp: &[&[u8]], initial_sp: u64,
    ) -> super::process::StartArea {
        let (strings, args, env) = Self::argv_area(stack_top, path, argv, envp);
        let words = 1 + argv.len() + 1 + envp.len() + 1;
        super::process::StartArea { strings, args, env, auxv: initial_sp + 8 * words as u64 }
    }

    /// Set up argc/argv/envp/auxv on the stack for a new process
    ///
    /// Writes the initial stack described by the process ABI.
    ///
    /// Stack layout (high to low addresses):
    ///
    ///   16 random bytes (for AT_RANDOM)
    ///   argv string data (null-terminated strings)
    ///   envp string data (null-terminated strings)
    ///   the pathname of the exec (for AT_EXECFN)
    ///   --- 8-byte alignment padding ---
    ///   AT_NULL (0, 0)                    // auxv terminator
    ///   AT_SECURE (23, secure)            // 1 when the IDs below differ
    ///   AT_EGID (14, egid)                // effective group ID
    ///   AT_GID (13, gid)                  // real group ID
    ///   AT_EUID (12, euid)                // effective user ID
    ///   AT_UID (11, uid)                  // real user ID
    ///   AT_EXECFN (31, ptr_to_path)       // the pathname given to execve(2)
    ///   AT_RANDOM (25, ptr_to_random)     // pointer to 16 random bytes
    ///   AT_BASE (7, bias)                 // interpreter images only
    ///   AT_PAGESZ (6, 4096)              // page size
    ///   AT_PHENT (4, phentsize)           // size of program header entry
    ///   AT_PHNUM (5, phnum)              // number of program headers
    ///   AT_PHDR (3, phdr_vaddr)           // address of program headers in memory
    ///   AT_ENTRY (9, entry_point)         // program entry point
    ///   NULL (envp terminator)            // 8 bytes of 0
    ///   envp[m-1] pointer
    ///   ...
    ///   envp[0] pointer
    ///   NULL (argv terminator)            // 8 bytes of 0
    ///   argv[n-1] pointer
    ///   ...
    ///   argv[0] pointer
    ///   argc                              <- RSP points here (16-byte aligned)
    ///
    /// Parameters:
    /// - page_table: The process's page table (for translating virtual to physical addresses)
    /// - stack_top: The top of the stack (highest address)
    /// - path: The pathname that execve(2) was given, which AT_EXECFN points to
    /// - argv: Array of argument strings (each must be null-terminated)
    /// - envp: Array of environment strings
    /// - plan: Program metadata for the auxiliary vector
    /// - cred: The identity the program runs with. A C library reads AT_SECURE
    ///   (or compares the IDs) to decide whether to start in secure mode.
    ///
    /// Returns: The initial RSP value (pointing to argc)
    fn setup_argv_on_stack(
        page_table: &crate::memory::process_memory::ProcessPageTable,
        stack_top: u64,
        path: &[u8],
        argv: &[&[u8]],
        envp: &[&[u8]],
        plan: ExecPlan,
        cred: &super::credentials::ProcessCredentials,
    ) -> Result<u64, &'static str> {
        let argc = argv.len();

        // We need to access the stack memory directly via physical addresses
        // since the new page table isn't active yet

        // --- Phase 1: Write data at the top of the stack (strings + random bytes) ---

        // Write 16 pseudo-random bytes for AT_RANDOM
        // Use a simple mix of the stack address and fixed values since we don't
        // have a strong PRNG requirement at boot time
        let random_addr = stack_top - 16;
        let random_seed = stack_top
            .wrapping_mul(0x5851F42D4C957F2D)
            .wrapping_add(0x14057B7EF767814F);
        let random_bytes: [u8; 16] = [
            (random_seed >> 0) as u8,
            (random_seed >> 8) as u8,
            (random_seed >> 16) as u8,
            (random_seed >> 24) as u8,
            (random_seed >> 32) as u8,
            (random_seed >> 40) as u8,
            (random_seed >> 48) as u8,
            (random_seed >> 56) as u8,
            (random_seed.wrapping_mul(0x2545F4914F6CDD1D) >> 0) as u8,
            (random_seed.wrapping_mul(0x2545F4914F6CDD1D) >> 8) as u8,
            (random_seed.wrapping_mul(0x2545F4914F6CDD1D) >> 16) as u8,
            (random_seed.wrapping_mul(0x2545F4914F6CDD1D) >> 24) as u8,
            (random_seed.wrapping_mul(0x2545F4914F6CDD1D) >> 32) as u8,
            (random_seed.wrapping_mul(0x2545F4914F6CDD1D) >> 40) as u8,
            (random_seed.wrapping_mul(0x2545F4914F6CDD1D) >> 48) as u8,
            (random_seed.wrapping_mul(0x2545F4914F6CDD1D) >> 56) as u8,
        ];
        Self::write_bytes_to_stack(page_table, random_addr, &random_bytes)?;

        // The strings go below the random bytes (`argv_area`).
        let (string_area_start, _, _) = Self::argv_area(stack_top, path, argv, envp);

        // Write argv strings and collect their addresses
        let mut string_addresses: Vec<u64> = Vec::new();
        string_addresses
            .try_reserve_exact(argc)
            .map_err(|_| "exec allocation failed")?;
        let mut current_string_addr = string_area_start;

        for arg in argv.iter() {
            string_addresses.push(current_string_addr);

            Self::write_bytes_to_stack(page_table, current_string_addr, arg)?;
            current_string_addr += arg.len() as u64;

            // Add null terminator if not present
            let len = arg.len();
            if len == 0 || arg[len - 1] != 0 {
                Self::write_bytes_to_stack(page_table, current_string_addr, &[0])?;
                current_string_addr += 1;
            }
        }

        // Write envp strings and collect their addresses
        let mut envp_addrs: Vec<u64> = Vec::new();
        envp_addrs
            .try_reserve_exact(envp.len())
            .map_err(|_| "exec allocation failed")?;

        for env in envp.iter() {
            envp_addrs.push(current_string_addr);

            Self::write_bytes_to_stack(page_table, current_string_addr, env)?;
            current_string_addr += env.len() as u64;

            // Add null terminator if not present
            let len = env.len();
            if len == 0 || env[len - 1] != 0 {
                Self::write_bytes_to_stack(page_table, current_string_addr, &[0])?;
                current_string_addr += 1;
            }
        }

        let path_addr = current_string_addr;
        Self::write_bytes_to_stack(page_table, path_addr, path)?;
        Self::write_bytes_to_stack(page_table, path_addr + path.len() as u64, &[0])?;

        // --- Phase 2: Build the pointer/value section below the strings ---

        // envp: envp.len() pointers + NULL terminator
        let envp_space = (envp.len() + 1) * 8;

        // argv: argc pointers + NULL terminator = (argc + 1) u64s
        let argv_space = (argc + 1) * 8;

        // argc: 1 u64
        let argc_space = 8;

        let total_ptr_space = argc_space + argv_space + envp_space + plan.auxv_size();

        // Position the pointer area below the string area
        let mut ptr_area = string_area_start - total_ptr_space as u64;

        // Align to 16 bytes (required by x86_64/ARM64 ABI)
        ptr_area = ptr_area & !15;

        // Write from the bottom up
        let rsp = ptr_area;
        let mut write_pos = rsp;

        // 1. Write argc
        Self::write_u64_to_stack(page_table, write_pos, argc as u64)?;
        write_pos += 8;

        // 2. Write argv pointers
        for addr in string_addresses.iter() {
            Self::write_u64_to_stack(page_table, write_pos, *addr)?;
            write_pos += 8;
        }

        // 3. Write argv NULL terminator
        Self::write_u64_to_stack(page_table, write_pos, 0)?;
        write_pos += 8;

        // 4. Write envp pointers
        for addr in envp_addrs.iter() {
            Self::write_u64_to_stack(page_table, write_pos, *addr)?;
            write_pos += 8;
        }

        // 5. Write envp NULL terminator
        Self::write_u64_to_stack(page_table, write_pos, 0)?;
        write_pos += 8;

        // 6. Write auxiliary vector entries, including the terminator.
        let identity = [
            u64::from(cred.user_ns.uid(cred.uid)),
            u64::from(cred.user_ns.uid(cred.euid)),
            u64::from(cred.user_ns.gid(cred.gid)),
            u64::from(cred.user_ns.gid(cred.egid)),
            u64::from(cred.secure()),
        ];
        for (key, value) in plan.auxv(random_addr, path_addr, identity) {
            Self::write_u64_to_stack(page_table, write_pos, key)?;
            write_pos += 8;
            Self::write_u64_to_stack(page_table, write_pos, value)?;
            write_pos += 8;
        }

        log::debug!(
            "setup_argv_on_stack: argc={}, RSP={:#x}, argv[0] at {:#x}",
            argc,
            rsp,
            string_addresses.first().copied().unwrap_or(0),
        );

        Ok(rsp)
    }

    /// Copy stack data through each mapped physical page of the new image.
    fn write_bytes_to_stack(
        page_table: &crate::memory::process_memory::ProcessPageTable,
        mut virt_addr: u64,
        mut bytes: &[u8],
    ) -> Result<(), &'static str> {
        while !bytes.is_empty() {
            let phys_addr = page_table
                .translate_page(VirtAddr::new(virt_addr))
                .ok_or("Failed to translate stack address")?;
            let count = bytes.len().min(4096 - (virt_addr as usize & 4095));
            let kernel_virt = crate::memory::physical_memory_offset() + phys_addr.as_u64();
            // SAFETY: this newly mapped stack page belongs exclusively to the
            // unpublished image; count is bounded by the remaining bytes in its frame.
            unsafe {
                core::ptr::copy_nonoverlapping(bytes.as_ptr(), kernel_virt.as_mut_ptr::<u8>(), count);
            }
            virt_addr += count as u64;
            bytes = &bytes[count..];
        }
        Ok(())
    }

    /// Write a u64, including when it straddles a page boundary.
    fn write_u64_to_stack(
        page_table: &crate::memory::process_memory::ProcessPageTable,
        virt_addr: u64,
        value: u64,
    ) -> Result<(), &'static str> {
        Self::write_bytes_to_stack(page_table, virt_addr, &value.to_le_bytes())
    }

    /// Return whether a live or creating process row still names a matching
    /// userspace translation-table root.
    pub(crate) fn any_live_root_matches<F>(&self, mut root_matches: F) -> bool
    where
        F: FnMut(u64) -> bool,
    {
        self.processes.values().any(|process| {
            !process.is_terminated() && process.cr3_value().is_some_and(&mut root_matches)
        })
    }

    /// The first row `any_live_root_matches` would find, by process ID: what
    /// holds a reclaim receipt on its live-row leg, for that receipt's row in
    /// `/proc/breenix/frames`.
    pub(crate) fn live_row_naming_root<F>(&self, mut root_matches: F) -> Option<u64>
    where
        F: FnMut(u64) -> bool,
    {
        self.processes
            .iter()
            .find(|(_, process)| {
                !process.is_terminated() && process.cr3_value().is_some_and(&mut root_matches)
            })
            .map(|(pid, _)| pid.as_u64())
    }
}

#[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
impl ProcessManager {
    /// Fork with the copy made under the caller's PROCESS_MANAGER guard, for
    /// the boot fixtures that fork a parent they built while holding it.
    pub(crate) fn fork_process_aarch64(
        &mut self,
        parent_pid: ProcessId,
        parent_context: crate::task::thread::CpuContext,
        child_page_table: Box<ProcessPageTable>,
    ) -> Result<ProcessId, &'static str> {
        let child_page_table = crate::memory::process_memory::UnpublishedPageTable::from_box(
            child_page_table,
            parent_pid.as_u64(),
        );
        // A fixture under PROCESS_MANAGER cannot reserve the child's reclaim
        // room, whose lock is not taken under it; its exit queues with growth.
        let mut fork = self.begin_fork(
            parent_pid,
            child_page_table,
            &crate::syscall::clone::ForkClone::FORK,
            None,
        )?;
        let copied = fork.copy();
        let mut abandoned = None;
        self.finish_fork_with(fork, copied, parent_context, &mut abandoned, false)
            .map(|(pid, _)| pid)
    }
}
