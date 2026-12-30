//! clone(2) and clone3(2): what a clone asks of its child (`ForkClone`), and
//! the child on its creator's memory (CLONE_VM), a thread or a process. A child
//! on a copy of the memory is fork's (`ProcessManager::begin_fork`).
//!
//! Each thread is a `Process` of its own in the kernel that shares its
//! creator's address space.

use super::clone_rules::{self as rules, *};
use super::pidfd::Placed;
use super::SyscallResult;
use crate::process::namespaces::Fresh;
use crate::process::pid_ns::PidNs;
use crate::process::process::Process;
use crate::process::vfork::Hold;
use crate::process::{ptrace, ProcessId};
use crate::task::thread::{current_pid_ns, CpuContext, Thread, ThreadPrivilege};
use alloc::sync::Arc;

/// The flags that vfork(2) is.
#[cfg(target_arch = "x86_64")]
pub const VFORK: u64 = CLONE_VM | CLONE_VFORK | SIGCHLD;

/// clone3's number, on both processors.
pub const CLONE3: u64 = 435;

/// What a clone asks of its child beyond a plain fork's copy.
#[derive(Clone)]
pub struct ForkClone {
    /// CLONE_FILES: the child shares the parent's descriptor table.
    pub share_files: bool,
    /// CLONE_FS: the child shares the parent's working directories.
    pub share_fs: bool,
    /// CLONE_SYSVSEM: the child shares the parent's SEM_UNDO adjustments.
    pub share_undo: bool,
    /// CLONE_CLEAR_SIGHAND: the signals that the parent catches have their
    /// default action in the child.
    pub clear_handlers: bool,
    /// CLONE_PARENT: the child's parent is its creator's.
    pub beside: bool,
    /// The signal that the parent gets when the child ends; 0, and a number
    /// that is no signal, for none.
    pub exit_signal: u8,
    /// The event by which a tracer of the parent hears of the child.
    pub event: Option<u32>,
    /// set_tid: the child, whose numbers are chosen
    /// (`ProcessManager::choose_numbers`).
    pub number: Option<ProcessId>,
    /// Its numbers in PID namespaces are given.
    pub entered: bool,
    /// CLONE_PIDFD: the descriptor that is to name the child.
    pub(crate) pidfd: Option<Placed>,
    /// CLONE_VFORK on a copy of the memory: what the parent waits for.
    pub vfork: Option<Hold>,
    /// CLONE_NEWNS, CLONE_NEWUSER, and the like: the namespaces made for the
    /// child, which it enters instead of the parent's.
    pub namespaces: Option<Arc<Fresh>>,
    /// The child's user stack pointer; the parent's when absent.
    stack: Option<u64>,
    /// CLONE_SETTLS: the child's thread pointer.
    tls: Option<u64>,
    /// CLONE_PARENT_SETTID: where the parent gets the child's thread ID.
    parent_tid: Option<u64>,
    /// CLONE_CHILD_SETTID: where the child's memory gets its thread ID.
    pub child_set_tid: Option<u64>,
    /// CLONE_CHILD_CLEARTID: the word cleared and woken when the child exits.
    pub child_clear_tid: Option<u64>,
}

/// A child that was made: by the kernel's number, and by the one that its creator has for
/// it. That one is read while PROCESS_MANAGER is still held from the child's making: later
/// the child can have ended and been waited for, and the number can be another's.
#[derive(Clone, Copy, PartialEq)]
pub struct Made {
    pub child: ProcessId,
    seen: u64,
}

impl Made {
    /// The caller is the creator, and holds PROCESS_MANAGER.
    pub fn new(child: ProcessId) -> Self {
        Self { child, seen: current_pid_ns().number(child) }
    }

    /// What the call that made it returns.
    pub fn result(made: Result<Self, u64>) -> SyscallResult {
        match made {
            Ok(made) => SyscallResult::Ok(made.seen),
            Err(errno) => SyscallResult::Err(errno),
        }
    }
}

impl ForkClone {
    /// A plain fork: a copy of everything, sharing nothing.
    pub const FORK: Self = Self {
        share_files: false,
        share_fs: false,
        share_undo: false,
        clear_handlers: false,
        beside: false,
        exit_signal: SIGCHLD as u8,
        event: Some(ptrace::event::FORK),
        number: None,
        entered: false,
        pidfd: None,
        vfork: None,
        namespaces: None,
        stack: None,
        tls: None,
        parent_tid: None,
        child_set_tid: None,
        child_clear_tid: None,
    };

