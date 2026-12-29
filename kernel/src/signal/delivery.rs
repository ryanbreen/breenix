//! Signal delivery to userspace
//!
//! This module handles delivering pending signals to processes when they
//! return to userspace from syscalls or interrupts.
//!
//! Architecture support:
//! - x86_64: Uses InterruptStackFrame and SavedRegisters (RAX-R15)
//! - AArch64: Uses Aarch64ExceptionFrame and SavedRegisters (X0-X30, SP, ELR, SPSR)

use super::constants::*;
use super::types::*;
use crate::memory::address_space_core::Lookup;
use crate::memory::anon_map::PrepareWriteError;
use crate::process::process::{JobReport, Process};
use crate::process::{ProcessId, ProcessManager};

/// Check for pending, unblocked signals with an observable disposition.
/// Ignored dispositions are filtered by SignalState's cached mask.
#[inline]
pub fn has_deliverable_signals(process: &Process) -> bool {
    process.signals.has_deliverable_signals()
}

/// What a return to user mode must act on: a deliverable signal, or a stop in
/// force. A stopped process's thread does not return to user mode,
/// even when nothing is pending, and whatever woke it.
///
/// An exited process needs no action: its thread passes through the return
/// path once more on its way out of exit (the syscall return), and leaves the
/// CPU there rather than return to user mode; its address space has already
/// gone to reclamation. A caught signal still pending there (a child's SIGCHLD)
/// found no stack for its frame, and the frame-fault exit that followed
/// restated the process's status as a SIGSEGV death, which its parent then
/// reaped (#2040).
#[inline]
pub fn needs_action_on_return_to_user(process: &Process) -> bool {
    !process.is_terminated()
        && (has_deliverable_signals(process) || process.held_by_stop())
}

/// Result of signal delivery
pub enum SignalDeliveryResult {
    /// No signals were delivered
    NoAction,
    /// Signal was delivered, process state may have changed
    Delivered,
    /// Process was terminated - caller should notify parent after releasing lock
    Terminated(ParentNotification),
    /// A caught signal's frame could not be installed on the user stack. The
    /// thread is no longer runnable and its SIGSEGV exit is deferred; the
    /// caller must not return it to user mode.
    FrameFault,
    /// A fatal default action deferred its exit; the thread must not resume.
    DeferredExit,
    /// A caught signal was chosen under PROCESS_MANAGER. Its frame is written
    /// after the lock is released (`install_planned_frame`) and committed
    /// under it again (`commit_planned_frame`), E2.8.
    Handler(FramePlan),
}

/// A caught signal chosen under PROCESS_MANAGER, with what writing its frame
/// needs from the process row (E2.8, docs/plans/e2-sleepable-contexts.md
/// §5.1): the signal, its action and siginfo, the alternate stack and the
/// mask the frame records. The frame is written with no process-manager
/// lock held, through the nofault user copy, in the context the return path
/// runs in. The row is left as it is until the frame is committed.
#[derive(Clone, Copy)]
pub struct FramePlan {
    sig: u32,
    action: SignalAction,
    info: SigInfo,
    alt: AltStack,
    frame_mask: u64,
    thread_id: u64,
    /// The interrupted system call, when `action` makes it fail.
    failed: Option<FailedCall>,
}

impl FramePlan {
    /// The thread the frame is for.
    pub fn thread_id(&self) -> u64 {
        self.thread_id
    }
}

/// The plan for delivering caught `sig` with `action`, read from the row.
/// PROCESS_MANAGER held. No plan for a row with no thread.
fn plan_frame(process: &Process, sig: u32, action: &SignalAction) -> Option<FramePlan> {
    Some(FramePlan {
        sig,
        action: *action,
        info: process.signals.next_info(sig),
        alt: *process.signals.alt_stack(),
        frame_mask: process
            .signals
            .thread
            .wait_mask()
            .unwrap_or_else(|| process.signals.blocked()),
        thread_id: process.main_thread.as_ref()?.id,
        failed: process.signals.thread.call_failed_by(action),
    })
}

/// Commit a frame written for `plan`: when the row still delivers the same
/// signal with the same action, take it and enter its handler
/// (`enter_handler`), and return true; the caller then points the return
/// context at the handler. Otherwise the row changed while the frame was
/// written (a signal arrived first, or the action changed): the frame, below
/// the interrupted stack pointer, is left unused, and the signal stays
/// pending for the next return to user mode. PROCESS_MANAGER held.
pub fn commit_planned_frame(process: &mut Process, plan: &FramePlan) -> bool {
    let action = *process.signals.get_handler(plan.sig);
    let same = process.signals.next_deliverable_signal() == Some(plan.sig)
        && action.handler == plan.action.handler
        && action.flags == plan.action.flags
        && action.mask == plan.action.mask
        && action.restorer == plan.action.restorer;
    if same {
        enter_handler(process, plan.sig, &plan.action);
    }
    same
}

/// `commit_planned_frame` for the current thread, taking PROCESS_MANAGER
/// for the commit: a bounded poll on x86, a try on ARM64, whose return paths
/// run with interrupts masked. A busy lock leaves the signal pending.
pub fn commit_planned_frame_for_thread(plan: &FramePlan) -> bool {
    #[cfg(target_arch = "x86_64")]
    let guard = crate::process::poll_manager();
    #[cfg(target_arch = "aarch64")]
    let guard = crate::process::try_manager();
    let Some(mut guard) = guard else {
        return false;
    };
    guard
        .as_mut()
        .and_then(|manager| manager.find_process_by_thread_mut(plan.thread_id))
        .is_some_and(|(_, process)| commit_planned_frame(process, plan))
}

/// `commit_planned_frame` for the current thread from task context (a
/// syscall return), waiting for PROCESS_MANAGER.
pub fn commit_planned_frame_waiting(plan: &FramePlan) -> bool {
    let mut guard = crate::process::manager();
    guard
        .as_mut()
        .and_then(|manager| manager.find_process_by_thread_mut(plan.thread_id))
        .is_some_and(|(_, process)| commit_planned_frame(process, plan))
}

/// A caught signal's frame could not be written: the stack cannot hold it,
/// so the process dies as a bad user-stack access, through the deferred
/// SIGSEGV exit a kernel-mode user fault takes. No PROCESS_MANAGER needed.
pub fn planned_frame_fault(plan: &FramePlan) -> SignalDeliveryResult {
    crate::task::process_task::defer_fault_sigsegv_exit(plan.thread_id);
    crate::task::scheduler::terminate_thread(plan.thread_id);
    SignalDeliveryResult::FrameFault
}

// =============================================================================
// x86_64 Signal Delivery
// =============================================================================

/// Deliver pending signals to a process (x86_64)
///
/// Called from check_need_resched_and_switch() before returning to userspace.
///
/// # Arguments
/// * `process` - The process to deliver signals to
///
/// # Returns
/// * `SignalDeliveryResult` indicating what action was taken
///
/// IMPORTANT: If `Terminated` is returned, the caller MUST call
/// `notify_parent_of_termination_deferred` AFTER releasing the process manager lock!
#[cfg(target_arch = "x86_64")]
pub fn deliver_pending_signals(process: &mut Process) -> SignalDeliveryResult {
    // A stopped process runs no handler, and a stop is taken where its thread
    // can be held off user mode (`take_stop_locked`), not here: the next
    // scheduling point does that.
    if stop_pending_or_in_force(process) {
        crate::task::scheduler::set_resched_wanted();
        return SignalDeliveryResult::NoAction;
    }
    // Process all deliverable signals in a loop (avoids unbounded recursion)
    loop {
        // Get next deliverable signal
        let sig = match process.signals.next_deliverable_signal() {
            Some(s) => s,
            None => return SignalDeliveryResult::NoAction,
        };

        // A stop found behind ignored signals is left the same way.
        if is_default_stop(process, sig) {
            crate::task::scheduler::set_resched_wanted();
            return SignalDeliveryResult::NoAction;
        }

        // Get the handler for this signal
        let action = *process.signals.get_handler(sig);

        log::debug!(
            "Delivering signal {} ({}) to process {}, handler={:#x}",
            sig,
            signal_name(sig),
            process.id.as_u64(),
            action.handler
        );

        match action.handler {
            SIG_DFL => {
                process.signals.take(sig);
                // Default action may terminate/stop the process
                match deliver_default_action(process, sig) {
                    DeliverResult::Delivered => return SignalDeliveryResult::Delivered,
                    DeliverResult::DeferredExit => return SignalDeliveryResult::DeferredExit,
                    DeliverResult::Terminated(notification) => {
                        return SignalDeliveryResult::Terminated(notification)
                    }
                    DeliverResult::Ignored => {
                        // Continue loop to check for more signals
                    }
                }
            }
            SIG_IGN => {
                process.signals.take(sig);
                log::debug!("Signal {} ignored by process {}", sig, process.id.as_u64());
                // Signal ignored - continue loop to check for more signals
            }
            _handler_addr => {
                // A user-defined handler: its frame is written once
                // PROCESS_MANAGER is released (`install_planned_frame`).
                // Only one user handler can be delivered at a time.
                return plan_frame(process, sig, &action)
                    .map_or(SignalDeliveryResult::NoAction, SignalDeliveryResult::Handler);
            }
        }
    }
}

// =============================================================================
// ARM64 Signal Delivery
// =============================================================================

/// Deliver pending signals to a process (ARM64)
///
/// Called from check_need_resched_and_switch() before returning to userspace.
///
/// # Arguments
/// * `process` - The process to deliver signals to
///
/// # Returns
/// * `SignalDeliveryResult` indicating what action was taken
///
/// IMPORTANT: If `Terminated` is returned, the caller MUST call
/// `notify_parent_of_termination_deferred` AFTER releasing the process manager lock!
#[cfg(target_arch = "aarch64")]
pub fn deliver_pending_signals(process: &mut Process) -> SignalDeliveryResult {
    // A stopped process runs no handler, and a stop is taken where its thread
    // can be held off user mode (`take_stop_locked`), not here: the next
    // scheduling point does that.
    if stop_pending_or_in_force(process) {
        crate::task::scheduler::set_resched_wanted();
        return SignalDeliveryResult::NoAction;
    }
    // Process all deliverable signals in a loop (avoids unbounded recursion)
    loop {
        // Get next deliverable signal
        let sig = match process.signals.next_deliverable_signal() {
            Some(s) => s,
            None => return SignalDeliveryResult::NoAction,
        };

        // A stop found behind ignored signals is left the same way.
        if is_default_stop(process, sig) {
            crate::task::scheduler::set_resched_wanted();
            return SignalDeliveryResult::NoAction;
        }

        // Get the handler for this signal
        let action = *process.signals.get_handler(sig);

        log::debug!(
            "Delivering signal {} ({}) to process {}, handler={:#x}",
            sig,
            signal_name(sig),
            process.id.as_u64(),
            action.handler
        );

        match action.handler {
            SIG_DFL => {
                process.signals.take(sig);
                // Default action may terminate/stop the process
                match deliver_default_action(process, sig) {
                    DeliverResult::Delivered => return SignalDeliveryResult::Delivered,
                    DeliverResult::DeferredExit => return SignalDeliveryResult::DeferredExit,
                    DeliverResult::Terminated(notification) => {
                        return SignalDeliveryResult::Terminated(notification)
                    }
                    DeliverResult::Ignored => {
                        // Continue loop to check for more signals
                    }
                }
            }
            SIG_IGN => {
                process.signals.take(sig);
                log::debug!("Signal {} ignored by process {}", sig, process.id.as_u64());
                // Signal ignored - continue loop to check for more signals
            }
            _handler_addr => {
                // A user-defined handler: its frame is written once
                // PROCESS_MANAGER is released (`install_planned_frame`).
                // Only one user handler can be delivered at a time.
                return plan_frame(process, sig, &action)
                    .map_or(SignalDeliveryResult::NoAction, SignalDeliveryResult::Handler);
            }
        }
    }
}

