//! The return-to-user continuation (E2.9, docs/plans/e2-sleepable-contexts.md
//! §5.1, "Signal frames"): the one place an interrupt or exception return's
//! owed work, a signal frame today, is done.
//!
//! An interrupt or exception return to user mode runs in the interrupt's
//! atomic context and writes no frame. When the thread owes work before user
//! mode (`Thread::needs_user_return_check`, the `user_work` mark), the return
//! runs this continuation on the thread's own kernel stack, after the
//! interrupt's own work and its EOI, in a syscall's regime: one
//! `park::Braked` level, so the depth is the baseline, and interrupts
//! enabled. The frame write may fault, sleep and restart there. The
//! continuation then masks interrupts and takes the normal exit, which
//! rechecks the mark and re-arms an interrupt for work still owed.
//!
//! * ARM64: the IRQ return calls [`aarch64_user_work`] from `boot.S` after
//!   `handle_irq` (which ends with the EOI) and before its switch decision;
//!   an EL0 fault that raises a caught signal calls [`continue_to_user_arm64`]
//!   from its exception handler. Both run the syscall return's delivery
//!   (`syscall_entry::check_and_deliver_signals_aarch64`), so one function
//!   writes ARM64 frames.
//! * x86-64: the timer's EOI and the user CR3 restore are the Tier-1 entry
//!   stub's last steps before IRETQ, so the continuation cannot run inside
//!   `check_need_resched_and_switch`. [`redirect_x86`] stashes the user
//!   context and rewrites the interrupt return to Ring 0, interrupts masked,
//!   at [`x86_user_work_entry`] on the thread's kernel stack top; the stub's
//!   kernel return path sends the EOI and IRETQs there. The continuation
//!   delivers, then returns to Ring 3 itself (`x86_user_work_exit`).

/// What the ARM64 continuation's delivery left for the return. (The x86
/// continuation returns to Ring 3 itself, or does not return.)
#[cfg(target_arch = "aarch64")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use = "a thread that delivery ended must not return to user mode"]
pub(crate) enum WorkEnd {
    /// Return to user mode, with the frame as delivery left it.
    Return,
    /// The thread must not run user code again: it is terminated, or its
    /// process is.
    Abandon,
}

// ===================================================================== ARM64

/// The IRQ return's continuation, from `boot.S`'s `irq_handler` after
/// `handle_irq` and before `check_need_resched_and_switch_arm64`, with
/// interrupts masked. Returns at once for an IRQ taken at EL1 or before
/// per-CPU data exists, or for a thread that owes no work. Does not return for
/// a thread delivery abandons, which waits here to be switched away: the
/// switch decision that follows can be put off, and would let it run on.
#[cfg(target_arch = "aarch64")]
#[no_mangle]
pub extern "C" fn aarch64_user_work(frame: &mut crate::arch_impl::aarch64::exception_frame::Aarch64ExceptionFrame) {
    if frame.spsr & 0xF != 0 || !crate::per_cpu_aarch64::is_initialized() {
        return;
    }
    if continue_to_user_arm64(frame) == WorkEnd::Abandon {
        // The level a syscall's return holds, which the wait gives up.
        crate::per_cpu::preemption_hold();
        crate::signal::delivery::abandon_syscall_return();
    }
}

/// Run the continuation for the current thread's return to EL0 through
/// `frame`, if it owes work: one `Braked` level, interrupts enabled, the
/// syscall return's delivery, then interrupts masked again. Called with
/// interrupts masked, at depth 0.
#[cfg(target_arch = "aarch64")]
pub(crate) fn continue_to_user_arm64(
    frame: &mut crate::arch_impl::aarch64::exception_frame::Aarch64ExceptionFrame,
) -> WorkEnd {
    let owed = crate::per_cpu_aarch64::current_thread().is_some_and(|thread| thread.needs_user_return_check());
    if !owed {
        return WorkEnd::Return;
    }
    let level = crate::task::park::Braked::new();
    // SAFETY: the interrupt's own work and its EOI are done; this is the
    // thread's own kernel stack, at the thread's baseline.
    unsafe { crate::arch_impl::aarch64::cpu::enable_interrupts() };
    let end = crate::arch_impl::aarch64::syscall_entry::check_and_deliver_signals_aarch64(frame);
    // SAFETY: the exit restores the frame's state from here.
    unsafe { crate::arch_impl::aarch64::cpu::disable_interrupts() };
    drop(level);
    end
}

