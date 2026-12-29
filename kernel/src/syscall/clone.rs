//! Clone syscall for thread creation
//!
//! Implements clone with CLONE_VM for creating threads that share the parent's
//! address space. Used by pthread_create via libbreenix-libc.
//!
//! Design: Each "thread" is a separate Process in the kernel that shares the
//! parent's page table via inherited_cr3. This minimizes changes to the
//! existing single-threaded process architecture while supporting std::thread.

use super::SyscallResult;
use crate::process::namespaces::Fresh;
use crate::process::process::Process;
use crate::process::ptrace;
use crate::task::thread::{CpuContext, Thread, ThreadPrivilege};
use alloc::sync::Arc;

/// Clone flags (Linux-compatible)
const CLONE_VM: u64 = 0x00000100;
const CLONE_THREAD: u64 = 0x00010000;
const CLONE_SIGHAND: u64 = 0x00000800;
const CLONE_FS: u64 = 0x00000200;
const CLONE_FILES: u64 = 0x00000400;
const CLONE_SYSVSEM: u64 = 0x00040000;
const CLONE_SETTLS: u64 = 0x00080000;
const CLONE_CHILD_CLEARTID: u64 = 0x00200000;
const CLONE_CHILD_SETTID: u64 = 0x01000000;
const CLONE_VFORK: u64 = 0x00004000;
const CLONE_PARENT_SETTID: u64 = 0x00100000;
/// The low byte of the flags: the signal the parent gets when the child ends.
const CSIGNAL: u64 = 0xff;
const SIGCHLD: u64 = 17;

/// The flags vfork(2) is: a child on its parent's memory, whose parent waits
/// until it has a successful exec or ends (clone(2), CLONE_VFORK).
#[cfg(target_arch = "x86_64")]
pub const VFORK: u64 = CLONE_VM | CLONE_VFORK | SIGCHLD;

/// Whether a clone asks for a new process rather than a thread, and so returns
/// twice, with clone(2)'s arguments: without CLONE_VM (how Linux libcs fork),
/// or in vfork's form, with a stack of its own (how they posix_spawn) or
/// without one.
pub fn is_fork_style(flags: u64) -> bool {
    flags & CLONE_VM == 0 || flags & (CLONE_VFORK | CLONE_THREAD) == CLONE_VFORK
}

/// What a fork-style clone asks of its child beyond a plain fork's copy
/// (`is_fork_style`). Its arguments follow Linux's clone order: flags, stack,
/// parent_tid, then child_tid and tls on x86-64, tls and child_tid on ARM64.
#[derive(Clone, Default)]
pub struct ForkClone {
    /// CLONE_FILES: the child shares the parent's descriptor table.
    pub share_files: bool,
    /// CLONE_FS: the child shares the parent's working directories.
    pub share_fs: bool,
    /// CLONE_SYSVSEM: the child shares the parent's SEM_UNDO adjustments.
    pub share_undo: bool,
    /// CLONE_NEWNS, CLONE_NEWUTS, CLONE_NEWIPC: the namespaces made for the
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

impl ForkClone {
    /// A plain fork: a copy of everything, sharing nothing.
    pub const FORK: Self = Self {
        share_files: false,
        share_fs: false,
        share_undo: false,
        namespaces: None,
        stack: None,
        tls: None,
        parent_tid: None,
        child_set_tid: None,
        child_clear_tid: None,
    };