    /// What `request` asks, but for `number`, `pidfd`, and `vfork`, which
    /// `create` gives. EINVAL for a namespace that Breenix has not, and for a
    /// stack that is no user address.
    fn of(request: &Request) -> Result<Self, u64> {
        let flags = request.flags;
        let has = |flag: u64| flags & flag != 0;
        // The registers that the child starts with name user addresses, as
        // those that sigreturn restores do.
        if request.stack > crate::memory::layout::USER_STACK_REGION_END {
            return Err(super::errno::EINVAL as u64);
        }
        // An FS base must be a user address, as ARCH_SET_FS requires.
        #[cfg(target_arch = "x86_64")]
        if has(CLONE_SETTLS) && request.tls >= crate::memory::layout::USER_STACK_REGION_END {
            return Err(super::errno::EPERM as u64);
        }
        let given = |flag: u64, addr: u64| (has(flag) && addr != 0).then_some(addr);
        let exit_signal = if has(CLONE_THREAD) { 0 } else { request.exit_signal };
        // ptrace(2), PTRACE_O_TRACECLONE: an ordinary clone, but for one whose
        // exit signal is SIGCHLD, a fork, and one with CLONE_VFORK, a vfork.
        let event = if has(CLONE_VFORK) {
            ptrace::event::VFORK
        } else if u64::from(exit_signal) == SIGCHLD {
            ptrace::event::FORK
        } else {
            ptrace::event::CLONE
        };
        Ok(Self {
            share_files: has(CLONE_FILES),
            share_fs: has(CLONE_FS),
            share_undo: has(CLONE_SYSVSEM),
            clear_handlers: has(CLONE_CLEAR_SIGHAND),
            beside: has(CLONE_PARENT) && !has(CLONE_THREAD),
            exit_signal,
            event: (!has(CLONE_UNTRACED)).then_some(event),
            number: None,
            entered: false,
            pidfd: None,
            vfork: None,
            namespaces: Fresh::for_clone(flags)?,
            stack: (request.stack != 0).then_some(request.stack),
            tls: has(CLONE_SETTLS).then_some(request.tls),
            parent_tid: given(CLONE_PARENT_SETTID, request.parent_tid),
            child_set_tid: given(CLONE_CHILD_SETTID, request.child_tid),
            child_clear_tid: given(CLONE_CHILD_CLEARTID, request.child_tid),
        })
    }

    /// Give the child's starting registers, copied from the parent's, the
    /// requested stack and thread pointer.
    pub fn apply_to_context(&self, context: &mut crate::task::thread::CpuContext) {
        #[cfg(target_arch = "x86_64")]
        {
            if let Some(stack) = self.stack {
                context.rsp = stack;
            }
            if let Some(tls) = self.tls {
                context.user_fs_base = tls;
                context.user_fs_base_set = true;
            }
        }
        #[cfg(target_arch = "aarch64")]
        {
            if let Some(stack) = self.stack {
                context.sp_el0 = stack;
            }
            if let Some(tls) = self.tls {
                context.tpidr_el0 = tls;
            }
        }
    }

    /// Store what the call gives, once the child is made and PROCESS_MANAGER is
    /// released, and before the child runs: CLONE_PIDFD's descriptor and
    /// CLONE_PARENT_SETTID's number in the parent, and CLONE_CHILD_SETTID's in
    /// the child's memory: `copy`, or the parent's if there is none. The page
    /// there may be absent, or still to be copied. An address that cannot be
    /// written is passed over.
    pub fn store_results(&self, made: Made, own_number: u64, copy: Option<&crate::memory::address_space::AddressSpace>) {
        // Each reads the number of its own PID namespace.
        let tid = own_number as u32;
        if let Some(pidfd) = &self.pidfd {
            pidfd.give();
        }
        if let Some(addr) = self.parent_tid {
            let _ = super::userptr::copy_to_user(addr as *mut u32, &(made.seen as u32));
        }
        match (self.child_set_tid, copy) {
            (None, _) => {}
            (Some(addr), Some(space)) => {
                crate::memory::foreign::write(space, addr, &tid.to_ne_bytes());
            }
            (Some(addr), None) => {
                let _ = super::userptr::copy_to_user(addr as *mut u32, &tid);
            }
        }
    }
}

/// clone(2), by this processor's order of its arguments, for `create`.
pub fn legacy(args: [u64; 5]) -> Result<Request, u64> {
    rules::from_clone(rules::ORDER, args).map_err(|errno| errno as u64)
}

/// clone3(2)'s struct at `at`, of `size` bytes, for `create`.
pub fn clone3(at: u64, size: u64) -> Result<Request, u64> {
    let (known, zeros) = rules::args_size(size).map_err(|errno| errno as u64)?;
    let mut words = [0u64; rules::ARGS_SIZE / 8];
    read_extensible(&mut words, at, known, zeros)?;
    rules::from_clone3(&CloneArgs::from(words), crate::memory::layout::USER_STACK_REGION_END).map_err(|errno| errno as u64)
}

/// Read `known` bytes of a structure at `at` that a later version may make longer: the
/// `zeros` bytes after them, which nobody here knows, have to be 0.
pub(super) fn read_extensible(words: &mut [u64], at: u64, known: usize, zeros: usize) -> Result<(), u64> {
    debug_assert!(known <= size_of_val(words));
    super::userptr::read_user_bytes(words.as_mut_ptr().cast(), at, known)?;
    for offset in known..known + zeros {
        if super::userptr::copy_from_user(at.wrapping_add(offset as u64) as *const u8)? != 0 {
            return Err(super::errno::E2BIG as u64);
        }
    }
    Ok(())
}