// =============================================================================
// Common Signal Delivery Logic
// =============================================================================

/// Result of delivering a signal's default action
pub enum DeliverResult {
    /// Signal was delivered, process state may have changed
    Delivered,
    /// Signal was ignored or no action needed
    Ignored,
    /// Process was terminated - caller should notify parent after releasing lock
    Terminated(ParentNotification),
    DeferredExit,
}

/// A pending SIGKILL ends a stopped process: it is not held stopped.
fn sigkill_pending(process: &Process) -> bool {
    process.signals.pending() & sig_mask(SIGKILL) != 0
}

/// Whether `sig` takes its default action in `process` and that action stops
/// the process.
fn is_default_stop(process: &Process, sig: u32) -> bool {
    matches!(default_action(sig), SignalDefaultAction::Stop)
        && process.signals.get_handler(sig).is_default()
}

/// Whether a thread of `process` has a stop to act on before it returns to
/// user mode: the process is stopped, or its next deliverable signal stops
/// it. A pending SIGKILL overrides both, and an exited process is not held.
pub fn stop_pending_or_in_force(process: &Process) -> bool {
    !process.is_terminated()
        && !sigkill_pending(process)
        && (process.held_by_stop()
            || process
                .signals
                .next_deliverable_signal()
                .is_some_and(|sig| is_default_stop(process, sig)))
}

/// Raise `sig` with `info` for the thread of `process`'s row, whose
/// instruction faulted, with PROCESS_MANAGER held. Returns whether a handler
/// will run for it, or its tracer is to see it first. When neither, the caller
/// ends the process: the instruction would only fault again.
pub fn raise_fault_signal(process: &mut Process, sig: u32, info: SigInfo) -> bool {
    process.signals.raise_unavoidable(sig, info);
    process.signals.get_handler(sig).is_handler() || process.signals.is_traced()
}

/// Deliver a signal's default action
/// Returns DeliverResult indicating what action was taken
fn deliver_default_action(process: &mut Process, sig: u32) -> DeliverResult {
    let action = default_action(sig);
    if matches!(action, SignalDefaultAction::Terminate | SignalDefaultAction::CoreDump) {
        crate::trace_count!(crate::tracing::providers::teardown::TEARDOWN_ENTRY_SIGNAL);
        if let Some(thread_id) = process.main_thread.as_ref().map(|thread| thread.id()) {
            let exit_code = signal_death_exit_code(process, sig);
            // Stop the scheduler thread under PM. The row becomes waitable
            // only after the worker releases cwd/root and takes custody of
            // descriptors and mappings. Reaping hides it from the worker.
            crate::task::scheduler::terminate_thread(thread_id);
            crate::task::process_task::defer_fault_exit(thread_id, exit_code);
            return DeliverResult::DeferredExit;
        }
    }

    // Rows without a thread cannot use the thread exit worker.
    match action {
        SignalDefaultAction::Terminate | SignalDefaultAction::CoreDump => {
            let exit_code = signal_death_exit_code(process, sig);
            crate::ipc::sysv::row_dying_locked(process);
            process.terminate(exit_code);
            notify_parent_of_termination(process)
                .map_or(DeliverResult::Delivered, DeliverResult::Terminated)
        }
        // Unreached: delivery leaves a stop pending for `take_stop_locked`.
        SignalDefaultAction::Stop => DeliverResult::Ignored,
        // SIGCONT continued the process when it was generated; its default
        // action leaves nothing to do here.
        SignalDefaultAction::Continue => DeliverResult::Ignored,
        SignalDefaultAction::Ignore => {
            log::debug!(
                "Signal {} ({}) ignored (default) by process {}",
                sig,
                signal_name(sig),
                process.id.as_u64()
            );
            DeliverResult::Ignored
        }
    }
}

// =============================================================================
// x86_64 User Handler Delivery
// =============================================================================

/// The user-mode return context an x86-64 signal handler is installed into:
/// an interrupt frame's, or the syscall return frame's.
#[cfg(target_arch = "x86_64")]
#[derive(Clone, Copy)]
pub struct X86UserReturn {
    pub rip: u64,
    pub rsp: u64,
    pub rflags: u64,
}

/// x86-64 syscall return: deliver the next caught signal. A default
/// disposition is left pending for the interrupt return path; a fatal one was
/// already taken by `take_fatal_default_signal`, and the caller has already
/// held the thread for a stop (`stop_pending_or_in_force`).
#[cfg(target_arch = "x86_64")]
pub fn plan_caught_signal_on_syscall_return(process: &mut Process) -> SignalDeliveryResult {
    loop {
        let Some(sig) = process.signals.next_deliverable_signal() else {
            return SignalDeliveryResult::NoAction;
        };
        let action = *process.signals.get_handler(sig);
        match action.handler {
            SIG_DFL => {
                // A stop found behind ignored signals stays pending, with the
                // sigsuspend mask, and the next scheduling point holds the
                // thread; the caller has already held it for any other stop.
                if matches!(default_action(sig), SignalDefaultAction::Stop) {
                    crate::task::scheduler::set_resched_wanted();
                }
                return SignalDeliveryResult::NoAction;
            }
            SIG_IGN => {
                process.signals.take(sig);
            }
            _handler_addr => {
                // Written once PROCESS_MANAGER is released (E2.8).
                return plan_frame(process, sig, &action)
                    .map_or(SignalDeliveryResult::NoAction, SignalDeliveryResult::Handler);
            }
        }
    }
}

/// What delivering a caught `sig` does to the dispositions and mask once its
/// frame is installed: SA_RESETHAND resets the action to SIG_DFL on entry to
/// the handler, and the handler runs with the signal (unless SA_NODEFER) and
/// its sa_mask blocked.
///
/// Dispositions are per thread-group row here. The reset is made in the row
/// whose thread takes the signal and copied to the group's other rows before
/// the process manager is released (`mark_group_reset`).
fn enter_handler(process: &mut Process, sig: u32, action: &SignalAction) {
    process.signals.take(sig);
    process.signals.thread.begin_handler(action);
    process.signals.thread.take_wait_mask();
    if action.flags & SA_RESETHAND != 0 {
        process.signals.set_handler(sig, SignalAction::default());
        process.signals.mark_group_reset(sig);
    }
    if (action.flags & SA_NODEFER) == 0 {
        // Block this signal while handler runs (prevents recursive delivery)
        process.signals.block_signals(sig_mask(sig));
    }
    // Also block any signals specified in the handler's mask
    process.signals.block_signals(action.mask);
}

/// The si_addr a fault signal reports, for the sigcontext's fault address.
fn fault_address(sig: u32, info: &SigInfo) -> u64 {
    if sig_mask(sig) & FAULT_SIGNALS != 0 && info.code > 0 {
        info.fields[0]
    } else {
        0
    }
}

/// What installing a handler frame reads and writes: the process row, under
/// PROCESS_MANAGER (`RowTarget`), or the thread's own copies of its row's
/// signal state, without it (`LocklessTarget`).
#[cfg(target_arch = "x86_64")]
trait HandlerTarget {
    /// The alternate signal stack.
    fn alt_stack(&self) -> AltStack;
    /// The siginfo the handler is given for `sig`.
    fn info(&self, sig: u32) -> SigInfo;
    /// The signal mask the frame records, which sigreturn restores.
    fn frame_mask(&self) -> u64;
    /// The thread the handler runs on, whose x87/SSE state the frame saves.
    fn thread_id(&self) -> Option<u64>;
    /// The interrupted system call, when `action` makes it fail.
    fn failed_call(&self, action: &SignalAction) -> Option<FailedCall>;
    /// Write `bytes` to the user stack at `addr`.
    fn write(&mut self, addr: u64, bytes: &[u8]) -> Result<(), PrepareWriteError>;
    /// The frame is written: take the signal and set the handler's mask. A
    /// planned frame does this at its commit instead (`commit_planned_frame`).
    fn frame_installed(&mut self, sig: u32, action: &SignalAction);
}

/// A plan made under PROCESS_MANAGER (`FramePlan`), for a frame written after
/// the lock is released, with the nofault copy through this CPU's page
/// tables, which are the thread's. Entering the handler waits for the commit
/// (`commit_planned_frame`).
#[cfg(target_arch = "x86_64")]
struct PlanTarget<'a> {
    plan: &'a FramePlan,
}

#[cfg(target_arch = "x86_64")]
impl HandlerTarget for PlanTarget<'_> {
    fn alt_stack(&self) -> AltStack {
        self.plan.alt
    }

    fn info(&self, _sig: u32) -> SigInfo {
        self.plan.info
    }

    fn frame_mask(&self) -> u64 {
        self.plan.frame_mask
    }

    fn thread_id(&self) -> Option<u64> {
        Some(self.plan.thread_id)
    }

    fn failed_call(&self, _action: &SignalAction) -> Option<FailedCall> {
        self.plan.failed
    }

    fn write(&mut self, addr: u64, bytes: &[u8]) -> Result<(), PrepareWriteError> {
        write_frame_bytes(addr, bytes)
    }

    fn frame_installed(&mut self, _sig: u32, _action: &SignalAction) {}
}

