//! ARM64 syscall entry and exit handling.
//!
//! This module provides the Rust-side handling for ARM64 syscalls.
//! The assembly entry point in `syscall_entry.S` saves registers and calls
//! `rust_syscall_handler_aarch64`, which dispatches to the appropriate syscall.
//!
//! ARM64 syscall convention (Linux compatible):
//!   - X8 = syscall number
//!   - X0-X5 = arguments (6 args max)
//!   - X0 = return value (or negative errno on error)
//!
//! Key differences from x86_64:
//!   - SVC #0 instead of INT 0x80 / SYSCALL
//!   - No SWAPGS - use TPIDR_EL1 directly for per-CPU data
//!   - ERET instead of IRETQ/SYSRET
//!   - TTBR0_EL1/TTBR1_EL1 instead of CR3

#[cfg(not(breenix_bas_kernel_asm))]
use core::arch::global_asm;
use core::sync::atomic::{AtomicBool, Ordering};

use super::cpu::without_interrupts;
use super::exception_frame::Aarch64ExceptionFrame;
use super::percpu::Aarch64PerCpu;
use crate::arch_impl::traits::{PerCpuOps, SyscallFrame};
use crate::tracing::providers::syscall::{trace_entry, trace_exit};

// Include the shared resume-PC guard macros and syscall assembly as one unit.
#[cfg(not(breenix_bas_kernel_asm))]
global_asm!(concat!(
    include_str!("resume_pc_guard.inc"),
    include_str!("syscall_entry.S")
));

// Static flag to track first EL0 syscall (mirrors x86_64's RING3_CONFIRMED)
static EL0_CONFIRMED: AtomicBool = AtomicBool::new(false);

/// Returns true if userspace has started (first EL0 syscall received).
/// Used by scheduler to determine if idle thread should use idle_loop or
/// restore saved context from boot.
pub fn is_el0_confirmed() -> bool {
    EL0_CONFIRMED.load(Ordering::Relaxed)
}

/// Emit one-time marker when first syscall from EL0 (userspace) is received.
/// Uses raw UART writes to avoid any locks (safe in syscall context).
/// Also advances test framework to Userspace stage if boot_tests is enabled.
#[inline(never)]
fn emit_el0_syscall_marker() {
    crate::serial_line::Line::new().bytes(
        b"EL0_SYSCALL: First syscall from userspace (SPSR confirms EL0)\n[ OK ] syscall path verified\n",
    );

    // Advance test framework to Userspace stage - we have confirmed EL0 execution
    // Note: We use advance_stage_marker_only() instead of advance_to_stage() because
    // we're in syscall context and cannot spawn kthreads or block on joins here.
    // The Userspace stage tests verify is_el0_confirmed() which is already true.
    #[cfg(feature = "boot_tests")]
    {
        crate::test_framework::advance_stage_marker_only(
            crate::test_framework::TestStage::Userspace,
        );
    }
}