/// The normal masked exit's recheck: work still owed (a signal that arrived
/// after the continuation, or a frame that could not be written) is taken by
/// a wake SGI to this CPU, whose return from EL0 runs the continuation.
#[cfg(target_arch = "aarch64")]
pub(crate) fn rearm_arm64() {
    if crate::per_cpu_aarch64::current_thread().is_some_and(|thread| thread.needs_user_return_check()) {
        crate::arch_impl::aarch64::gic::send_sgi(
            crate::arch_impl::aarch64::constants::SGI_WAKE as u8,
            crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id() as u8,
        );
    }
}

// ==================================================================== x86-64

/// The user context an x86 interrupt return was going to resume: the
/// registers the entry stub pushed, then the IRET frame, in the order
/// `x86_user_work_exit` pops them.
#[cfg(target_arch = "x86_64")]
#[derive(Clone)]
#[repr(C)]
struct UserFrame {
    regs: crate::task::process_context::SavedRegisters,
    rip: u64,
    cs: u64,
    rflags: u64,
    rsp: u64,
    ss: u64,
}

#[cfg(target_arch = "x86_64")]
crate::syscall::ptrace::x86_context!(UserFrame, regs);

/// One stash per CPU, written by [`redirect_x86`] and read by
/// [`x86_user_work_continue`] before it enables interrupts: between the two
/// this CPU runs only the entry stub's exit, the IRETQ and the entry, each
/// with interrupts masked, so no other thread runs here in between.
#[cfg(target_arch = "x86_64")]
struct Stash(core::cell::UnsafeCell<core::mem::MaybeUninit<UserFrame>>);

// SAFETY: each CPU uses only its own slot, with interrupts masked.
#[cfg(target_arch = "x86_64")]
unsafe impl Sync for Stash {}

#[cfg(target_arch = "x86_64")]
static STASH: [Stash; crate::task::scheduler::MAX_CPUS] =
    [const { Stash(core::cell::UnsafeCell::new(core::mem::MaybeUninit::uninit())) }; crate::task::scheduler::MAX_CPUS];

#[cfg(target_arch = "x86_64")]
extern "C" {
    fn x86_user_work_entry() -> !;
    fn x86_user_work_exit(frame: *const UserFrame) -> !;
}

#[cfg(target_arch = "x86_64")]
core::arch::global_asm!(
    ".global x86_user_work_entry",
    "x86_user_work_entry:",
    // Reached by IRETQ in Ring 0 with interrupts masked; the SysV entry
    // slot is supplied by aligning and calling.
    "    and rsp, -16",
    "    call {continuation}",
    "    ud2",
    ".global x86_user_work_exit",
    "x86_user_work_exit:",
    // rdi = a UserFrame on this thread's kernel stack, interrupts masked.
    "    mov rsp, rdi",
    "    pop r15",
    "    pop r14",
    "    pop r13",
    "    pop r12",
    "    pop r11",
    "    pop r10",
    "    pop r9",
    "    pop r8",
    "    pop rdi",
    "    pop rsi",
    "    pop rbp",
    "    pop rbx",
    "    pop rdx",
    "    pop rcx",
    "    pop rax",
    // The entry stub swapped to the kernel GS on entry from Ring 3; the
    // Ring 0 return to the continuation kept it.
    "    swapgs",
    "    iretq",
    continuation = sym x86_user_work_continue,
);