/// Make the child that `request` asks for, and return its number. `context`
/// gives the caller's registers, from which the child goes on with 0 as the
/// call's result, and `fork` makes a child on a copy of the memory.
///
/// With CLONE_VFORK the caller sleeps until the child's exec or its end.
/// Init's memory is no other process's to run on (`refuses_init_group_clone`):
/// its vfork is a fork, as POSIX and vfork(2) allow.
pub fn create(
    request: Result<Request, u64>,
    context: impl Fn() -> CpuContext,
    fork: impl FnOnce(ForkClone) -> Result<Made, u64>,
) -> SyscallResult {
    let request = match request {
        Ok(request) => request,
        Err(errno) => return SyscallResult::Err(errno),
    };
    let mut clone = match ForkClone::of(&request) {
        Ok(clone) => clone,
        Err(errno) => return SyscallResult::Err(errno),
    };
    Made::result(if request.flags & RARE != 0 || request.set_tid.1 != 0 {
        with_extras(&request, clone, context, fork)
    } else {
        make(request.flags, &mut clone, context, fork)
    })
}

/// The flags for which something is made, or looked up, before the child is.
const RARE: u64 = CLONE_PIDFD | CLONE_PARENT | CLONE_INTO_CGROUP;

#[cold]
fn with_extras(
    request: &Request,
    mut clone: ForkClone,
    context: impl Fn() -> CpuContext,
    fork: impl FnOnce(ForkClone) -> Result<Made, u64>,
) -> Result<Made, u64> {
    // No descriptor names a cgroup, because there are none.
    if request.cgroup.is_some() {
        return Err(super::errno::EBADF as u64);
    }
    // clone(2): "CLONE_PARENT was specified ... and the caller is an init
    // process".
    if clone.beside && with_caller(|manager, caller| manager.child_parent(caller, true).is_none()) {
        return Err(super::errno::EINVAL as u64);
    }
    let chosen = Chosen::take(request, &clone)?;
    clone.number = chosen.as_ref().map(|chosen| chosen.child);
    clone.entered = chosen.is_some();
    if request.flags & CLONE_PIDFD != 0 {
        clone.pidfd = match Placed::new(request.pidfd, request.flags & CLONE_THREAD != 0) {
            Ok(placed) => Some(placed),
            Err(errno) => {
                if let Some(chosen) = chosen {
                    chosen.settle(false);
                }
                return Err(errno);
            }
        };
    }
    let made = make(request.flags, &mut clone, context, fork);
    if let Some(chosen) = chosen {
        chosen.settle(made.is_ok());
    }
    if made.is_err() {
        if let Some(placed) = &clone.pidfd {
            placed.undo();
        }
    }
    made
}

fn with_caller(ask: impl FnOnce(&crate::process::ProcessManager, ProcessId) -> bool) -> bool {
    let Some(tid) = crate::task::scheduler::current_thread_id() else {
        return false;
    };
    let guard = crate::process::manager();
    guard.as_ref().and_then(|manager| Some((manager, manager.find_process_by_thread(tid)?.0)))
        .is_some_and(|(manager, caller)| ask(manager, caller))
}

/// The child that set_tid is asked for, with its numbers taken.
struct Chosen {
    child: ProcessId,
    pids: PidNs,
}

impl Chosen {
    /// set_tid: the numbers it asks for, from the innermost PID namespace of the child
    /// outward. In the first one it is a number that no process of this boot has had,
    /// because a pidfd holds a number (`pidfd`): EEXIST for the others, whether or
    /// not they are still in use. Each namespace asks its owner's CAP_SYS_ADMIN or
    /// CAP_CHECKPOINT_RESTORE.
    fn take(request: &Request, clone: &ForkClone) -> Result<Option<Self>, u64> {
        use crate::process::privilege::{require_over, Operation};
        let (at, count) = request.set_tid;
        if count == 0 {
            return Ok(None);
        }
        let fresh = clone.namespaces.as_ref().and_then(|fresh| fresh.pids());
        let pids = match fresh {
            Some(pids) => pids.clone(),
            None => crate::process::namespaces::children()?,
        };
        let mut numbers = [0u32; rules::MAX_PID_NS_LEVEL as usize + 1];
        let count = count as usize;
        rules::levels(count, pids.level()).map_err(|errno| errno as u64)?;
        for (index, number) in numbers[..count].iter_mut().enumerate() {
            let asked = super::userptr::copy_from_user(at.wrapping_add(4 * index as u64) as *const i32)?;
            *number = rules::chosen_number(asked, crate::process::pid_ns::PID_MAX).map_err(|errno| errno as u64)?;
        }
        let mut level = Some(&pids);
        for _ in 0..count {
            let Some(pids) = level else { break };
            require_over(Operation::ChooseNumber, &pids.owner())?;
            level = pids.parent();
        }
        let child = crate::process::with_process_manager(|manager| manager.choose_numbers(&pids, &numbers[..count]))
            .unwrap_or(Err(super::errno::ESRCH as u64))?;
        Ok(Some(Self { child, pids }))
    }

    fn settle(self, made: bool) {
        crate::process::with_process_manager(|manager| manager.settle_numbers(&self.pids, self.child, made));
    }
}