/// Write `bytes` of a signal frame at user address `addr`: with the user
/// copy, whose faults may sleep, in a context that may park (E2.9), and with
/// the nofault copy otherwise (E2.8). A fault the address space resolves
/// without waiting -- the stack's copy-on-write, a first touch -- goes ahead
/// inside either copy. When
/// the copy stops, each page of the range is classified under the mapping
/// lock, tried and not waited for: a page in no writable mapping, or a
/// stack page the stack cannot grow to, is a frame the stack cannot hold
/// (`Fault`, the process dies of SIGSEGV); a page the stack can grow to is
/// grown here, under the page-table lock; another page could not be reached
/// without waiting, and the copy is tried once more, the signal staying
/// pending if it stops again (`Retry`). This is the failure handling of the
/// table copy it replaces (`anon_map::prepare_write`, before E2.8).
fn write_frame_bytes(addr: u64, bytes: &[u8]) -> Result<(), PrepareWriteError> {
    if !crate::memory::layout::is_valid_user_range(addr, bytes.len()) {
        return Err(PrepareWriteError::Fault);
    }
    // In task context (the return-to-user continuation, a syscall return) the
    // copy's faults may sleep and restart (E2.9): an absent stack page, a
    // mapping lock held by a munmap. A copy that stops anyway is classified
    // below, as a nofault copy's is.
    let copied = if crate::task::park::context() == crate::task::park::ParkContext::Sleepable {
        crate::syscall::userptr::write_user_bytes(addr, bytes.as_ptr(), bytes.len())
    } else {
        crate::syscall::userptr::write_user_bytes_nofault(addr, bytes.as_ptr(), bytes.len())
    };
    if copied.is_ok() {
        return Ok(());
    }
    let Some(space) = crate::memory::address_space::current_for_fault() else {
        return Err(PrepareWriteError::Fault);
    };
    {
        let Some(mapping) = space.fault_mapping() else {
            return Err(PrepareWriteError::Retry);
        };
        let end = addr.saturating_add(bytes.len() as u64);
        let mut at = addr & !4095;
        while at < end {
            let vma = mapping
                .vmas
                .iter()
                .find(|vma| vma.start.as_u64() <= at && at < vma.end.as_u64());
            match vma {
                Some(vma) if !vma.prot.contains(crate::memory::vma::Protection::WRITE) => {
                    return Err(PrepareWriteError::Fault);
                }
                Some(_) => {}
                // Only grow below the recorded bottom; an absent page above
                // it may have been unmapped and is not brought back.
                None if crate::memory::layout::is_user_stack_address(at) => {
                    let mut tables = space.tables();
                    match crate::process::limits::grow_user_stack(&mapping, &mut tables, at, false) {
                        Lookup::Resolved => {}
                        Lookup::NoMemory => return Err(PrepareWriteError::Retry),
                        _ => return Err(PrepareWriteError::Fault),
                    }
                }
                None => return Err(PrepareWriteError::Fault),
            }
            at += 4096;
        }
    }
    crate::syscall::userptr::write_user_bytes_nofault(addr, bytes.as_ptr(), bytes.len())
        .map_err(|_| PrepareWriteError::Retry)
}

/// The current thread's own signal state (`ThreadSignals::mirror`), for a
/// timer's signal, with the siginfo that goes with it and the alternate
/// stack read from the mirror beforehand. The frame is written with this CPU
/// on the thread's page tables, and a write that would fault is refused
/// rather than resolved.
#[cfg(target_arch = "x86_64")]
struct LocklessTarget<'a> {
    signals: &'a ThreadSignals,
    thread_id: u64,
    info: SigInfo,
    alt: AltStack,
}

#[cfg(target_arch = "x86_64")]
impl HandlerTarget for LocklessTarget<'_> {
    fn alt_stack(&self) -> AltStack {
        self.alt
    }

    fn info(&self, _sig: u32) -> SigInfo {
        self.info
    }

    fn frame_mask(&self) -> u64 {
        self.signals
            .wait_mask()
            .unwrap_or_else(|| self.signals.blocked.load(core::sync::atomic::Ordering::Relaxed))
    }

    fn thread_id(&self) -> Option<u64> {
        Some(self.thread_id)
    }

    fn failed_call(&self, action: &SignalAction) -> Option<FailedCall> {
        self.signals.call_failed_by(action)
    }

    fn write(&mut self, addr: u64, bytes: &[u8]) -> Result<(), PrepareWriteError> {
        crate::syscall::userptr::write_user_bytes_nofault(addr, bytes.as_ptr(), bytes.len())
            .map_err(|_| PrepareWriteError::Retry)
    }

    fn frame_installed(&mut self, sig: u32, action: &SignalAction) {
        use core::sync::atomic::Ordering;
        self.signals.begin_handler(action);
        self.signals.take_wait_mask();
        let mut mask = action.mask;
        if (action.flags & SA_NODEFER) == 0 {
            mask |= sig_mask(sig);
        }
        self.signals
            .blocked
            .fetch_or(mask & !UNCATCHABLE_SIGNALS, Ordering::Relaxed);
    }
}

/// Deliver a due timer signal -- an interval timer's, or a POSIX timer's --
/// or a standard signal kill or tgkill generated without PROCESS_MANAGER
/// (`ThreadSignals::sent`) to its user handler on the way back to Ring 3,
/// from the current thread's own signal state and without PROCESS_MANAGER,
/// so a CPU that stopped while holding that lock does not hold the handler up
/// (#1635, #1650). Returns whether it did. It declines, leaving the signal
/// due, whenever the process-manager path is needed: the row holds a pending
/// signal or a stop, more than one such signal is due, the action is a
/// default one or SA_RESETHAND, the dispositions are being rewritten, the
/// timer table is busy, or the frame cannot be written without a fault
/// resolved.
#[cfg(target_arch = "x86_64")]
fn deliver_timer_signal_lockless(
    thread_id: u64,
    signals: &ThreadSignals,
    timers: Option<&super::IntervalTimers>,
    user_return: &mut X86UserReturn,
    saved_regs: &mut crate::task::process_context::SavedRegisters,
) -> bool {
    use core::sync::atomic::Ordering;
    let mirror = &signals.mirror;
    if mirror.pending() != 0
        || mirror.job_stopped()
        || mirror.traced()
        || signals.posix_retry.load(Ordering::Acquire)
    {
        return false;
    }
    let ignored = mirror.ignored();
    let blocked = signals.blocked.load(Ordering::Relaxed);
    let itimer = signals.timer_pending.load(Ordering::Acquire) & !ignored & !blocked;
    let posix = signals.posix_pending.load(Ordering::Acquire) & !ignored & !blocked;
    let sent = signals.sent.load(Ordering::Acquire) & !ignored & !blocked;
    if (itimer | posix | sent).count_ones() != 1 || [itimer, posix, sent].iter().filter(|&&due| due != 0).count() != 1 {
        return false;
    }
    let sig = (itimer | posix | sent).trailing_zeros() + 1;
    let bit = sig_mask(sig);
    let (Some(action), Some(alt)) = (mirror.action(sig), mirror.alt_stack()) else {
        return false;
    };
    if !action.is_handler() || action.flags & SA_RESETHAND != 0 {
        return false;
    }

    if sent != 0 {
        let Some((info, process)) = signals.take_sent(sig) else {
            return false;
        };
        let mut target = LocklessTarget { signals, thread_id, info, alt };
        let installed =
            install_user_handler_x86_64(&mut target, user_return, saved_regs, sig, action.handler, &action);
        if installed.is_ok() {
            crate::arch_impl::x86_64::fpu::reset_current();
        }
        if installed.is_err() {
            signals.restore_sent(sig, &info, process);
            return false;
        }
        return true;
    }

    if itimer != 0 {
        if signals.timer_pending.fetch_and(!bit, Ordering::AcqRel) & bit == 0 {
            return false;
        }
        let mut target = LocklessTarget { signals, thread_id, info: SigInfo::kernel(), alt };
        let installed =
            install_user_handler_x86_64(&mut target, user_return, saved_regs, sig, action.handler, &action);
        if installed.is_ok() {
            crate::arch_impl::x86_64::fpu::reset_current();
        }
        if installed.is_err() {
            signals.timer_pending.fetch_or(bit, Ordering::AcqRel);
            return false;
        }
        return true;
    }

    // The claim holds the process's timer table until the frame is written,
    // so a timer_delete or timer_settime in a sibling thread waits for the
    // outcome; a claim dropped undelivered leaves the signal due for the
    // process-manager path, as if it had never been claimed.
    let Some(claim) = timers.and_then(|timers| timers.posix.try_claim_due(signals, bit)) else {
        return false;
    };
    if claim.sig() != sig {
        return false;
    }
    let mut target = LocklessTarget { signals, thread_id, info: claim.info(), alt };
    let installed =
        install_user_handler_x86_64(&mut target, user_return, saved_regs, sig, action.handler, &action);
    if installed.is_ok() {
        crate::arch_impl::x86_64::fpu::reset_current();
    }
    if installed.is_err() {
        return false;
    }
    claim.commit();
    true
}

/// `deliver_timer_signal_lockless` for current thread `thread_id`, on its
/// return to Ring 3 at `user_return` with `saved_regs`, writing the frame
/// through the thread's own page tables. It declines for a thread with no
/// cached root, a deferred SIGKILL or a CPU-limit signal pending: those are
/// the process-manager path's.
#[cfg(target_arch = "x86_64")]
pub fn deliver_current_timer_signal_lockless(
    thread_id: u64,
    user_return: &mut X86UserReturn,
    saved_regs: &mut crate::task::process_context::SavedRegisters,
) -> bool {
    deliver_current_lockless(thread_id, user_return, saved_regs, true)
}

/// `deliver_current_timer_signal_lockless`; with `claim_posix` false it
/// declines a POSIX timer's signal, whose claim tries the process's timer
/// table lock, and so takes no lock at all.
#[cfg(target_arch = "x86_64")]
fn deliver_current_lockless(
    thread_id: u64,
    user_return: &mut X86UserReturn,
    saved_regs: &mut crate::task::process_context::SavedRegisters,
    claim_posix: bool,
) -> bool {
    let Some(thread) = crate::per_cpu::current_thread() else {
        return false;
    };
    if thread.id != thread_id
        || thread.cached_ttbr0 == 0
        || thread.signals.breakpoint.is_pending()
        || thread.kill_pending()
        || thread
            .resource_limits
            .as_ref()
            .is_some_and(|limits| limits.has_pending_cpu_signals())
    {
        return false;
    }
    let root = thread.cached_ttbr0;
    unsafe {
        use x86_64::registers::control::{Cr3, Cr3Flags};
        use x86_64::structures::paging::PhysFrame;
        use x86_64::PhysAddr;
        if Cr3::read().0.start_address().as_u64() != root & !0xfff {
            crate::memory::tlb::note_root_load(root);
            Cr3::write(
                PhysFrame::containing_address(PhysAddr::new(root)),
                Cr3Flags::empty(),
            );
        }
    }
    deliver_timer_signal_lockless(
        thread_id,
        &thread.signals,
        thread.signal_timers.as_deref().filter(|_| claim_posix),
        user_return,
        saved_regs,
    )
}