    /// Check a fork-style clone's flags and take its arguments. Flags that
    /// need a shared address space (CLONE_SIGHAND, CLONE_THREAD), an exit
    /// signal other than SIGCHLD, and flags Breenix does not implement are
    /// refused with EINVAL rather than ignored.
    pub fn from_args(flags: u64, stack: u64, parent_tid: u64, arg4: u64, arg5: u64) -> Result<Self, u64> {
        const SUPPORTED: u64 = CSIGNAL
            | CLONE_VM
            | CLONE_VFORK
            | CLONE_FS
            | CLONE_FILES
            | CLONE_SYSVSEM
            | CLONE_SETTLS
            | CLONE_PARENT_SETTID
            | CLONE_CHILD_SETTID
            | CLONE_CHILD_CLEARTID
            | crate::syscall::namespace_rules::KINDS as u64;
        let einval = Err(super::errno::EINVAL as u64);
        if flags & !SUPPORTED != 0 || flags & CSIGNAL != SIGCHLD {
            return einval;
        }
        // CLONE_VM reaches here only in vfork's form (`is_fork_style`).
        if flags & CLONE_VM != 0 && flags & CLONE_VFORK == 0 {
            return einval;
        }
        #[cfg(target_arch = "x86_64")]
        let (child_tid, tls) = (arg4, arg5);
        #[cfg(not(target_arch = "x86_64"))]
        let (tls, child_tid) = (arg4, arg5);
        // An FS base must be a user address, as ARCH_SET_FS requires.
        #[cfg(target_arch = "x86_64")]
        if flags & CLONE_SETTLS != 0 && tls >= crate::memory::layout::USER_STACK_REGION_END {
            return Err(super::errno::EPERM as u64);
        }
        let given = |flag: u64, addr: u64| (flags & flag != 0 && addr != 0).then_some(addr);
        let namespaces = Fresh::for_clone(flags)?;
        Ok(Self {
            share_files: flags & CLONE_FILES != 0,
            share_fs: flags & CLONE_FS != 0,
            share_undo: flags & CLONE_SYSVSEM != 0,
            namespaces,
            stack: (stack != 0).then_some(stack),
            tls: (flags & CLONE_SETTLS != 0).then_some(tls),
            parent_tid: given(CLONE_PARENT_SETTID, parent_tid),
            child_set_tid: given(CLONE_CHILD_SETTID, child_tid),
            child_clear_tid: given(CLONE_CHILD_CLEARTID, child_tid),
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

    /// CLONE_PARENT_SETTID, once PROCESS_MANAGER is released: store the
    /// child's thread ID in the parent's memory.
    pub fn store_parent_tid(&self, tid: u64) {
        if let Some(addr) = self.parent_tid {
            let _ = super::userptr::copy_to_user(addr as *mut u32, &(tid as u32));
        }
    }
}

/// How a vfork child starts, for `sys_clone_thread`.
pub struct Vfork<'a> {
    /// Its creator's registers, with 0 as the system call's result.
    context: CpuContext,
    /// What its creator waits on (`process::vfork`).
    hold: crate::process::vfork::Hold,
    clone: &'a ForkClone,
    /// Set when init is refused, whose vfork is a fork.
    refused_init: &'a mut bool,
}

/// A fork-style clone with CLONE_VM (`is_fork_style`): vfork(2). The child
/// returns from the system call as its creator does, on the creator's memory,
/// and on its stack unless `clone` gives another; the creator sleeps until the
/// child's exec or its end. `context` is the creator's registers.
///
/// `None` asks for a fork instead, a copy whose creator does not wait: without
/// CLONE_VM, and for init, whose memory no other process may run on
/// (`refuses_init_group_clone`). POSIX and vfork(2) let vfork be fork.
pub fn sys_vfork(flags: u64, clone: &ForkClone, context: impl FnOnce() -> CpuContext) -> Option<SyscallResult> {
    if flags & CLONE_VM == 0 {
        return None;
    }
    let Ok((wait, hold)) = crate::process::vfork::begin() else {
        return Some(SyscallResult::Err(super::errno::ENOMEM as u64));
    };
    let mut context = context();
    let traced = super::ptrace::traced_registers(&context);
    clone.apply_to_context(&mut context);
    #[cfg(target_arch = "x86_64")]
    let (stack, pc) = {
        context.rax = 0;
        (context.rsp, context.rip)
    };
    #[cfg(target_arch = "aarch64")]
    let (stack, pc) = {
        context.x0 = 0;
        (context.sp_el0, context.elr_el1)
    };
    let mut refused_init = false;
    let start = Vfork { context, hold, clone, refused_init: &mut refused_init };
    let created = sys_clone_thread(flags, stack, pc, 0, 0, 0, Some(start));
    match created {
        SyscallResult::Ok(child) => {
            super::ptrace::vforked(traced, child, || {
                wait.wait(crate::memory::address_space::current().as_deref())
            });
        }
        SyscallResult::Err(_) if refused_init => return None,
        SyscallResult::Err(_) => {}
    }
    Some(created)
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

/// sys_clone_thread - create a new thread sharing the parent's address space
///
/// Breenix extension: instead of the standard Linux clone semantics where both
/// parent and child return from the syscall, we support a fn_ptr + fn_arg style:
///   - child_stack: top of the child's user stack
///   - fn_ptr: entry point for the child thread (set as RIP)
///   - fn_arg: argument for the child (set as RDI)
///   - child_tidptr: address to write child TID and clear on exit
///   - tls: with CLONE_SETTLS, the child's thread pointer (TPIDR_EL0 on
///     ARM64, the FS base on x86-64); without it the child starts with its
///     creator's
///
/// Syscall args: clone(flags, child_stack, fn_ptr, fn_arg, child_tidptr, tls)
///   - arg1 (RDI): flags
///   - arg2 (RSI): child_stack (top of stack, grows down)
///   - arg3 (RDX): fn_ptr (entry point function)
///   - arg4 (R10): fn_arg (argument to pass in RDI)
///   - arg5 (R8):  child_tidptr (for CLONE_CHILD_CLEARTID / CLONE_CHILD_SETTID)
///   - arg6 (R9):  tls (for CLONE_SETTLS)
///
/// `vfork` is a new process in clone(2)'s own form instead (`sys_vfork`), whose
/// other arguments it carries: `child_stack` and `fn_ptr` are then where the
/// child's registers point. It answers with the child's PID, for wait(2), and
/// a clone in Breenix's form with the child's thread ID.
pub fn sys_clone_thread(
    flags: u64,
    child_stack: u64,
    fn_ptr: u64,
    fn_arg: u64,
    child_tidptr: u64,
    tls: u64,
    vfork: Option<Vfork<'_>>,
) -> SyscallResult {
    // Validate required flags
    if flags & CLONE_VM == 0 {
        // Without CLONE_VM, use fork instead
        log::warn!("clone: called without CLONE_VM, use fork instead");
        return SyscallResult::Err(super::errno::EINVAL as u64);
    }

    if flags & CLONE_THREAD != 0 && flags & CLONE_SIGHAND == 0 {
        return SyscallResult::Err(super::errno::EINVAL as u64);
    }

    // The registers the thread starts with name user addresses, as those that
    // sigreturn restores do.
    let user = |address: u64| address != 0 && address < crate::memory::layout::USER_STACK_REGION_END;
    if !user(child_stack) || !user(fn_ptr) {
        return SyscallResult::Err(super::errno::EINVAL as u64);
    }
    // An FS base must be a user address, as ARCH_SET_FS requires.
    #[cfg(target_arch = "x86_64")]
    if flags & CLONE_SETTLS != 0 && tls >= crate::memory::layout::USER_STACK_REGION_END {
        return SyscallResult::Err(super::errno::EPERM as u64);
    }
    let child_tidptr = vfork.as_ref().map_or(child_tidptr, |vfork| {
        vfork.clone.child_set_tid.or(vfork.clone.child_clear_tid).unwrap_or(0)
    });

    // Get current thread/process info
    let thread_id = match crate::task::scheduler::current_thread_id() {
        Some(id) => id,
        None => return SyscallResult::Err(super::errno::ESRCH as u64),
    };

    // A joined thread's kernel stack stays scheduler-owned until its retirement
    // grace elapses. Drain before consuming another finite stack slot: busy CPUs
    // need not enter idle housekeeping between clones (#1975). As in fork, no
    // process-manager guard may be held across the scheduler harvest and release.
    // ARM64 retains its existing schedule-context drain.
    #[cfg(target_arch = "x86_64")]
    crate::task::scheduler::reclaim_terminated_threads();

    // The namespaces the flags ask for, made before the process manager is
    // taken. A refused clone drops them after it.
    let namespaces = match vfork.as_ref().map_or_else(|| Fresh::for_clone(flags), |vfork| Ok(vfork.clone.namespaces.clone())) {
        Ok(namespaces) => namespaces,
        Err(errno) => return SyscallResult::Err(errno),
    };

    // What admitting the new thread allocates, and its thread-index slot,
    // before the process manager is taken and before the child is published
    // (DEV-68(2)). The allocations below come before the row is inserted or
    // the TID is written, so a refusal returns ENOMEM (or EAGAIN for a full
    // thread index) with the child unpublished (E1-13;
    // tools/kmem-host-tests/tests/e1_13_lifecycle.rs).
    let admission = match crate::task::scheduler::reserve_admission(ThreadPrivilege::User) {
        Ok(admission) => admission,
        Err(refused) => return SyscallResult::Err(refused.errno()),
    };
    // The new row's exit's room on the reclaim queue: the row may be the last
    // on its address space when it exits. Reserved outside PROCESS_MANAGER,
    // because the queue's lock is not taken under it (E1-13c).
    let reclaim_room = match crate::task::process_task::reserve_process_reclaim() {
        Ok(room) => room,
        Err(_) => return SyscallResult::Err(super::errno::ENOMEM as u64),
    };
    let mut manager_guard = crate::process::manager();
    let manager = match manager_guard.as_mut() {
        Some(m) => m,
        None => return SyscallResult::Err(super::errno::ESRCH as u64),
    };

    // Find the parent process and admit the clone before copying any parent
    // state out of the process-manager transaction.
    let parent_pid = match manager.find_process_by_thread(thread_id) {
        Some((pid, _)) => pid,
        None => return SyscallResult::Err(super::errno::ESRCH as u64),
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
        return SyscallResult::Err(super::errno::EAGAIN as u64);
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
            return SyscallResult::Err(super::errno::ENOMEM as u64);
        }

        // Thread group ID: inherit from parent or use parent's pid
        let tg_id = process.thread_group_id.unwrap_or(parent_pid.as_u64());

        let cwd = if flags & CLONE_FS != 0 {
            process.cwd.share()
        } else {
            match process.cwd.try_copy() {
                Ok(cwd) => cwd,
                Err(_) => return SyscallResult::Err(super::errno::ENOMEM as u64),
            }
        };
        let signals = if flags & CLONE_SIGHAND != 0 {
            process.signals.try_new_thread()
        } else {
            process.signals.try_fork()
        };
        let Ok(signals) = signals else {
            return SyscallResult::Err(super::errno::ENOMEM as u64);
        };
        (tg_id, cwd, process.namespaces.ipc(), process.lock_owner.clone(), signals)
    };

    // P5b: refuse a CLONE_VM join into the designated init's thread group. This returns
    // above `allocate_pid`, so a refused clone allocates nothing and creates no row.
    if refuses_init_group_clone(manager, parent_tg_id) {
        if let Some(vfork) = vfork {
            *vfork.refused_init = true;
        }
        crate::tracing::providers::teardown::record_init_group_refusal();
        #[cfg(feature = "boot_tests")]
        let walk = crate::tracing::providers::teardown::init_group_walk_census(manager);
        // The walk emits on serial; drop the process-manager guard before any output.
        drop(manager_guard);
        #[cfg(feature = "boot_tests")]
        crate::tracing::providers::teardown::emit_init_group_walk(walk);
        return SyscallResult::Err(super::errno::EINVAL as u64);
    }

    // Room for the row, and in its creator's children for a new process,
    // before the descriptor table is borrowed below.
    let Ok(row) = manager.reserve_row() else {
        return SyscallResult::Err(super::errno::ENOMEM as u64);
    };
    if flags & CLONE_THREAD == 0 {
        let parent = manager.get_process_mut(parent_pid)
            .expect("parent remains present under PM during clone");
        if parent.reserve_child().is_err() {
            return SyscallResult::Err(super::errno::ENOMEM as u64);
        }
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
        // A vfork child is a fork's child to FD_CLOFORK (POSIX fcntl).
        match parent_fds.prepare_copy(vfork.is_some()) {
            Ok(copy) => Some(copy),
            Err(error) => return SyscallResult::Err(error as u64),
        }
    };

    // Allocate child process ID
    let child_pid = manager.allocate_pid();

    // The child's names, its thread's signal words, its FP state and room in
    // its creator's children, before anything that must be undone.
    let child_thread_id = crate::task::thread::allocate_thread_id();
    let enomem = || SyscallResult::Err(super::errno::ENOMEM as u64);
    let Ok(thread_name) = crate::task::fallible::try_format(format_args!("clone-child-{}", child_thread_id)) else {
        return enomem();
    };
    let Ok(thread_signals) = crate::task::fallible::try_arc(crate::signal::ThreadSignals::with_mask(0)) else {
        return enomem();
    };
    let child_name = if flags & CLONE_THREAD != 0 {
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
        return SyscallResult::Err(super::errno::ENOMEM as u64);
    }

    // Allocate a kernel stack for the child thread
    let kernel_stack = match crate::memory::alloc_kernel_stack(16 * 1024) {
        Ok(stack) => stack,
        Err(reason) => {
            log::error!("clone: failed to allocate kernel stack: {}", reason);
            if shares_undo {
                crate::ipc::sysv::unshare_undo(&parent_ipc, child_pid);
            }
            return SyscallResult::Err(super::errno::ENOMEM as u64);
        }
    };
    let kernel_stack_top = kernel_stack.top();

    // Set up CPU context for the child
    // Child starts at fn_ptr with fn_arg in RDI, using child_stack
    #[cfg(target_arch = "x86_64")]
    let child_context = {
        let mut ctx = CpuContext::new(
            x86_64::VirtAddr::new(fn_ptr),
            x86_64::VirtAddr::new(child_stack),
            ThreadPrivilege::User,
        );
        ctx.rdi = fn_arg; // First argument per SysV ABI
        // Without CLONE_SETTLS the thread starts with its creator's FS base,
        // which is still loaded during the creator's syscall.
        ctx.user_fs_base = if flags & CLONE_SETTLS != 0 {
            tls
        } else {
            x86_64::registers::model_specific::FsBase::read().as_u64()
        };
        ctx.user_fs_base_set = true;
        ctx
    };

    #[cfg(target_arch = "aarch64")]
    let child_context = {
        let mut ctx = CpuContext::new_user_thread(fn_ptr, child_stack, 0);
        ctx.x0 = fn_arg; // First argument per AAPCS64
        ctx.tpidr_el0 = if flags & CLONE_SETTLS != 0 {
            tls
        } else {
            let creator: u64;
            // SAFETY: reading the calling thread's own TPIDR_EL0.
            unsafe {
                core::arch::asm!("mrs {}, tpidr_el0", out(reg) creator, options(nomem, nostack));
            }
            creator
        };
        ctx
    };
    let vforks = vfork.is_some();
    // A vfork child goes on from its creator's registers instead.
    let (child_context, hold, clone_args) = match vfork {
        None => (child_context, None, None),
        #[allow(unused_mut)]
        Some(Vfork { mut context, hold, clone, .. }) => {
            #[cfg(target_arch = "aarch64")]
            {
                context.sp = kernel_stack_top.as_u64();
            }
            (context, Some(hold), Some(clone))
        }
    };

    // Set up TLS for child
    #[cfg(target_arch = "x86_64")]
    let tls_block = x86_64::VirtAddr::new(0x10000 + child_thread_id * 0x1000);
    #[cfg(not(target_arch = "x86_64"))]
    let tls_block = crate::memory::arch_stub::VirtAddr::new(0x10000 + child_thread_id * 0x1000);

    // Dispatch needs the registration (`switch_tls`): a refusal is ENOMEM,
    // before the child is published (E1-13).
    #[cfg(target_arch = "x86_64")]
    if crate::tls::register_thread_tls(child_thread_id, tls_block).is_err() {
        if shares_undo {
            crate::ipc::sysv::unshare_undo(&parent_ipc, child_pid);
        }
        return SyscallResult::Err(super::errno::ENOMEM as u64);
    }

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
        context: child_context,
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
    let entry_point = x86_64::VirtAddr::new(fn_ptr);
    #[cfg(not(target_arch = "x86_64"))]
    let entry_point = crate::memory::arch_stub::VirtAddr::new(fn_ptr);

    let parent = manager.get_process(parent_pid)
        .expect("parent remains present under PM during clone");
    // The row starts with an empty table; the descriptor references are
    // taken last, below, so a refusal does not drop them under PM (#813, E1-13).
    let child_row = crate::ipc::fd::FdTable::try_empty()
        .map_err(|_| ())
        .and_then(|empty| Process::try_fork_child(child_pid, child_name, entry_point, parent, empty).map_err(|_| ()));
    let Ok(mut child_process) = child_row else {
        if shares_undo {
            crate::ipc::sysv::unshare_undo(&parent_ipc, child_pid);
        }
        return enomem();
    };
    child_process.forked_without_exec = flags & CLONE_THREAD == 0;
    // A vfork child has limits of its own, as a fork child has.
    if hold.is_none() {
        child_process.limits = parent.limits.clone();
    }
    // The parent of a vfork child waits for each of its threads, and for a
    // vfork child that it leaves behind. Another process that it starts on the
    // same memory (CLONE_VM without CLONE_VFORK) holds nobody, as on Linux: the
    // parent goes on once the direct child has run a program or ended. The
    // memory stays for that process, whose row is counted (`add_row`, below).
    child_process.vfork = match hold {
        Some(hold) => Some(hold.within(parent.vfork.as_ref())),
        None if flags & CLONE_THREAD != 0 => parent.vfork.clone(),
        None => None,
    };
    child_process.cred = parent.cred.clone();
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
    if flags & CLONE_THREAD != 0 {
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
    child_process.parent = Some(parent_pid);
    // The child runs on the parent's address space (CLONE_VM, E2.8). It joins
    // the space's rows below, once no refusal follows: a refused clone drops
    // this row without leaving the space.
    child_process.address_space = parent.address_space.clone();
    if flags & CLONE_THREAD == 0 {
        child_process.cpu.borrow_space();
    }
    child_process.thread_group_id = (flags & CLONE_THREAD != 0).then_some(parent_tg_id);
    // A thread shares its process's record locks (POSIX fcntl).
    if flags & CLONE_THREAD != 0 {
        child_process.lock_owner = parent_lock_owner;
    }
    child_process.cwd = parent_cwd;
    if let Some(fresh) = &namespaces {
        child_process.namespaces.enter(fresh, &child_process.cwd);
    }
    // Threads of a process share its signal dispositions (sys_sigaction keeps
    // the group's copies in step) and start with the creator's signal mask.
    child_process.signals = parent_signals;
    // A thread of a stopped process starts stopped. A new process does not.
    if flags & CLONE_THREAD != 0 {
        crate::signal::delivery::inherit_stop(&mut child_process, parent);
    }
    // clone(2)'s event is a fork's for a child whose end sends SIGCHLD
    // (ptrace(2), PTRACE_O_TRACECLONE).
    let event = match (vforks, flags & CSIGNAL) {
        (true, _) => ptrace::event::VFORK,
        (false, SIGCHLD) => ptrace::event::FORK,
        (false, _) => ptrace::event::CLONE,
    };
    if crate::process::ProcessManager::trace_child(parent, &mut child_process, event).is_err() {
        if shares_undo {
            crate::ipc::sysv::unshare_undo(&parent_ipc, child_pid);
        }
        return enomem();
    }

    // Set clear_child_tid for thread exit notification
    if flags & CLONE_CHILD_CLEARTID != 0 && child_tidptr != 0 {
        child_process.clear_child_tid = Some(child_tidptr);
    }

    // Write child TID to child_tidptr (CLONE_CHILD_SETTID), but only after
    // PROCESS_MANAGER is dropped. The pointer may reference a CoW page.
    let child_tid_write = if flags & CLONE_CHILD_SETTID != 0 && child_tidptr != 0 {
        Some((child_tidptr as *mut u32, child_thread_id as u32))
    } else {
        None
    };

    // Write child TID to parent's tidptr (CLONE_PARENT_SETTID)
    // (handled by caller since we return the tid)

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
    if flags & CLONE_THREAD != 0 {
        child_process.lock_owner.join();
    }
    // One more row on the parent's address space, under PROCESS_MANAGER, where
    // rows join and leave (E2.8); its exit leaves it.
    if let Some(space) = child_process.address_space.as_ref() {
        space.add_row();
    }
    child_process.exit_reclaim_room = Some(reclaim_room);
    manager.insert_process(row, child_pid, child_process);

    // Publication is complete only after the row exists. Make both the row and
    // its main thread runnable while the same process-manager guard is held.
    {
        let child = manager
            .get_process_mut(child_pid)
            .expect("clone child remains present immediately after insertion");
        child.set_ready();
        child
            .main_thread
            .as_mut()
            .expect("clone child retains its attached main thread")
            .state = crate::task::thread::ThreadState::Ready;
    }

    // A new process is its creator's child. A thread is not, so wait does not
    // select it; its exit hook reaps its row (`reap_if_unwaited`, #1712).
    if flags & CLONE_THREAD == 0 {
        if let Some(parent) = manager.get_process_mut(parent_pid) {
            parent.add_child(child_pid);
        }
    }
    // Of a vfork its tracer hears before the wait (`sys_vfork`).
    if !vforks {
        if let Some(parent) = manager.get_process_mut(parent_pid) {
            parent.note_event(event, child_pid.as_u64());
        }
    }

    drop(manager_guard);

    let answer = match clone_args {
        Some(clone) => {
            clone.store_parent_tid(child_thread_id);
            child_pid.as_u64()
        }
        None => child_thread_id,
    };
    if let Some((ptr, tid)) = child_tid_write {
        let _ = super::userptr::copy_to_user(ptr, &tid);
    }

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
        "clone: created child thread {} (pid {}) for parent pid {}, fn_ptr={:#x}, stack={:#x}",
        child_thread_id,
        child_pid.as_u64(),
        parent_pid.as_u64(),
        fn_ptr,
        child_stack
    );

    SyscallResult::Ok(answer)
}