fn make(
    flags: u64,
    clone: &mut ForkClone,
    context: impl Fn() -> CpuContext,
    fork: impl FnOnce(ForkClone) -> Result<Made, u64>,
) -> Result<Made, u64> {
    let shared = flags & CLONE_VM != 0;
    if flags & CLONE_VFORK == 0 {
        return if shared {
            sys_clone_thread(flags, clone, context(), None, &mut false)
        } else {
            fork(clone.clone())
        };
    }
    let Ok((wait, hold)) = crate::process::vfork::begin() else {
        return Err(super::errno::ENOMEM as u64);
    };
    let context = context();
    let traced = super::ptrace::traced_registers(&context);
    let made = if shared {
        let mut refused_init = false;
        let made = sys_clone_thread(flags, clone, context, Some(hold), &mut refused_init);
        if refused_init && flags & CLONE_THREAD == 0 {
            // A copy, whose creator does not wait.
            clone.event = clone.event.map(|_| ptrace::event::FORK);
            return fork(clone.clone());
        }
        made
    } else {
        let mut clone = clone.clone();
        clone.vfork = Some(hold);
        fork(clone)
    };
    if let Ok(made) = made {
        super::ptrace::vforked(traced, made.child.as_u64(), || wait.wait(crate::memory::address_space::current().as_deref()));
    }
    made
}

/// P5b: the designated init cannot acquire `CLONE_VM` siblings.
///
/// The sole consultation of the init authority on the clone path. `derived_tg_id` is the
/// parent's *effective* thread-group id (`thread_group_id.unwrap_or(pid)`), and init's is
/// derived the same way, so the comparison is group-to-group and never pid-to-pid. With no
/// designated init this refuses nothing, which is the defined behaviour of a build with no
/// real init.
pub fn refuses_init_group_clone(
    manager: &crate::process::ProcessManager,
    derived_tg_id: u64,
) -> bool {
    let Some(init) = manager.designated_init() else {
        return false;
    };
    let init_tg_id = manager
        .get_process(init)
        .and_then(|process| process.thread_group_id)
        .unwrap_or(init.as_u64());
    derived_tg_id == init_tg_id
}