/// Hand a NoSwitch interrupt return's owed work to the continuation: stash
/// the user context, and point the interrupt return at
/// [`x86_user_work_entry`] in Ring 0, on this thread's kernel stack top,
/// with interrupts masked. A thread that owes no work is left alone.
#[cfg(target_arch = "x86_64")]
pub(crate) fn redirect_x86(
    saved_regs: &crate::task::process_context::SavedRegisters,
    interrupt_frame: &mut x86_64::structures::idt::InterruptStackFrame,
) {
    let owed = crate::per_cpu::current_thread().is_some_and(|thread| thread.needs_user_return_check());
    let stack_top = crate::per_cpu::kernel_stack_top();
    if !owed || stack_top == 0 {
        return;
    }
    let user = UserFrame {
        regs: saved_regs.clone(),
        rip: interrupt_frame.instruction_pointer.as_u64(),
        cs: interrupt_frame.code_segment.0 as u64,
        rflags: interrupt_frame.cpu_flags.bits(),
        rsp: interrupt_frame.stack_pointer.as_u64(),
        ss: interrupt_frame.stack_segment.0 as u64,
    };
    // SAFETY: this CPU's slot, with interrupts masked (see `Stash`).
    unsafe { (*STASH[crate::per_cpu::cpu_id()].0.get()).write(user) };
    // SAFETY: a Ring 0 return to the continuation entry on this thread's
    // own kernel stack, which the IRETQ leaves empty above the new SP.
    unsafe {
        interrupt_frame.as_mut().update(|frame| {
            frame.code_segment = crate::gdt::kernel_code_selector();
            frame.stack_segment = crate::gdt::kernel_data_selector();
            frame.instruction_pointer = x86_64::VirtAddr::new(x86_user_work_entry as *const () as u64);
            // Reserved bit 1 only: interrupts stay masked until the
            // continuation has read the stash.
            let flags = &mut frame.cpu_flags as *mut x86_64::registers::rflags::RFlags as *mut u64;
            *flags = 0x2;
            frame.stack_pointer = x86_64::VirtAddr::new((stack_top & !0xF).saturating_sub(8));
        });
    }
}

/// The x86 continuation, entered from [`x86_user_work_entry`].
#[cfg(target_arch = "x86_64")]
extern "C" fn x86_user_work_continue() -> ! {
    // SAFETY: written by `redirect_x86` on this CPU, on which only the
    // masked exit, IRETQ and entry have run since.
    let mut user = unsafe { (*STASH[crate::per_cpu::cpu_id()].0.get()).assume_init_read() };
    // Not inside the entry stub's register restore any more.
    crate::per_cpu::clear_return_guard();
    let level = crate::task::park::Braked::new();
    // SAFETY: the interrupt's EOI was sent on the way here; this is the
    // thread's own kernel stack, at its baseline.
    unsafe { crate::arch_enable_interrupts() };
    loop {
        crate::syscall::ptrace::report(&mut user);
        if deliver_x86(&mut user) {
            crate::signal::delivery::hold_stopped_thread_on_syscall_return();
        } else if !crate::syscall::ptrace::owes_more(&mut user) {
            break;
        }
    }
    // SAFETY: masked from here to the IRETQ.
    unsafe { crate::arch_disable_interrupts() };
    drop(level);
    // The return to Ring 3 on this CPU, which may not be the one the
    // interrupt was taken on: the thread's stack in TSS.RSP0, its root in CR3,
    // and the stub's user-return CR3s cleared or set to it, as the syscall
    // exit and the stub would leave them.
    crate::per_cpu::update_tss_rsp0(crate::per_cpu::kernel_stack_top());
    if let Some(root) = crate::memory::address_space::current_for_fault().map(|space| space.root()) {
        if root != 0 {
            // SAFETY: the thread's own page-table root.
            unsafe {
                use x86_64::registers::control::{Cr3, Cr3Flags};
                crate::memory::tlb::note_root_load(root);
                Cr3::write(
                    x86_64::structures::paging::PhysFrame::containing_address(x86_64::PhysAddr::new(root)),
                    Cr3Flags::empty(),
                );
            }
            crate::per_cpu::set_saved_process_cr3(root);
        }
    }
    crate::per_cpu::set_next_cr3(0);
    if crate::per_cpu::current_thread().is_some_and(|thread| thread.needs_user_return_check()) {
        // Still owed: an interrupt as soon as Ring 3 unmasks takes it.
        crate::task::scheduler::retry_after_interrupts_x86();
    }
    // Ring 3 is user time again, as at the end of the interrupt return this
    // replaces (`ReturnUserTime`), which saw the redirected Ring 0 frame and
    // left the thread in system time.
    crate::task::thread::resume_user_time();
    // SAFETY: `user` is this thread's Ring 3 context, as delivery left it.
    unsafe { x86_user_work_exit(&user) }
}