/// `deliver_current_timer_signal_lockless` on a syscall return: the handler
/// frame is installed from, and the return is rewritten in, the syscall frame.
/// A POSIX timer's signal is left to the process-manager path that follows
/// (`syscall::handler`'s `deliver_signals_on_syscall_return`): claiming it
/// tries the process's timer table lock, and the syscall return takes none
/// whose fallback is not direct.
#[cfg(target_arch = "x86_64")]
pub fn deliver_timer_signal_on_syscall_return(
    thread_id: u64,
    frame: &mut crate::syscall::handler::SyscallFrame,
) -> bool {
    let mut user_return = X86UserReturn {
        rip: frame.rip,
        rsp: frame.rsp,
        rflags: frame.rflags,
    };
    let mut regs = crate::task::process_context::SavedRegisters {
        rax: frame.rax,
        rbx: frame.rbx,
        rcx: frame.rcx,
        rdx: frame.rdx,
        rsi: frame.rsi,
        rdi: frame.rdi,
        rbp: frame.rbp,
        r8: frame.r8,
        r9: frame.r9,
        r10: frame.r10,
        r11: frame.r11,
        r12: frame.r12,
        r13: frame.r13,
        r14: frame.r14,
        r15: frame.r15,
    };
    if !deliver_current_lockless(thread_id, &mut user_return, &mut regs, false) {
        return false;
    }
    frame.rip = user_return.rip;
    frame.rsp = user_return.rsp;
    frame.rflags = user_return.rflags;
    frame.rax = regs.rax;
    frame.rbx = regs.rbx;
    frame.rcx = regs.rcx;
    frame.rdx = regs.rdx;
    frame.rsi = regs.rsi;
    frame.rdi = regs.rdi;
    frame.rbp = regs.rbp;
    frame.r8 = regs.r8;
    frame.r9 = regs.r9;
    frame.r10 = regs.r10;
    frame.r11 = regs.r11;
    frame.r12 = regs.r12;
    frame.r13 = regs.r13;
    frame.r14 = regs.r14;
    frame.r15 = regs.r15;
    true
}

/// Write the frame for `plan`, chosen under PROCESS_MANAGER, on the user
/// stack, and point `user_return` and `saved_regs` at the handler. No
/// process-manager lock is held (E2.8): the frame goes through the nofault
/// copy (`write_frame_bytes`). The caller passes copies of its return context
/// and applies them, and resets the FP state for the handler
/// (`fpu::reset_current`), only once the frame is committed
/// (`commit_planned_frame`).
#[cfg(target_arch = "x86_64")]
pub(crate) fn install_planned_frame(
    plan: &FramePlan,
    user_return: &mut X86UserReturn,
    saved_regs: &mut crate::task::process_context::SavedRegisters,
) -> Result<(), PrepareWriteError> {
    install_user_handler_x86_64(
        &mut PlanTarget { plan },
        user_return,
        saved_regs,
        plan.sig,
        plan.action.handler,
        &plan.action,
    )
}

/// Write the frame of a handler for `sig` on the user stack, and point
/// `user_return` and `saved_regs` at the handler, called as
/// `handler(sig, &frame.info, &frame.uc)` (sigaction(2), SA_SIGINFO). The
/// frame goes below the interrupted code's red zone, or at the top of the
/// alternate stack when SA_ONSTACK asks for it and the thread is not already
/// there (sigaltstack(2)). Above it are the return trampoline, for an action
/// without a restorer, and the x87 and vector state
/// (`xstate_layout::signal_placement`).
///
/// No PROCESS_MANAGER is held, and nothing is allocated. On an error the
/// return context is as it was: `Fault` when no stack can hold the frame,
/// and `Retry` when the signal is to stay pending. The caller resets the FP
/// state for the handler (`fpu::reset_current`).
#[cfg(target_arch = "x86_64")]
fn install_user_handler_x86_64(
    target: &mut impl HandlerTarget,
    user_return: &mut X86UserReturn,
    saved_regs: &mut crate::task::process_context::SavedRegisters,
    sig: u32,
    handler_addr: u64,
    action: &SignalAction,
) -> Result<(), PrepareWriteError> {
    use crate::arch_impl::x86_64::{fpu, xstate_layout};

    // IRETQ to a non-canonical address faults in the kernel, not in the
    // handler (Intel SDM vol. 2, IRET).
    if x86_64::VirtAddr::try_new(handler_addr).is_err() {
        return Err(PrepareWriteError::Fault);
    }
    let Some(thread_id) = target.thread_id() else {
        return Err(PrepareWriteError::Retry);
    };

    let sp = user_return.rsp;
    let alt = target.alt_stack();
    let alt_top = alt.base.saturating_add(alt.size as u64);
    let use_alt_stack = action.flags & SA_ONSTACK != 0
        && alt.flags & SS_DISABLE == 0
        && alt.size > 0
        && !alt.contains_sp(sp);
    let use_restorer = action.flags & SA_RESTORER != 0 && action.restorer != 0;
    let image_size = fpu::frame_size();
    let place = xstate_layout::signal_placement(
        sp,
        alt.base,
        alt_top,
        use_alt_stack,
        image_size as u64,
        SignalFrame::SIZE as u64,
        (!use_restorer).then_some(super::trampoline::SIGNAL_TRAMPOLINE_SIZE as u64),
    )
    .ok_or(PrepareWriteError::Fault)?;
    let fp_addr = place.image;
    let length = (fp_addr - place.rsp) as usize + image_size;
    if !crate::memory::layout::is_valid_user_range(place.rsp, length) {
        return Err(PrepareWriteError::Fault);
    }

    let info = target.info(sig);
    let frame_mask = target.frame_mask();
    let (rip, rax) = FailedCall::resume(target.failed_call(action), user_return.rip, saved_regs.rax);
    let frame = SignalFrame {
        return_address: place.trampoline.unwrap_or(action.restorer),
        uc: UContext {
            uc_flags: if image_size == xstate_layout::LEGACY_SIZE { 0 } else { UC_BREENIX_XSTATE_V1 },
            uc_link: 0,
            uc_stack: alt.stack_t(sp),
            uc_mcontext: SigContext {
                r8: saved_regs.r8,
                r9: saved_regs.r9,
                r10: saved_regs.r10,
                r11: saved_regs.r11,
                r12: saved_regs.r12,
                r13: saved_regs.r13,
                r14: saved_regs.r14,
                r15: saved_regs.r15,
                rdi: saved_regs.rdi,
                rsi: saved_regs.rsi,
                rbp: saved_regs.rbp,
                rbx: saved_regs.rbx,
                rdx: saved_regs.rdx,
                rax,
                rcx: saved_regs.rcx,
                rsp: sp,
                rip,
                eflags: user_return.rflags,
                cs: crate::gdt::user_code_selector().0,
                gs: 0,
                fs: 0,
                ss: crate::gdt::user_data_selector().0,
                err: info.trap.error,
                trapno: info.trap.number,
                oldmask: frame_mask,
                cr2: fault_address(sig, &info),
                fpstate: fp_addr,
                reserved: [0; 8],
            },
            uc_sigmask: frame_mask,
        },
        info: info.to_linux(sig),
    };

    // From the top down, the way the stack grows.
    fpu::export_signal(thread_id, |image| target.write(fp_addr, image))
        .unwrap_or(Err(PrepareWriteError::Retry))?;
    if let Some(addr) = place.trampoline {
        target.write(addr, &super::trampoline::SIGNAL_TRAMPOLINE)?;
    }
    // SAFETY: SignalFrame is repr(C) plain data with no padding (types.rs
    // checks each size against its fields), and each field is initialized.
    let bytes = unsafe {
        core::slice::from_raw_parts(core::ptr::addr_of!(frame) as *const u8, SignalFrame::SIZE)
    };
    target.write(place.rsp, bytes)?;
    target.frame_installed(sig, action);

    // System V x86-64 psABI 3.2: the first three arguments are in RDI, RSI,
    // and RDX, AL counts the vector registers a call with a variable argument
    // list uses, and DF is clear on entry to a function. TF and RF belong to
    // the interrupted instruction (Intel SDM vol. 3, 18.3), not the handler's.
    const DF: u64 = 1 << 10;
    const TF: u64 = 1 << 8;
    const RF: u64 = 1 << 16;
    user_return.rip = handler_addr;
    user_return.rsp = place.rsp;
    user_return.rflags &= !(DF | TF | RF);
    saved_regs.rdi = u64::from(sig);
    saved_regs.rsi = place.rsp + core::mem::offset_of!(SignalFrame, info) as u64;
    saved_regs.rdx = place.rsp + core::mem::offset_of!(SignalFrame, uc) as u64;
    saved_regs.rax = 0;
    Ok(())
}

// =============================================================================
// ARM64 User Handler Delivery
// =============================================================================