/// Make a child on the caller's memory (CLONE_VM), a thread of its process or a
/// process. It goes on from `context`, the caller's
/// registers, with 0 as the call's result, and with the stack and the thread
/// pointer that `clone` gives. With `hold` its creator waits for it
/// (`process::vfork`). `refused_init` is set when init is refused.
fn sys_clone_thread(
    flags: u64,
    clone: &ForkClone,
    mut context: CpuContext,
    hold: Option<Hold>,
    refused_init: &mut bool,
) -> Result<Made, u64> {
    clone.apply_to_context(&mut context);
    #[cfg(target_arch = "x86_64")]
    let (child_stack, entry) = {
        context.rax = 0;
        (context.rsp, context.rip)
    };
    #[cfg(target_arch = "aarch64")]
    let (child_stack, entry) = {
        context.x0 = 0;
        (context.sp_el0, context.elr_el1)
    };
    // A thread belongs to its creator's process; a process is made by CLONE_VM
    // alone.
    let is_thread = flags & CLONE_THREAD != 0;

    // Get current thread/process info
    let thread_id = match crate::task::scheduler::current_thread_id() {
        Some(id) => id,
        None => return Err(super::errno::ESRCH as u64),
    };

    // A joined thread's kernel stack stays scheduler-owned until its retirement
    // grace elapses. Drain before consuming another finite stack slot: busy CPUs
    // need not enter idle housekeeping between clones (#1975). As in fork, no
    // process-manager guard may be held across the scheduler harvest and release.
    // ARM64 retains its existing schedule-context drain.
    #[cfg(target_arch = "x86_64")]
    crate::task::scheduler::reclaim_terminated_threads();

    // What admitting the new thread allocates, and its thread-index slot,
    // before the process manager is taken and before the child is published
    // (DEV-68(2)). The allocations below come before the row is inserted or
    // the TID is written, so a refusal returns ENOMEM (or EAGAIN for a full
    // thread index) with the child unpublished (E1-13;
    // tools/kmem-host-tests/tests/e1_13_lifecycle.rs).
    let admission = match crate::task::scheduler::reserve_admission(ThreadPrivilege::User) {
        Ok(admission) => admission,
        Err(refused) => return Err(refused.errno()),
    };
    // The new row's exit's room on the reclaim queue: the row may be the last
    // on its address space when it exits. Reserved outside PROCESS_MANAGER,
    // because the queue's lock is not taken under it (E1-13c).
    let reclaim_room = match crate::task::process_task::reserve_process_reclaim() {
        Ok(room) => room,
        Err(_) => return Err(super::errno::ENOMEM as u64),
    };
    let mut manager_guard = crate::process::manager();
    let manager = match manager_guard.as_mut() {
        Some(m) => m,
        None => return Err(super::errno::ESRCH as u64),
    };

    // Find the parent process and admit the clone before copying any parent
    // state out of the process-manager transaction.
    let parent_pid = match manager.find_process_by_thread(thread_id) {
        Some((pid, _)) => pid,
        None => return Err(super::errno::ESRCH as u64),
    };
    // A thread whose group is dying (a group exit or a fatal signal set
    // `group_end_status` on every row) creates no thread the kills would miss.
    let group_dying = manager
        .get_process(parent_pid)
        .is_some_and(|process| process.group_end_status.is_some());
    if group_dying
        || !manager.admit_clone_into(parent_pid)
        || !crate::process::limits::fork_allowed(manager, parent_pid)
    {
        return Err(super::errno::EAGAIN as u64);
    }
    let (parent_tg_id, parent_cwd, parent_ipc, parent_lock_owner, parent_signals) = {
        let process = manager
            .get_process(parent_pid)
            .expect("admitted clone parent remains present under process-manager guard");

        // The address space the clone shares.
        if process.cr3_value().is_none() {
            log::error!(
                "clone: parent process {} has no page table",
                parent_pid.as_u64()
            );
            return Err(super::errno::ENOMEM as u64);
        }

        // Thread group ID: inherit from parent or use parent's pid
        let tg_id = process.thread_group_id.unwrap_or(parent_pid.as_u64());

        let cwd = if flags & CLONE_FS != 0 {
            process.cwd.share()
        } else {
            match process.cwd.try_copy() {
                Ok(cwd) => cwd,
                Err(_) => return Err(super::errno::ENOMEM as u64),
            }
        };
        // pid_namespaces(7): a process's threads are in one PID namespace, and this one
        // has made another for its children.
        if is_thread && process.namespaces.children != process.pid_ns {
            return Err(super::errno::EINVAL as u64);
        }
        // sigaltstack(2): a child on its creator's memory has no alternate
        // stack, but for a vfork's.
        let signals = if flags & CLONE_VFORK == 0 {
            process.signals.try_new_thread()
        } else {
            process.signals.try_fork()
        };
        let Ok(signals) = signals else {
            return Err(super::errno::ENOMEM as u64);
        };
        (tg_id, cwd, process.namespaces.ipc(), process.lock_owner.clone(), signals)
    };

    // P5b: refuse a CLONE_VM join into the designated init's thread group. This returns
    // above `allocate_pid`, so a refused clone allocates nothing and creates no row.
    if refuses_init_group_clone(manager, parent_tg_id) {
        *refused_init = true;
        crate::tracing::providers::teardown::record_init_group_refusal();
        #[cfg(feature = "boot_tests")]
        let walk = crate::tracing::providers::teardown::init_group_walk_census(manager);
        // The walk emits on serial; drop the process-manager guard before any output.
        drop(manager_guard);
        #[cfg(feature = "boot_tests")]
        crate::tracing::providers::teardown::emit_init_group_walk(walk);
        return Err(super::errno::EINVAL as u64);
    }

    // A process that shares its creator's dispositions (CLONE_SIGHAND) without
    // being of its thread group: what the rows of both hold.
    let shared_handlers = if is_thread || flags & CLONE_SIGHAND == 0 {
        None
    } else if let Some(shared) = manager.get_process(parent_pid).and_then(|parent| parent.shared_handlers.clone()) {
        Some(shared)
    } else {
        match crate::task::fallible::try_arc(()) {
            Ok(shared) => Some(shared),
            Err(_) => return Err(super::errno::ENOMEM as u64),
        }
    };

    // Room for the row, and in its parent's children for a new process,
    // before the descriptor table is borrowed below.
    let Ok(row) = manager.reserve_row() else {
        return Err(super::errno::ENOMEM as u64);
    };
    // The row that the child is a child of: a thread's is its creator's.
    let Some(child_parent) = manager.child_parent(parent_pid, clone.beside) else {
        return Err(super::errno::EINVAL as u64);
    };
    if !is_thread
        && !manager.get_process_mut(child_parent.0).is_some_and(|parent| parent.reserve_child().is_ok())
    {
        return Err(super::errno::ENOMEM as u64);
    }

    // Prepare a private table before allocating child resources (including
    // TLS and SEM_UNDO). CLONE_FILES shares the existing table.
    let parent_fds = &manager
        .get_process(parent_pid)
        .expect("parent remains present under PM during clone")
        .fd_table;
    let private_fds = if flags & CLONE_FILES != 0 {
        None
    } else {
        // A new process is a fork's child to FD_CLOFORK (POSIX fcntl).
        match parent_fds.prepare_copy(!is_thread) {
            Ok(copy) => Some(copy),
            Err(error) => return Err(error as u64),
        }
    };

    // Allocate child process ID
    let child_pid = clone.number.unwrap_or_else(|| manager.allocate_pid());

    // The child's names, its thread's signal words, its FP state and room in
    // its creator's children, before anything that must be undone.
    let child_thread_id = child_pid.as_u64();
    let enomem = || Err(super::errno::ENOMEM as u64);
    let Ok(thread_name) = crate::task::fallible::try_format(format_args!("clone-child-{}", child_thread_id)) else {
        return enomem();
    };
    let Ok(thread_signals) = crate::task::fallible::try_arc(crate::signal::ThreadSignals::with_mask(0)) else {
        return enomem();
    };
    let child_name = if is_thread {
        crate::task::fallible::try_format(format_args!("thread-{}", child_pid.as_u64())).map_err(|_| ())
    } else {
        // A process sharing the address space runs the parent's program.
        let parent = manager.get_process(parent_pid)
            .expect("parent remains present under PM during clone");
        crate::task::fallible::try_string(&parent.name).map_err(|_| ())
    };
    let Ok(child_name) = child_name else {
        return enomem();
    };
    #[cfg(target_arch = "x86_64")]
    let fpu = match crate::arch_impl::x86_64::fpu::FpuState::inherit(thread_id, None) {
        Ok(fpu) => fpu,
        Err(_) => return enomem(),
    };

    // CLONE_SYSVSEM: the child shares its creator's SEM_UNDO adjustments,
    // from before the row is published until it exits. Without it the child
    // starts with none, as after fork.
    let shares_undo = flags & CLONE_SYSVSEM != 0;
    if shares_undo && crate::ipc::sysv::share_undo(&parent_ipc, parent_pid, child_pid).is_err() {
        return Err(super::errno::ENOMEM as u64);
    }

    // Allocate a kernel stack for the child thread
    let kernel_stack = match crate::memory::alloc_kernel_stack(16 * 1024) {
        Ok(stack) => stack,
        Err(reason) => {
            log::error!("clone: failed to allocate kernel stack: {}", reason);
            if shares_undo {
                crate::ipc::sysv::unshare_undo(&parent_ipc, child_pid);
            }
            return Err(super::errno::ENOMEM as u64);
        }
    };
    let kernel_stack_top = kernel_stack.top();

    #[cfg(target_arch = "aarch64")]
    {
        context.sp = kernel_stack_top.as_u64();
    }

    // Set up TLS for child
    #[cfg(target_arch = "x86_64")]
    let tls_block = x86_64::VirtAddr::new(0x10000 + child_thread_id * 0x1000);
    #[cfg(not(target_arch = "x86_64"))]
    let tls_block = crate::memory::arch_stub::VirtAddr::new(0x10000 + child_thread_id * 0x1000);

    // Dispatch needs the registration (`switch_tls`): a refusal is ENOMEM,
    // before the child is published (E1-13). A refusal after it drops the
    // entry, as for fork.
    #[cfg(target_arch = "x86_64")]
    let tls_reservation = {
        let reserved = crate::tls::reserve_thread_tls(child_thread_id)
            .and_then(|slot| crate::tls::register_thread_tls(child_thread_id, tls_block).map(|()| slot));
        let Ok(slot) = reserved else {
            if shares_undo {
                crate::ipc::sysv::unshare_undo(&parent_ipc, child_pid);
            }
            return Err(super::errno::ENOMEM as u64);
        };
        slot
    };

    #[cfg(target_arch = "x86_64")]
    let stack_top_addr = x86_64::VirtAddr::new(child_stack);
    #[cfg(not(target_arch = "x86_64"))]
    let stack_top_addr = crate::memory::arch_stub::VirtAddr::new(child_stack);

    // Calculate stack bottom (assume 2MB stack, doesn't need to be exact)
    let stack_bottom_addr = {
        #[cfg(target_arch = "x86_64")]
        {
            x86_64::VirtAddr::new(child_stack.saturating_sub(2 * 1024 * 1024))
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            crate::memory::arch_stub::VirtAddr::new(child_stack.saturating_sub(2 * 1024 * 1024))
        }
    };

    // #650 census C rows this as the tree's only production `Blocked` thread
    // construction, and it is legal rather than a park. The publication interlock
    // for a new row is `ProcessState::Creating`, not the thread's state:
    // `Process::new` opens the row `Creating`, `admits_clone` refuses a `Creating`
    // row and `is_unpublished` reports it, and the row leaves `Creating` only at
    // the `set_ready()` below. That readying and the matching `Ready` store on this
    // thread happen under the same process-manager guard that `insert_process`
    // runs under, with no early return between them, so no observer can ever see
    // this thread blocked: it is an admission-time initial state, not a wait with
    // an owed wake. It is therefore deliberately outside the derived
    // blocked-publication family rule, which reads a blocked publication as a park
    // and demands a blocking-primitive name that an initial state has no business
    // carrying. Whether constructions belong under that rule at all is the P9
    // admission-interlock question.
    let mut child_thread = Thread {
        id: child_thread_id,
        wake: None,
        park: crate::task::park::ParkState::new(),
        name: thread_name,
        state: crate::task::thread::ThreadState::Blocked,
        #[cfg(target_arch = "aarch64")]
        wait_site: crate::task::thread::WaitSite::default(),
        #[cfg(target_arch = "aarch64")]
        lockup_progress: Default::default(),
        #[cfg(target_arch = "aarch64")]
        io_park_epoch: core::sync::atomic::AtomicU64::new(0),
        context,
        stack_top: stack_top_addr,
        stack_bottom: stack_bottom_addr,
        kernel_stack_top: Some(kernel_stack_top),
        kernel_stack_allocation: Some(kernel_stack),
        #[cfg(target_arch = "x86_64")]
        fpu: Some(fpu),
        #[cfg(target_arch = "aarch64")]
        fpsimd: crate::arch_impl::aarch64::fpsimd::capture(),
        tls_block,
        sched: crate::task::thread::SchedPolicy::DEFAULT,
        time_slice: 10,
        entry_point: None,
        privilege: ThreadPrivilege::User,
        has_started: false, // Will be set up via first_userspace_entry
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
        signals: thread_signals,
        signal_timers: None,
        address_space: None,
        owner_pid: Some(child_pid.as_u64()),
        ns_number: 0,
        cached_ttbr0: 0,
        wait_loop_iters: core::sync::atomic::AtomicU64::new(0),
        kill_custody: core::sync::atomic::AtomicU64::new(0),
        futex_group: core::sync::atomic::AtomicU64::new(0),
        cpu_affinity: None,
    };

    // Set has_started to true so we go through the restore path (not first_entry)
    // Actually, for clone children we want has_started=true because the context
    // is fully set up (like fork children)
    child_thread.has_started = true;

    // Create child process
    #[cfg(target_arch = "x86_64")]
    let entry_point = x86_64::VirtAddr::new(entry);
    #[cfg(not(target_arch = "x86_64"))]
    let entry_point = crate::memory::arch_stub::VirtAddr::new(entry);

    let parent = manager.get_process(parent_pid)
        .expect("parent remains present under PM during clone");
    // The row starts without descriptors; their references are taken last,
    // below, so a refusal does not drop them under PM (#813, E1-13).
    //
    // Threads of a process share its signal dispositions (sys_sigaction keeps
    // the rows' copies in step), as another process does with CLONE_SIGHAND,
    // and each child starts with the creator's signal mask.
    let child_row = Process::try_fork_child(
        child_pid, child_name, entry_point, parent, crate::ipc::fd::FdTable::closed(), parent_cwd, parent_signals,
    );
    let Ok(mut child_process) = child_row else {
        if shares_undo {
            crate::ipc::sysv::unshare_undo(&parent_ipc, child_pid);
        }
        return enomem();
    };
    child_process.forked_without_exec = !is_thread;
    // A process has limits of its own, as a fork child has.
    if is_thread {
        child_process.limits = parent.limits.clone();
    }
    // The parent of a vfork child waits for each of its threads, and for a
    // vfork child that it leaves behind. Another process that it starts on the
    // same memory (CLONE_VM without CLONE_VFORK) holds nobody, as on Linux: the
    // parent goes on once the direct child has run a program or ended. The
    // memory stays for that process, whose row is counted (`add_row`, below).
    child_process.vfork = match hold {
        Some(hold) => Some(hold.within(parent.vfork.as_ref())),
        None if is_thread => parent.vfork.clone(),
        None => None,
    };
    child_process.nice = parent.nice;
    child_process.oom_score_adj = parent.oom_score_adj;
    // The creator's scheduling policy, which sched_setscheduler keeps in step
    // with the scheduler's copy. Under SCHED_RESET_ON_FORK a new thread does
    // not inherit a negative nice either.
    let creator_sched = parent.main_thread.as_ref().map(|thread| thread.sched);
    if creator_sched.is_some_and(|sched| sched.reset_on_fork) {
        child_process.nice = child_process.nice.max(0);
    }
    // The nice value as the scheduler and CPU accounting read it.
    child_process.signals.thread.usage.set_nice(child_process.nice);
    // A thread's CPU time is its process's: the group shares one account.
    if is_thread {
        child_process.reaper = parent.reaper.share_thread();
        child_process.cpu = parent.cpu.clone();
        child_process.itimers = parent.itimers.clone();
    }
    // Every task runs the image its creator runs.
    child_process.exe = parent.exe.clone();
    child_process.cmdline = parent.cmdline.clone();
    child_process.cmdline_area = parent.cmdline_area;
    // A thread is in its process's process group and session.
    child_process.pgid = parent.pgid;
    crate::tty::ctty::inherit(&mut child_process, parent);
    child_process.parent = Some(child_parent.0);
    child_process.exit_signal = child_parent.1.unwrap_or(clone.exit_signal);
    if let Some(fresh) = &clone.namespaces {
        child_process.enter(fresh);
    }
    let numbered = if is_thread {
        manager.number_thread(&mut child_process, parent, clone.entered)
    } else {
        manager.start_in_namespaces(&mut child_process, clone.entered)
    };
    let Ok(numbered) = numbered else {
        if shares_undo {
            crate::ipc::sysv::unshare_undo(&parent_ipc, child_pid);
        }
        return enomem();
    };
    // The child runs on the parent's address space (CLONE_VM, E2.8). It joins
    // the space's rows below, once no refusal follows: a refused clone drops
    // this row without leaving the space.
    child_process.address_space = parent.address_space.clone();
    if !is_thread {
        child_process.cpu.borrow_space();
        if let Some(space) = &child_process.address_space {
            space.lend();
        }
    }
    child_process.thread_group_id = is_thread.then_some(parent_tg_id);
    // A thread shares its process's record locks (POSIX fcntl).
    if is_thread {
        child_process.lock_owner = parent_lock_owner;
    }
    if clone.clear_handlers {
        child_process.signals.reset_caught();
    }
    child_process.shared_handlers = if is_thread {
        parent.shared_handlers.clone()
    } else {
        shared_handlers.clone()
    };
    // A thread of a stopped process starts stopped. A new process does not.
    if is_thread {
        crate::signal::delivery::inherit_stop(&mut child_process, parent);
    }
    if clone.event.is_some_and(|event| crate::process::ProcessManager::trace_child(parent, &mut child_process, event).is_err()) {
        if shares_undo {
            crate::ipc::sysv::unshare_undo(&parent_ipc, child_pid);
        }
        return enomem();
    }

    child_process.clear_child_tid = clone.child_clear_tid;

    // A new thread starts with its creator's CPU affinity and scheduling
    // policy (`SchedPolicy::for_child`).
    let creator = manager
        .get_process(parent_pid)
        .and_then(|parent| parent.main_thread.as_ref());
    child_thread.cpu_affinity =
        crate::task::thread::CpuPin::for_child(creator.and_then(|thread| thread.cpu_affinity));
    if let Some(sched) = creator_sched {
        child_thread.sched = sched.for_child();
    }
    child_process.attach_main_thread_unpublished(child_thread);
    // The scheduler's copy of the thread, the last allocation, before the row
    // is inserted.
    let mut scheduler_thread = match child_process
        .main_thread
        .as_mut()
        .expect("clone child retains its attached main thread")
        .try_publish_to_scheduler()
    {
        Ok(thread) => thread,
        Err(_) => {
            if shares_undo {
                crate::ipc::sysv::unshare_undo(&parent_ipc, child_pid);
            }
            return enomem();
        }
    };
    // The copy was made from the unpublished row's Blocked thread. It is
    // published Ready, as the row's thread is made Ready below: a Blocked
    // copy is no waiting placement to a pinned thread's home CPU.
    scheduler_thread.state = crate::task::thread::ThreadState::Ready;

    // The steps below cannot be refused: take the descriptor references now.
    child_process.fd_table = match private_fds {
        Some(table) => table.publish(),
        None => parent_fds.share(),
    };
    child_process.fd_table.set_limit(
        child_process
            .limits
            .get(crate::process::limits::NOFILE)
            .soft,
    );

    // Add child to process manager. From here the row is published and leaves
    // its lock owner through the terminated-state transition, so it joins now.
    if is_thread {
        child_process.lock_owner.join();
    }
    // One more row on the parent's address space, under PROCESS_MANAGER, where
    // rows join and leave (E2.8); its exit leaves it.
    if let Some(space) = child_process.address_space.as_ref() {
        space.add_row();
    }
    child_process.exit_reclaim_room = Some(reclaim_room);
    if let Some(pidfd) = &clone.pidfd {
        pidfd.file.name(&child_process);
    }
    manager.insert_process(row, child_pid, child_process);
    numbered.keep();
    #[cfg(target_arch = "x86_64")]
    tls_reservation.publish();

    // Publication is complete only after the row exists. Make both the row and
    // its main thread runnable while the same process-manager guard is held.
    let own_number = {
        let child = manager
            .get_process_mut(child_pid)
            .expect("clone child remains present immediately after insertion");
        child.set_ready();
        let thread = child.main_thread.as_mut().expect("clone child retains its attached main thread");
        thread.state = crate::task::thread::ThreadState::Ready;
        thread.own_number()
    };
    let made = Made::new(child_pid);

    // A new process is its creator's child. A thread is not, so wait does not
    // select it; its exit hook reaps its row (`reap_if_unwaited`, #1712).
    if !is_thread {
        if let Some(parent) = manager.get_process_mut(child_parent.0) {
            parent.add_child(child_pid);
        }
        if let Some(handlers) = shared_handlers {
            manager.for_each_group_row_mut(parent_pid, |row| row.shared_handlers = Some(handlers.clone()));
        }
    }
    // Of a vfork its tracer hears before the wait (`make`).
    if let Some(event) = clone.event.filter(|&event| event != ptrace::event::VFORK) {
        if let Some(parent) = manager.get_process_mut(parent_pid) {
            parent.note_event(event, child_pid.as_u64());
        }
    }

    drop(manager_guard);

    clone.store_results(made, own_number, None);

    // Add thread to scheduler, into the room `admission` reserved.
    crate::task::scheduler::spawn_admitted(scheduler_thread, admission);

    // A group kill that ran between the release of PROCESS_MANAGER and the
    // spawn ended the row while its thread was in no scheduler queue, so the
    // thread was spawned Ready all the same. Kill it again now that the
    // scheduler has it. The creator is still in this syscall, so its row is
    // live and the group's address space with it: the thread cannot have run
    // on a released one in between.
    //
    // Once spawned, the thread may also have run and exited by itself on
    // another CPU, which ends its row too. That row carries no
    // `group_end_status`, which only a kill sets. Killing it again marked it
    // with SIGKILL and status 0, and the signal took the whole group with
    // status 0 while its creator was still running (#1349).
    let child_ended = crate::process::with_process_manager(|manager| {
        manager
            .get_process(child_pid)
            .map_or(Some(0), |child| match (child.state, child.group_end_status) {
                (crate::process::ProcessState::Terminated(code), Some(_)) => Some(code),
                _ => None,
            })
    })
    .flatten();
    if let Some(code) = child_ended {
        crate::syscall::signal::kill_process_now(child_pid, code, None);
    }

    log::debug!(
        "clone: created child thread {} (pid {}) for parent pid {}, entry={:#x}, stack={:#x}",
        child_thread_id,
        child_pid.as_u64(),
        parent_pid.as_u64(),
        entry,
        child_stack
    );

    Ok(made)
}