/// Tracks this thread across blocking syscalls without depending on CPU residency.
struct SyscallScope(Option<&'static AtomicBool>);

impl SyscallScope {
    fn enter() -> Self {
        let flag = crate::task::thread::current_thread_signals().map(|signals| &signals.in_syscall);
        if let Some(flag) = flag {
            flag.store(true, Ordering::Release);
        }
        Self(flag)
    }
}

impl Drop for SyscallScope {
    fn drop(&mut self) {
        if let Some(flag) = self.0 {
            flag.store(false, Ordering::Release);
        }
    }
}

/// Main syscall handler called from assembly.
///
/// This is the ARM64 equivalent of `rust_syscall_handler` for x86_64.
/// It dispatches syscalls and handles signal delivery on return.
///
/// # Safety
///
/// This function is called from assembly with a valid frame pointer.
/// The frame must be properly aligned and contain saved register state.
#[no_mangle]
pub extern "C" fn rust_syscall_handler_aarch64(frame: &mut Aarch64ExceptionFrame) {
    // The whole-call trace's first point (`profile::calltrace`).
    #[cfg(feature = "profile")]
    crate::profile::calltrace::handler_enter(frame.syscall_number(), frame.x0, frame.x1);

    // Increment preempt count FIRST (prevents scheduling during syscall)
    // CRITICAL: No logging before this point - timer interrupt + logger lock = deadlock
    Aarch64PerCpu::preemption_hold();

    // Check if this is from EL0 (userspace) by examining SPSR
    let from_el0 = (frame.spsr & 0xF) == 0; // M[3:0] = 0 means EL0

    // Verify this came from userspace (security check)
    if !from_el0 {
        // Don't log here - just return error
        frame.set_return_value(u64::MAX); // Error
        Aarch64PerCpu::preemption_release();
        return;
    }

    let _syscall_scope = SyscallScope::enter();

    // One-time marker for first syscall from EL0 (userspace confirmed)
    // This is the ARM64 equivalent of x86_64's RING3_CONFIRMED marker
    // A load first: after the first syscall this shared line is only read.
    if !EL0_CONFIRMED.load(Ordering::Relaxed) && !EL0_CONFIRMED.swap(true, Ordering::Relaxed) {
        // First syscall from userspace! Print marker via raw UART (no locks)
        emit_el0_syscall_marker();
    }

    handle_el0_syscall(frame);
    #[cfg(feature = "profile")]
    crate::profile::calltrace::record(crate::profile::calltrace::HANDLER_EXIT, 0, frame.x0);
}

/// The syscall in `frame`, from kill custody through the return path, with
/// the entry's level held; it releases that level last. The E2.10a kernel
/// test (`user_space_probe`) runs a syscall through here.
#[inline]
pub(crate) fn handle_el0_syscall(frame: &mut Aarch64ExceptionFrame) {
    // The one test of the entry hook (`EntryHook`): clear for a thread without
    // filters and without a tracer that watches its calls, which goes on. The
    // frame is read after it.
    let syscall_num = match crate::task::thread::entry_hooked() {
        None => frame.syscall_number(),
        Some(thread) => match admitted_at_entry(thread, frame) {
            Some(number) => number,
            None => return,
        },
    };
    trace_entry(syscall_num);
    // The profiler's per-syscall count and time, both dispatch paths below.
    #[cfg(feature = "profile")]
    let profile_syscall = crate::profile::SyscallScope::enter(syscall_num);

    // Dispatch to syscall handler.
    // Some syscalls need special handling because they require access to the frame.
    // Resolve the raw number to a SyscallNumber via from_u64().
    use crate::syscall::SyscallNumber;

    let resolved_num = SyscallNumber::from_u64(syscall_num);

    // A SIGKILL does not take this thread before the syscall's return
    // path: see `KillCustody::enter_syscall_as`. The class decides whether the
    // syscall keeps the entry's level while it runs (design §4.4).
    let class = crate::syscall::class::of(resolved_num);
    let custody = crate::task::thread::KillCustody::enter_syscall_as(class);

    // The profiler resolves EL0 PCs through each process's executable
    // mappings, recorded before an exit takes them away.
    #[cfg(feature = "profile")]
    if matches!(resolved_num, Some(SyscallNumber::Exit | SyscallNumber::ExitGroup)) {
        crate::profile::snapshot_current_images();
    }
    // And the executable mappings a munmap, mprotect, mremap, fixed mmap or
    // execve can remove, from the read before it to the read after it.
    #[cfg(feature = "profile")]
    let profile_mapping_change = match resolved_num {
        Some(SyscallNumber::Munmap | SyscallNumber::Mprotect | SyscallNumber::Mremap) => {
            crate::profile::MappingChange::enter(frame.arg1(), frame.arg2())
        }
        Some(SyscallNumber::Mmap)
            if crate::memory::vma::MmapFlags::from_bits_truncate(frame.arg4() as u32)
                .contains(crate::memory::vma::MmapFlags::FIXED) =>
        {
            crate::profile::MappingChange::enter(frame.arg1(), frame.arg2())
        }
        Some(SyscallNumber::Exec) => crate::profile::MappingChange::exec(),
        _ => None,
    };

    #[cfg(feature = "profile")]
    crate::profile::calltrace::record(crate::profile::calltrace::BODY_ENTER, syscall_num as u32, 0);
    // Made again in here, with nothing held, when it failed because the kernel had no
    // memory for it: this is where a call waits for that. The arguments are read in
    // here, so that no call keeps them for that.
    let result = loop {
        let frame = crate::syscall::read_afresh(frame);
        let (arg1, arg2, arg3) = (frame.arg1(), frame.arg2(), frame.arg3());
        let (arg4, arg5, arg6) = (frame.arg4(), frame.arg5(), frame.arg6());
        let result = match resolved_num {
            Some(SyscallNumber::Exit) => {
                crate::syscall::ptrace::exiting((arg1 as i32) & 0xff, frame);
                sys_exit_aarch64((arg1 as i32) & 0xff, Some(custody), true)
            }
            Some(SyscallNumber::ExitGroup) => {
                crate::syscall::handlers::end_thread_group_peers((arg1 as i32) & 0xff);
                crate::syscall::ptrace::exiting((arg1 as i32) & 0xff, frame);
                sys_exit_aarch64((arg1 as i32) & 0xff, Some(custody), true)
            }
            Some(SyscallNumber::Fork) => fork_again_after_swap(frame, crate::syscall::clone::ForkClone::FORK),
            Some(SyscallNumber::Exec) => {
                let exec_result = sys_exec_aarch64(frame, crate::syscall::exec::Request::named(arg1), arg2, arg3);
                super::trace::trace_exec(b'H');
                exec_result
            }
            Some(SyscallNumber::Sigreturn) => {
                // SIGRETURN restores ALL registers from signal frame - don't overwrite X0 after
                match crate::syscall::signal::sys_sigreturn_with_frame_aarch64(frame) {
                    crate::syscall::SyscallResult::Ok(_) => {
                        crate::task::thread::syscall_return_braked(class);
                        drop(custody);
                        deliver_on_syscall_return(frame);
                        Aarch64PerCpu::preemption_release();
                        return;
                    }
                    crate::syscall::SyscallResult::Err(errno) => (-(errno as i64)) as u64,
                }
            }
            Some(SyscallNumber::Pause) => {
                match crate::syscall::signal::sys_pause_with_frame_aarch64(frame) {
                    crate::syscall::SyscallResult::Ok(r) => r,
                    crate::syscall::SyscallResult::Err(e) => (-(e as i64)) as u64,
                }
            }
            Some(SyscallNumber::Sigsuspend) => {
                match crate::syscall::signal::sys_sigsuspend_with_frame_aarch64(arg1, arg2, frame) {
                    crate::syscall::SyscallResult::Ok(r) => r,
                    crate::syscall::SyscallResult::Err(e) => (-(e as i64)) as u64,
                }
            }
            // Here, because the child goes on from the registers in the frame.
            Some(SyscallNumber::Clone) => {
                clone_from(frame, crate::syscall::clone::legacy([arg1, arg2, arg3, arg4, arg5]))
            }
            Some(syscall) => dispatch_syscall_enum(
                syscall, arg1, arg2, arg3, arg4, arg5, arg6,
                #[cfg(feature = "profile")]
                frame,
            ),
            None if syscall_num == crate::syscall::SETRLIMIT_SYSCALL_NUMBER => {
                result_to_u64(crate::syscall::handlers::sys_setrlimit(arg1, arg2))
            }
            None if syscall_num == crate::syscall::MSYNC_SYSCALL_NUMBER => {
                result_to_u64(crate::syscall::mmap::sys_msync(arg1, arg2, arg3 as u32))
            }
            None if syscall_num == crate::syscall::RT_SIGQUEUEINFO_SYSCALL_NUMBER => result_to_u64(
                crate::syscall::signal::sys_rt_sigqueueinfo(arg1 as i32 as i64, arg2 as i32, arg3),
            ),
            None if syscall_num == crate::syscall::TKILL_SYSCALL_NUMBER => {
                result_to_u64(crate::syscall::signal::sys_tkill(arg1 as i32 as i64, arg2 as i32))
            }
            None if syscall_num == crate::syscall::TGKILL_SYSCALL_NUMBER => result_to_u64(
                crate::syscall::signal::sys_tgkill(arg1 as i32 as i64, arg2 as i32 as i64, arg3 as i32),
            ),
            None if syscall_num == crate::syscall::EXECVEAT_SYSCALL_NUMBER => {
                let request = crate::syscall::exec::Request::at(arg1 as i32, arg2, arg5 as u32);
                sys_exec_aarch64(frame, request, arg3, arg4)
            }
            None if syscall_num == crate::syscall::clone::CLONE3 => {
                clone_from(frame, crate::syscall::clone::clone3(arg1, arg2))
            }
            None => match crate::syscall::dispatch_numbered(syscall_num, [arg1, arg2, arg3, arg4, arg5, arg6]) {
                Some(result) => result_to_u64(result),
                None => {
                    crate::syscall::unknown_number(syscall_num);
                    (-38_i64) as u64 // -ENOSYS
                }
            },
        };
        let errno = (result as i64).wrapping_neg();
        if errno <= 0 {
            break result;
        }
        // None: made again, with nothing held, now that there may be memory for it.
        if let Some(errno) = crate::syscall::again::refused(resolved_num, syscall_num, errno as u64) {
            break (errno as i64).wrapping_neg() as u64;
        }
    };
    #[cfg(feature = "profile")]
    crate::profile::calltrace::record(crate::profile::calltrace::BODY_EXIT, syscall_num as u32, result);
    #[cfg(feature = "profile")]
    if let Some(change) = profile_mapping_change {
        change.finish();
    }

    // The return path runs braked for both classes (design §4.5).
    crate::task::thread::syscall_return_braked(class);
    drop(custody);

    // Set return value in X0
    trace_exit(result as i64);
    #[cfg(feature = "profile")]
    drop(profile_syscall);
    if result == (-i64::from(crate::syscall::errno::RESTART_CALL)) as u64 {
        // No result: X0 keeps the first argument for the call made once more.
        frame.elr = crate::syscall::send_back(frame.elr);
    } else {
        frame.set_return_value(result);
    }

    // Check for pending signals before returning to userspace. User CPU time
    // starts only at the reschedule check that follows, the last work before
    // the ERET (`check_need_resched_and_switch_arm64`).
    deliver_on_syscall_return(frame);

    // Trace: about to return from syscall handler to assembly (will ERET)
    super::trace::trace_exec(b'D');

    // Decrement preempt count on syscall exit
    Aarch64PerCpu::preemption_release();
}

/// Show the call in `frame` to the tracer of `thread`, the calling thread, and
/// to its filters. The number to run, or None when they refused the call: it did
/// not run, and its return path has. It runs braked in a kill-custody section of
/// its own, as a system call does, because it may wait, and ending the thread
/// takes locks.
#[cold]
#[inline(never)]
fn admitted_at_entry(thread: &crate::signal::ThreadSignals, frame: &mut Aarch64ExceptionFrame) -> Option<u64> {
    use crate::syscall::ptrace::Entry;
    const CLASS: crate::syscall::class::SyscallClass = crate::syscall::class::SyscallClass::Braked;
    let custody = crate::task::thread::KillCustody::enter_syscall_as(CLASS);
    let number = frame.syscall_number();
    let admitted = match crate::syscall::ptrace::before_call(thread, frame, number) {
        Entry::Run(number) => Ok(number),
        Entry::Return(value) => Err(value),
        // As for a death by a signal: no exit record is formatted.
        Entry::End(code) => {
            crate::syscall::ptrace::exiting(code, frame);
            sys_exit_aarch64(code, Some(custody), false)
        }
    };
    crate::task::thread::syscall_return_braked(CLASS);
    drop(custody);
    let value = match admitted {
        Ok(number) => return Some(number),
        Err(value) => value,
    };
    trace_entry(number);
    trace_exit(value as i64);
    frame.set_return_value(value);
    deliver_on_syscall_return(frame);
    Aarch64PerCpu::preemption_release();
    None
}

/// Trace function called before ERET to EL0 (for debugging).
///
/// This is intentionally minimal to avoid slowing down the return path.
#[no_mangle]
pub extern "C" fn trace_eret_to_el0(_elr: u64, _spsr: u64) {
    // Trace: about to ERET back to userspace
    super::trace::trace_exec(b'B');
}

// =============================================================================
// Signal delivery on syscall return (ARM64)
// =============================================================================

/// Check for and deliver pending signals before returning to EL0 (ARM64)
///
/// This function checks if the current process has any deliverable signals.
/// If so, it modifies the exception frame to jump to the signal handler
/// instead of returning to the original code. It is the one ARM64 writer of
/// signal frames: the syscall return calls it, and so does the
/// return-to-user continuation of the IRQ and EL0 exception returns
/// (`signal::user_work`, E2.9). Task context: it may wait for
/// PROCESS_MANAGER, and the frame write may fault and sleep.
///
/// `Abandon` when the thread must not run EL0 code again. The caller keeps it
/// in the kernel: the switch decision before the return can be put off, when
/// another CPU holds this one's queue, and would let it run on.
pub(crate) fn check_and_deliver_signals_aarch64(frame: &mut Aarch64ExceptionFrame) -> crate::signal::user_work::WorkEnd {
    if crate::per_cpu_aarch64::current_thread().is_some_and(|thread| !thread.needs_user_return_check()) {
        return crate::signal::user_work::WorkEnd::Return;
    }
    work_before_el0(frame)
}

/// The rest of `check_and_deliver_signals_aarch64`, for a thread that has
/// something to do. Its registers and stack are no cost of a call that has not.
#[cold]
#[inline(never)]
fn work_before_el0(frame: &mut Aarch64ExceptionFrame) -> crate::signal::user_work::WorkEnd {
    // A stop holds the thread, outside PM, until SIGCONT; what is pending then
    // is checked again, in this loop rather than by recursion.
    // A traced thread tells its tracer of each signal before it is delivered.
    let mut abandon = false;
    loop {
        crate::syscall::ptrace::report(frame);
        if deliver_signals_aarch64(frame, &mut abandon) {
            crate::signal::delivery::hold_stopped_thread_on_syscall_return();
        } else if abandon || !crate::syscall::ptrace::owes_more() {
            break;
        }
    }
    if abandon {
        crate::signal::user_work::WorkEnd::Abandon
    } else {
        crate::signal::user_work::WorkEnd::Return
    }
}

/// The syscall return's delivery. Does not return for a thread that must not
/// run EL0 code again.
fn deliver_on_syscall_return(frame: &mut Aarch64ExceptionFrame) {
    if check_and_deliver_signals_aarch64(frame) == crate::signal::user_work::WorkEnd::Abandon {
        crate::signal::delivery::abandon_syscall_return();
    }
}

/// One pass of `check_and_deliver_signals_aarch64`: true when the process is
/// stopped, or has a stop to take, and no signal was delivered. Sets `abandon`
/// when the thread must not return to EL0.
fn deliver_signals_aarch64(frame: &mut Aarch64ExceptionFrame, abandon: &mut bool) -> bool {
    if crate::per_cpu_aarch64::current_thread().is_some_and(|thread| !thread.needs_user_return_check()) {
        return false;
    }
    // Get current thread ID
    let current_thread_id = match crate::task::scheduler::current_thread_id() {
        Some(id) => id,
        None => return false,
    };

    // 0 is the no-thread sentinel, not a live thread id - no signals
    if current_thread_id == 0 {
        return false;
    }

    // A syscall return must complete signal delivery before allowing EL0 to
    // run: pause/sigsuspend have promised a caught handler, and a default fatal
    // signal must precede an immediate exit syscall. Contention is not absence
    // of a signal. This task-context check runs after the syscall's guards drop.
    let mut manager_guard = crate::process::manager();

    // Track if signal termination happened (for parent notification after lock release)
    let mut signal_termination_info: Option<crate::signal::delivery::ParentNotification> = None;
    // A signal death ends the whole thread group (pid and exit status).
    let mut group_death: Option<(crate::process::ProcessId, i32)> = None;
    // A caught signal chosen under the lock, whose frame is written after it.
    let mut planned = None;

    if let Some(ref mut manager) = *manager_guard {
        // Find the process for this thread
        if let Some((_pid, process)) = manager.find_process_by_thread_mut(current_thread_id) {
            // Check alarms
            crate::signal::delivery::check_and_fire_alarm(process);
            crate::signal::delivery::collect_itimer_signals(process);

            // Check if there are any deliverable signals, or a stop in force
            if !crate::signal::delivery::needs_action_on_return_to_user(process) {
                if process.signals.restore_wait_mask() {
                    return true;
                }
                process.signals.clear_quiet_return_hint();
                return false;
            }

            // A stop is acted on before any other signal: the thread is held
            // until SIGCONT, and what is pending then is delivered after.
            if crate::signal::delivery::stop_pending_or_in_force(process) {
                return true;
            }

            // A default action that ends the process must take effect before
            // EL0 runs again. It is carried out without the lock held and does
            // not return. Its kill custody is opened in this hold, the hold a
            // kill claims in (#3405): a group peer's kill from here on is left
            // pending, and this thread ends its own row. A kill that claimed
            // the thread first leaves no section to open; the exit then waits
            // for that kill.
            if let Some(sig) = crate::signal::delivery::take_fatal_default_signal(process) {
                let custody = crate::task::thread::KillCustody::try_enter();
                let code = crate::signal::delivery::signal_death_exit_code(process, sig);
                drop(manager_guard);
                if sig != crate::signal::constants::SIGKILL {
                    crate::syscall::ptrace::exiting(code, frame);
                }
                exit_by_signal_aarch64(sig, custody);
            }

            // Switch to process's page table for signal delivery
            if let Some(ttbr0) = process.cr3_value() {
                crate::arch_impl::aarch64::ttbr0::adopt_process_ttbr0(ttbr0);
            }

            // Deliver signals: a caught one's frame is written once the lock
            // is released (E2.8).
            let signal_result = crate::signal::delivery::deliver_pending_signals(process);

            use crate::signal::delivery::SignalDeliveryResult;
            if let crate::process::ProcessState::Terminated(code) = process.state {
                group_death = Some((process.id, code));
            }
            match signal_result {
                SignalDeliveryResult::Terminated(notification) => {
                    crate::task::scheduler::set_resched_wanted();
                    signal_termination_info = Some(notification);
                }
                SignalDeliveryResult::DeferredExit => {
                    // A fatal default action can follow an ignored signal.
                    // Switch away at the assembly reschedule check before ERET.
                    // The exit drain handles the row and its thread group.
                    crate::task::scheduler::set_resched_wanted();
                    *abandon = true;
                }
                SignalDeliveryResult::FrameFault => {
                    crate::task::scheduler::set_resched_wanted();
                    group_death = Some((process.id, -(crate::signal::constants::SIGSEGV as i32)));
                }
                SignalDeliveryResult::Handler(plan) => {
                    planned = Some((plan, process.id));
                }
                SignalDeliveryResult::NoAction | SignalDeliveryResult::Delivered => {}
            }
        }
    }

    // Drop manager guard BEFORE notifying parent to avoid deadlock
    drop(manager_guard);

    // A caught signal's frame, written with PROCESS_MANAGER released and
    // committed under it (E2.8). This is task context, so the commit waits
    // for the lock and the write may fault and sleep (E2.9); a frame that
    // could not be written or committed leaves the signal pending, and the
    // exit's recheck re-arms an interrupt for it (`user_work::rearm_arm64`).
    if let Some((plan, pid)) = planned {
        let user_sp = super::context::read_sp_el0();
        let mut saved_regs =
            crate::task::process_context::SavedRegisters::from_exception_frame_with_sp(frame, user_sp);
        match crate::signal::delivery::install_planned_frame(&plan, &saved_regs) {
            Ok(entry) if crate::signal::delivery::commit_planned_frame_waiting(&plan) => {
                crate::signal::delivery::apply_planned_frame(&entry, frame, &mut saved_regs);
                saved_regs.apply_to_frame(frame);
                if saved_regs.sp != user_sp {
                    unsafe {
                        super::context::write_sp_el0(saved_regs.sp);
                    }
                }
            }
            Err(crate::memory::anon_map::PrepareWriteError::Fault) => {
                let _ = crate::signal::delivery::planned_frame_fault(&plan);
                crate::task::scheduler::set_resched_wanted();
                group_death = Some((pid, -(crate::signal::constants::SIGSEGV as i32)));
            }
            _ => crate::task::scheduler::set_resched_wanted(),
        }
    }

    // Notify parent if signal terminated a child - this unblocks waitpid()
    if let Some(notification) = signal_termination_info {
        crate::signal::delivery::notify_parent_of_termination_deferred(&notification);
        *abandon = true;
    }
    if let Some((pid, exit_code)) = group_death {
        crate::signal::delivery::terminate_thread_group_peers(pid, exit_code);
        *abandon = true;
    }
    false
}

// =============================================================================
// Syscall dispatch
// =============================================================================

/// Convert SyscallResult to raw u64 return value (positive or negative errno)
#[inline]
fn result_to_u64(result: crate::syscall::SyscallResult) -> u64 {
    match result {
        crate::syscall::SyscallResult::Ok(v) => v,
        crate::syscall::SyscallResult::Err(e) => (-(e as i64)) as u64,
    }
}

/// ARM64-specific exit implementation.
///
/// This is separate from the shared dispatcher because ARM64 needs to pivot
/// through its per-CPU scheduler stack before publishing `Terminated`.
///
/// CRITICAL: This function must NEVER return. The final inline scheduler
/// handoff switches away explicitly; the terminated thread is never eligible
/// to be re-scheduled.
/// If this function returned, the userspace exit() caller (e.g., musl's
/// `for(;;) __syscall(SYS_exit, ec)` loop) would re-enter exit, causing
/// double-terminate and double-decrement of COW page refcounts.
///
/// `custody` is the exit's kill-custody section, the exit syscall's own or
/// the one a signal exit opened (`exit_by_signal_aarch64`), held until the
/// row has exited. `report_exit` logs the `[syscall] exit` line; a signal
/// death (`exit_by_signal_aarch64`) has printed its own. A thread's row, which
/// ends no process, logs neither that line nor asks for the ASID census: both
/// were once written to the UART synchronously, at about 2.5 ms per exit on
/// ARM64 QEMU, which made a program's thread creation and join cost that much
/// each (#2088). A process's exit now writes neither to the UART either (F4):
/// the line goes to the kernel log and the census is written ahead of the next
/// record (`serial_line::census_due`).
fn sys_exit_aarch64(
    exit_code: i32,
    custody: Option<crate::task::thread::KillCustody>,
    report_exit: bool,
) -> ! {
    if let Some(thread_id) = crate::task::scheduler::current_thread_id() {
        use crate::process::stage;
        let mut lap = stage::Lap::start();
        // Extract info under PM lock, but do NOT log while holding it.
        let (pid_for_log, name_for_log, left, thread_row) = {
            let mut manager_guard = crate::process::manager();
            if let Some(ref mut manager) = *manager_guard {
                if let Some((_pid, process)) = manager.find_process_by_thread_mut(thread_id) {
                    process.exit_started = true;
                    let pid_val = _pid.as_u64();
                    let thread_row = process.is_non_leader_thread();
                    // A copy on the stack: a clone of the name could be
                    // refused, and an exit cannot be (E1-13b).
                    let name_val = (!thread_row).then(|| crate::process::LogName::of(&process.name));
                    let left = crate::syscall::thread_end::Left::take(process);
                    (Some(pid_val), name_val, left, thread_row)
                } else {
                    (None, None, None, false)
                }
            } else {
                (None, None, None, false)
            }
        }; // PM lock dropped here

        if let Some(left) = left {
            left.settle();
        }

        // Outside the PM lock. The line goes to the kernel log, where
        // suite_console reads it from /proc/kmsg, and to serial only at the
        // debug log level: an exit waits on no UART (F4).
        if report_exit && !thread_row {
            if let (Some(pid), Some(name)) = (pid_for_log, &name_for_log) {
                crate::serial_line::lifecycle_diagnostic(format_args!(
                    "[syscall] exit({}) pid={} name={}\n", exit_code, pid, name
                ));
            } else {
                crate::serial_line::lifecycle_diagnostic(format_args!(
                    "[syscall] exit({}) thread={}\n", exit_code, thread_id
                ));
            }
        }

        lap.lap(stage::EXIT_ROW);
        // Leave the retiring userspace address space before process teardown
        // drops its page-table root. Clear both assembly return shadows so no
        // later return path can reinstall that retired root.
        super::switch_ttbr0_to_kernel();
        unsafe {
            Aarch64PerCpu::set_saved_process_cr3(0);
            Aarch64PerCpu::set_next_cr3(0);
        }

        // #786 follow-on: the ASID census sample the gates read.
        //
        // The boot-path emission in `main_aarch64.rs` fires before any process
        // root has been published -- measured on a production-profile boot, it
        // prints all four counters at 0 -- and the userspace heartbeat's cold
        // `/proc/trace/counters` read, which is the other emission site, first
        // happens at 20 s of uptime, past the window either gate keeps QEMU
        // alive for. A process exit is the point that is reached in every
        // profile after real dispatch has happened, so the census is sampled
        // here, unconditionally: a census that prints only when it likes the
        // answer feeds a self-fulfilling gate literal.
        // claim-lint:ok: the boot-path line reading
        // `[TTBR0_ASID_CENSUS:untagged=0:tagged=0:kernel=0:cleared=0]` and the
        // 1 of 1 `[PT_ROOT_CUSTODY:` line in a whole production boot are both in
        // planning/green-program/aarch64-testing/serials/asid-ratchet/04-prod-boot1-serial.txt
        //
        // Each exit asks for the census without writing it (F4). The line is
        // written, with the counters as they are then, ahead of the next record
        // that reaches the UART, so a serial record after an exit follows a
        // census at least as recent as that exit; exits in between share it.
        if !thread_row {
            crate::arch_impl::aarch64::ttbr0::asid_census_due();
        }
        lap.lap(stage::EXIT_ROOT);

        // This thread has left its root above and keeps preemption disabled,
        // so its address space can be retired before its parent can reap it.
        crate::task::process_task::ProcessScheduler::handle_own_exit(thread_id, exit_code);
        lap.lap(stage::EXIT_THREAD);

        let has_other_userspace_threads =
            crate::task::scheduler::with_scheduler(|sched| {
                sched.has_userspace_threads_other_than(thread_id)
            })
            .unwrap_or(false);

        if !has_other_userspace_threads {
            report_last_userspace_exit(exit_code);
        }

        // The row has exited: a kill now finds it terminated and does nothing.
        drop(custody);
        lap.lap(stage::EXIT_LAST);

        // This call first pivots to the neutral per-CPU scheduler stack. Its
        // trampoline marks this thread Terminated only after that pivot and
        // immediately dispatches a successor.
        super::context_switch::schedule_terminated_from_exit(thread_id);
    }

    panic!("AArch64 sys_exit invoked without a current scheduler thread");
}

/// The last userspace thread exited: the report `run-aarch64-test-suite.sh`
/// reads. Written once, when no userspace thread is left, so it is not a
/// per-process record.
fn report_last_userspace_exit(exit_code: i32) {
    crate::serial_println!();
    crate::serial_println!("========================================");
    crate::serial_println!("  Userspace Test Complete!");
    crate::serial_println!("  Exit code: {}", exit_code);
    crate::serial_println!("========================================");
    crate::serial_println!();
}

/// Finish a syscall return whose pending signal `sig`, taken by
/// `take_fatal_default_signal`, ends the calling process. The thread leaves
/// through `sys_exit_aarch64`, as `exit` does, which releases the row's
/// address space and retires the row once it is reaped, with the status
/// `signal_death_exit_code` gives, and the rest of its thread group dies with
/// it. Called with no process-manager lock held and with the syscall's
/// preemption_hold() still in force; never returns.
///
/// `custody` is the exit's kill-custody section, opened in the
/// process-manager hold that took `sig`, and held, as the exit syscall holds
/// its own, until the row has exited. Without it, two peers of a group whose
/// SIGKILL reached them both could each claim the other here, and a claimed
/// thread that went on to its exit handoff found itself owned by the CPU its
/// kill had queued it to, not by this one (#3405). An empty `custody` means
/// a kill claimed this thread first: it must not end its row itself, and waits
/// for that kill to switch it away (`KillCustody::enter_after_claim`).
fn exit_by_signal_aarch64(sig: u32, custody: Option<crate::task::thread::KillCustody>) -> ! {
    // A direct call, so the park records this site (`#[track_caller]`).
    let custody = match custody {
        Some(custody) => custody,
        None => crate::task::thread::KillCustody::enter_after_claim(),
    };
    let Some(thread_id) = crate::task::scheduler::current_thread_id() else {
        panic!("AArch64 signal exit invoked without a current scheduler thread");
    };
    let row = crate::process::with_process_manager(|manager| {
        manager.find_process_by_thread(thread_id).map(|(pid, process)| {
            // A thread row of a group whose exit (exit_group, or another
            // thread's fatal signal) killed it: the process's death is reported
            // once, by the thread that ended it, not once per thread (F4).
            let group_peer = sig == crate::signal::constants::SIGKILL
                && process.group_end_status.is_some()
                && process.thread_group_id.is_some_and(|group| group != pid.as_u64());
            (
                pid,
                crate::process::LogName::of(&process.name),
                crate::signal::delivery::signal_death_exit_code(process, sig),
                group_peer,
            )
        })
    })
    .flatten();
    let exit_code = row.as_ref().map_or_else(
        || crate::signal::delivery::fatal_exit_code(sig).unwrap_or(-(sig as i32)),
        |&(_, _, exit_code, _)| exit_code,
    );
    if let Some((pid, name, _, group_peer)) = row {
        if !group_peer {
            crate::serial_println!(
                "[signal] Process {} ({}) terminated by signal {} ({})",
                pid.as_u64(),
                name,
                sig,
                crate::signal::constants::signal_name(sig)
            );
        }
        crate::signal::delivery::terminate_thread_group_peers(pid, exit_code);
    }
    sys_exit_aarch64(exit_code, Some(custody), false)
}

/// Dispatch a syscall to the appropriate handler using the resolved SyscallNumber.
///
/// Uses the shared SyscallNumber enum to ensure new syscalls are automatically
/// picked up by both architectures. The syscalls `rust_syscall_handler_aarch64`
/// handles itself never reach it; all others delegate to shared implementations.
///
/// Returns the syscall result (positive for success, negative errno for error).
fn dispatch_syscall_enum(
    syscall: crate::syscall::SyscallNumber,
    arg1: u64,
    arg2: u64,
    arg3: u64,
    arg4: u64,
    arg5: u64,
    arg6: u64,
    #[cfg(feature = "profile")] frame: &Aarch64ExceptionFrame,
) -> u64 {
    use crate::syscall::SyscallNumber;

    // Dispatch using the shared enum — adding a new SyscallNumber variant
    // without adding a match arm here will produce a compiler warning.
    match syscall {
        // EXIT, FORK, CLONE, EXEC, and SIGRETURN are handled before dispatch_syscall_enum
        // is called (exit owns the syscall's kill custody; the others need frame
        // access). If they somehow reach here, return ENOSYS.
        SyscallNumber::Exit
        | SyscallNumber::ExitGroup
        | SyscallNumber::Fork
        | SyscallNumber::Clone
        | SyscallNumber::Exec
        | SyscallNumber::Sigreturn => (-38_i64) as u64,
        // PAUSE and SIGSUSPEND also handled before dispatch
        SyscallNumber::Pause | SyscallNumber::Sigsuspend => (-38_i64) as u64,

        // I/O syscalls (ARM64 io module)
        SyscallNumber::Write => {
            result_to_u64(crate::syscall::handlers::sys_write(arg1, arg2, arg3))
        }
        SyscallNumber::Read => result_to_u64(crate::syscall::handlers::sys_read(arg1, arg2, arg3)),
        SyscallNumber::Close => result_to_u64(crate::syscall::pipe::sys_close(arg1 as i32)),
        SyscallNumber::Dup => result_to_u64(crate::syscall::handlers::sys_dup(arg1)),
        SyscallNumber::Dup2 => result_to_u64(crate::syscall::handlers::sys_dup2(arg1, arg2)),
        SyscallNumber::Fcntl => {
            result_to_u64(crate::syscall::handlers::sys_fcntl(arg1, arg2, arg3))
        }
        SyscallNumber::Poll => {
            result_to_u64(crate::syscall::handlers::sys_poll(arg1, arg2, arg3 as i32))
        }
        SyscallNumber::Select => result_to_u64(crate::syscall::handlers::sys_select(
            arg1 as i32,
            arg2,
            arg3,
            arg4,
            arg5,
        )),
        SyscallNumber::Ioctl => result_to_u64(crate::syscall::ioctl::sys_ioctl(arg1, arg2, arg3)),
        SyscallNumber::Pipe => result_to_u64(crate::syscall::pipe::sys_pipe(arg1)),
        SyscallNumber::Pipe2 => result_to_u64(crate::syscall::pipe::sys_pipe2(arg1, arg2)),

        // Memory syscalls
        SyscallNumber::Brk => result_to_u64(crate::syscall::memory::sys_brk(arg1)),
        SyscallNumber::Mmap => result_to_u64(crate::syscall::mmap::sys_mmap(
            arg1,
            arg2,
            arg3 as u32,
            arg4 as u32,
            arg5 as i32,
            arg6,
        )),
        SyscallNumber::Munmap => result_to_u64(crate::syscall::mmap::sys_munmap(arg1, arg2)),
        SyscallNumber::Mprotect => {
            result_to_u64(crate::syscall::mmap::sys_mprotect(arg1, arg2, arg3 as u32))
        }

        // Signal syscalls
        SyscallNumber::Kill => {
            result_to_u64(crate::syscall::signal::sys_kill(arg1 as i32 as i64, arg2 as i32))
        }
        SyscallNumber::Sigaction => result_to_u64(crate::syscall::signal::sys_sigaction(
            arg1 as i32,
            arg2,
            arg3,
            arg4,
        )),
        SyscallNumber::Sigprocmask => result_to_u64(crate::syscall::signal::sys_sigprocmask(
            arg1 as i32,
            arg2,
            arg3,
            arg4,
        )),
        SyscallNumber::Sigtimedwait => {
            result_to_u64(crate::syscall::signal::sys_sigtimedwait(arg1, arg2, arg3, arg4))
        }
        SyscallNumber::Sigpending => {
            result_to_u64(crate::syscall::signal::sys_sigpending(arg1, arg2))
        }
        SyscallNumber::Sigaltstack => {
            result_to_u64(crate::syscall::signal::sys_sigaltstack(
                arg1,
                arg2,
                crate::arch_impl::aarch64::context::read_sp_el0(),
            ))
        }
        SyscallNumber::Alarm => result_to_u64(crate::syscall::signal::sys_alarm(arg1)),
        SyscallNumber::Getitimer => {
            result_to_u64(crate::syscall::signal::sys_getitimer(arg1 as i32, arg2))
        }
        SyscallNumber::Setitimer => result_to_u64(crate::syscall::signal::sys_setitimer(
            arg1 as i32,
            arg2,
            arg3,
        )),

        // Process syscalls
        SyscallNumber::GetPid => sys_getpid(),
        SyscallNumber::Getppid => sys_getppid(),
        SyscallNumber::GetTid => sys_gettid(),
        SyscallNumber::SetTidAddress => {
            result_to_u64(crate::syscall::handlers::sys_set_tid_address(arg1))
        }
        SyscallNumber::Wait4 => result_to_u64(crate::syscall::wait::sys_waitpid(
            arg1 as i64,
            arg2,
            arg3 as u32,
            arg4,
        )),
        SyscallNumber::Waitid => result_to_u64(crate::syscall::wait::sys_waitid(
            arg1 as u32,
            arg2,
            arg3,
            arg4 as u32,
        )),
        SyscallNumber::Yield => result_to_u64(crate::syscall::handlers::sys_yield()),
        SyscallNumber::GetTime => sys_get_time(),
        SyscallNumber::ClockGetTime => sys_clock_gettime(arg1 as u32, arg2 as *mut Timespec),
        SyscallNumber::ClockGetRes => result_to_u64(crate::syscall::clocks::sys_clock_getres(arg1 as u32, arg2)),
        SyscallNumber::ClockNanosleep => result_to_u64(crate::syscall::sleep::clock_nanosleep(arg1 as u32, arg2, arg3, arg4)),
        SyscallNumber::Gettimeofday => result_to_u64(crate::syscall::clocks::sys_gettimeofday(arg1, arg2)),
        SyscallNumber::Time => result_to_u64(crate::syscall::clocks::sys_time(arg1)),
        SyscallNumber::ClockSetTime => result_to_u64(crate::syscall::time::sys_clock_settime(
            arg1 as u32,
            arg2 as *const crate::syscall::time::Timespec,
        )),
        SyscallNumber::Nanosleep => result_to_u64(crate::syscall::time::sys_nanosleep(arg1, arg2)),
        SyscallNumber::Futex => {
            #[cfg(feature = "profile")]
            let attribution = crate::profile::futex::FutexCall::enter(frame, arg2 as u32);
            let result = crate::syscall::futex::sys_futex(
                arg1,
                arg2 as u32,
                arg3 as u32,
                arg4,
                arg5,
                arg6 as u32,
                #[cfg(feature = "profile")]
                attribution.as_ref(),
            );
            #[cfg(feature = "profile")]
            if let Some(call) = attribution {
                call.complete(&result);
            }
            result_to_u64(result)
        }
        SyscallNumber::GetRandom => result_to_u64(crate::syscall::random::sys_getrandom(
            arg1,
            arg2,
            arg3 as u32,
        )),

        // Session syscalls
        SyscallNumber::SetPgid => result_to_u64(crate::syscall::session::sys_setpgid(
            arg1 as i32,
            arg2 as i32,
        )),
        SyscallNumber::SetSid => result_to_u64(crate::syscall::session::sys_setsid()),
        SyscallNumber::GetPgid => result_to_u64(crate::syscall::session::sys_getpgid(arg1 as i32)),
        SyscallNumber::GetSid => result_to_u64(crate::syscall::session::sys_getsid(arg1 as i32)),

        // Filesystem syscalls
        SyscallNumber::Chmod => result_to_u64(crate::syscall::metadata::sys_chmod(arg1, arg2 as u32)),
        SyscallNumber::Fchmod => result_to_u64(crate::syscall::metadata::sys_fchmod(arg1 as i32, arg2 as u32)),
        SyscallNumber::Fchmodat => result_to_u64(crate::syscall::metadata::sys_fchmodat(arg1 as i32, arg2, arg3 as u32)),
        SyscallNumber::Chown => result_to_u64(crate::syscall::metadata::sys_chown(arg1, arg2 as u32, arg3 as u32)),
        SyscallNumber::Lchown => result_to_u64(crate::syscall::metadata::sys_lchown(arg1, arg2 as u32, arg3 as u32)),
        SyscallNumber::Fchown => result_to_u64(crate::syscall::metadata::sys_fchown(arg1 as i32, arg2 as u32, arg3 as u32)),
        SyscallNumber::Fchownat => result_to_u64(crate::syscall::metadata::sys_fchownat(arg1 as i32, arg2, arg3 as u32, arg4 as u32, arg5 as u32)),
        SyscallNumber::Setgroups => result_to_u64(crate::syscall::handlers::sys_setgroups(arg1, arg2)),
        SyscallNumber::Getgroups => result_to_u64(crate::syscall::handlers::sys_getgroups(arg1 as i32, arg2)),
        SyscallNumber::Access => result_to_u64(crate::syscall::fs::sys_access(arg1, arg2 as u32)),
        SyscallNumber::Getcwd => result_to_u64(crate::syscall::fs::sys_getcwd(arg1, arg2)),
        SyscallNumber::Chdir => result_to_u64(crate::syscall::fs::sys_chdir(arg1)),
        SyscallNumber::Fchdir => result_to_u64(crate::syscall::fs::sys_fchdir(arg1)),
        SyscallNumber::Open => {
            result_to_u64(crate::syscall::fs::sys_open(arg1, arg2 as u32, arg3 as u32))
        }
        SyscallNumber::Lseek => result_to_u64(crate::syscall::fs::sys_lseek(
            arg1 as i32,
            arg2 as i64,
            arg3 as i32,
        )),
        SyscallNumber::Fstat => result_to_u64(crate::syscall::fs::sys_fstat(arg1 as i32, arg2)),
        SyscallNumber::Fstatfs => result_to_u64(crate::syscall::fs::sys_fstatfs(arg1 as i32, arg2)),
        SyscallNumber::Getdents64 => {
            result_to_u64(crate::syscall::fs::sys_getdents64(arg1 as i32, arg2, arg3))
        }
        SyscallNumber::Rename => result_to_u64(crate::syscall::fs::sys_rename(arg1, arg2)),
        SyscallNumber::Mkdir => result_to_u64(crate::syscall::fs::sys_mkdir(arg1, arg2 as u32)),
        SyscallNumber::Rmdir => result_to_u64(crate::syscall::fs::sys_rmdir(arg1)),
        SyscallNumber::Link => result_to_u64(crate::syscall::fs::sys_link(arg1, arg2)),
        SyscallNumber::Unlink => result_to_u64(crate::syscall::fs::sys_unlink(arg1)),
        SyscallNumber::Symlink => result_to_u64(crate::syscall::fs::sys_symlink(arg1, arg2)),
        SyscallNumber::Readlink => {
            result_to_u64(crate::syscall::fs::sys_readlink(arg1, arg2, arg3))
        }
        SyscallNumber::Mknod => {
            result_to_u64(crate::syscall::fifo::sys_mknod(arg1, arg2 as u32, arg3))
        }

        // *at variants (ARM64 Linux uses these instead of legacy syscalls)
        SyscallNumber::Openat => result_to_u64(crate::syscall::fs::sys_openat(
            arg1 as i32,
            arg2,
            arg3 as u32,
            arg4 as u32,
        )),
        SyscallNumber::Faccessat => result_to_u64(crate::syscall::fs::sys_faccessat(
            arg1 as i32,
            arg2,
            arg3 as u32,
            0,
        )),
        SyscallNumber::Mkdirat => result_to_u64(crate::syscall::fs::sys_mkdirat(
            arg1 as i32,
            arg2,
            arg3 as u32,
        )),
        SyscallNumber::Mknodat => result_to_u64(crate::syscall::fs::sys_mknodat(
            arg1 as i32,
            arg2,
            arg3 as u32,
            arg4,
        )),
        SyscallNumber::Unlinkat => result_to_u64(crate::syscall::fs::sys_unlinkat(
            arg1 as i32,
            arg2,
            arg3 as i32,
        )),
        SyscallNumber::Symlinkat => {
            result_to_u64(crate::syscall::fs::sys_symlinkat(arg1, arg2 as i32, arg3))
        }
        SyscallNumber::Linkat => result_to_u64(crate::syscall::fs::sys_linkat(
            arg1 as i32,
            arg2,
            arg3 as i32,
            arg4,
            arg5 as i32,
        )),
        SyscallNumber::Renameat => result_to_u64(crate::syscall::fs::sys_renameat(
            arg1 as i32,
            arg2,
            arg3 as i32,
            arg4,
        )),
        SyscallNumber::Readlinkat => result_to_u64(crate::syscall::fs::sys_readlinkat(
            arg1 as i32,
            arg2,
            arg3,
            arg4,
        )),
        SyscallNumber::Dup3 => result_to_u64(crate::syscall::handlers::sys_dup3(arg1, arg2, arg3)),
        SyscallNumber::Pselect6 => result_to_u64(crate::syscall::handlers::sys_pselect6(
            arg1 as i32,
            arg2,
            arg3,
            arg4,
            arg5,
            arg6,
        )),

        // PTY syscalls
        SyscallNumber::PosixOpenpt => result_to_u64(crate::syscall::pty::sys_posix_openpt(arg1)),
        SyscallNumber::Grantpt => result_to_u64(crate::syscall::pty::sys_grantpt(arg1)),
        SyscallNumber::Unlockpt => result_to_u64(crate::syscall::pty::sys_unlockpt(arg1)),
        SyscallNumber::Ptsname => result_to_u64(crate::syscall::pty::sys_ptsname(arg1, arg2, arg3)),

        // Socket syscalls
        SyscallNumber::Socket => {
            result_to_u64(crate::syscall::socket::sys_socket(arg1, arg2, arg3))
        }
        SyscallNumber::Connect => {
            result_to_u64(crate::syscall::socket::sys_connect(arg1, arg2, arg3))
        }
        SyscallNumber::Accept => {
            result_to_u64(crate::syscall::socket::sys_accept(arg1, arg2, arg3))
        }
        SyscallNumber::SendTo => result_to_u64(crate::syscall::socket::sys_sendto(
            arg1, arg2, arg3, arg4, arg5, arg6,
        )),
        SyscallNumber::RecvFrom => result_to_u64(crate::syscall::socket::sys_recvfrom(
            arg1, arg2, arg3, arg4, arg5, arg6,
        )),
        SyscallNumber::Bind => result_to_u64(crate::syscall::socket::sys_bind(arg1, arg2, arg3)),
        SyscallNumber::Listen => result_to_u64(crate::syscall::socket::sys_listen(arg1, arg2)),
        SyscallNumber::Shutdown => result_to_u64(crate::syscall::socket::sys_shutdown(arg1, arg2)),
        SyscallNumber::Socketpair => result_to_u64(crate::syscall::socket::sys_socketpair(
            arg1, arg2, arg3, arg4,
        )),
        SyscallNumber::Getsockname => {
            result_to_u64(crate::syscall::socket::sys_getsockname(arg1, arg2, arg3))
        }
        SyscallNumber::Getpeername => {
            result_to_u64(crate::syscall::socket::sys_getpeername(arg1, arg2, arg3))
        }
        SyscallNumber::Setsockopt => result_to_u64(crate::syscall::socket::sys_setsockopt(
            arg1, arg2, arg3, arg4, arg5,
        )),
        SyscallNumber::Getsockopt => result_to_u64(crate::syscall::socket::sys_getsockopt(
            arg1, arg2, arg3, arg4, arg5,
        )),

        // Graphics syscalls
        SyscallNumber::GetMousePos => {
            result_to_u64(crate::syscall::pointer::sys_get_mouse_pos(arg1, arg2))
        }

        // Display takeover
        SyscallNumber::TakeOverDisplay => {
            result_to_u64(crate::syscall::handlers::sys_take_over_display())
        }
        SyscallNumber::GiveBackDisplay => {
            result_to_u64(crate::syscall::handlers::sys_give_back_display())
        }
        // Vectored I/O
        SyscallNumber::Readv => result_to_u64(crate::syscall::iovec::sys_readv(arg1, arg2, arg3)),
        SyscallNumber::Writev => result_to_u64(crate::syscall::iovec::sys_writev(arg1, arg2, arg3)),
        SyscallNumber::Mremap => result_to_u64(crate::syscall::mremap::sys_mremap(arg1, arg2, arg3, arg4, arg5)),
        SyscallNumber::Madvise => result_to_u64(crate::syscall::memory_advice::sys_madvise(arg1, arg2, arg3)),
        SyscallNumber::Ppoll => result_to_u64(crate::syscall::handlers::sys_ppoll(
            arg1, arg2, arg3, arg4, arg5,
        )),
        SyscallNumber::SetRobustList => {
            result_to_u64(crate::syscall::thread_end::sys_set_robust_list(arg1, arg2))
        }
        // arch_prctl is x86_64 only - return ENOSYS on ARM64
        SyscallNumber::ArchPrctl => (-(crate::syscall::errno::ENOSYS as i64)) as u64,
        SyscallNumber::Sync => result_to_u64(crate::syscall::fs::sys_sync()),
        SyscallNumber::Statfs => result_to_u64(crate::syscall::fs::sys_statfs(arg1, arg2)),
        SyscallNumber::Mount => result_to_u64(crate::fs::ufs::sys_mount(arg1, arg2, arg3, arg4, arg5)),
        SyscallNumber::Umount2 => result_to_u64(crate::fs::ufs::sys_umount2(arg1, arg2)),
        SyscallNumber::Fsync => result_to_u64(crate::syscall::fs::sys_fsync(arg1 as i32)),
        SyscallNumber::Fdatasync => result_to_u64(crate::syscall::fs::sys_fsync(arg1 as i32)),
        SyscallNumber::Truncate => result_to_u64(crate::syscall::fs::sys_truncate(arg1, arg2 as i64)),
        SyscallNumber::Ftruncate => result_to_u64(crate::syscall::fs::sys_ftruncate(arg1 as i32, arg2 as i64)),
        // Filesystem: newfstatat
        SyscallNumber::Newfstatat => result_to_u64(crate::syscall::fs::sys_newfstatat(
            arg1 as i32,
            arg2,
            arg3,
            arg4 as u32,
        )),
        // Testing/diagnostic syscalls
        SyscallNumber::CowStats => {
            result_to_u64(crate::syscall::handlers::sys_cow_stats(arg1))
        }
        SyscallNumber::SimulateOom => sys_simulate_oom_aarch64(arg1),
        // Resource limits and system info
        SyscallNumber::Getrlimit => {
            result_to_u64(crate::syscall::handlers::sys_getrlimit(arg1, arg2))
        }
        SyscallNumber::Prlimit64 => result_to_u64(crate::syscall::handlers::sys_prlimit64(
            arg1, arg2, arg3, arg4,
        )),
        SyscallNumber::Uname => result_to_u64(crate::syscall::leaf::sys_uname(arg1)),
        // epoll
        SyscallNumber::EpollCreate1 => {
            result_to_u64(crate::syscall::epoll::sys_epoll_create1(arg1 as u32))
        }
        SyscallNumber::EpollCtl => result_to_u64(crate::syscall::epoll::sys_epoll_ctl(
            arg1 as i32,
            arg2 as i32,
            arg3 as i32,
            arg4,
        )),
        SyscallNumber::EpollWait => result_to_u64(crate::syscall::epoll::sys_epoll_pwait(
            arg1 as i32,
            arg2,
            arg3 as i32,
            arg4 as i32,
            0,
            0,
        )),
        SyscallNumber::EpollPwait => result_to_u64(crate::syscall::epoll::sys_epoll_pwait(
            arg1 as i32,
            arg2,
            arg3 as i32,
            arg4 as i32,
            arg5,
            arg6,
        )),
        // Identity syscalls
        SyscallNumber::Getuid => result_to_u64(crate::syscall::handlers::sys_getuid()),
        SyscallNumber::Geteuid => result_to_u64(crate::syscall::handlers::sys_geteuid()),
        SyscallNumber::Getgid => result_to_u64(crate::syscall::handlers::sys_getgid()),
        SyscallNumber::Getegid => result_to_u64(crate::syscall::handlers::sys_getegid()),
        SyscallNumber::Setuid => result_to_u64(crate::syscall::handlers::sys_setuid(arg1 as u32)),
        SyscallNumber::Setgid => result_to_u64(crate::syscall::handlers::sys_setgid(arg1 as u32)),
        SyscallNumber::Setreuid => {
            result_to_u64(crate::syscall::handlers::sys_setreuid(arg1 as u32, arg2 as u32))
        }
        SyscallNumber::Setregid => {
            result_to_u64(crate::syscall::handlers::sys_setregid(arg1 as u32, arg2 as u32))
        }
        // Priorities and CPU usage
        SyscallNumber::Getpriority => {
            result_to_u64(crate::syscall::priority::sys_getpriority(arg1, arg2))
        }
        SyscallNumber::Setpriority => {
            result_to_u64(crate::syscall::priority::sys_setpriority(arg1, arg2, arg3))
        }
        SyscallNumber::Getrusage => result_to_u64(crate::syscall::rusage::sys_getrusage(arg1, arg2)),
        SyscallNumber::Times => result_to_u64(crate::syscall::rusage::sys_times(arg1)),
        // File creation mask
        SyscallNumber::Umask => result_to_u64(crate::syscall::handlers::sys_umask(arg1 as u32)),
        // Timestamps
        SyscallNumber::Utimensat => result_to_u64(crate::syscall::fs::sys_utimensat(
            arg1 as i32,
            arg2,
            arg3,
            arg4 as u32,
        )),
        // Positional I/O
        SyscallNumber::Pread64 => result_to_u64(crate::syscall::handlers::sys_pread64(
            arg1 as i32,
            arg2,
            arg3,
            arg4 as i64,
        )),
        SyscallNumber::Pwrite64 => result_to_u64(crate::syscall::handlers::sys_pwrite64(
            arg1 as i32,
            arg2,
            arg3,
            arg4 as i64,
        )),
        // Process spawning (no fork — avoids MAP_SHARED page corruption)
        SyscallNumber::Spawn => sys_spawn_aarch64(arg1, arg2, arg3),
    }
}

/// Timespec structure for clock_gettime (matches POSIX/Linux ABI)
#[repr(C)]
#[derive(Copy, Clone)]
pub struct Timespec {
    pub tv_sec: i64,
    pub tv_nsec: i64,
}

/// sys_get_time implementation - returns monotonic NANOSECONDS since boot.
///
/// This is the EL0-reachable `GET_TIME`: `rust_syscall_handler_aarch64` above
/// dispatches `SyscallNumber::GetTime` here, and the `GET_TIME` arm in
/// `exception.rs::handle_syscall` is reached only by an SVC issued from EL1.
/// The two return different units, and this one is the one userspace sees.
///
/// #767: the doc comment here read "returns ticks directly" and the body
/// comment "Return monotonic nanoseconds as ticks" while the function returned
/// `secs * 1e9 + nanos`. That is the same unit falsehood #767 files against
/// `get_monotonic_time()`, in the one `get_time` implementation userspace can
/// actually reach, so it is corrected here rather than left standing.
fn sys_get_time() -> u64 {
    let (secs, nanos) = crate::time::get_monotonic_time_ns();
    secs as u64 * 1_000_000_000 + nanos as u64
}

/// sys_getpid - Get the current process ID (ARM64)
fn sys_getpid() -> u64 {
    result_to_u64(crate::syscall::leaf::sys_getpid())
}

/// sys_getppid - Get the parent process ID (ARM64)
fn sys_getppid() -> u64 {
    let thread_id = crate::task::scheduler::current_thread_id().unwrap_or(0);
    if thread_id == 0 {
        return 0;
    }

    if let Some(ref manager) = *crate::process::manager() {
        if let Some((pid, process)) = manager.find_process_by_thread(thread_id) {
            // A thread's row records the thread that created it as its
            // parent; the process's parent is its leader's, and that parent
            // is the process the forking thread belongs to.
            let leader = process
                .thread_group_id
                .and_then(|tgid| manager.get_process(crate::process::ProcessId::new(tgid)))
                .filter(|leader| leader.id != pid)
                .unwrap_or(process);
            if let Some(parent_pid) = leader.parent {
                return manager.thread_group_of(parent_pid).unwrap_or(parent_pid.as_u64());
            }
        }
    }

    0
}

/// sys_gettid - Get the current thread ID (ARM64)
fn sys_gettid() -> u64 {
    crate::task::thread::current_number().unwrap_or(0)
}

/// sys_clock_gettime implementation - delegates to shared syscall/time.rs
fn sys_clock_gettime(clock_id: u32, user_timespec_ptr: *mut Timespec) -> u64 {
    // Use the shared implementation which properly uses copy_to_user
    // This is critical for CoW (Copy-on-Write) support - writing directly
    // to userspace memory would fail on CoW pages in forked children.
    match crate::syscall::time::sys_clock_gettime(
        clock_id,
        user_timespec_ptr as *mut crate::syscall::time::Timespec,
    ) {
        crate::syscall::SyscallResult::Ok(v) => v,
        crate::syscall::SyscallResult::Err(e) => (-(e as i64)) as u64,
    }
}

// =============================================================================
// Fork syscall implementation for ARM64
// =============================================================================

/// sys_fork for ARM64 - creates a child process with Copy-on-Write memory
///
/// This function captures the parent's full register state from the exception frame
/// and creates a child process that will resume from the same point.
///
/// Returns:
/// - To parent: child PID (positive)
/// - To child: 0
/// - On error: negative errno
fn sys_fork_aarch64(frame: &Aarch64ExceptionFrame, clone: crate::syscall::clone::ForkClone) -> u64 {
    // Breadcrumb: fork entry on CPU 0
    let cpu_id = crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id() as usize;
    if cpu_id == 0 {
        crate::arch_impl::aarch64::timer_interrupt::CPU0_BREADCRUMB_ID
            .store(50, core::sync::atomic::Ordering::Relaxed);
        let ctl: u64;
        unsafe {
            core::arch::asm!("mrs {}, cntv_ctl_el0", out(reg) ctl, options(nomem, nostack));
        }
        crate::arch_impl::aarch64::timer_interrupt::CPU0_BREADCRUMB_CTL
            .store(ctl, core::sync::atomic::Ordering::Relaxed);
    }
    crate::serial_line::breadcrumb(b'F'); // Fork entry
    use crate::process::stage;
    let mut lap = stage::Lap::start();

    // Create a CpuContext from the exception frame
    // A fork-style clone's child starts with its requested stack and TLS.
    let mut parent_context = fork_context(frame);
    clone.apply_to_context(&mut parent_context);

    // NOTE: No without_interrupts wrapper! The PM lock handles its own interrupt
    // disabling. Wrapping the entire fork in without_interrupts caused deadlocks
    // on single-CPU ARM64: fork acquires the logger lock, heap allocator lock,
    // FRAME_METADATA lock, and pipe buffer locks while interrupts are disabled.
    // If ANY other thread was preempted while holding one of those locks, the
    // single CPU deadlocks permanently (can't schedule lock holder to release it).
    // This was the root cause of the intermittent 1-in-5 boot hang.

    // Get current thread ID (lock-free read — safe without interrupt-disabling)
    let current_thread_id = match crate::task::scheduler::current_thread_id() {
        Some(id) if id != 0 => id,
        _ => return (-22_i64) as u64, // -EINVAL
    };

    // Phase 1: Read parent info under PM lock (NO logging — interrupts disabled)
    crate::serial_line::breadcrumb(b'1'); // Fork phase 1: PM lock
    let parent_pid = {
        let manager_guard = crate::process::manager();
        let process_info = if let Some(ref manager) = *manager_guard {
            manager.find_process_by_thread(current_thread_id)
        } else {
            None
        };
        match process_info {
            Some((pid, _process)) => pid,
            None => return (-3_i64) as u64, // -ESRCH
        }
    }; // PM lock dropped, interrupts restored
    crate::serial_line::breadcrumb(b'2'); // Fork phase 1 done, PM lock dropped
    lap.lap(stage::FORK_LOOKUP);

    // Reclaim quiesced process frames and scheduler-owned kernel stacks before
    // consuming more of either finite allocator pool.
    crate::task::process_task::reclaim_deferred_process_resources();
    crate::task::scheduler::reclaim_terminated_threads();
    lap.lap(stage::FORK_DRAIN);

    // Create child page table OUTSIDE PM lock (heap allocation safe — interrupts enabled)
    crate::serial_line::breadcrumb(b'3'); // Fork: allocating page table
    let child_page_table = match crate::memory::process_memory::ProcessPageTable::new()
        .and_then(|pt| crate::memory::process_memory::UnpublishedPageTable::new(pt, parent_pid.as_u64()))
    {
        Ok(pt) => pt,
        Err(_e) => return (-12_i64) as u64, // -ENOMEM
    };
    crate::serial_line::breadcrumb(b'4'); // Fork: page table allocated
    lap.lap(stage::FORK_TABLE);

    // Everything admitting the child's thread allocates, before any of the
    // child is published (DEV-68(2)): a refusal returns ENOMEM or EAGAIN.
    let admission = match crate::task::scheduler::reserve_admission(
        crate::task::thread::ThreadPrivilege::User,
    ) {
        Ok(admission) => admission,
        Err(refused) => return (-(refused.errno() as i64)) as u64,
    };
    // The child's exit's room on the reclaim queue, reserved before the child
    // is published and outside PROCESS_MANAGER, because the queue's lock is not
    // taken under it (E1-13c).
    let reclaim_room = match crate::task::process_task::reserve_process_reclaim() {
        Ok(room) => room,
        Err(_) => return (-(crate::syscall::errno::ENOMEM as i64)) as u64,
    };
    lap.lap(stage::FORK_ADMIT);

    // Phase 2: take what the fork needs from the parent under the PM lock and
    // claim the parent's address space for the copy (NO logging inside —
    // interrupts disabled by PM lock).
    crate::serial_line::breadcrumb(b'5'); // Fork phase 2: PM lock
    let fork = {
        let mut manager_guard = crate::process::manager().after_fork_copy(|manager| {
            manager.get_process(parent_pid).and_then(|parent| parent.cr3_value())
        });
        if let Some(ref mut manager) = *manager_guard {
            if !crate::process::limits::fork_allowed(manager, parent_pid) {
                return (-11_i64) as u64;
            }
            manager.begin_fork(parent_pid, child_page_table, &clone, Some(reclaim_room))
        } else {
            Err("Process manager not available")
        }
    };
    let Ok(mut fork) = fork else {
        return (-12_i64) as u64; // -ENOMEM
    };

    // Phase 3: copy the parent's page tables into the child's without the PM
    // lock, with interrupts enabled as in the rest of the syscall. Preemption
    // stays disabled, so this CPU holds the parent's claim until the copy
    // gives it up, before phase 4 takes the lock (`memory::fork_copy`).
    lap.lap(stage::FORK_BEGIN);
    let copied = fork.copy();
    lap.lap(stage::FORK_COPY);

    // Phase 4: publish the child under the PM lock (NO logging inside). An
    // abandoned child, declared before the guard, is released after the unlock.
    let mut abandoned = None;
    let mut manager_guard = crate::process::manager();
    let fork_result = if let Some(ref mut manager) = *manager_guard {
        manager.finish_fork(fork, copied, parent_context, &mut abandoned)
    } else {
        Err("Process manager not available")
    };

    match fork_result {
        Ok((child_pid, child_thread)) => {
            // finish_fork made the scheduler's copy before it published the row.
            let child_info = Some((child_thread.id, child_thread));

            // `finish_fork` stored CLONE_CHILD_SETTID before it published the
            // row (`ProcessManager::store_child_set_tid`).
            // Drop PM lock BEFORE any logging or scheduler operations
            drop(manager_guard);
            lap.lap(stage::FORK_FINISH);
            crate::serial_line::breadcrumb(b'9'); // Fork: PM lock dropped

            if let Some((child_thread_id, child_thread)) = child_info {
                clone.store_results(child_thread_id, child_thread.address_space.as_deref());
                crate::serial_line::breadcrumb(b'S'); // Fork: calling spawn_front
                crate::task::scheduler::spawn_front_admitted(child_thread, admission);
                crate::tracing::providers::process::trace_spawn_front(
                    current_thread_id as u16,
                    child_thread_id as u16,
                );
                // Breadcrumb: child created and spawned
                crate::serial_line::breadcrumb(b'C'); // Child created
                if cpu_id == 0 {
                    crate::arch_impl::aarch64::timer_interrupt::CPU0_BREADCRUMB_ID
                        .store(51, core::sync::atomic::Ordering::Relaxed);
                    let ctl: u64;
                    unsafe {
                        core::arch::asm!("mrs {}, cntv_ctl_el0", out(reg) ctl, options(nomem, nostack));
                    }
                    crate::arch_impl::aarch64::timer_interrupt::CPU0_BREADCRUMB_CTL
                        .store(ctl, core::sync::atomic::Ordering::Relaxed);
                }
                lap.lap(stage::FORK_SPAWN);
                child_pid.as_u64()
            } else {
                (-12_i64) as u64 // -ENOMEM
            }
        }
        Err(_e) => {
            drop(manager_guard);
            (-12_i64) as u64 // -ENOMEM
        }
    }
}

/// The caller's registers at its system call, from which its child goes on.
fn fork_context(frame: &Aarch64ExceptionFrame) -> crate::task::thread::CpuContext {
    // Read SP_EL0 (user stack pointer) which isn't in the exception frame
    let user_sp: u64;
    // SAFETY: reading the calling thread's own SP_EL0.
    unsafe {
        core::arch::asm!("mrs {}, sp_el0", out(reg) user_sp, options(nomem, nostack));
    }
    crate::task::thread::CpuContext::from_aarch64_frame(frame, user_sp)
}

/// clone(2) and clone3(2): the child goes on from the caller's registers.
fn clone_from(frame: &Aarch64ExceptionFrame, request: Result<crate::syscall::clone_rules::Request, u64>) -> u64 {
    use crate::syscall::SyscallResult;
    result_to_u64(crate::syscall::clone::create(request, || fork_context(frame), |clone| {
        let made = fork_again_after_swap(frame, clone) as i64;
        if made < 0 { SyscallResult::Err(made.unsigned_abs()) } else { SyscallResult::Ok(made as u64) }
    }))
}

/// Fork, and again once a page in swap that the fork needs is back.
fn fork_again_after_swap(frame: &Aarch64ExceptionFrame, clone: crate::syscall::clone::ForkClone) -> u64 {
    let failed = |errno: u64| (errno as i64).wrapping_neg() as u64;
    crate::memory::swap::forking(clone.child_set_tid, failed, || sys_fork_aarch64(frame, clone.clone()))
}

// =============================================================================
// Exec syscall implementation for ARM64
// =============================================================================

#[inline(always)]
fn read_ttbr0_for_exec() -> u64 {
    let ttbr0: u64;
    unsafe {
        core::arch::asm!("mrs {}, ttbr0_el1", out(reg) ttbr0, options(nomem, nostack));
    }
    ttbr0
}

#[inline(always)]
fn restore_ttbr0_after_failed_exec(ttbr0: u64) {
    debug_assert_ne!(ttbr0, 0);
    if ttbr0 == 0 {
        return;
    }

    // The install block carries `nostack` and deliberately not `nomem`: the two
    // shadow stores below have to stay on this side of the barriers, and
    // `nomem` would tell the compiler the block touches no memory and leave it
    // free to move them across. Compiler ordering only -- no instruction added.
    unsafe {
        core::arch::asm!(
            "dsb ishst",
            "msr ttbr0_el1, {}",
            "isb",
            "tlbi vmalle1is",
            "dsb ish",
            "isb",
            in(reg) ttbr0,
            options(nostack)
        );
        Aarch64PerCpu::set_saved_process_cr3(ttbr0);
        Aarch64PerCpu::set_next_cr3(0);
    }
}

/// sys_exec for ARM64 - Replace current process with a new program
///
/// This function replaces the current process's address space with a new program.
/// On ARM64, we update the exception frame to point to the new program's entry point.
///
/// Arguments:
/// - frame: Mutable reference to the exception frame (to update ELR_EL1/SP_EL0)
/// - request: The program, as execve(2) or execveat(2) names it
/// - argv_ptr: Pointer to the NUL-terminated argument vector
/// - envp_ptr: Pointer to the NUL-terminated environment vector
///
/// Returns:
/// - 0 on success (though exec() never returns on success)
/// - Negative errno on error
fn sys_exec_aarch64(
    frame: &mut Aarch64ExceptionFrame,
    request: Result<crate::syscall::exec::Request, u64>,
    argv_ptr: u64,
    envp_ptr: u64,
) -> u64 {
    // The FD_CLOEXEC descriptors a committed exec closed, closed as the
    // last step, outside PROCESS_MANAGER.
    let mut closed: Option<crate::ipc::fd::DeferredFdCloses> = None;
    use crate::process::stage;
    let mut lap = stage::Lap::start();
    // Trace: exec syscall entered
    super::trace::trace_exec(b'E');

    log::debug!(
        "sys_exec_aarch64: argv_ptr={:#x}",
        argv_ptr
    );

    let current_thread_id = match crate::task::scheduler::current_thread_id() {
        Some(id) => id,
        None => {
            log::error!("sys_exec_aarch64: No current thread");
            return (-22_i64) as u64; // -EINVAL
        }
    };

    if current_thread_id == 0 {
        // 0 is the no-thread sentinel; there is no caller to exec on behalf of.
        log::error!("sys_exec_aarch64: current thread id is the no-thread sentinel");
        return (-22_i64) as u64; // -EINVAL
    }

    let mut request = match request {
        Ok(request) => request,
        Err(errno) => {
            super::trace::trace_exec(b'X'); // Error path
            return (-(errno as i64)) as u64;
        }
    };
    let program_name = request.take_path();

    // Trace: program name parsed successfully
    super::trace::trace_exec(b'N');


    let mut arguments = match crate::syscall::exec::Arguments::copy_from_user(&program_name, argv_ptr, envp_ptr) {
        Ok(arguments) => arguments,
        Err(errno) => return (-(errno as i64)) as u64,
    };
    lap.lap(stage::EXEC_ARGS);

    let (process_image, (image_identity, exe)) = match crate::syscall::exec::read_image(&program_name, &mut arguments, |path| {
        request.load(path, |path| load_elf_from_ext2(path, crate::exec_elf::Purpose::Exec))
            .map(|(data, identity, exe)| (data, (identity, exe)))
    }) {
        Ok(data) => data,
        Err(errno) => return (-(errno as i64)) as u64,
    };

    // Trace: ELF file loaded from filesystem
    super::trace::trace_exec(b'L');
    lap.lap(stage::EXEC_IMAGE);


    // The new image's credentials are decided before its stack is built, so
    // the auxiliary vector reports them; the commit refuses if they change.
    let (current_pid, image_cred, old_gpu_owner) = {
        let manager_guard = crate::process::manager();
        if let Some(ref manager) = *manager_guard {
            if let Some((pid, row)) = manager.find_process_by_thread(current_thread_id) {
                match manager.credentials_after_exec(pid, image_identity) {
                    Some(cred) => (pid, cred, row.thread_group_id.unwrap_or(pid.as_u64())),
                    None => return (-3_i64) as u64, // -ESRCH
                }
            } else {
                log::error!(
                    "sys_exec_aarch64: Thread {} not found in any process",
                    current_thread_id
                );
                return (-3_i64) as u64; // -ESRCH
            }
        } else {
            log::error!("sys_exec_aarch64: Process manager not available");
            return (-12_i64) as u64; // -ENOMEM
        }
    };

    log::debug!(
        "sys_exec_aarch64: Replacing process {} (thread {}) with new program",
        current_pid.as_u64(),
        current_thread_id
    );

    let (argv_slices, envp_slices) = match arguments.slices() {
        Ok(slices) => slices,
        Err(errno) => return (-(errno as i64)) as u64,
    };
    let process_name = match request.process_name(&program_name, Some(&exe)) {
        Ok(name) => name,
        Err(errno) => return (-(errno as i64)) as u64,
    };
    let prepared = match crate::process::manager::ProcessManager::prepare_exec_image(
        current_pid,
        process_image,
        Some(&process_name),
        Some(exe),
        &program_name,
        &argv_slices,
        &envp_slices,
        image_identity,
        image_cred,
    ) {
        Ok(image) => image,
        Err(error) => return (-(crate::syscall::exec::manager_errno(error) as i64)) as u64,
    };
    // Room on the reclaim queue for the roots the commit supersedes, held
    // before the commit and before any peer is ended: after the commit a queue
    // that cannot grow would abandon them (E1-13).
    let reclaim_room = core::cell::Cell::new(match crate::task::process_task::reserve_process_reclaim() {
        Ok(room) => Some(room),
        Err(_) => return (-12_i64) as u64, // -ENOMEM
    });
    // The roots the commit supersedes, retired after the masked window.
    let superseded_roots = core::cell::Cell::new(None);
    lap.lap(stage::EXEC_PREPARE);
    // `attempt` gives back `GroupRunning` while another thread of the process
    // still runs (`ProcessManager::exec_blocked_by_group`); `exec_point::run`
    // waits for that thread and tries again.
    let attempt = |current_pid: crate::process::ProcessId,
                   room: &mut crate::process::manager::ExecRoom| without_interrupts(|| {
        let mut manager_guard = crate::process::manager();
        let previous_ttbr0;
        let exec_result = {
            let Some(manager) = manager_guard.as_mut() else {
                log::error!("sys_exec_aarch64: Process manager not available");
                return crate::syscall::exec_point::Attempt::Refused; // which ends the process
            };

            // Trace: calling exec_process_with_argv (process manager)
            super::trace::trace_exec(b'M');

            // The manager may take the old process root after its final
            // fallible setup step. Install the shared kernel TTBR0 first so
            // exec cannot retire the root currently active on this CPU. Capture
            // the exact hardware value so every error can roll this temporary
            // transition back before the syscall handler returns.
            previous_ttbr0 = read_ttbr0_for_exec();
            super::switch_ttbr0_to_kernel();

            manager.exec_process_with_argv(current_pid, room)
        };

        let (new_entry_point, new_rsp, commit, superseded) = match exec_result {
            Ok(value) => {
                // Trace: exec_process_with_argv succeeded
                super::trace::trace_exec(b'S');
                value
            }
            Err(e) => {
                restore_ttbr0_after_failed_exec(previous_ttbr0);
                if e == crate::process::manager::EXEC_GROUP_RUNNING {
                    return crate::syscall::exec_point::Attempt::GroupRunning;
                }
                if e == crate::process::manager::EXEC_PAST_POINT_OF_NO_RETURN {
                    return crate::syscall::exec_point::Attempt::PastNoReturn;
                }
                log::error!("sys_exec_aarch64: Failed to exec process: {}", e);
                // No receipt was produced, so there is nothing to commit; the guard drops on
                // return from this closure.
                return crate::syscall::exec_point::Attempt::Refused;
            }
        };

        log::debug!(
            "sys_exec_aarch64: Successfully replaced process address space, entry point: {:#x}",
            new_entry_point
        );

        let new_ttbr0 = commit.new_page_table_root();

        // Release the process-manager lock BEFORE taking the scheduler lock: Level 1 (SCHEDULER)
        // must never be acquired under Level 2 (PROCESS_MANAGER). Dropping the guard restores the
        // *saved* DAIF, which the enclosing without_interrupts already masked, so interrupts stay
        // masked across the whole window and this CPU cannot context-switch away.
        drop(manager_guard);

        commit.apply();
        // The old image's windows go with it (docs/gui/breengel.md section 17.2).
        crate::window::exec_done_current();

        log::debug!("sys_exec_aarch64: Setting TTBR0_EL1 to {:#x}", new_ttbr0);
        // Installing through the shared discipline publishes `saved_process_cr3`,
        // which the `.Lrestore_saved_ttbr` arm of `syscall_entry.S` would
        // otherwise use to switch TTBR0 back to the pre-exec page table that
        // `exec_process_with_argv` has already freed. It also clears
        // `next_cr3`, whose arm in that corridor runs FIRST and which this site
        // previously left holding whatever the last dispatch or idle redirect
        // published there.
        crate::arch_impl::aarch64::ttbr0::adopt_process_ttbr0(new_ttbr0);
        // Trace: TTBR0 page table switched
        super::trace::trace_exec(b'P');
        // The roots exec superseded retire once no CPU can still walk them:
        // after this masked window, on this CPU when `exit_root_proof` holds.
        superseded_roots.set(superseded.and_then(|mut receipt| receipt.take_contents()));

        // The prepared image chooses the EL0 entry, including PT_INTERP handoff.
        frame.elr = new_entry_point;

        unsafe {
            core::arch::asm!(
                "msr sp_el0, {}",
                in(reg) new_rsp,
                options(nomem, nostack)
            );
        }

        frame.x0 = 0;
        frame.x1 = 0;
        frame.x2 = 0;
        frame.x3 = 0;
        frame.x4 = 0;
        frame.x5 = 0;
        frame.x6 = 0;
        frame.x7 = 0;
        frame.x8 = 0;
        frame.x9 = 0;
        frame.x10 = 0;
        frame.x11 = 0;
        frame.x12 = 0;
        frame.x13 = 0;
        frame.x14 = 0;
        frame.x15 = 0;
        frame.x16 = 0;
        frame.x17 = 0;
        frame.x18 = 0;
        frame.x19 = 0;
        frame.x20 = 0;
        frame.x21 = 0;
        frame.x22 = 0;
        frame.x23 = 0;
        frame.x24 = 0;
        frame.x25 = 0;
        frame.x26 = 0;
        frame.x27 = 0;
        frame.x28 = 0;
        frame.x29 = 0;
        frame.x30 = 0;

        frame.spsr = 0x0; // EL0t, DAIF clear

        // The new image starts from the initial FP/SIMD state, not the old one's.
        crate::arch_impl::aarch64::fpsimd::reset_current();

        // Trace: frame registers zeroed, SPSR set
        super::trace::trace_exec(b'F');

        log::debug!(
            "sys_exec_aarch64: Frame updated - ELR={:#x}, SP_EL0={:#x}",
            frame.elr,
            new_rsp
        );
        // Trace: about to return 0 from exec syscall
        super::trace::trace_exec(b'R');

        closed = Some(room.take_closes());
        crate::syscall::exec_point::Attempt::Committed(0)
    });
    // The room the commit takes is made before the other threads are ended;
    // past that kill a refusal ends the process (DEV-98(2)).
    let result = crate::syscall::exec_point::run(
        current_pid,
        |pid| crate::process::manager::ProcessManager::prepare_exec_room(pid, prepared),
        |pid, room| crate::syscall::exec::kill_other_threads(pid, room),
        |pid| crate::syscall::exec::wait_for_other_threads(pid),
        attempt,
        |pid| crate::syscall::exec::end_exec_past_point_of_no_return(pid, reclaim_room.take()),
    );
    // Only a commit sets the superseded roots, so whatever `run` returns
    // they are retired or queued here.
    if let Some(reclaim) = superseded_roots
        .take()
        .and_then(|reclaim| {
            crate::task::process_task::retire_now_or_queue(
                reclaim,
                current_thread_id,
                crate::task::process_task::RetireOrigin::Exec,
            )
        })
    {
        crate::task::process_task::enqueue_reserved_process_reclaim(reclaim, reclaim_room.take());
    }
    let result = match result {
        Ok(result) => result,
        Err(errno) => return (-(errno as i64)) as u64,
    };
    lap.lap(stage::EXEC_COMMIT);

    // The new image holds no GPU handles (docs/gui/gpu.md section 1.16); with no lock held.
    if result == 0 {
        crate::gpu::owner_ended(old_gpu_owner);
        crate::syscall::exec::close_remaining_cloexec();
        crate::syscall::futex::pi_thread_exec(current_thread_id);
    }

    // The exec lock-order counters are only live after an exec has actually run. This is the only
    // site on the aarch64 boot path where a gate can observe `commits >= 1`; it sits OUTSIDE the
    // masked window and outside the manager/scheduler critical sections, and exists only in
    // boot_tests builds so the production exec path is untouched.
    #[cfg(feature = "boot_tests")]
    if result == 0 {
        crate::test_framework::emit_exec_lock_order_counters();
    }

    drop(closed);
    lap.lap(stage::EXEC_TAIL);
    result
}

/// Load an ELF binary from a filesystem path into a new page table.
///
/// Returns the mapped image (or, for exec, the `#!` line) on success, or an
/// errno on failure.
///
/// NOTE: This function intentionally has NO logging to avoid timing overhead.
/// The program image at `path`, the identity its set-ID bits confer, and its
/// file.
fn load_elf_from_ext2(
    path: impl AsRef<[u8]>,
    purpose: crate::exec_elf::Purpose,
) -> Result<(crate::exec_elf::Image, crate::process::credentials::ExecIdentity, alloc::sync::Arc<crate::fs::vfs::exec::Executable>), i32> {
    let cred = crate::fs::permissions::Credentials::current(false).map_err(|errno| errno as i32)?;
    crate::fs::vfs::exec::load_image(path, &cred, crate::syscall::exec::caller_killed, purpose)
        .map_err(|errno| match errno.0 {
            crate::syscall::errno::EISDIR => crate::syscall::errno::EACCES,
            errno => errno,
        })
}

// =============================================================================
// Assembly function declarations
// =============================================================================

extern "C" {
    /// Entry point for syscalls from EL0 (defined in syscall_entry.S).
    /// Not called directly from Rust - used by exception vector.
    #[allow(dead_code)]
    pub fn syscall_entry_from_el0();

}

// =============================================================================
// Testing/diagnostic syscall implementations for ARM64
// =============================================================================

/// sys_simulate_oom - Enable or disable OOM simulation (for testing) - ARM64 implementation
///
/// This syscall is used to test the kernel's behavior when frame allocation fails
/// during Copy-on-Write page faults. When OOM simulation is enabled, all frame
/// allocations will return None, causing CoW faults to fail and processes to be
/// terminated with SIGSEGV.
///
/// Parameters:
/// - enable: 1 to enable OOM simulation, 0 to disable
///
/// Returns: 0 on success, -ENOSYS if testing feature is not compiled in
///
/// # Safety
/// Only enable OOM simulation briefly for testing! Extended OOM simulation will
/// crash the kernel because it affects ALL frame allocations.
fn sys_simulate_oom_aarch64(enable: u64) -> u64 {
    #[cfg(feature = "testing")]
    {
        if enable != 0 {
            crate::memory::frame_allocator::enable_oom_simulation();
            log::info!("sys_simulate_oom_aarch64: OOM simulation ENABLED");
        } else {
            crate::memory::frame_allocator::disable_oom_simulation();
            log::info!("sys_simulate_oom_aarch64: OOM simulation disabled");
        }
        0
    }

    #[cfg(not(feature = "testing"))]
    {
        let _ = enable; // suppress unused warning
        log::warn!("sys_simulate_oom_aarch64: testing feature not compiled in");
        (-38_i64) as u64 // -ENOSYS - function not implemented
    }
}

/// sys_spawn — create a new process directly from an ELF path (no fork).
///
/// This avoids fork+exec entirely, preventing MAP_SHARED page corruption that
/// occurs when fork duplicates a process with GPU compositor texture mappings.
///
/// arg1 = path_ptr (null-terminated C string to ELF binary path)
/// arg2 = argv_ptr (null-terminated array of string pointers, or NULL)
/// arg3 = envp_ptr (the child's environment, likewise)
///
/// Returns: child PID on success, negative errno on failure.
fn sys_spawn_aarch64(path_ptr: u64, argv_ptr: u64, envp_ptr: u64) -> u64 {
    use crate::syscall::userptr::copy_cstr_from_user;

    if path_ptr == 0 {
        return (-14_i64) as u64; // -EFAULT
    }

    // Read path from userspace
    let program_path = match copy_cstr_from_user(path_ptr) {
        Ok(name) => name,
        Err(errno) => return (-(errno as i64)) as u64,
    };

    crate::diag_println!("[spawn] path='{}'", program_path);

    // execve(2)'s limit: a list over ARG_MAX is E2BIG.
    let arguments = match crate::syscall::exec::Arguments::for_spawn(&program_path, argv_ptr, envp_ptr) {
        Ok(arguments) => arguments,
        Err(errno) => return (-(errno as i64)) as u64,
    };

    // Load ELF from filesystem (with interrupts enabled for I/O) into the
    // child's own page table, before the process manager is taken.
    let loaded = if program_path.contains('/') {
        load_elf_from_ext2(&program_path, crate::exec_elf::Purpose::Spawn)
    } else {
        let Ok(bin_path) = crate::task::fallible::try_format(format_args!("/bin/{}", program_path)) else {
            return (-12_i64) as u64; // -ENOMEM
        };
        load_elf_from_ext2(&bin_path, crate::exec_elf::Purpose::Spawn).inspect_err(|errno| {
            crate::serial_println!("[spawn] Failed to load /bin/{}: {}", program_path, errno);
        })
    };
    let (elf_vec, exe) = match loaded
        .and_then(|(image, _, exe)| image.into_elf().map(|elf| (elf, exe)).map_err(|errno| errno.0))
    {
        Ok(image) => image,
        Err(errno) => return (-(errno as i64)) as u64,
    };

    // Get caller's PID
    let current_thread_id = match crate::task::scheduler::current_thread_id() {
        Some(id) => id,
        None => return (-3_i64) as u64, // -ESRCH
    };

    let parent_pid = {
        let manager_guard = crate::process::manager();
        if let Some(ref manager) = *manager_guard {
            if let Some((pid, _)) = manager.find_process_by_thread(current_thread_id) {
                pid
            } else {
                return (-3_i64) as u64; // -ESRCH
            }
        } else {
            return (-12_i64) as u64; // -ENOMEM
        }
    };

    // Extract a short name from the path
    let short_name = program_path
        .rsplit('/')
        .next()
        .unwrap_or(&program_path)
        .trim_end_matches(".elf");
    let Ok(process_name) = crate::task::fallible::try_string(short_name) else {
        return (-12_i64) as u64; // -ENOMEM
    };

    let (argv_slices, envp_slices) = match arguments.slices() {
        Ok(slices) => slices,
        Err(errno) => return (-(errno as i64)) as u64,
    };

    // Everything admitting the child's thread allocates, before any of the
    // child is published (DEV-68(2)).
    let admission = match crate::task::scheduler::reserve_admission(
        crate::task::thread::ThreadPrivilege::User,
    ) {
        Ok(admission) => admission,
        Err(refused) => return (-(refused.errno() as i64)) as u64,
    };
    // The child's exit's room on the reclaim queue, reserved before the child
    // is published and outside PROCESS_MANAGER, because the queue's lock is not
    // taken under it (E1-13c).
    let reclaim_room = match crate::task::process_task::reserve_process_reclaim() {
        Ok(room) => room,
        Err(_) => return (-(crate::syscall::errno::ENOMEM as i64)) as u64,
    };

    // Create the process under PM lock (same pattern as create_user_process —
    // no arch_without_interrupts needed, the PM lock provides synchronization).
    // spawn_process makes the scheduler's copy of the child's main thread
    // before it publishes the row.
    let child = {
        let mut manager_guard = crate::process::manager();
        if let Some(ref mut manager) = *manager_guard {
            manager.spawn_process(parent_pid, process_name, elf_vec, program_path.as_bytes(), &argv_slices, &envp_slices, Some(exe), reclaim_room)
        } else {
            Err("Process manager not available")
        }
    };

    match child {
        Ok((pid, thread)) => {
            // Add the child's main thread to the scheduler so it actually runs.
            crate::task::scheduler::spawn_admitted(thread, admission);
            crate::diag_println!("[spawn] Success: child PID {} scheduled", pid.as_u64());
            pid.as_u64()
        }
        Err("Process limit exceeded") => (-11_i64) as u64, // -EAGAIN
        Err(e) => {
            crate::serial_println!("[spawn] Failed: {}", e);
            (-(crate::syscall::exec::manager_errno(e) as i64)) as u64
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_el0_confirmed_initial_state() {
        // EL0_CONFIRMED starts as false in test context
        // (may be true if other tests ran first)
        let initial = EL0_CONFIRMED.load(Ordering::Relaxed);
        if !initial {
            assert!(!is_el0_confirmed());
        }
    }

    #[test]
    fn test_el0_confirmed_swap_behavior() {
        let was_confirmed = EL0_CONFIRMED.load(Ordering::Relaxed);
        let prev = EL0_CONFIRMED.swap(true, Ordering::SeqCst);
        assert_eq!(prev, was_confirmed);
        assert!(is_el0_confirmed());
    }
}