/// Set up user stack and registers to call a user-defined signal handler (ARM64)
///
/// This modifies the exception frame so that when we return to userspace,
/// we jump to the signal handler instead of the interrupted code.
///
/// The frame is Linux's: the handler is called as
/// `handler(sig, &frame.info, &frame.uc)` with SP at the frame, X30 at the
/// restorer (or the trampoline written to the stack) and X29 at a frame
/// record holding the interrupted X29 and X30. The context saves the
/// FP/SIMD registers, v0-v31 with FPSR and FPCR, which the handler starts
/// with, as on Linux.
///
/// The frame is written from `plan`, chosen under PROCESS_MANAGER, with no
/// process-manager lock held (E2.8), through the nofault copy
/// (`write_frame_bytes`). The return context's changes come back as an
/// `ArmHandlerEntry`, which the caller applies (`apply_planned_frame`) only
/// once the frame is committed (`commit_planned_frame`).
#[cfg(target_arch = "aarch64")]
pub(crate) fn install_planned_frame(
    plan: &FramePlan,
    saved_regs: &crate::task::process_context::SavedRegisters,
) -> Result<ArmHandlerEntry, PrepareWriteError> {
    let (sig, action, handler_addr) = (plan.sig, &plan.action, plan.action.handler);
    // On ARM64, user SP is in SP_EL0, which we save in saved_regs.sp
    let original_sp = saved_regs.sp;

    // Check if we should use the alternate signal stack
    // SA_ONSTACK flag means use alt stack if one is configured and enabled
    // A handler interrupting code already on the alternate stack nests below
    // it there, as one without SA_ONSTACK does on any stack.
    let use_alt_stack = (action.flags & SA_ONSTACK) != 0
        && (plan.alt.flags & super::constants::SS_DISABLE as u32) == 0
        && plan.alt.size > 0
        && !plan.alt.contains_sp(original_sp);

    let top = if use_alt_stack {
        // Use alternate stack - stack grows down, so start at top (base + size)
        match plan.alt.base.checked_add(plan.alt.size as u64) {
            Some(alt_top) => alt_top,
            None => return Err(PrepareWriteError::Fault),
        }
    } else {
        original_sp
    };

    // The caller's restorer (SA_RESTORER), or the page that sigaction made for
    // a handler without one. Only if it could make none is the trampoline
    // written to the stack, which works when the stack is executable.
    let (below, trampoline_addr) = if action.restorer != 0 {
        (top, None)
    } else {
        let size = super::trampoline::SIGNAL_TRAMPOLINE_SIZE as u64;
        let Some(addr) = top.checked_sub(size) else {
            return Err(PrepareWriteError::Fault);
        };
        let addr = addr & !0xF;
        (addr, Some(addr))
    };
    let Some(frame_sp) = below
        .checked_sub(SignalFrame::SIZE as u64)
        .map(|base| base & !0xF)
    else {
        return Err(PrepareWriteError::Fault);
    };
    // A frame on the alternate stack, first or nested, must fit on it.
    let alt = &plan.alt;
    if (use_alt_stack || alt.contains_sp(original_sp))
        && (!alt.contains_sp(frame_sp)
            || alt.base.checked_add(alt.size as u64).is_none_or(|end| top > end))
    {
        return Err(PrepareWriteError::Fault);
    }
    let return_addr = trampoline_addr.unwrap_or(action.restorer);

    let info = plan.info;
    let blocked = plan.frame_mask;
    let (pc, x0) = FailedCall::resume(plan.failed, saved_regs.elr, saved_regs.x0);
    let regs = [
        x0,
        saved_regs.x1,
        saved_regs.x2,
        saved_regs.x3,
        saved_regs.x4,
        saved_regs.x5,
        saved_regs.x6,
        saved_regs.x7,
        saved_regs.x8,
        saved_regs.x9,
        saved_regs.x10,
        saved_regs.x11,
        saved_regs.x12,
        saved_regs.x13,
        saved_regs.x14,
        saved_regs.x15,
        saved_regs.x16,
        saved_regs.x17,
        saved_regs.x18,
        saved_regs.x19,
        saved_regs.x20,
        saved_regs.x21,
        saved_regs.x22,
        saved_regs.x23,
        saved_regs.x24,
        saved_regs.x25,
        saved_regs.x26,
        saved_regs.x27,
        saved_regs.x28,
        saved_regs.x29,
        saved_regs.x30,
    ];

    let mut signal_frame = SignalFrame {
        info: info.to_linux(sig),
        uc: UContext {
            uc_flags: 0,
            uc_link: 0,
            uc_stack: plan.alt.stack_t(original_sp),
            uc_sigmask: blocked,
            unused: [0; 120],
            _pad: 0,
            uc_mcontext: SigContext {
                fault_address: fault_address(sig, &info),
                regs,
                sp: original_sp,
                pc,
                pstate: saved_regs.spsr,
                _pad: 0,
                reserved: SigContextReserved([0; 4096]),
            },
        },
        frame_record: [saved_regs.x29, saved_regs.x30],
    };
    // The FP/SIMD record, for a fault the ESR record, then the empty record
    // (the zeroed bytes after them) that ends the list.
    let mut fpsimd = FpsimdContext {
        magic: FpsimdContext::MAGIC,
        size: FpsimdContext::SIZE,
        fpsr: 0,
        fpcr: 0,
        vregs: [0; 32],
    };
    crate::arch_impl::aarch64::fpsimd::save(&mut fpsimd);
    let reserved = signal_frame.uc.uc_mcontext.reserved.0.as_mut_ptr();
    // SAFETY: the reserved area is 16-byte aligned and larger than both
    // records, which are repr(C) plain data with no padding, and the second
    // starts at a multiple of 16 bytes.
    unsafe {
        core::ptr::write(reserved as *mut FpsimdContext, fpsimd);
        if info.trap.error != 0 {
            core::ptr::write(
                reserved.add(FpsimdContext::SIZE as usize) as *mut EsrContext,
                EsrContext {
                    magic: EsrContext::MAGIC,
                    size: EsrContext::SIZE,
                    esr: info.trap.error,
                },
            );
        }
    }

    if let Some(addr) = trampoline_addr {
        write_frame_bytes(addr, &super::trampoline::SIGNAL_TRAMPOLINE)?;
    }
    // SignalFrame is repr(C) plain data with no padding (types.rs checks each
    // size against its fields), and each field is initialized.
    let bytes = unsafe {
        core::slice::from_raw_parts(
            core::ptr::addr_of!(signal_frame) as *const u8,
            SignalFrame::SIZE,
        )
    };
    write_frame_bytes(frame_sp, bytes)?;

    let info_addr = frame_sp + core::mem::offset_of!(SignalFrame, info) as u64;
    let uc_addr = frame_sp + core::mem::offset_of!(SignalFrame, uc) as u64;
    let record_addr = frame_sp + core::mem::offset_of!(SignalFrame, frame_record) as u64;

    log::debug!(
        "Signal {} delivered to handler at {:#x}{}, SP={:#x}->{:#x}, return={:#x}",
        sig,
        handler_addr,
        if use_alt_stack { " on ALTERNATE STACK" } else { "" },
        original_sp,
        frame_sp,
        return_addr
    );

    // When the handler returns (via RET instruction), it jumps to x30; the
    // actual SP_EL0 update happens on exception return.
    // void handler(int signum, siginfo_t *info, void *ucontext)
    Ok(ArmHandlerEntry {
        elr: handler_addr,
        x30: return_addr,
        x29: record_addr,
        sp: frame_sp,
        args: [sig as u64, info_addr, uc_addr],
    })
}

/// The return context a committed ARM64 signal frame enters its handler with.
#[cfg(target_arch = "aarch64")]
pub struct ArmHandlerEntry {
    elr: u64,
    x30: u64,
    x29: u64,
    sp: u64,
    args: [u64; 3],
}

/// Point the exception return at the handler of a committed frame.
#[cfg(target_arch = "aarch64")]
pub fn apply_planned_frame(
    entry: &ArmHandlerEntry,
    exception_frame: &mut crate::arch_impl::aarch64::exception_frame::Aarch64ExceptionFrame,
    saved_regs: &mut crate::task::process_context::SavedRegisters,
) {
    exception_frame.elr = entry.elr;
    saved_regs.elr = entry.elr;
    exception_frame.x30 = entry.x30;
    saved_regs.x30 = entry.x30;
    exception_frame.x29 = entry.x29;
    saved_regs.x29 = entry.x29;
    saved_regs.sp = entry.sp;
    exception_frame.x0 = entry.args[0];
    exception_frame.x1 = entry.args[1];
    exception_frame.x2 = entry.args[2];
    saved_regs.x0 = entry.args[0];
    saved_regs.x1 = entry.args[1];
    saved_regs.x2 = entry.args[2];
}

// =============================================================================
// Parent Notification (Architecture-Independent)
// =============================================================================

/// Store information about parent notification that needs to happen after lock is released
///
/// This is used to defer parent notification until after the process manager lock is released,
/// avoiding deadlocks when signal delivery happens while the manager lock is held.
pub struct ParentNotification {
    pub parent_pid: crate::process::ProcessId,
    pub child_pid: crate::process::ProcessId,
}

/// A child's stop or continue that its parent has to be told about: SIGCHLD,
/// unless the parent's SIGCHLD action has SA_NOCLDSTOP, and a wake for a
/// parent waiting in waitpid or waitid.
#[derive(Debug, Clone, Copy)]
pub struct JobNotification {
    pub parent_pid: ProcessId,
    pub child_pid: ProcessId,
}

/// Tell the parent of a stop or continue, with the process-manager lock held
/// by the caller. The wake takes the scheduler lock, in the PM-then-scheduler
/// order signal delivery uses, and writes no serial output: a stop can be
/// reported from an interrupt return (`hold_stopped_thread_on_interrupt_return`),
/// with the try-locked guard that path already holds.
pub fn notify_parent_of_job_change_locked(
    manager: &mut ProcessManager,
    notification: &JobNotification,
) {
    // A parent that traces the child hears of the stop from its thread alone.
    if manager.traces(notification.parent_pid, notification.child_pid) {
        return;
    }
    let info = manager.get_process(notification.child_pid).and_then(|child| {
        let (code, status) = match child.job.report? {
            JobReport::Stopped(sig) => (CLD_STOPPED, sig as i32),
            JobReport::Continued => (CLD_CONTINUED, SIGCONT as i32),
        };
        Some(SigInfo::child(code, child.id.as_u64() as u32, child.cred.uid, status))
    });
    let notify = manager.get_process(notification.parent_pid)
        .is_some_and(|p| p.signals.get_handler(SIGCHLD).flags & SA_NOCLDSTOP == 0);
    let signal_wake = if notify {
        manager.queue_process_signal(notification.parent_pid, SIGCHLD, info.unwrap_or_else(SigInfo::kernel))
    } else { None };
    let Some(parent) = manager.get_process_mut(notification.parent_pid) else { return; };
    let signal_eligible = parent.signals.has_deliverable_signals();
    let parent_tid = parent.main_thread.as_ref().map(|thread| thread.id);
    // waitpid always, in whichever threads of the parent wait: the child is
    // the process's. A signal wait when the SIGCHLD is deliverable.
    if let Some(group) = manager.thread_group_of(notification.parent_pid) {
        for thread in manager.group_rows(group).filter_map(|row| row.main_thread.as_ref()) {
            crate::task::scheduler::wake_for_child_exit(thread.id);
        }
    }
    if let Some(parent_tid) = parent_tid.filter(|_| signal_eligible) {
        crate::task::scheduler::wake_for_signal(parent_tid, false);
    }
    if let Some(tid) = signal_wake {
        crate::task::scheduler::wake_for_signal(tid, true);
    }
}

/// Mark `row` as stopped by `sig`, with PM held: its thread is held on its way
/// to user mode, or tells its tracer there, and a pending SIGCONT is discarded.
fn mark_stopped(row: &mut Process, sig: u32) {
    row.job.stopped = Some(sig);
    row.signals.thread.mirror.set_job_stopped(row.held_by_stop());
    if let Some(trace) = row.trace.as_mut() {
        trace.process_stopped();
        row.note_trace();
    }
    row.signals.thread.return_work.store(true, core::sync::atomic::Ordering::Release);
    row.signals.clear_pending(SIGCONT);
}

/// Give `thread`, a row not yet published, the stop its creator is under.
/// A stop signal stops the process, not a thread (POSIX 2.4.3), and its creator
/// can still be in clone when that happens. The creator is live and its row
/// carries any stop of the process, so what holds the creator holds the new
/// thread too, before it runs any user code. PM is held from here until the
/// row is published, so a later stop or SIGCONT finds the row in its group.
pub fn inherit_stop(thread: &mut Process, creator: &Process) {
    if let Some(sig) = creator.job.stopped {
        mark_stopped(thread, sig);
    }
}