/// One pass of the x86 continuation's delivery, in task context: what the
/// syscall return does (`syscall::handler`), plus the default dispositions
/// it leaves to an interrupt return. True when the thread is stopped and
/// no signal was delivered.
#[cfg(target_arch = "x86_64")]
fn deliver_x86(user: &mut UserFrame) -> bool {
    use crate::signal::delivery::{self, SignalDeliveryResult, X86UserReturn};
    let Some(thread_id) = crate::per_cpu::current_thread_id_lock_free() else {
        return false;
    };
    if thread_id == 0 || crate::per_cpu::current_thread().is_some_and(|thread| !thread.needs_user_return_check()) {
        return false;
    }
    let mut user_return = X86UserReturn { rip: user.rip, rsp: user.rsp, rflags: user.rflags };
    if delivery::deliver_current_timer_signal_lockless(thread_id, &mut user_return, &mut user.regs) {
        apply_x86(user, &user_return);
        return false;
    }
    let mut guard = crate::process::manager();
    let Some(manager) = guard.as_mut() else {
        return false;
    };
    let Some((_pid, process)) = manager.find_process_by_thread_mut(thread_id) else {
        return false;
    };
    delivery::check_and_fire_alarm(process);
    delivery::collect_itimer_signals(process);
    if !delivery::needs_action_on_return_to_user(process) {
        if process.signals.restore_wait_mask() {
            return true;
        }
        process.signals.clear_quiet_return_hint();
        return false;
    }
    if delivery::stop_pending_or_in_force(process) {
        return true;
    }
    if let Some(sig) = delivery::take_fatal_default_signal(process) {
        let code = delivery::signal_death_exit_code(process, sig);
        drop(guard);
        if sig != crate::signal::constants::SIGKILL {
            crate::syscall::ptrace::exiting(code, user);
        }
        delivery::exit_by_signal_on_syscall_return(sig);
    }
    if let Some(root) = process.cr3_value() {
        // SAFETY: the thread's own page-table root, for the frame write.
        unsafe {
            use x86_64::registers::control::{Cr3, Cr3Flags};
            crate::memory::tlb::note_root_load(root);
            Cr3::write(
                x86_64::structures::paging::PhysFrame::containing_address(x86_64::PhysAddr::new(root)),
                Cr3Flags::empty(),
            );
        }
    }
    let result = delivery::deliver_pending_signals(process);
    let terminated = process.is_terminated();
    drop(guard);
    let plan = match result {
        SignalDeliveryResult::Handler(plan) => plan,
        SignalDeliveryResult::Terminated(notification) => {
            delivery::notify_parent_of_termination_deferred(&notification);
            delivery::abandon_syscall_return();
        }
        SignalDeliveryResult::FrameFault | SignalDeliveryResult::DeferredExit => delivery::abandon_syscall_return(),
        SignalDeliveryResult::Delivered if terminated => delivery::abandon_syscall_return(),
        SignalDeliveryResult::Delivered | SignalDeliveryResult::NoAction => return false,
    };
    let mut regs = user.regs.clone();
    match delivery::install_planned_frame(&plan, &mut user_return, &mut regs) {
        Ok(()) if delivery::commit_planned_frame_waiting(&plan) => {
            user.regs = regs;
            apply_x86(user, &user_return);
            crate::arch_impl::x86_64::fpu::reset_current();
        }
        Err(crate::memory::anon_map::PrepareWriteError::Fault) => {
            let _ = delivery::planned_frame_fault(&plan);
            delivery::exit_frame_fault_on_syscall_return();
        }
        // Not written, or not committed: the signal stays pending, and the
        // exit's recheck re-arms an interrupt for it.
        _ => {}
    }
    false
}

#[cfg(target_arch = "x86_64")]
fn apply_x86(user: &mut UserFrame, user_return: &crate::signal::delivery::X86UserReturn) {
    user.rip = user_return.rip;
    user.rsp = user_return.rsp;
    user.rflags = user_return.rflags;
}