/// Stop `pid`'s process for stop signal `sig`, with PM held: every row of its
/// thread group is stopped, a pending SIGCONT is discarded, and a thread
/// waiting on no CPU to resume in user mode is parked at once. A thread
/// running on another CPU is sent there to a scheduling point, where it is
/// held; one waiting in a syscall is held at that syscall's return, and its
/// wait goes on meanwhile. The parent is told once no thread can still be
/// running in user mode. `caller_tid` is the thread taking the stop, which is
/// in the kernel and is held before it returns to user mode.
fn stop_thread_group(
    manager: &mut ProcessManager,
    pid: ProcessId,
    sig: u32,
    caller_tid: Option<u64>,
) {
    let Some(group) = manager.thread_group_of(pid) else {
        return;
    };
    // x86_64: each thread under the lock of the CPU that owns it (#1649).
    #[cfg(target_arch = "x86_64")]
    for row in manager.group_rows_mut(group) {
        mark_stopped(row, sig);
        let Some(thread_id) = row.main_thread.as_ref().map(|thread| thread.id) else {
            continue;
        };
        if row.signals.is_traced() {
            continue;
        }
        if crate::task::scheduler::park_for_stop(thread_id, Some(thread_id) == caller_tid) {
            row.job.parked = true;
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    crate::task::scheduler::with_scheduler(|scheduler| {
        for row in manager.group_rows_mut(group) {
            mark_stopped(row, sig);
            let Some(thread_id) = row.main_thread.as_ref().map(|thread| thread.id) else {
                continue;
            };
            if row.signals.is_traced() {
                continue;
            }
            if scheduler.block_ready_user_thread(thread_id) {
                row.job.parked = true;
            } else if Some(thread_id) != caller_tid {
                scheduler.kick_thread(thread_id);
            }
        }
    });
    wake_traced(manager, group);
    if let Some(leader) = manager.get_process_mut(ProcessId::new(group)) {
        // The stop replaces a continue the parent has not waited for.
        leader.job.report = None;
        leader.job.report_owed = true;
    }
    complete_stop_report(manager, group, caller_tid);
}

/// Wake the traced threads of `group` that have something to tell: they do that
/// on their way to user mode, so their waits end. PM is held, and the scheduler
/// lock is not.
fn wake_traced(manager: &ProcessManager, group: u64) {
    if !crate::process::ptrace::any() {
        return;
    }
    let owes = |row: &&Process| row.trace.as_ref().is_some_and(|trace| trace.owes_stop());
    for thread in manager.group_rows(group).filter(owes).filter_map(|row| row.main_thread.as_ref()) {
        crate::task::scheduler::wake_for_signal(thread.id, true);
    }
}

/// The thread of `pid`'s row is held in a stop for its tracer, which may be the
/// last that its process's stop waited for. PM is held.
pub fn note_thread_held(manager: &mut ProcessManager, pid: ProcessId) {
    if let Some(group) = manager.thread_group_of(pid) {
        complete_stop_report(manager, group, None);
    }
}

/// The signal that stopped thread group `group`, while it is stopped. Every
/// thread still running or able to run is marked, by the stop
/// (`stop_thread_group`) or by its creator's mark (`inherit_stop`).
fn group_stop(manager: &ProcessManager, group: u64) -> Option<u32> {
    manager.group_rows(group).find_map(|row| row.job.stopped)
}

/// Report thread group `group`'s stop to its parent once no thread of it can
/// still be running in user mode: each is blocked, terminated, or
/// `caller_tid`, which is in the kernel and is held before it returns. Called
/// where a stop is taken and wherever one of the group's threads is held.
fn complete_stop_report(manager: &mut ProcessManager, group: u64, caller_tid: Option<u64>) {
    let leader = ProcessId::new(group);
    if !manager
        .get_process(leader)
        .is_some_and(|row| row.job.report_owed)
    {
        return;
    }
    #[cfg(target_arch = "x86_64")]
    let quiescent = manager.group_rows(group).all(|row| {
        row.main_thread.as_ref().is_none_or(|thread| {
            Some(thread.id) == caller_tid || !crate::task::scheduler::thread_may_run(thread.id)
        })
    });
    #[cfg(not(target_arch = "x86_64"))]
    let quiescent = crate::task::scheduler::with_scheduler(|scheduler| {
        manager.group_rows(group).all(|row| {
            row.main_thread.as_ref().is_none_or(|thread| {
                Some(thread.id) == caller_tid || !scheduler.thread_may_run(thread.id)
            })
        })
    })
    .unwrap_or(false);
    if !quiescent {
        return;
    }
    // A leader whose thread has ended is no longer stopped, or anything else:
    // the stop is that of the threads still in the group.
    let Some(sig) = group_stop(manager, group) else {
        return;
    };
    let Some(row) = manager.get_process_mut(leader) else {
        return;
    };
    row.job.report_owed = false;
    row.job.report = Some(JobReport::Stopped(sig));
    if let Some(parent_pid) = row.parent {
        notify_parent_of_job_change_locked(
            manager,
            &JobNotification {
                parent_pid,
                child_pid: leader,
            },
        );
    }
}

/// Generate stop signal `sig` for `pid`, with PM held. When its action is the
/// default and `pid` does not block it, the stop is taken now for the whole
/// process, or discarded when `sig` is not SIGSTOP and the process group is
/// orphaned (POSIX); either way the signal is consumed and this returns true.
/// Otherwise it returns false and the caller queues the signal: a caught stop
/// signal runs its handler, and a blocked one is taken where it is unblocked
/// (`take_stop_locked`). `caller_tid` is the generating thread, in the kernel,
/// or None from an interrupt handler.
pub fn generate_stop_locked(
    manager: &mut ProcessManager,
    pid: ProcessId,
    sig: u32,
    caller_tid: Option<u64>,
) -> bool {
    let Some(group) = manager.thread_group_of(pid) else {
        return true;
    };
    // A stop signal discards a pending SIGCONT.
    for row in manager.group_rows_mut(group) {
        row.signals.clear_pending(SIGCONT);
    }
    let Some(process) = manager.get_process(pid) else {
        return true;
    };
    if !is_default_stop(process, sig) || process.signals.is_blocked(sig) {
        return false;
    }
    // A tracer sees the signal first, and may keep it from its process.
    if manager.group_rows(group).any(|row| row.signals.is_traced()) {
        return false;
    }
    // Already stopped: there is nothing more to take or report.
    if group_stop(manager, group).is_some() {
        return true;
    }
    if sig != SIGSTOP && manager.process_group_is_orphaned(process.pgid) {
        return true;
    }
    stop_thread_group(manager, pid, sig, caller_tid);
    true
}

/// Tell a traced row that its process was continued.
fn note_continued(row: &mut Process) {
    if let Some(trace) = row.trace.as_mut() {
        trace.process_continued();
        row.note_trace();
    }
}

/// SIGCONT generated for `pid`, with PM held: every pending stop signal of
/// its process is discarded, and a stopped process is continued, its threads
/// the stop parked are made ready, and its parent is told. SIGCONT does this
/// even when it is blocked or ignored; the caller then queues it as usual.
pub fn continue_thread_group_locked(manager: &mut ProcessManager, pid: ProcessId) {
    let Some(group) = manager.thread_group_of(pid) else {
        return;
    };
    let mut was_stopped = false;
    // x86_64: each wake under the lock of the CPU that owns the thread
    // (#1649).
    #[cfg(target_arch = "x86_64")]
    for row in manager.group_rows_mut(group) {
        row.signals.discard_pending(STOP_SIGNALS);
        was_stopped |= row.job.stopped.take().is_some();
        row.signals.thread.mirror.set_job_stopped(false);
        note_continued(row);
        if core::mem::take(&mut row.job.parked) {
            if let Some(thread) = row.main_thread.as_ref() {
                let _ = crate::task::scheduler::unblock_thread(thread.id);
            }
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    crate::task::scheduler::with_scheduler(|scheduler| {
        for row in manager.group_rows_mut(group) {
            row.signals.discard_pending(STOP_SIGNALS);
            was_stopped |= row.job.stopped.take().is_some();
            row.signals.thread.mirror.set_job_stopped(false);
            note_continued(row);
            if core::mem::take(&mut row.job.parked) {
                if let Some(thread) = row.main_thread.as_ref() {
                    let _ = scheduler.unblock(thread.id);
                }
            }
        }
    });
    wake_traced(manager, group);
    if !was_stopped {
        return;
    }
    crate::task::scheduler::set_resched_wanted();
    let leader = ProcessId::new(group);
    let Some(row) = manager.get_process_mut(leader) else {
        return;
    };
    // A stop the parent was never told of is not reported as continued.
    if core::mem::take(&mut row.job.report_owed) {
        return;
    }
    row.job.report = Some(JobReport::Continued);
    if let Some(parent_pid) = row.parent {
        notify_parent_of_job_change_locked(
            manager,
            &JobNotification {
                parent_pid,
                child_pid: leader,
            },
        );
    }
}

/// Take the stop thread `thread_id` has to act on before it returns to user
/// mode, with PM held, and return whether its process is stopped, so that the
/// caller holds the thread. The next signal to deliver is taken when its
/// default action stops the process: SIGSTOP always does, and SIGTSTP,
/// SIGTTIN, and SIGTTOU are discarded in an orphaned process group (POSIX
/// 2.4.3), where nothing would continue it. A caught signal that comes first
/// is delivered first, and a pending SIGKILL ends the process instead. A
/// timer's signal not yet queued on the row (`collect_timer_signals`) is left
/// for the check that queues it.
pub fn take_stop_locked(manager: &mut ProcessManager, thread_id: u64) -> bool {
    loop {
        let Some((pid, row)) = manager.find_process_by_thread_mut(thread_id) else {
            return false;
        };
        if row.is_terminated() || sigkill_pending(row) {
            return false;
        }
        if row.held_by_stop() {
            return true;
        }
        let stop = row
            .signals
            .next_deliverable_signal()
            .filter(|&sig| is_default_stop(row, sig) && row.signals.is_pending(sig));
        let Some(sig) = stop else {
            return false;
        };
        row.signals.take(sig);
        let pgid = row.pgid;
        let traced = row.signals.is_traced();
        if row.job.stopped.is_some() {
            // Its tracer let the signal through in a process that is stopped
            // already: this thread alone tells of the stop again.
            mark_stopped(row, sig);
            return false;
        }
        if sig == SIGSTOP || !manager.process_group_is_orphaned(pgid) {
            stop_thread_group(manager, pid, sig, Some(thread_id));
            return !traced;
        }
    }
}

/// Hold the current thread, `thread_id`, on an interrupt's return to user
/// mode while its process is stopped, taking a pending stop first. Called
/// before the switch decision with no lock held. Returns true when the thread
/// has been blocked: the caller then switches away, saving its user context
/// for SIGCONT to resume. Interrupt-path rules: the process manager is only
/// try-locked, on x86_64 polled for a bounded time (false when it stays busy,
/// and the next scheduling point retries),
/// the scheduler lock is the interrupt-safe one the switch takes anyway, and
/// nothing here writes serial output.
pub fn hold_stopped_thread_on_interrupt_return(thread_id: u64) -> bool {
    hold_stopped_thread_on_interrupt_return_or_busy(thread_id).unwrap_or(false)
}

/// `hold_stopped_thread_on_interrupt_return`, telling a busy process manager
/// apart: None when it was held elsewhere and nothing was decided, so the
/// caller can retry before the thread runs a user instruction rather than at
/// the next tick.
pub fn hold_stopped_thread_on_interrupt_return_or_busy(thread_id: u64) -> Option<bool> {
    #[cfg(target_arch = "x86_64")]
    let mut guard = crate::process::poll_manager()?;
    #[cfg(not(target_arch = "x86_64"))]
    let mut guard = crate::process::try_manager()?;
    let Some(manager) = guard.as_mut() else {
        return Some(false);
    };
    if !take_stop_locked(manager, thread_id) {
        return Some(false);
    }
    let blocked = crate::task::scheduler::with_current(|scheduler| {
        let current = scheduler.current_thread_mut().map(|thread| thread.id);
        if current == Some(thread_id) {
            scheduler.block_current();
        }
        current == Some(thread_id)
    })
    .unwrap_or(false);
    if !blocked {
        return Some(false);
    }
    let Some(group) = manager
        .find_process_by_thread_mut(thread_id)
        .map(|(pid, row)| {
            row.job.parked = true;
            pid
        })
        .and_then(|pid| manager.thread_group_of(pid))
    else {
        return Some(true);
    };
    complete_stop_report(manager, group, None);
    Some(true)
}

/// Hold the calling thread at a syscall's return to user mode while its
/// process is stopped, taking a pending stop first. It waits as a blocked
/// syscall does, parked for SIGCONT, and returns once the process is no
/// longer stopped or a SIGKILL is pending; the caller then delivers what is
/// pending. A thread the kill path terminated, or whose row has been reaped,
/// never returns to user mode: it waits for the scheduler to switch away.
/// Called with no process-manager lock held and with the syscall's
/// preemption_hold() in force, which it is again on return.
pub fn hold_stopped_thread_on_syscall_return() {
    let Some(thread_id) = crate::task::scheduler::current_thread_id() else {
        return;
    };
    loop {
        // Block first, then look: a SIGCONT after the look finds the thread
        // parked and wakes it.
        let terminated = crate::task::scheduler::with_current(|scheduler| {
            match scheduler.current_thread_mut() {
                Some(thread) if thread.state != crate::task::thread::ThreadState::Terminated => {
                    scheduler.block_current_in_syscall();
                    false
                }
                _ => true,
            }
        })
        .unwrap_or(true);
        if terminated {
            abandon_syscall_return();
        }
        let held = crate::process::with_process_manager(|manager| {
            let held = take_stop_locked(manager, thread_id);
            let (pid, row) = manager.find_process_by_thread_mut(thread_id)?;
            row.job.parked = held;
            if held {
                if let Some(group) = manager.thread_group_of(pid) {
                    complete_stop_report(manager, group, None);
                }
            }
            Some(held)
        })
        .flatten();
        match held {
            Some(true) => {
                crate::per_cpu::preemption_release();
                crate::task::scheduler::yield_current();
                crate::arch_halt_while_blocked();
                crate::per_cpu::preemption_hold();
            }
            Some(false) => break,
            // The row is gone: the process has exited under the thread.
            None => abandon_syscall_return(),
        }
    }
    let terminated =
        crate::task::scheduler::with_current(|scheduler| match scheduler.current_thread_mut() {
            Some(thread) if thread.state != crate::task::thread::ThreadState::Terminated => {
                thread.blocked_in_syscall = false;
                thread.set_ready();
                false
            }
            _ => true,
        })
        .unwrap_or(true);
    if terminated {
        abandon_syscall_return();
    }
}

/// End a syscall return whose thread must never run user code again: it was
/// terminated, or its process's row is gone. The thread is marked terminated
/// and waits, preemptible, for the scheduler to switch away for good.
pub(crate) fn abandon_syscall_return() -> ! {
    crate::task::scheduler::with_current(|scheduler| {
        if let Some(thread) = scheduler.current_thread_mut() {
            thread.set_terminated();
        }
    });
    crate::task::scheduler::set_resched_wanted();
    crate::per_cpu::preemption_release();
    loop {
        crate::arch_halt_with_interrupts();
    }
}

/// The exit status a death by `sig`'s default action reports, or None when
/// that default action does not end the process. This kernel writes no core
/// file, so no status says that one was written (wait(2), WCOREDUMP).
pub fn fatal_exit_code(sig: u32) -> Option<i32> {
    match default_action(sig) {
        SignalDefaultAction::Terminate | SignalDefaultAction::CoreDump => Some(-(sig as i32)),
        _ => None,
    }
}

/// The exit status a fault signal's default action ends a process with, as
/// signal delivery reports it (`fatal_exit_code`), for the fault paths that
/// end the process themselves.
pub fn fault_death_exit_code(sig: u32) -> i32 {
    fatal_exit_code(sig).unwrap_or(-(sig as i32))
}

/// The exit status `process` reports when `sig` ends it. A process that was
/// already ending ends its other threads with SIGKILL, and one status is
/// reported for all of them (POSIX _exit, wait(2)): the one it was ending
/// with, not that SIGKILL's.
pub fn signal_death_exit_code(process: &Process, sig: u32) -> i32 {
    process
        .group_end_status
        .filter(|_| sig == SIGKILL)
        .unwrap_or_else(|| fault_death_exit_code(sig))
}

/// A signal's default action ends the whole process, not one thread: kill the
/// other live threads of `pid`'s thread group with the status `pid` died with.
/// Must be called with no process-manager lock held, from process context.
///
/// A deferred fault exit can be drained by a thread of one of those peers on
/// its own way back to user mode (ARM64). That peer is not torn down under the
/// thread running this: it gets SIGKILL with the group's status, which its
/// return to user mode acts on.
pub fn terminate_thread_group_peers(pid: crate::process::ProcessId, exit_code: i32) {
    let current = crate::task::scheduler::current_thread_id();
    let group = crate::process::with_process_manager(|manager| {
        // A row an exec killed dies alone: the thread that exec'd goes on as
        // the process (`Process::killed_by_exec`).
        if manager.get_process(pid).is_some_and(|row| row.killed_by_exec) {
            return None;
        }
        // A leader that already ended with its own exit, while the rest of
        // its group ran on, reports the status the process dies with now,
        // not that exit's.
        let group = manager
            .get_process(pid)
            .map(|row| row.thread_group_id.unwrap_or(pid.as_u64()));
        if let Some(leader) = group.and_then(|group| manager.get_process_mut(ProcessId::new(group))) {
            if !leader.group_exit_reported {
                leader.restate_exit_status(exit_code);
            }
        }
        // The peers are marked in this one acquisition, before any is
        // killed: a peer's clone refuses from here on, so the group gains no
        // thread the kills below would miss.
        manager.mark_group_peers_for_exit(pid, |row| {
            mark_group_peer(row, exit_code, current, false);
        })
    })
    .flatten();
    let Some(group) = group else {
        return;
    };
    // The kills walk the process table in PID order, a step per
    // PROCESS_MANAGER hold, and build no list, so the exit cannot be refused
    // memory (E1-13b). A row created during the walk is met and marked too,
    // and no row is killed twice (`ProcessManager::next_group_peer_to_end`).
    let mut after = None;
    while let Some(peer) = crate::process::with_process_manager(|manager| {
        manager.next_group_peer_to_end(pid, group, after, |row| mark_group_peer(row, exit_code, current, false))
    })
    .flatten()
    {
        after = Some(peer);
        crate::syscall::signal::kill_process_now(peer, exit_code, None);
    }
}

/// POSIX exec by a thread of `pid`'s process ends the process's other
/// threads: they are marked, and SIGKILL is published and claimed on each,
/// in one acquisition, and they are killed after it. The process does not exit, so no
/// status is restated. Kills no thread and returns EINTR when `pid` was
/// itself marked first, by another thread's exec or by an exit or fatal
/// signal of the process: that is ending this thread too, and of two threads
/// that exec at once exactly one goes on. Kills no thread and returns ENOMEM
/// when the peer list or the room for their pending signals is refused
/// (E1-13), which leaves the group intact. `before_mark` runs under the same
/// hold, after those refusals and before any peer is marked; its error is
/// returned with no thread killed (exec's room check, #3371 second review).
pub fn terminate_peers_for_exec(
    pid: crate::process::ProcessId,
    before_mark: impl FnOnce(&mut crate::process::ProcessManager) -> Result<(), u64>,
) -> Result<(), u64> {
    const EINTR: u64 = crate::syscall::errno::EINTR as u64;
    const ENOMEM: u64 = crate::syscall::errno::ENOMEM as u64;
    let current = crate::task::scheduler::current_thread_id();
    let (peers, claims) = crate::process::with_process_manager(|manager| {
        let caller = manager.get_process(pid).ok_or(EINTR)?;
        if caller.group_end_status.is_some() || sigkill_pending(caller) {
            return Err(EINTR);
        }
        // A refused list or reservation, before any peer is excluded,
        // leaves the group intact (E1-13).
        let peers = manager.try_thread_group_peers(pid).map_err(|_| ENOMEM)?;
        // Reserve before excluding any peer: failure leaves the group intact.
        let capacity = peers.iter().filter_map(|peer| manager.get_process(*peer))
            .fold(0usize, |n, row| n.saturating_add(row.signals.exec_pending_capacity()));
        if !manager.get_process_mut(pid).ok_or(EINTR)?.signals.reserve_exec_pending(capacity) {
            return Err(ENOMEM);
        }
        // Room for each peer's claim below, refused before any peer is marked.
        let mut claims = alloc::vec::Vec::new();
        claims.try_reserve_exact(peers.len()).map_err(|_| ENOMEM)?;
        // The caller's last check before its point of no return, under the
        // hold that marks the peers: a refusal leaves the group intact.
        before_mark(manager)?;
        for peer in &peers {
            if let Some(row) = manager.get_process_mut(*peer) {
                row.signals.thread.exec_victim.store(true, core::sync::atomic::Ordering::Release);
            }
        }
        // A sender either precedes this drain or observes exec_victim after
        // its post and regenerates under PM on the surviving thread.
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        for &peer in &peers {
            if let Some(row) = manager.get_process_mut(peer) {
                row.signals.collect_sent_signals();
            }
            loop {
                let row = manager.get_process_mut(peer).ok_or(EINTR)?;
                let bits = row.signals.process_pending;
                if bits == 0 { break; }
                let sig = bits.trailing_zeros() + 1;
                if let Some(moved) = row.signals.take_process_directed(sig) {
                    manager.get_process_mut(pid).ok_or(EINTR)?.signals.accept_moved(moved, sig);
                }
            }
        }
        let peers = mark_thread_group_peers(manager, peers, 0, current, true);
        // SIGKILL is published, and each peer claimed, in the hold that
        // marks it (#1414). A marked peer inside a system call is refused
        // its descriptor additions from the next hold on
        // (`ipc::fd::refuse_marked_installer`), and by then SIGKILL is
        // pending, so its return to user mode ends it and user mode does
        // not see the refusal's result. A claimed peer is outside its
        // sections and cannot enter one (`Thread::claim_for_kill`).
        for &peer in &peers {
            let claimed = crate::syscall::signal::claim_kill_locked(manager, peer, 0);
            crate::task::fallible::push_reserved(&mut claims, claimed);
        }
        Ok((peers, claims))
    })
    .unwrap_or(Err(EINTR))?;
    for (peer, claimed) in peers.into_iter().zip(claims) {
        crate::syscall::signal::kill_process_now(peer, 0, Some(claimed));
    }
    Ok(())
}

/// Mark `peers`, the other live rows of a thread group, as dying with
/// `exit_code`, and as killed by an exec when `by_exec`, under
/// PROCESS_MANAGER, and return the ones to kill, filtered in place. The
/// peers are marked in this one acquisition, before any is killed: a peer's
/// clone refuses from here on, so the group gains no thread the kills miss.
fn mark_thread_group_peers(
    manager: &mut crate::process::ProcessManager,
    mut peers: alloc::vec::Vec<crate::process::ProcessId>,
    exit_code: i32,
    current: Option<u64>,
    by_exec: bool,
) -> alloc::vec::Vec<crate::process::ProcessId> {
    peers.retain(|&peer| {
        manager
            .get_process_mut(peer)
            .is_some_and(|row| mark_group_peer(row, exit_code, current, by_exec))
    });
    peers
}

/// Mark `row`, a peer in a thread group that is ending, as dying with
/// `exit_code`, and as killed by an exec when `by_exec`. Returns whether the
/// caller is to kill it: not when it runs this thread, which is told by a
/// pending SIGKILL instead. The others are killed after the marking hold,
/// and `kill_process_now` leaves SIGKILL pending on a peer only when it
/// cannot claim it (#1413).
fn mark_group_peer(row: &mut Process, exit_code: i32, current: Option<u64>, by_exec: bool) -> bool {
    row.group_end_status.get_or_insert(exit_code);
    row.killed_by_exec |= by_exec;
    let runs_this = current.is_some() && row.main_thread.as_ref().map(|thread| thread.id) == current;
    if runs_this {
        row.signals.set_pending(SIGKILL);
    }
    !runs_this
}

/// Take the calling process's next deliverable signal off its pending set
/// when that signal has the default action and the action ends the process,
/// returning its number. The syscall return paths call this under the
/// process-manager lock, so it does no logging, locking or allocation.
pub fn take_fatal_default_signal(process: &mut Process) -> Option<u32> {
    let sig = fatal_default_signal(process)?;
    process.signals.take(sig);
    Some(sig)
}

/// The signal `take_fatal_default_signal` would take, left pending.
pub fn fatal_default_signal(process: &Process) -> Option<u32> {
    // A pending SIGKILL ends the process before any other signal is acted on.
    if sigkill_pending(process) {
        return Some(SIGKILL);
    }
    // A stopped process dies of SIGKILL only; anything else waits for SIGCONT.
    if process.held_by_stop() {
        return None;
    }
    let sig = process.signals.next_deliverable_signal()?;
    if !process.signals.get_handler(sig).is_default() || fatal_exit_code(sig).is_none() {
        return None;
    }
    Some(sig)
}

/// The x86-64 syscall return could not take the process-manager lock, so it
/// leaves pending signals to the next interrupt return. A SIGKILL that a kill
/// left pending because this thread was inside its syscall
/// (`Thread::mark_kill_pending`) must not wait for that: an interrupt return
/// ends the process in place and never retires its row (#1175). Wait for the
/// lock and leave through the syscall return's exit instead, which does not
/// return. Does nothing for a thread no such kill is pending for.
#[cfg(target_arch = "x86_64")]
pub fn exit_if_killed_on_syscall_return() {
    if !crate::per_cpu::current_thread().is_some_and(|thread| thread.kill_pending()) {
        return;
    }
    let Some(thread_id) = crate::task::scheduler::current_thread_id() else {
        return;
    };
    let killed = crate::process::with_process_manager(|manager| {
        let (_, process) = manager.find_process_by_thread_mut(thread_id)?;
        sigkill_pending(process).then(|| process.signals.clear_pending(SIGKILL))
    })
    .flatten();
    if killed.is_some() {
        exit_by_signal_on_syscall_return(SIGKILL);
    }
}

/// Finish an x86-64 syscall return whose pending signal `sig`, taken by
/// `take_fatal_default_signal`, ends the calling process. The death runs
/// through the exit path `sys_exit` uses, which closes descriptors and tells
/// the parent outside the process-manager lock; the rest of the thread group
/// dies with the same status. The thread then waits, preemptible, for the
/// scheduler to switch away: returning would run Ring 3 code after the process died. The thread is never
/// resumed.
///
/// Called with no process-manager lock held and with the syscall's single
/// preemption_hold() still in force.
#[cfg(target_arch = "x86_64")]
pub fn exit_by_signal_on_syscall_return(sig: u32) -> ! {
    let exit_code = crate::task::scheduler::current_thread_id()
        .and_then(|thread_id| {
            crate::process::with_process_manager(|manager| {
                manager
                    .find_process_by_thread(thread_id)
                    .map(|(_, process)| signal_death_exit_code(process, sig))
            })
            .flatten()
        })
        .unwrap_or_else(|| fatal_exit_code(sig).unwrap_or(-(sig as i32)));
    exit_on_syscall_return(exit_code)
}

/// Finish an x86-64 syscall return whose caught signal's frame could not be
/// installed (`SignalDeliveryResult::FrameFault`). The process dies as a bad
/// user-stack access, with the status a user page fault reports, through the
/// same exit as `exit_by_signal_on_syscall_return`.
#[cfg(target_arch = "x86_64")]
pub fn exit_frame_fault_on_syscall_return() -> ! {
    exit_on_syscall_return(-(SIGSEGV as i32))
}

#[cfg(target_arch = "x86_64")]
fn exit_on_syscall_return(exit_code: i32) -> ! {
    if let Some(thread_id) = crate::task::scheduler::current_thread_id() {
        let row = crate::process::with_process_manager(|manager| {
            manager
                .find_process_by_thread(thread_id)
                .map(|(pid, _)| pid)
        })
        .flatten();
        if let Some(pid) = row {
            terminate_thread_group_peers(pid, exit_code);
            let left = crate::process::with_process_manager(|manager| {
                manager.get_process_mut(pid).and_then(crate::syscall::thread_end::Left::take)
            })
            .flatten();
            if let Some(left) = left {
                left.settle();
            }
        }
        crate::task::process_task::ProcessScheduler::handle_thread_exit(thread_id, exit_code);
    }
    crate::task::scheduler::with_current(|scheduler| {
        if let Some(thread) = scheduler.current_thread_mut() {
            thread.set_terminated();
        }
    });
    crate::task::scheduler::set_resched_wanted();
    crate::per_cpu::preemption_release();
    loop {
        crate::arch_halt_with_interrupts();
    }
}

/// Notify parent process when a child process is terminated by signal
///
/// This function:
/// 1. Sends SIGCHLD to the parent process
/// 2. Unblocks the parent's threads that are blocked on waitpid
///
/// This is critical for waitpid() to work correctly when children are killed by signals.
///
/// IMPORTANT: This function must be called AFTER the process manager lock is released!
/// It will try to acquire the lock internally, so calling it while the lock is held
/// will cause a deadlock.
pub fn notify_parent_of_termination_deferred(notification: &ParentNotification) {
    let parent_pid = notification.parent_pid;
    let child_pid = notification.child_pid;

    log::debug!(
        "notify_parent_of_termination_deferred: notifying parent {} about child {} termination",
        parent_pid.as_u64(),
        child_pid.as_u64()
    );

    // Get process manager to find and update parent
    // This is safe because we're called after the caller released their lock
    let (parent_thread_id, waiters, auto_reaped, signal_wake) = {
        let mut manager_guard = crate::process::manager();
        let Some(ref mut manager) = *manager_guard else {
            log::warn!("notify_parent_of_termination_deferred: no process manager");
            return;
        };
        if manager.held_for_tracer(child_pid) {
            return;
        }
        let child_info = manager.get_process(child_pid).map(child_exit_info);
        // A parent that declines zombies reaps the child now; the row is
        // dropped once the guard is released (condition C8).
        let auto_reaped = manager.reap_if_unwaited(child_pid);

        let signal_wake = manager.queue_end_signal(parent_pid, child_pid, child_info.unwrap_or_else(SigInfo::kernel));
        // Find parent process and wake its child-status wait
        let parent_thread_id = if let Some(parent_process) = manager.get_process_mut(parent_pid) {
            // Send SIGCHLD to parent

            log::debug!(
                "notify_parent_of_termination_deferred: sent SIGCHLD to parent {} for child {} termination",
                parent_pid.as_u64(),
                child_pid.as_u64()
            );

            // Get parent's main thread ID for unblocking
            parent_process
                .main_thread
                .as_ref()
                .map(|t| (t.id, parent_process.signals.has_deliverable_signals()))
        } else {
            log::warn!(
                "notify_parent_of_termination_deferred: parent process {} not found for child {}",
                parent_pid.as_u64(),
                child_pid.as_u64()
            );
            None
        };
        (parent_thread_id, manager.child_waiters(parent_pid), auto_reaped, signal_wake)
        // manager_guard is dropped here
    };
    drop(auto_reaped);
    crate::syscall::pidfd::ended_or_reaped();
    if let Some(tid) = signal_wake {
        crate::task::scheduler::wake_for_signal(tid, true);
    }

    // Wake the parent's threads blocked in waitpid (BlockedOnChildExit).
    crate::task::process_task::wake_child_waiters(waiters, child_pid);
    // Unblock the parent's thread if it's waiting on sigsuspend
    if let Some((parent_tid, signal_eligible)) = parent_thread_id {
        // A child exit wakes waitpid even when SIGCHLD is ignored or blocked.
        // Signal waits only wake when there is actual delivery work.
        if signal_eligible {
            crate::task::scheduler::wake_for_signal(parent_tid, false);
        }
        log::debug!(
            "notify_parent_of_termination_deferred: unblocked parent thread {} for child {} termination",
            parent_tid,
            child_pid.as_u64()
        );
    }
}

/// The siginfo of the SIGCHLD `child`'s exit raises: how it ended, its PID
/// and real user ID, and its exit status or the signal that ended it.
pub fn child_exit_info(child: &Process) -> SigInfo {
    let (code, status) = child_exit_code_status(child.exit_code.unwrap_or(0));
    SigInfo::child(code, child.id.as_u64() as u32, child.cred.uid, status)
}

/// Internal function called from deliver_default_action
/// Returns parent notification info if parent should be notified (does NOT acquire lock)
fn notify_parent_of_termination(process: &Process) -> Option<ParentNotification> {
    // A thread's row is nobody's child: its exit hook reaps it, and the
    // process's parent hears when the last thread ends.
    if process.is_non_leader_thread() {
        return None;
    }
    let parent_pid = process.parent?;

    log::debug!(
        "notify_parent_of_termination: process {} has parent {}, notification queued",
        process.id.as_u64(),
        parent_pid.as_u64()
    );

    Some(ParentNotification {
        parent_pid,
        child_pid: process.id,
    })
}

// =============================================================================
// Timer Functions (Architecture-Independent)
// =============================================================================

/// Collect process timers the scheduler expired, including while this thread
/// was blocked. Expiry and recipient selection belong to the scheduler.
#[inline]
pub fn collect_itimer_signals(process: &mut Process) {
    process.signals.collect_timer_signals(&process.itimers);
    #[cfg(target_arch = "x86_64")]
    if let Some((sig, code, address)) = process.signals.thread.breakpoint.take() {
        raise_fault_signal(process, sig, SigInfo::fault(code, address));
    }
}

/// Consume resource-limit signals at a user-return boundary.
#[inline]
pub fn check_cpu_resource_limit(process: &mut Process) {
    process.check_cpu_limit();
}

/// Compatibility entry name used by return paths; this checks CPU limits only.
pub use check_cpu_resource_limit as check_and_fire_alarm;
