//! Thread management for preemptive multitasking
//!
//! This module implements real threads with preemptive scheduling,
//! building on top of the existing async executor infrastructure.
//!
//! Architecture-specific details:
//! - x86_64: Uses RIP, RSP, RFLAGS, and general purpose registers (RAX-R15)
//! - AArch64: Uses PC (ELR_EL1), SP, SPSR, and general purpose registers (X0-X30)

use core::sync::atomic::{AtomicU64, Ordering};

#[cfg(target_arch = "x86_64")]
pub use x86_64::VirtAddr;

// Use the shared arch_stub VirtAddr for non-x86_64 architectures
#[cfg(not(target_arch = "x86_64"))]
pub use crate::memory::arch_stub::VirtAddr;

/// A program's thread has the number of its row in the process table
/// (`ProcessManager::allocate_pid`), so the first thread of a process has the
/// process's number everywhere that a program can see it. The other threads,
/// which are the kernel's own, count from here, above every number a process
/// can get (`pid_t` is 32 bits with a sign). The low bits keep them off the
/// slots that early processes take in the thread index (`rq::index`), and
/// apart from those in the 16 bits a trace record has. 0 stands for no thread.
static NEXT_THREAD_ID: AtomicU64 = AtomicU64::new(0x8000_f800);

/// The number for a new thread of the kernel.
pub fn allocate_thread_id() -> u64 {
    NEXT_THREAD_ID.fetch_add(1, Ordering::SeqCst)
}

/// Thread states
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadState {
    /// Thread is currently running on CPU
    Running,
    /// Thread is ready to run and in scheduler queue
    Ready,
    /// Thread is blocked waiting for something
    #[allow(dead_code)]
    Blocked,
    /// Thread is blocked waiting for a signal (pause syscall)
    BlockedOnSignal,
    /// Thread is blocked waiting for a child to exit (waitpid syscall)
    BlockedOnChildExit,
    /// Thread is blocked waiting for a timer to expire (nanosleep syscall)
    BlockedOnTimer,
    /// Thread is blocked waiting for device I/O completion (AHCI, etc.)
    BlockedOnIO,
    /// Thread has terminated
    Terminated,
}

#[cfg(target_arch = "aarch64")]
pub(crate) use super::lockup::WaitSite;

impl ThreadState {
    /// True for every variant the scheduler treats as parked waiting on
    /// some external event, as opposed to `Running`, `Ready`, or
    /// `Terminated`. `schedule()` and `unblock()` (task/scheduler.rs) both
    /// switch on this exact five-variant set in several places; this
    /// predicate exists so the next missed site is impossible instead of a
    /// sixth hand-copied match arm (#673 review, m4). Some call sites
    /// (per_cpu::can_schedule(), unblock()) recognize a deliberately
    /// DIFFERENT subset for their own documented reasons and do not use
    /// this predicate -- see their own comments.
    #[inline(always)]
    pub fn is_blocked(self) -> bool {
        matches!(
            self,
            ThreadState::Blocked
                | ThreadState::BlockedOnSignal
                | ThreadState::BlockedOnChildExit
                | ThreadState::BlockedOnTimer
                | ThreadState::BlockedOnIO
        )
    }
}

/// Thread privilege level
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadPrivilege {
    /// Kernel thread (Ring 0)
    Kernel,
    /// User thread (Ring 3)
    User,
}

// =============================================================================
// x86_64 CPU Context
// =============================================================================

/// CPU context saved during context switch (x86_64)
#[cfg(target_arch = "x86_64")]
#[derive(Debug, Clone)]
#[repr(C)]
pub struct CpuContext {
    /// General purpose registers
    pub rax: u64,
    pub rbx: u64,
    pub rcx: u64,
    pub rdx: u64,
    pub rsi: u64,
    pub rdi: u64,
    pub rbp: u64,
    pub rsp: u64,
    pub r8: u64,
    pub r9: u64,
    pub r10: u64,
    pub r11: u64,
    pub r12: u64,
    pub r13: u64,
    pub r14: u64,
    pub r15: u64,

    /// Instruction pointer
    pub rip: u64,

    /// CPU flags
    pub rflags: u64,

    /// Segment registers (for userspace support)
    pub cs: u64,
    pub ss: u64,
    /// Explicit ARCH_SET_FS value, including a valid zero base.
    pub user_fs_base: u64,
    pub user_fs_base_set: bool,
}

#[cfg(target_arch = "x86_64")]
impl CpuContext {
    /// Create a CpuContext from a syscall frame (captures actual register values at syscall time)
    pub fn from_syscall_frame(frame: &crate::syscall::handler::SyscallFrame) -> Self {
        Self {
            rax: frame.rax,
            rbx: frame.rbx,
            rcx: frame.rcx,
            rdx: frame.rdx,
            rsi: frame.rsi,
            rdi: frame.rdi,
            rbp: frame.rbp,
            rsp: frame.rsp,
            r8: frame.r8,
            r9: frame.r9,
            r10: frame.r10,
            r11: frame.r11,
            r12: frame.r12,
            r13: frame.r13,
            r14: frame.r14,
            r15: frame.r15,
            rip: frame.rip,
            rflags: frame.rflags,
            cs: frame.cs,
            ss: frame.ss,
            // The base that the caller runs with. After an exec that is its
            // TLS block's, which the child's own block does not stand for.
            user_fs_base: crate::tls::user_fs_base(),
            user_fs_base_set: true,
        }
    }

    /// Create a new CPU context for a thread entry point
    pub fn new(entry_point: VirtAddr, stack_pointer: VirtAddr, privilege: ThreadPrivilege) -> Self {
        Self {
            // Zero all general purpose registers
            rax: 0,
            rbx: 0,
            rcx: 0,
            rdx: 0,
            rsi: 0,
            rdi: 0,
            rbp: 0,
            // IRETQ enters kernel Rust without CALL pushing a return address.
            // Reserve its slot so the SysV callee starts with RSP % 16 == 8.
            rsp: match privilege {
                ThreadPrivilege::Kernel => (stack_pointer.as_u64() & !0xF).saturating_sub(8),
                ThreadPrivilege::User => stack_pointer.as_u64(),
            },
            r8: 0,
            r9: 0,
            r10: 0,
            r11: 0,
            r12: 0,
            r13: 0,
            r14: 0,
            r15: 0,

            // Set instruction pointer to entry point
            rip: entry_point.as_u64(),

            // Set default flags based on privilege
            // For kernel threads, start with interrupts disabled to prevent
            // immediate preemption before critical initialization
            // CRITICAL: Bit 1 (0x2) must ALWAYS be set in RFLAGS!
            rflags: match privilege {
                ThreadPrivilege::Kernel => 0x002, // No IF flag - interrupts disabled
                ThreadPrivilege::User => 0x202, // IF flag set + mandatory bit 1 - interrupts enabled
            },

            // Segments based on privilege level
            // Note: These values are just placeholders - the actual segment selectors
            // will be set correctly during context restore based on the GDT
            cs: match privilege {
                ThreadPrivilege::Kernel => 0x08, // Kernel code segment
                ThreadPrivilege::User => 0x33,   // User code segment (based on GDT log)
            },
            ss: match privilege {
                ThreadPrivilege::Kernel => 0x10, // Kernel data segment
                ThreadPrivilege::User => 0x2b,   // User data segment (based on GDT log)
            },
            user_fs_base: 0,
            user_fs_base_set: false,
        }
    }
}

// =============================================================================
// AArch64 CPU Context
// =============================================================================

/// CPU context saved during context switch (AArch64)
///
/// ARM64 calling convention (AAPCS64):
/// - X0-X7: Arguments/results (caller-saved)
/// - X8: Indirect result (caller-saved)
/// - X9-X15: Temporaries (caller-saved)
/// - X16-X17: Intra-procedure call (caller-saved)
/// - X18: Platform register (reserved)
/// - X19-X28: Callee-saved registers
/// - X29: Frame pointer (FP)
/// - X30: Link register (LR) - return address
/// - SP: Stack pointer
/// - PC: Program counter (stored in ELR_EL1 for exceptions)
#[cfg(target_arch = "aarch64")]
#[derive(Debug, Clone)]
#[repr(C)]
pub struct CpuContext {
    // All general-purpose registers x0-x30
    // We save ALL registers (not just callee-saved) because:
    // 1. Fork needs x0 for return value (child gets 0, parent gets child PID)
    // 2. Kernel thread preemption can happen mid-loop, caller-saved registers
    //    (x0-x18) may contain loop variables, pointers, etc. that must be preserved.
    pub x0: u64,
    pub x1: u64,
    pub x2: u64,
    pub x3: u64,
    pub x4: u64,
    pub x5: u64,
    pub x6: u64,
    pub x7: u64,
    pub x8: u64,
    pub x9: u64,
    pub x10: u64,
    pub x11: u64,
    pub x12: u64,
    pub x13: u64,
    pub x14: u64,
    pub x15: u64,
    pub x16: u64,
    pub x17: u64,
    pub x18: u64,
    // Callee-saved registers
    pub x19: u64,
    pub x20: u64,
    pub x21: u64,
    pub x22: u64,
    pub x23: u64,
    pub x24: u64,
    pub x25: u64,
    pub x26: u64,
    pub x27: u64,
    pub x28: u64,
    pub x29: u64, // Frame pointer (FP)
    pub x30: u64, // Link register (LR) - return address for context switch

    /// Stack pointer
    pub sp: u64,

    // For userspace threads:
    /// User stack pointer (SP_EL0)
    pub sp_el0: u64,
    /// Exception return address (user PC)
    pub elr_el1: u64,
    /// Saved program status (includes EL0 mode bits)
    pub spsr_el1: u64,
    /// Thread pointer (TPIDR_EL0) - used by musl/libc for Thread Local Storage
    pub tpidr_el0: u64,

    /// Identity word. Stamped by every constructor, never written again, and
    /// checked by the ret-based dispatch admission before a raw pointer into
    /// this row is used to restore callee-saved registers, SP and a link
    /// register. A pointer that no longer names a live `CpuContext` — a row
    /// whose `Vec` buffer moved or was freed and reused — almost never carries
    /// the word, so the admission refuses instead of restoring whatever the
    /// memory now holds. Placed last so every offset the assembly knows
    /// (x19@152 .. elr_el1@264) is unchanged; the const-asserts below pin that.
    pub magic: u64,
}

/// The value `CpuContext::magic` carries for the whole life of a context.
#[cfg(target_arch = "aarch64")]
pub const CPU_CONTEXT_MAGIC: u64 = 0x4252_5843_5458_3031; // "BRXCTX01"

#[cfg(target_arch = "aarch64")]
impl CpuContext {
    /// True when this row still looks like a live, kernel-constructed context.
    #[inline(always)]
    pub fn identity_is_intact(&self) -> bool {
        self.magic == CPU_CONTEXT_MAGIC
    }
}

#[cfg(target_arch = "aarch64")]
impl CpuContext {
    /// Create a new CPU context for a thread entry point
    pub fn new(entry_point: VirtAddr, stack_pointer: VirtAddr, privilege: ThreadPrivilege) -> Self {
        match privilege {
            ThreadPrivilege::Kernel => {
                Self::new_kernel_thread(entry_point.as_u64(), stack_pointer.as_u64())
            }
            ThreadPrivilege::User => {
                Self::new_user_thread(entry_point.as_u64(), stack_pointer.as_u64(), 0)
            }
        }
    }

    /// Create a context for a new kernel thread.
    ///
    /// The thread will start executing at `entry_point` with the given stack.
    pub fn new_kernel_thread(entry_point: u64, stack_top: u64) -> Self {
        Self {
            x0: 0, // Result register (not used for initial context)
            x1: 0,
            x2: 0,
            x3: 0,
            x4: 0,
            x5: 0,
            x6: 0,
            x7: 0,
            x8: 0,
            x9: 0,
            x10: 0,
            x11: 0,
            x12: 0,
            x13: 0,
            x14: 0,
            x15: 0,
            x16: 0,
            x17: 0,
            x18: 0,
            x19: 0,
            x20: 0,
            x21: 0,
            x22: 0,
            x23: 0,
            x24: 0,
            x25: 0,
            x26: 0,
            x27: 0,
            x28: 0,
            x29: 0,
            x30: entry_point, // LR = entry point (ret will jump here)
            sp: stack_top,
            sp_el0: 0,
            elr_el1: 0,
            // SPSR with EL1h mode and IRQs enabled
            spsr_el1: 0x5, // EL1h, DAIF clear
            tpidr_el0: 0,
            magic: CPU_CONTEXT_MAGIC,
        }
    }

    /// Create a context for a new userspace thread.
    ///
    /// The thread will start executing at `entry_point` in EL0 with the given
    /// user stack. Kernel stack is used for exception handling.
    pub fn new_user_thread(entry_point: u64, user_stack_top: u64, kernel_stack_top: u64) -> Self {
        Self {
            x0: 0, // Result register (starts at 0 for new threads)
            x1: 0,
            x2: 0,
            x3: 0,
            x4: 0,
            x5: 0,
            x6: 0,
            x7: 0,
            x8: 0,
            x9: 0,
            x10: 0,
            x11: 0,
            x12: 0,
            x13: 0,
            x14: 0,
            x15: 0,
            x16: 0,
            x17: 0,
            x18: 0,
            x19: 0,
            x20: 0,
            x21: 0,
            x22: 0,
            x23: 0,
            x24: 0,
            x25: 0,
            x26: 0,
            x27: 0,
            x28: 0,
            x29: 0,
            x30: 0,
            sp: kernel_stack_top,   // Kernel SP for exceptions
            sp_el0: user_stack_top, // User stack pointer
            elr_el1: entry_point,   // Where to jump in userspace
            // SPSR for EL0: mode=0 (EL0t), DAIF clear (interrupts enabled)
            spsr_el1: 0x0, // EL0t with interrupts enabled
            tpidr_el0: 0,  // TLS pointer, set by musl during __init_tls
            magic: CPU_CONTEXT_MAGIC,
        }
    }

    /// Create a CpuContext from an ARM64 exception frame (captures actual register values at syscall time)
    ///
    /// This captures the userspace context from the exception frame saved by the syscall entry.
    /// The exception frame contains all registers as they were at the time of the SVC instruction.
    pub fn from_aarch64_frame(
        frame: &crate::arch_impl::aarch64::exception_frame::Aarch64ExceptionFrame,
        user_sp: u64,
    ) -> Self {
        // Read TPIDR_EL0 (user TLS pointer) so forked children inherit it
        let tpidr: u64;
        unsafe {
            core::arch::asm!("mrs {}, tpidr_el0", out(reg) tpidr, options(nomem, nostack));
        }
        Self {
            // All general-purpose registers from the exception frame
            x0: frame.x0,
            x1: frame.x1,
            x2: frame.x2,
            x3: frame.x3,
            x4: frame.x4,
            x5: frame.x5,
            x6: frame.x6,
            x7: frame.x7,
            x8: frame.x8,
            x9: frame.x9,
            x10: frame.x10,
            x11: frame.x11,
            x12: frame.x12,
            x13: frame.x13,
            x14: frame.x14,
            x15: frame.x15,
            x16: frame.x16,
            x17: frame.x17,
            x18: frame.x18,
            x19: frame.x19,
            x20: frame.x20,
            x21: frame.x21,
            x22: frame.x22,
            x23: frame.x23,
            x24: frame.x24,
            x25: frame.x25,
            x26: frame.x26,
            x27: frame.x27,
            x28: frame.x28,
            x29: frame.x29,       // Frame pointer
            x30: frame.x30,       // Link register
            sp: 0,                // Kernel SP will be set when scheduling
            sp_el0: user_sp,      // User stack pointer (passed separately since it's in SP_EL0)
            elr_el1: frame.elr,   // Return address (where to resume after syscall)
            spsr_el1: frame.spsr, // Saved program status
            tpidr_el0: tpidr,     // User TLS pointer (inherited by forked child)
            magic: CPU_CONTEXT_MAGIC,
        }
    }
}

/// The timer-heap pops seen during one timed wait. Armed with the wait's
/// deadline when the wait is published; only a heap entry carrying that
/// deadline belongs to the wait. An entry left by an earlier wait on the same
/// thread carries a different deadline and is counted, not attributed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimerPopRecord {
    /// The deadline the current wait armed, in monotonic nanoseconds.
    pub deadline_ns: u64,
    /// What the pop of this wait's own entry saw.
    pub own_entry: TimerPop,
    /// Expired entries from earlier waits that were discarded during this one.
    pub stale_entries: u32,
}

impl TimerPopRecord {
    pub fn armed(deadline_ns: u64) -> Self {
        Self {
            deadline_ns,
            own_entry: TimerPop::NotPopped,
            stale_entries: 0,
        }
    }
}

/// What `Scheduler::wake_expired_timers` saw when it popped a wait's own entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimerPop {
    /// The entry has not expired yet.
    NotPopped,
    /// `wake_time_ns` still held the deadline, so the pop ended the wait.
    WakeTimeSet,
    /// `wake_time_ns` had been cleared, so the pop was a no-op. A wait still
    /// blocked at that point has lost its deadline.
    WakeTimeCleared,
}

/// CPU time of one process: what every copy of every thread it has had was
/// charged, and what the children it has waited for used. Shared by the rows
/// of a thread group, so each thread reads the same totals. Atomic so the
/// scheduler charges it without the process manager lock.
///
/// Two clocks are kept. Timer ticks (`own`, `children`) feed /proc and the CPU
/// resource limit. Nanoseconds split between user and system mode, stamped at
/// kernel entry and exit (`Thread::switch_timer_mode`) and charged at ticks,
/// switches and exits (`Thread::update_timer_cpu`), feed getrusage, times,
/// the CPU-time clocks and timers, and ITIMER_VIRTUAL and ITIMER_PROF.
#[derive(Default)]
pub struct CpuAccount {
    pub finished: super::usage::Totals,
    pub waited: super::usage::Totals,
    /// Immutable thread-group identity, shared by every CLONE_THREAD member.
    pub process_id: u64,
    /// The process's PID namespace, for good, and its number there, which getpid(2)
    /// returns.
    pub pid_ns: crate::process::pid_ns::PidNs,
    pub shown_id: u64,
    /// Set for good once the process is in a user namespace other than the first, which
    /// no process comes back to.
    in_user_ns: core::sync::atomic::AtomicBool,
    own: AtomicU64,
    children: AtomicU64,
    pub user_ns: AtomicU64,
    pub system_ns: AtomicU64,
    children_user_ns: AtomicU64,
    children_system_ns: AtomicU64,
    /// acct(5) ASU: a privileged operation succeeded for this process.
    used_privilege: core::sync::atomic::AtomicBool,
    /// acct(2): this process's record has been queued.
    accounted: core::sync::atomic::AtomicBool,
    /// acct(2): the record this process's exit queues, held here until it
    /// is written, so queueing it only links this account (`process::acct`).
    pub(crate) acct: crate::process::acct::Cell,
    /// acct(5) ac_mem: the resident page-milliseconds of the address spaces
    /// this process has left (`leave_space`).
    resident_area: AtomicU64,
    /// The address space whose page-time counts for this process: 0 for the one
    /// it was made with, or `BORROWED_SPACE`.
    counted_space: AtomicU64,
    /// The process has ended, which a wait and a pidfd both read here, and its
    /// leader has been reaped. Set under PROCESS_MANAGER, and read by pidfds without
    /// it (`syscall::pidfd`).
    exited: core::sync::atomic::AtomicBool,
    reaped: core::sync::atomic::AtomicBool,
    /// Odd once its first thread has ended, whatever the others do. An exec by
    /// another thread gives the process a first thread again, and the next number.
    first_turns: core::sync::atomic::AtomicU32,
}

/// `CpuAccount::counted_space` of a process on its creator's memory.
const BORROWED_SPACE: u64 = u64::MAX;

impl CpuAccount {
    pub fn new(process_id: u64) -> Self {
        Self { process_id, shown_id: process_id, ..Self::default() }
    }

    /// `new`, for a process of `pid_ns`, which has given it its number.
    pub fn new_in(process_id: u64, pid_ns: crate::process::pid_ns::PidNs) -> Self {
        let shown_id = pid_ns.number(crate::process::ProcessId::new(process_id));
        Self { process_id, shown_id, pid_ns, ..Self::default() }
    }

    /// The process is in a user namespace of its own from now on.
    pub fn enter_user_ns(&self) {
        self.in_user_ns.store(true, Ordering::Release);
    }

    pub fn in_user_ns(&self) -> bool {
        self.in_user_ns.load(Ordering::Acquire)
    }

    /// The process performed a privileged operation (`privilege::require`).
    pub fn note_privilege(&self) {
        self.used_privilege.store(true, Ordering::Relaxed);
    }

    pub fn used_privilege(&self) -> bool {
        self.used_privilege.load(Ordering::Relaxed)
    }

    /// True for the one caller that may queue this process's acct record.
    pub fn claim_accounting(&self) -> bool {
        !self.accounted.swap(true, Ordering::AcqRel)
    }

    /// A row of the process leaves `space`, before `AddressSpace::leave_row`
    /// and under PROCESS_MANAGER. The peak of resident memory is the space's,
    /// so each process that ran there reports it as getrusage's ru_maxrss. The
    /// space's area, for acct(5)'s average, goes to one process at a time: the
    /// one it was made for, and what is left after that to the last one there.
    pub fn leave_space(&self, space: &crate::memory::address_space::AddressSpace) {
        let mut tables = space.tables();
        let Some(table) = tables.table.as_mut() else {
            return;
        };
        self.finished.peak(table.resident.peak * 4);
        let counted = self.counted_space.load(Ordering::Relaxed);
        if counted == 0 || counted == space.id() || space.rows() == 1 {
            let area = table.resident.take_area(crate::time::get_monotonic_time());
            self.resident_area.fetch_add(area, Ordering::Relaxed);
        }
    }

    /// The process runs from now on on `space`, which its exec made. Until now
    /// the space it left was counted.
    pub fn enter_new_space(&self, space: &crate::memory::address_space::AddressSpace) {
        if let Some(table) = space.tables().table.as_mut() {
            table.resident.take_area(crate::time::get_monotonic_time());
        }
        self.counted_space.store(space.id(), Ordering::Relaxed);
    }

    /// The process, a new one, runs on its creator's address space (CLONE_VM).
    pub fn borrow_space(&self) {
        self.counted_space.store(BORROWED_SPACE, Ordering::Relaxed);
    }

    /// Resident page-milliseconds of the address spaces left so far.
    pub fn resident_area(&self) -> u64 {
        self.resident_area.load(Ordering::Relaxed)
    }

    /// The process has ended (`ProcessManager::publish_end`).
    pub fn mark_exited(&self) {
        self.exited.store(true, Ordering::Release);
    }

    pub fn exited(&self) -> bool {
        self.exited.load(Ordering::Acquire)
    }

    /// Its first thread has ended, or there is one again. PROCESS_MANAGER held.
    pub fn set_first_ended(&self, ended: bool) {
        let turns = self.first_turns.load(Ordering::Relaxed);
        if (turns % 2 != 0) != ended {
            self.first_turns.store(turns.wrapping_add(1), Ordering::Release);
        }
    }

    pub fn first_ended(&self) -> bool {
        self.first_turns() % 2 != 0
    }

    pub fn first_turns(&self) -> u32 {
        self.first_turns.load(Ordering::Acquire)
    }

    /// The thread group's leader has been reaped by a waiter.
    pub fn mark_reaped(&self) {
        self.reaped.store(true, Ordering::Release);
    }

    pub fn reaped(&self) -> bool {
        self.reaped.load(Ordering::Acquire)
    }

    /// User and system nanoseconds charged so far.
    pub fn split_ns(&self) -> (u64, u64) {
        (self.user_ns.load(Ordering::Relaxed), self.system_ns.load(Ordering::Relaxed))
    }

    /// User and system nanoseconds of the children waited for.
    pub fn children_split_ns(&self) -> (u64, u64) {
        (
            self.children_user_ns.load(Ordering::Relaxed),
            self.children_system_ns.load(Ordering::Relaxed),
        )
    }

    /// Add a waited-for child's user and system time, its own and its
    /// children's, in nanoseconds.
    pub fn add_children_ns(&self, user_ns: u64, system_ns: u64) {
        self.children_user_ns.fetch_add(user_ns, Ordering::Relaxed);
        self.children_system_ns.fetch_add(system_ns, Ordering::Relaxed);
    }

    pub fn charge(&self, ticks: u64) {
        self.own.fetch_add(ticks, Ordering::Relaxed);
    }

    pub fn ticks(&self) -> u64 {
        self.own.load(Ordering::Relaxed)
    }

    /// Add a waited-for child's time, its own and its children's.
    pub fn add_children(&self, ticks: u64) {
        self.children.fetch_add(ticks, Ordering::Relaxed);
    }

    pub fn children_ticks(&self) -> u64 {
        self.children.load(Ordering::Relaxed)
    }
}

/// A thread's scheduling policy and real-time priority (#1320).
///
/// SCHED_FIFO and SCHED_RR threads run ahead of every other thread, higher
/// priority first. A SCHED_FIFO thread keeps its processor until it blocks,
/// yields or a higher-priority thread is ready; a SCHED_RR thread also gives
/// it up to another of its priority at the end of each quantum. SCHED_OTHER
/// and SCHED_BATCH threads share what is left, in turn, and SCHED_IDLE threads
/// run only when nothing else can.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SchedPolicy {
    /// SCHED_OTHER (0), SCHED_FIFO (1), SCHED_RR (2), SCHED_BATCH (3) or
    /// SCHED_IDLE (5); or `KERNEL`, which no user thread can have.
    pub policy: u8,
    /// 1 to 99 for SCHED_FIFO and SCHED_RR, 0 for the others.
    pub priority: u8,
    /// The thread called sched_yield: the next reschedule puts it behind the
    /// other threads of its priority.
    pub yielded: bool,
    /// SCHED_RESET_ON_FORK: a thread or process this one creates starts with
    /// SCHED_OTHER in place of a real-time policy, and without the flag.
    pub reset_on_fork: bool,
    /// SCHED_RR, and SCHED_OTHER and SCHED_BATCH: the CPU time, in timer
    /// ticks, the thread has used of its current quantum. A preemption leaves
    /// it; the quantum's end resets it, and so does the end of a SCHED_OTHER
    /// or SCHED_BATCH turn for any other reason (`Thread::settle_outgoing`).
    pub rr_used: u64,
    /// The thread's total CPU time when `rr_used` was last brought up to
    /// date.
    pub rr_seen: u64,
    /// Decided when the thread was switched out: it goes back to the head of
    /// its priority rather than behind the others (`Thread::settle_outgoing`).
    pub head_on_requeue: bool,
    /// The rank the thread inherits from the threads blocked on the
    /// priority-inheritance futexes it owns, directly or through a chain of
    /// owners (FUTEX_LOCK_PI); 0 for none.
    pub inherited: u8,
    /// The rank of the highest priority ceiling of the PTHREAD_PRIO_PROTECT
    /// mutexes the thread holds (`sys_breenix_prio_ceiling`); 0 for none.
    pub ceiling: u8,
    /// The thread is exiting, on its own way out of the kernel, and has left
    /// the priority-inheritance futexes it owned (`futex::pi_thread_exit`):
    /// one it still names as owner is treated as having lost its owner.
    pub pi_exited: bool,
}

impl SchedPolicy {
    pub const OTHER: u8 = 0;
    pub const FIFO: u8 = 1;
    pub const RR: u8 = 2;
    pub const BATCH: u8 = 3;
    pub const IDLE: u8 = 5;
    /// The kernel threads that end processes killed by a fatal signal and
    /// drain deferred reclamation: they rank above the real-time priorities
    /// (rank 101 against at most 100), so runnable SCHED_FIFO threads on each
    /// CPU cannot keep a group's deaths from being carried out or dead address
    /// spaces from being freed.
    pub const KERNEL: u8 = 0x80;
    /// A thread's policy until it is changed: SCHED_OTHER.
    pub const DEFAULT: Self = Self {
        policy: Self::OTHER,
        priority: 0,
        yielded: false,
        reset_on_fork: false,
        rr_used: 0,
        rr_seen: 0,
        head_on_requeue: false,
        inherited: 0,
        ceiling: 0,
        pi_exited: false,
    };
    /// A SCHED_RR quantum, in timer ticks (`sched_rr_get_interval`).
    pub const RR_QUANTUM_TICKS: u64 = 10;
    /// The policy of the kernel's fatal-exit and reclaim threads (`KERNEL`).
    pub const KERNEL_EXIT: Self = Self {
        policy: Self::KERNEL,
        ..Self::DEFAULT
    };

    pub fn is_realtime(&self) -> bool {
        matches!(self.policy, Self::FIFO | Self::RR)
    }

    /// Where the thread stands in a run queue: SCHED_IDLE lowest, then
    /// SCHED_OTHER and SCHED_BATCH, then real-time threads by priority, then
    /// the kernel's fatal-exit thread. A priority inherited through a
    /// priority-inheritance futex, or taken from a priority-protect mutex's
    /// ceiling, raises it (`inherited`, `ceiling`).
    pub fn rank(&self) -> u8 {
        self.own_rank().max(self.inherited).max(self.ceiling)
    }

    /// The rank of the thread's own policy and priority, before anything it
    /// inherits or takes from a ceiling.
    pub fn own_rank(&self) -> u8 {
        match self.policy {
            Self::IDLE => 0,
            Self::FIFO | Self::RR => 1 + self.priority,
            Self::KERNEL => 101,
            _ => 1,
        }
    }

    /// Whether the thread runs above its own rank, on an inherited priority
    /// or a ceiling. It then keeps its processor as a SCHED_FIFO thread
    /// would, unless it is a SCHED_RR thread.
    pub fn is_boosted(&self) -> bool {
        self.rank() > self.own_rank()
    }

    /// `new`, with what this policy holds that sched_setscheduler does not
    /// set: the inherited rank, the ceiling and the exit mark.
    pub fn keeping_boosts(&self, new: Self) -> Self {
        Self {
            inherited: self.inherited,
            ceiling: self.ceiling,
            pi_exited: self.pi_exited,
            ..new
        }
    }

    /// The policy a thread or process created by one with this policy starts
    /// with (fork, clone).
    pub fn for_child(self) -> Self {
        if self.reset_on_fork {
            Self {
                policy: if self.is_realtime() { Self::OTHER } else { self.policy },
                ..Self::DEFAULT
            }
        } else {
            Self {
                yielded: false,
                rr_used: 0,
                rr_seen: 0,
                head_on_requeue: false,
                inherited: 0,
                ceiling: 0,
                pi_exited: false,
                ..self
            }
        }
    }
}

/// Stable IRQ registration owned by the admitted scheduler thread. IRQ
/// readers access this allocation without borrowing the mutable thread.
pub(crate) struct ThreadWake {
    pub(crate) node: super::wake_inbox::WakeNode,
    #[cfg(target_arch = "aarch64")]
    pub(crate) thread: core::sync::atomic::AtomicPtr<Thread>,
    #[cfg(target_arch = "aarch64")]
    pub(crate) index_next: core::sync::atomic::AtomicPtr<ThreadWake>,
    #[cfg(target_arch = "aarch64")]
    pub(crate) cpu: core::sync::atomic::AtomicUsize,
    #[cfg(target_arch = "aarch64")]
    pub(crate) timer_group: core::sync::atomic::AtomicUsize,
    #[cfg(target_arch = "aarch64")]
    pub(crate) terminated: core::sync::atomic::AtomicBool,
}

impl ThreadWake {
    pub(crate) fn new(
        tid: u64,
        #[cfg(target_arch = "aarch64")] thread: *mut Thread,
    ) -> Self {
        Self {
            node: super::wake_inbox::WakeNode::new(tid),
            #[cfg(target_arch = "aarch64")]
            thread: core::sync::atomic::AtomicPtr::new(thread),
            #[cfg(target_arch = "aarch64")]
            index_next: core::sync::atomic::AtomicPtr::new(core::ptr::null_mut()),
            #[cfg(target_arch = "aarch64")]
            cpu: core::sync::atomic::AtomicUsize::new(0),
            #[cfg(target_arch = "aarch64")]
            timer_group: core::sync::atomic::AtomicUsize::new(0),
            #[cfg(target_arch = "aarch64")]
            terminated: core::sync::atomic::AtomicBool::new(false),
        }
    }
}

/// Extended Thread Control Block for preemptive multitasking
pub struct Thread {
    /// Thread ID
    pub id: u64,
    pub(crate) wake: Option<alloc::sync::Arc<ThreadWake>>,
    /// The park contract's per-thread state: the wait word and the baseline
    /// (`task::park`, E2.2).
    pub(crate) park: super::park::ParkState,

    /// Thread name (for debugging)
    pub name: alloc::string::String,

    /// Current state
    pub state: ThreadState,

    /// Owns this thread's atomic record while it is blocked.
    #[cfg(target_arch = "aarch64")]
    pub(crate) wait_site: WaitSite,

    #[cfg(target_arch = "aarch64")]
    pub(crate) lockup_progress: super::lockup::ThreadProgress,

    /// Advances when the scheduler saves this thread while it is blocked on I/O.
    #[cfg(target_arch = "aarch64")]
    pub(crate) io_park_epoch: AtomicU64,

    /// CPU context (registers)
    pub context: CpuContext,

    /// x87/SSE registers while the thread is not current on a CPU
    #[cfg(target_arch = "x86_64")]
    pub fpu: Option<crate::arch_impl::x86_64::fpu::FpuState>,

    /// FP/SIMD registers while the thread is not current on a CPU, stored
    /// where a context switch saves the thread's registers and loaded by
    /// `arch_impl::aarch64::fpsimd::load_incoming`
    #[cfg(target_arch = "aarch64")]
    pub fpsimd: crate::signal::FpsimdContext,

    /// Stack information
    pub stack_top: VirtAddr,
    pub stack_bottom: VirtAddr,

    /// Kernel stack for syscalls/interrupts (only for userspace threads)
    pub kernel_stack_top: Option<VirtAddr>,

    /// Kernel stack allocation (must be kept alive for RAII)
    #[allow(dead_code)]
    pub kernel_stack_allocation: Option<crate::memory::kernel_stack::KernelStack>,

    /// TLS block address
    pub tls_block: VirtAddr,

    /// Scheduling policy and real-time priority (sched_setscheduler).
    pub sched: SchedPolicy,

    /// Time slice remaining (in timer ticks)
    pub time_slice: u32,

    /// Entry point function
    pub entry_point: Option<fn()>,

    /// Privilege level
    pub privilege: ThreadPrivilege,

    /// Has this thread ever run? (false for brand new threads)
    pub has_started: bool,

    /// Is the thread blocked inside a syscall? (for pause/waitpid)
    /// When true, the thread should resume in kernel mode, not userspace.
    /// This prevents the scheduler from restoring stale userspace context.
    pub blocked_in_syscall: bool,

    /// Set while the thread sleeps in a device completion wait that signals
    /// cannot end (`Completion::wait_timeout_uninterruptible`), so procfs
    /// reports it in Linux's uninterruptible state `D`. Meaningful only while
    /// the state is `BlockedOnIO`; the wait clears it when it resumes.
    pub uninterruptible_io: bool,

    /// Was this thread's context saved by schedule_from_kernel() (inline schedule)?
    /// When true, the thread should be resumed via ret-based dispatch (restore
    /// callee-saved regs + SP, then ret to x30) instead of ERET. This avoids
    /// the CPU 0 IRQ death bug where ERET dispatches a thread into code that
    /// re-masks DAIF.I (e.g., inside a without_interrupts block).
    /// Matches Linux's cpu_switch_to approach: kernel-to-kernel switches use ret.
    pub saved_by_inline_schedule: bool,

    /// Kernel PSTATE captured by the ret-based inline schedule path.
    /// `context.spsr_el1` remains paired with `context.elr_el1`; inline resume
    /// metadata must not turn a saved user PC into an apparent EL1 return.
    pub inline_schedule_spsr: u64,

    /// Diagnostic: pre-save ELR observed immediately before the inline asm save.
    /// This preserves evidence when the inline resume PC differs from stale ELR.
    pub inline_schedule_prev_elr: u64,

    /// Diagnostic: caller LR saved in the suspended schedule_from_kernel() frame.
    /// Used to detect whether the inline-saved kernel frame is already corrupt
    /// by the time a later exception save overwrites this thread's context.
    pub inline_schedule_caller_lr: u64,

    /// Diagnostic: original SP of the suspended schedule_from_kernel() frame.
    /// Used to distinguish dormant-frame overwrite from later publication of an
    /// incorrect thread.context.sp value.
    pub inline_schedule_saved_sp: u64,

    /// Saved userspace context when blocked in syscall (for signal delivery)
    /// When a thread blocks in a syscall (pause/waitpid), we save the pre-syscall
    /// userspace context here. If a signal arrives while blocked, we use this
    /// context to deliver the signal handler (with RAX = -EINTR).
    pub saved_userspace_context: Option<CpuContext>,

    /// Absolute monotonic wake time in nanoseconds (for nanosleep)
    /// When set, the scheduler will unblock this thread when the monotonic
    /// clock reaches this value.
    pub wake_time_ns: Option<u64>,
    /// Re-evaluate this wait when CLOCK_REALTIME changes.
    pub realtime_sleep: bool,

    /// What `Scheduler::wake_expired_timers` has done with the timer-heap
    /// entries of this thread's current timed wait, keyed by the deadline the
    /// wait armed. `None` while the current wait has no deadline. Read by the
    /// futex timed-wait record (#608 F4).
    pub timer_pop: Option<TimerPopRecord>,

    /// Counter-backed tick timestamp when this thread started its current run.
    pub run_start_ticks: u64,

    /// Accumulated CPU ticks consumed by this thread across all scheduling quanta.
    /// Updated in schedule() when the thread is switched out.
    pub cpu_ticks_total: u64,

    pub resource_limits: Option<alloc::sync::Arc<crate::process::limits::Limits>>,
    /// The process account every tick in `cpu_ticks_total` is also charged
    /// to, so a process's CPU time outlives its threads. Attached when the
    /// thread becomes a process's main thread; None for kernel threads.
    pub cpu_account: Option<alloc::sync::Arc<CpuAccount>>,
    pub signals: alloc::sync::Arc<crate::signal::ThreadSignals>,
    pub signal_timers: Option<alloc::sync::Arc<crate::signal::IntervalTimers>>,
    /// The address space this thread runs on (`memory::address_space`): set
    /// before it first runs and replaced only by its own exec commit, so the
    /// thread reads it without a lock. Empty for kernel threads.
    pub address_space: Option<alloc::sync::Arc<crate::memory::address_space::AddressSpace>>,

    /// Owner PID for per-process CPU accounting in top. Idle threads and
    /// kernel threads without a process leave this unset.
    pub owner_pid: Option<u64>,
    /// Its number in a PID namespace of its own (`process::pid_ns`), and 0 in the
    /// first one, where `number` is it.
    pub ns_number: u64,

    /// Last known good TTBR0/CR3 value for this thread's userspace address space.
    /// On ARM64 this lets the scheduler resume blocked-in-syscall threads without
    /// taking PROCESS_MANAGER in the hot dispatch path when the lock is contended.
    /// On x86_64 it is the root a user thread is dispatched on, filled at its
    /// first dispatch and replaced by exec (`interrupts::context_switch`).
    pub cached_ttbr0: u64,

    /// How many times this thread has parked on one of the kernel's halt
    /// primitives -- `crate::arch_halt_with_interrupts`, `crate::arch_halt`,
    /// the private one in `graphics/render_task.rs` -- or in the
    /// loop that parks on a raw `enable_and_hlt`/`wfi` and bumps this by hand
    /// (`task/executor.rs`'s `sleep_if_idle`, once per arch arm). Between them those are
    /// the park points of every blocking wait loop in the kernel (#772).
    /// Ruling R113 (2026-09-03) retired the proxy; the split this count feeds
    /// is its replacement.
    /// `crate::arch_halt_with_interrupts` carries the full park census,
    /// including the two families of halt loop that are NOT counted -- the 6
    /// raw `enable_and_hlt` idle and terminal loops, and the bare-halt
    /// instruction sites beyond them.
    // claim-lint:ok: 25 of 25 arch_halt_with_interrupts call sites and 24 of 24
    // arch_halt call sites under kernel/src reach a bump, counted by grep in
    // this slot.
    ///
    /// The dispatch mark stamps this value at dispatch; the save site reads it
    /// again. A save whose frame is byte-identical to the mark therefore splits
    /// two ways that used to be recorded as one: the thread went round its wait
    /// loop and re-parked on the same halt (the count advanced), or it retired
    /// no instructions (the count is unchanged).
    ///
    /// Bumped in thread context, read from the interrupt-return path on the same
    /// CPU, so it is an atomic rather than a plain `u64`. Relaxed ordering is
    /// enough: the value is only ever compared against a stamp of itself.
    pub wait_loop_iters: AtomicU64,

    /// Kill custody: the low bits count the kernel sections this thread is
    /// inside that a SIGKILL must let it finish, and `KILL_CLAIMED` records
    /// that `kill_process_now` has taken the thread, and `KILL_PENDING` that
    /// it left SIGKILL pending instead. Entry and claim are both
    /// compare-and-swap on this one word, so a thread is never killed inside a
    /// section and never enters one once claimed. See `KillCustody`.
    pub kill_custody: AtomicU64,
    /// x86_64: the key group of this thread's private futexes, plus one: its
    /// address space's lifetime id, or its pid. 0 until a futex call has read
    /// it from the process row; exec clears it. A private futex call that
    /// finds it set keys the word without PROCESS_MANAGER (#1650).
    pub futex_group: AtomicU64,

    /// Optional CPU target: `Some(pin)` pins the thread; the empty state permits
    /// migration.
    ///
    /// The pin carries *why* it exists, because the two reasons need opposite
    /// treatment when the home CPU stops dispatching. See `CpuPin`.
    ///
    /// Nothing in this tree stamps a pin yet: `spawn_on_cpu` is the only
    /// function that writes this field and it has 0 callers, as does the
    /// `kthread_run_on_cpu` that wraps it. 14 of 15 sites that build a
    /// `Thread` set this to `None` outright -- both child-creation paths
    /// included, because a pin is not inherited -- and the 15th, the `Clone`
    /// impl, carries whatever its source held, which is the empty state today.
    ///
    /// The field lives in two copies -- this process-table row and the
    /// publication clone `publish_to_scheduler` hands the scheduler -- and the
    /// scheduler's copy is the one every placement decision reads:
    /// `find_target_cpu_for_wakeup`, the park, and `add_thread_inner`'s
    /// publication discard all reach it through `self.get_thread*`, never
    /// through the process table. Nothing clears a live pin, so the two cannot
    /// drift while a thread runs; the one write that corrects a pin
    /// (`add_thread_inner`, on a pin the online bound rejected) happens after
    /// the publication clone has been pushed, so it corrects the copy the
    /// scheduler reads.
    // claim-lint:ok: 14 of 15 `Thread` build sites in kernel/src carry
    // `cpu_affinity: None`, and `spawn_on_cpu` has 1 call site
    // (`kthread::kthread_run_on_cpu`) which itself has 0 -- all counted by grep
    // over kernel/src in this round.
    pub cpu_affinity: Option<CpuPin>,
}

/// Why a thread is pinned to one CPU, alongside which CPU that is.
///
/// The kind is not decoration: it decides what happens when the home CPU stops
/// accepting wakeups.
///
/// * `per_cpu_worker` -- the thread services state that lives in that CPU's
///   per-CPU block (`deferred/N` and its word of posted work). Running it
///   anywhere else reads the wrong bitmap, so migrating it is not a legal
///   disposition; if its home CPU is offline or stalled it stays parked until
///   the home CPU comes back. Linux parks per-CPU kthreads on CPU-down for the
///   same reason.
/// * not a worker -- a temporary hold pen: placement only, released by whoever
///   set it. Parking one of those would strand whatever the pen is holding, so
///   a hold-pen pin is retained on its queue rather than parked.
///
/// The dispositions those two kinds imply are not implemented here. This branch
/// lands the representation and the one placement arm that reads it; the wake
/// filter, the park protocol and the steal/reclaim dispositions are separate
/// changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuPin {
    /// The CPU this thread must run on.
    pub cpu: usize,
    /// Whether the pin exists because the work itself is CPU-local.
    pub per_cpu_worker: bool,
    /// The CPUs the thread may run on, as sched_getaffinity reports them;
    /// `cpu` is one of them.
    pub allowed: u64,
    /// Whether a child created by fork or clone inherits the pin: a CPU
    /// affinity sched_setaffinity set is inherited, as on Linux; a per-CPU
    /// worker's or a hold pen's is not.
    pub inherited: bool,
    /// Whether the pin was set while its thread stood on another CPU -- running
    /// there, or named there by a handoff record or a held wake -- so that
    /// the thread's next placement is the pin's own move to `cpu`, not a
    /// migration of a thread already at home. 3 of 3 constructors below leave
    /// it false; `set_user_affinity` sets it, and the migration guard clears
    /// it once it places the thread on `cpu`.
    pub relocating: bool,
}

/// `CpuPin` values minted since boot, by any of its constructors.
///
/// Monotonic: it is never decremented, so it over-counts a pin that was built
/// and then dropped or cleared, and it under-counts by 0. A reading of 0 is
/// therefore a statement that 0 `Thread::cpu_affinity` fields in the kernel
/// hold `Some`, which is what `Scheduler::retain_cpu_affine_thread` reads it
/// for: on that reading the guard answers "no constraint" from 1 relaxed load
/// and 1 compare, instead of searching `self.threads` once per migration site.
/// claim-lint:ok: every constructor of `CpuPin` increments this and 0
/// `CpuPin { .. }` literals exist in kernel/src outside the type's own
/// definition, both counted by
/// `tests/loopback_pump_structure.rs::every_cpu_pin_is_minted_by_a_counting_constructor`
///
/// The increment happens inside the constructor, before the value can be
/// stored into a thread row, and a row only becomes visible to another CPU
/// through the scheduler lock -- so the lock's release/acquire pair is the edge
/// that keeps a live pin from being paired with a 0 reading here, and
/// `Relaxed` is enough for the counter's own accesses.
pub static CPU_PINS_STAMPED: AtomicU64 = AtomicU64::new(0);

impl CpuPin {
    /// The pin a child of a thread holding `pin` starts with.
    pub fn for_child(pin: Option<CpuPin>) -> Option<CpuPin> {
        // A child starts on its pin's CPU, so it has no move to make.
        pin.filter(|pin| pin.inherited).map(|mut pin| {
            pin.relocating = false;
            pin
        })
    }

    /// A pin whose work lives in `cpu`'s per-CPU state.
    pub fn per_cpu_worker(cpu: usize) -> Self {
        CPU_PINS_STAMPED.fetch_add(1, Ordering::Relaxed);
        Self {
            cpu,
            per_cpu_worker: true,
            allowed: 1 << cpu,
            inherited: false,
            relocating: false,
        }
    }

    /// The pin sched_setaffinity sets on a user thread allowed to run only on
    /// the CPUs in `allowed`: it runs on `cpu`, one of them, and is placed
    /// there and on no other CPU, as a per-CPU worker is, so a wake held for
    /// a CPU that stopped dispatching waits for it rather than migrating.
    /// Allowed several CPUs but not all, the thread still runs on the one.
    pub fn user_affinity(cpu: usize, allowed: u64) -> Self {
        CPU_PINS_STAMPED.fetch_add(1, Ordering::Relaxed);
        Self {
            cpu,
            per_cpu_worker: true,
            allowed,
            inherited: true,
            relocating: false,
        }
    }

    /// A hold-pen pin: placement only, released by whoever set it.
    ///
    /// No caller yet -- the aarch64 testing-profile loader that stages user
    /// threads on the boot CPU is a separate change. It is defined here because
    /// the kind is what makes the two pins distinguishable at all, and a pin
    /// type with only one kind cannot carry the distinction the reclaim
    /// disposition will read.
    pub fn hold_pen(cpu: usize) -> Self {
        CPU_PINS_STAMPED.fetch_add(1, Ordering::Relaxed);
        Self {
            cpu,
            per_cpu_worker: false,
            allowed: 1 << cpu,
            inherited: false,
            relocating: false,
        }
    }
}

/// Set in `Thread::kill_custody` once a kill has claimed the thread.
const KILL_CLAIMED: u64 = 1 << 63;

/// Set in `Thread::kill_custody` once a kill has been left pending for the
/// thread because it was inside a section: see `mark_kill_pending`.
const KILL_PENDING: u64 = 1 << 62;

/// The bits of `Thread::kill_custody` that count open sections.
const CUSTODY_COUNT: u64 = !(KILL_CLAIMED | KILL_PENDING);

impl Thread {
    /// This thread is being switched out while it can still run: decide
    /// whether it goes back to the head of its priority (#1320). A SCHED_FIFO
    /// thread does unless it yielded; a SCHED_RR thread does unless it yielded
    /// or has used up its quantum, which then starts again. A SCHED_OTHER or
    /// SCHED_BATCH thread does while its turn lasts (`nice_quantum::keeps_turn`,
    /// given its `rivals`), and its next turn starts when this one
    /// ends. Any other thread goes behind the rest. Records the decision for
    /// the requeue (`head_on_requeue`) and returns it.
    pub fn settle_outgoing(&mut self, now: u64, rivals: super::nice_quantum::Rivals) -> bool {
        let total = self.cpu_ticks_total + now.saturating_sub(self.run_start_ticks);
        let quantum = self.quantum_ticks();
        let takes_turns = self.takes_turns();
        let sched = &mut self.sched;
        let yielded = core::mem::take(&mut sched.yielded);
        let boosted = sched.is_boosted();
        let head = match sched.policy {
            SchedPolicy::FIFO => !yielded,
            _ if boosted && sched.policy != SchedPolicy::RR => !yielded,
            SchedPolicy::RR => {
                sched.rr_used += total.saturating_sub(sched.rr_seen);
                sched.rr_seen = total;
                if yielded || sched.rr_used >= SchedPolicy::RR_QUANTUM_TICKS {
                    sched.rr_used = 0;
                    false
                } else {
                    true
                }
            }
            _ if takes_turns => {
                sched.rr_used += total.saturating_sub(sched.rr_seen);
                sched.rr_seen = total;
                let keeps = super::nice_quantum::keeps_turn(sched.rr_used, quantum, yielded, rivals);
                if !keeps {
                    sched.rr_used = 0;
                }
                keeps
            }
            _ => false,
        };
        sched.head_on_requeue = head;
        head
    }

    /// The ticks left of the turn a SCHED_OTHER or SCHED_BATCH thread holds,
    /// read just after `settle_outgoing` kept the turn; no value for a thread
    /// that does not hold one.
    pub fn turn_left(&self) -> Option<u32> {
        (self.takes_turns() && self.sched.head_on_requeue).then(|| {
            let left = u64::from(self.quantum_ticks()).saturating_sub(self.sched.rr_used);
            left.clamp(1, u64::from(super::nice_quantum::MAX_TICKS)) as u32
        })
    }

    /// This thread is being switched out and cannot run: a yield is used up,
    /// it is requeued behind the others when it wakes, and a SCHED_OTHER or
    /// SCHED_BATCH thread's turn ends, so it starts a whole quantum when it
    /// next runs.
    pub fn settle_blocked(&mut self, now: u64) {
        let total = self.cpu_ticks_total + now.saturating_sub(self.run_start_ticks);
        let takes_turns = self.takes_turns();
        let sched = &mut self.sched;
        sched.yielded = false;
        sched.head_on_requeue = false;
        if takes_turns {
            sched.rr_used = 0;
            sched.rr_seen = total;
        }
    }

    /// Whether the thread's turns on a CPU are set by its nice value: a
    /// SCHED_OTHER or SCHED_BATCH thread not running on a boosted rank.
    #[inline]
    fn takes_turns(&self) -> bool {
        matches!(self.sched.policy, SchedPolicy::OTHER | SchedPolicy::BATCH) && !self.sched.is_boosted()
    }

    /// What threads that take turns at each reschedule share
    /// (`nice_quantum::keeps_turn`): their rank and nice value; no value for a
    /// thread whose turns its nice value does not set, or that has ended.
    pub fn turn_key(&self) -> Option<(u8, i8)> {
        (self.takes_turns() && self.state != ThreadState::Terminated)
            .then(|| (self.sched.rank(), self.signals.usage.nice()))
    }

    /// Charge the time since `run_start_ticks` to this thread, its process's
    /// CPU account and its resource limits, and start the next interval at
    /// `now`. Called before blocking, switching away or exiting.
    pub fn charge_cpu(&mut self, now: u64) {
        self.charge_timer_cpu();
        // A remote CPU may read a counter behind this thread's last CPU.
        let ran = now.saturating_sub(self.run_start_ticks);
        self.cpu_ticks_total = self.cpu_ticks_total.saturating_add(ran);
        self.run_start_ticks = self.run_start_ticks.max(now);
        if let Some(account) = &self.cpu_account {
            account.charge(ran);
        }
        if let Some(limits) = &self.resource_limits {
            limits.charge_cpu(ran);
        }
    }

    /// Lock-free admission to the full signal/stop/CPU-limit return check.
    pub fn needs_user_return_check(&self) -> bool {
        self.signals.needs_return_check()
            || self.resource_limits.as_ref().is_some_and(|limits| limits.has_pending_cpu_signals())
    }

    /// Charge the interval this thread is running in, when it is: a thread
    /// that dies where it runs keeps that time. A blocked thread was charged
    /// when it blocked, so nothing is added for it.
    pub fn charge_cpu_if_running(&mut self, now: u64) {
        if self.state == ThreadState::Running && !self.blocked_in_syscall {
            self.charge_cpu(now);
        }
    }

    /// Account each dispatched interval once, including a remote scheduler
    /// read racing a local tick.
    ///
    /// The interval's split between user and system mode is taken here, from
    /// the kernel-mode counter ticks the running CPU recorded at its
    /// user/kernel transitions (`switch_timer_mode`): the transitions write
    /// only this thread's own words, and the shared counters are charged
    /// here, at a tick, a switch, a CPU-time read or the exit. One charger
    /// at a time ends the interval and claims its kernel-mode ticks
    /// (`ThreadSignals::charge_run`).
    fn update_timer_cpu(&self, stop: bool) {
        let Some((user, system)) = crate::arch_without_interrupts(|| self.signals.charge_run(stop)) else {
            return;
        };
        self.signals.user_ns.fetch_add(user, Ordering::Relaxed);
        self.signals.system_ns.fetch_add(system, Ordering::Relaxed);
        if let Some(account) = &self.cpu_account {
            account.user_ns.fetch_add(user, Ordering::Relaxed);
            account.system_ns.fetch_add(system, Ordering::Relaxed);
        }
    }

    /// A thread made current without a dispatch (`add_thread_as_current`)
    /// starts its run interval at its first transition.
    #[cold]
    fn start_undispatched_clock(&self) {
        crate::arch_without_interrupts(|| self.signals.start_run(true));
    }

    /// The index has just published which process's timers the thread receives.
    pub(crate) fn join_timers(&self) {
        if let Some(timers) = &self.signal_timers {
            // The first to join is the thread the process began with.
            let _ = timers.member.compare_exchange(0, self.id, Ordering::Relaxed, Ordering::Relaxed);
        }
    }

    pub fn charge_timer_cpu(&self) { self.update_timer_cpu(false); }

    pub fn stop_timer_cpu(&self) { self.update_timer_cpu(true); }

    /// Each change of `state` says whether the thread is a load from here on (`usage::set_active`).
    #[inline]
    pub fn set_load(&self, active: bool) {
        super::usage::set_active(&self.signals.usage, active);
    }

    /// A thread that ran, or was blocked, is ready: it waits for a processor from here on.
    #[inline]
    pub fn await_processor(&self) {
        self.signals.usage.ready_at.store(crate::time::tsc::read_tsc(), Ordering::Relaxed);
        self.set_load(true);
    }

    pub fn block_timer_cpu(&self) {
        self.signals.usage.blocked_out.store(true, Ordering::Relaxed);
        self.signals.usage.ready_at.store(0, Ordering::Relaxed);
        self.set_load(self.uninterruptible_io);
        self.stop_timer_cpu();
    }

    /// Update this CPU's clock and the thread's own words on a mode
    /// transition. Both paths use local stores, without shared RMWs.
    fn switch_timer_mode(&self, user: bool) {
        if self.signals.cpu_clock.load(Ordering::Relaxed) == 0 {
            self.start_undispatched_clock();
        }
        if user {
            self.signals.leave_kernel_mode();
        } else if self.signals.in_user.load(Ordering::Relaxed) {
            self.signals.enter_kernel_mode();
        }
        self.signals.in_user.store(user, Ordering::Relaxed);
        self.account_mode(user);
    }

    #[inline]
    fn account_mode(&self, user: bool) {
        use super::cpu_time::Mode;
        super::usage::enter(if self.signals.usage.idle.load(Ordering::Relaxed) {
            Mode::Idle
        } else if !user || self.cpu_account.is_none() {
            Mode::System
        } else if self.signals.usage.niced() {
            Mode::Nice
        } else {
            Mode::User
        });
    }

    /// The quantum, in timer ticks, a CPU gives this thread when it
    /// dispatches it: set by the nice value for SCHED_OTHER and SCHED_BATCH
    /// (`nice_quantum`). SCHED_FIFO, SCHED_RR, SCHED_IDLE, kernel threads, and
    /// a thread running on a boosted rank get nice 0's.
    ///
    /// Read by the dispatching CPU from its current thread. A policy change
    /// made by another CPU meanwhile takes effect from the next dispatch.
    #[inline]
    pub fn quantum_ticks(&self) -> u32 {
        if self.takes_turns() {
            super::nice_quantum::ticks(self.signals.usage.nice())
        } else {
            super::nice_quantum::BASE_TICKS
        }
    }

    /// Claim this thread for an immediate kill. Refused while the thread is
    /// inside a kill-custody section; the caller then defers the kill.
    pub(crate) fn claim_for_kill(&self) -> bool {
        self.kill_custody
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |word| {
                (word & CUSTODY_COUNT == 0).then_some(word | KILL_CLAIMED)
            })
            .is_ok()
    }

    /// Withdraw a claim taken by `claim_for_kill` when the kill was deferred.
    pub(crate) fn release_kill_claim(&self) {
        self.kill_custody.fetch_and(!KILL_CLAIMED, Ordering::AcqRel);
    }

    /// Whether the thread is inside a kill-custody section.
    pub(crate) fn in_kill_custody(&self) -> bool {
        self.kill_custody.load(Ordering::Acquire) & CUSTODY_COUNT != 0
    }

    /// Record that a SIGKILL left pending for this thread waits for it to
    /// leave its section. From here on the thread must not sleep in a wait
    /// the signal ends: a wake that found it still running is not repeated,
    /// so such a wait started afterwards could last for ever. The scheduler's
    /// block primitives refuse to block it (`must_not_sleep`), and its wait
    /// goes on to its signal check. Set and read under the scheduler lock, so
    /// each block either sees it or comes before the wake that follows it.
    pub(crate) fn mark_kill_pending(&self) {
        self.kill_custody.fetch_or(KILL_PENDING, Ordering::AcqRel);
    }

    /// Whether a block primitive must refuse to block this thread: a SIGKILL
    /// is pending for it and it is inside no section but its syscall's own.
    /// A nested section (an ext2 lock it holds or is queued for) is one the
    /// kill lets it finish; its waits end when the lock is released, and the
    /// holder they wait for may need this CPU, so they still sleep.
    pub(crate) fn must_not_sleep(&self) -> bool {
        let word = self.kill_custody.load(Ordering::Acquire);
        word & KILL_PENDING != 0 && word & CUSTODY_COUNT <= 1
    }

    /// Whether a block primitive must refuse to publish this thread, the
    /// running one, blocked: it is terminated, or it must not sleep
    /// (`must_not_sleep`).
    ///
    /// A kill terminates a thread it claimed while that thread can still be
    /// running on its CPU, until the exit kick switches it away. In that
    /// window the thread can enter a syscall, find itself claimed and park
    /// for the termination (`park_core::enter_syscall`). Its publication
    /// would overwrite `Terminated` with a blocked state, and the claim's
    /// wait is ended only by a withdrawal, which a kill that went on to
    /// terminate does not make: the thread
    /// would outlive its process, its kernel stack unreaped and its cached
    /// root holding the process's reclaim receipt (DEV-141(2)(4)). Refused,
    /// the wait ends as killed and the thread halts, preemptible, until the
    /// scheduler switches the terminated thread away.
    pub(crate) fn refuses_block(&self) -> bool {
        self.state == ThreadState::Terminated || self.must_not_sleep()
    }

    /// Whether a SIGKILL was left pending for this thread while it was inside
    /// a section (`mark_kill_pending`).
    pub(crate) fn kill_pending(&self) -> bool {
        self.kill_custody.load(Ordering::Acquire) & KILL_PENDING != 0
    }

    /// Cache `root` as the page-table root this user thread is dispatched on:
    /// x86_64's dispatch sets it at its first lookup, and exec's commit sets
    /// it on both architectures.
    pub(crate) fn set_dispatch_root(&mut self, root: u64) {
        self.cached_ttbr0 = root;
        #[cfg(target_arch = "x86_64")]
        if self.state != ThreadState::Terminated {
            crate::task::scheduler::publish_cached_root(self, root);
        }
    }
}

/// A kernel section the running thread must be allowed to finish before a
/// SIGKILL takes it: it holds, or is queued for, a lock other threads need.
/// While one is open, `kill_process_now` leaves SIGKILL pending instead of
/// terminating the thread, and the thread dies at its return to user mode
/// with the lock released. A thread already claimed by a kill enters no
/// section, and must not take the lock either: see `try_enter`.
///
/// A wait follows one rule. A wait that a kill may not end holds a section
/// while it sleeps, so a kill left pending does not keep it awake
/// (`Thread::must_not_sleep`). A wait that a kill may end asks whether the
/// kill reaches past the sections that enclose its own (`kill_ends_wait`).
pub struct KillCustody {
    /// The thread's `kill_custody`; none when there is nothing to close.
    word: Option<&'static AtomicU64>,
    /// The sections open when this one opened.
    outer: u64,
}

impl KillCustody {
    /// Open a section for the running thread. `None` means a kill has claimed
    /// it: its termination is imminent and would discard anything it then
    /// acquired, so the caller must wait for the termination, or for the
    /// claim to be withdrawn, and try again. With no current thread there is
    /// nothing a kill could claim, and the guard is empty.
    pub fn try_enter() -> Option<Self> {
        #[cfg(target_arch = "x86_64")]
        let thread = crate::per_cpu::current_thread();
        #[cfg(target_arch = "aarch64")]
        let thread = crate::per_cpu_aarch64::current_thread();
        let Some(thread) = thread else {
            return Some(Self::empty());
        };
        let thread: &'static Thread = thread;
        let word = &thread.kill_custody;
        word.fetch_update(Ordering::AcqRel, Ordering::Acquire, |count| {
            (count & KILL_CLAIMED == 0).then_some(count + 1)
        })
        .ok()
        .map(|before| KillCustody { word: Some(word), outer: before & CUSTODY_COUNT })
    }

    /// A section with nothing to close.
    const fn empty() -> Self {
        KillCustody { word: None, outer: 0 }
    }

    /// `try_enter`, for work that must run inside some section: with one open
    /// already, that one serves and this is empty. A page fault taken in user
    /// mode has none, unlike a syscall, so it opens one before it takes a lock
    /// of a file system or a device; one taken by a syscall's copy must not
    /// nest, since the syscall's waits still end for a kill.
    pub fn ensure() -> Option<Self> {
        if current_cpu_thread().is_some_and(Thread::in_kill_custody) {
            return Some(Self::empty());
        }
        Self::try_enter()
    }

    /// Whether a pending kill ends a wait made for this section: one is
    /// pending, and the section is inside none but the syscall's own, as in
    /// `Thread::must_not_sleep`. A section that encloses it is one the kill
    /// lets finish, with each wait inside it.
    pub fn kill_ends_wait(&self) -> bool {
        self.word.is_some_and(|word| word.load(Ordering::Acquire) & KILL_PENDING != 0) && self.outer <= 1
    }

    /// Open the section a syscall runs in, from syscall entry to the start of
    /// its return to user mode. Everything a syscall owns lives on its kernel
    /// stack, which a termination discards without running a destructor, so a
    /// SIGKILL never takes a thread inside one: it stays pending, wakes the
    /// thread's wait, and ends the process at the syscall's return, once the
    /// stack has been unwound. A thread a kill claimed while it was in user
    /// mode has not started the syscall and has opened no section. It waits,
    /// preemptible, for the termination to switch it away, or for the claim to
    /// be withdrawn (`park_core::enter_syscall`). Called with the syscall's
    /// preemption_hold() in force; returns at `class`'s depth, which is also
    /// the thread's park baseline until the return path
    /// ([`syscall_return_braked`]): the entry's level is kept for a braked
    /// syscall and released for a preemptible one (design §4.4).
    /// claim-lint:ok: the rule is enforced by compare-and-swap in
    /// `Thread::claim_for_kill` and `EntryCustody::try_open`, kernel/src/task/thread.rs.
    #[track_caller]
    pub fn enter_syscall_as(class: crate::syscall::class::SyscallClass) -> Self {
        // The entry's level pins this read: the hooks below reach the thread
        // through it, not through this CPU's data.
        let Some(thread) = current_cpu_thread() else {
            if class == crate::syscall::class::SyscallClass::Preemptible {
                crate::per_cpu::preemption_release();
            }
            return Self::empty();
        };
        thread.switch_timer_mode(false);
        let site = core::panic::Location::caller() as *const core::panic::Location<'static> as u64;
        super::park::enter_syscall_custody(&EntryCustody { thread, site }, class.baseline());
        KillCustody { word: Some(&thread.kill_custody), outer: 0 }
    }

    /// Open a section for the running thread on its return to user mode,
    /// after `try_enter` found it claimed by a kill: the signal exit's
    /// custody (#3405). A claim is made under PROCESS_MANAGER and is final
    /// once that hold ends, so the kill goes on to terminate this thread and
    /// to end its row. The thread must not end the row itself: it parks,
    /// preemptible, as a claimed syscall entry does
    /// (`park_core::enter_syscall`), and the termination switches it away for
    /// good. Should the claim be withdrawn, the section opens and the caller
    /// goes on. Called at the return path's braked baseline, with interrupts
    /// enabled.
    #[cfg(target_arch = "aarch64")]
    #[track_caller]
    pub fn enter_after_claim() -> Self {
        let Some(thread) = current_cpu_thread() else {
            return Self::empty();
        };
        let site = core::panic::Location::caller() as *const core::panic::Location<'static> as u64;
        super::park::enter_syscall_custody(&EntryCustody { thread, site }, 1);
        KillCustody { word: Some(&thread.kill_custody), outer: 0 }
    }
}

/// The start of a syscall's return path, after its dispatch, for `class`:
/// the return path runs braked for both classes (`park_core::return_braked`).
/// A preemptible syscall takes the syscall brake back here.
#[inline]
pub fn syscall_return_braked(class: crate::syscall::class::SyscallClass) {
    super::park::return_braked(class.baseline());
}

/// The running thread's custody at syscall entry, for
/// `park_core::enter_syscall`.
struct EntryCustody {
    thread: &'static Thread,
    site: u64,
}

impl super::park_core::CustodyHooks for EntryCustody {
    fn try_open(&self) -> bool {
        self.thread
            .kill_custody
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                (count & KILL_CLAIMED == 0).then_some(count + 1)
            })
            .is_ok()
    }

    fn claimed(&self) -> bool {
        self.thread.kill_custody.load(Ordering::Acquire) & KILL_CLAIMED != 0
    }

    fn withdrawals(&self) -> &super::event_queue::EventQueue {
        KILL_CLAIM_WITHDRAWN.event_queue()
    }

    fn site(&self) -> u64 {
        self.site
    }

    fn record_baseline(&self, levels: u32) {
        super::park::enter_syscall(self.thread, levels);
    }

    fn halt(&self) {
        crate::arch_halt_with_interrupts();
    }
}

/// Threads a kill claimed at syscall entry, waiting for the claim's
/// withdrawal (`park_core::enter_syscall`).
static KILL_CLAIM_WITHDRAWN: super::waitqueue::WaitQueue = super::waitqueue::WaitQueue::new();

/// Wake the threads waiting at syscall entry for a claim's withdrawal, after
/// the code that withdrew claims (`Thread::release_kill_claim`) has done so.
/// Through the inbox, so a caller holding the process manager may call it;
/// not under the scheduler lock, which a waiter takes inside the queue's
/// lock. A woken thread whose claim still stands waits again. The entry of a
/// waiter a kill terminated instead stays on the queue until the next wake
/// clears it; thread IDs come from counters that only increase
/// (`NEXT_THREAD_ID`), so that wake finds no live thread with its ID.
pub(crate) fn wake_kill_claim_waiters() {
    KILL_CLAIM_WITHDRAWN.notify_all_deferred();
}

/// Charge the calling thread's CPU time to user mode from here on, if it was
/// being charged to system mode. The return to user mode calls this last,
/// after the signal check and delivery, so the work of returning is system
/// time; `KillCustody::enter_syscall_as` started charging system time.
/// A thread that has exited is left alone: its clock was stopped when it was
/// terminated, and a fault that killed it may still return through here.
pub fn resume_user_time() {
    // User mode holds no syscall brake: clear the park baseline that
    // `KillCustody::enter_syscall_as` recorded.
    super::park::leave_syscall();
    if let Some(thread) = current_cpu_thread() {
        if thread.state != ThreadState::Terminated && !thread.signals.in_user.load(Ordering::Relaxed) {
            thread.switch_timer_mode(true);
        }
    }
}

/// Charge the calling thread's CPU time to system mode from here on, if it was
/// being charged to user mode: an exception taken from user mode.
pub fn enter_kernel_time() {
    if let Some(thread) = current_cpu_thread() {
        if thread.state != ThreadState::Terminated && thread.signals.in_user.load(Ordering::Relaxed) {
            thread.switch_timer_mode(false);
        }
    }
}

/// Charges an interrupt or fault taken from user mode to system time while
/// its handler runs, and resumes user time when the handler returns there.
/// For handlers that return straight to the interrupted context; a return
/// path that may dispatch another thread resumes user time itself.
pub struct TrapTime(bool);

impl TrapTime {
    /// `from_user`: the trap interrupted user mode.
    pub fn enter(from_user: bool) -> Self {
        if from_user {
            enter_kernel_time();
        }
        TrapTime(from_user)
    }
}

impl Drop for TrapTime {
    fn drop(&mut self) {
        if self.0 {
            resume_user_time();
        }
    }
}

/// Whether the calling thread is a program's, in a system call: between the two
/// ends of its `KillCustody`, without a lock. Its way out of the kernel then runs
/// the deferred work posted on its CPU. Called with interrupts masked.
#[inline]
pub(crate) fn current_in_syscall() -> bool {
    current_cpu_thread().is_some_and(|thread| {
        thread.privilege == ThreadPrivilege::User
            && thread.kill_custody.load(Ordering::Relaxed) & CUSTODY_COUNT != 0
    })
}

/// The calling thread's lock-free signal words. None from a kernel thread.
pub fn current_thread_signals() -> Option<&'static crate::signal::ThreadSignals> {
    current_cpu_thread().map(|thread| &*thread.signals)
}

/// The same, for another thread to read while the calling one sleeps.
pub fn share_current_thread_signals() -> Option<alloc::sync::Arc<crate::signal::ThreadSignals>> {
    current_cpu_thread().map(|thread| thread.signals.clone())
}

/// The calling thread, when system call entry has work to do for it before the
/// call runs (`EntryHook`): one test of a per-thread word. Called with the
/// entry's preemption level held, which pins the per-CPU read.
#[inline]
pub fn entry_hooked() -> Option<&'static crate::signal::ThreadSignals> {
    current_thread_signals().filter(|signals| signals.entry.armed())
}

/// Whether an exec by another thread of the calling thread's process has
/// marked it to end (`ThreadSignals::exec_victim`, stored under
/// PROCESS_MANAGER by `terminate_peers_for_exec`). False from a kernel
/// thread. Read under PROCESS_MANAGER, it sees the marks published before
/// that hold (`ipc::fd::refuse_marked_installer`).
pub fn current_thread_exec_victim() -> bool {
    current_thread_signals().is_some_and(|signals| signals.exec_victim.load(Ordering::Acquire))
}

/// The calling thread's own user and system nanoseconds, charged up to now
/// first. None from a kernel thread.
pub fn current_thread_cpu_split_ns() -> Option<(u64, u64)> {
    // A preemptible syscall reaches this (clock_gettime's thread CPU-time
    // clock, E2.10a): the per-CPU read of the thread is masked, so it is
    // this thread's, and the charge counts up to now on its own CPU.
    crate::arch_without_interrupts(|| {
        let thread = current_cpu_thread()?;
        thread.charge_timer_cpu();
        Some(thread.signals.cpu_split_ns())
    })
}

impl Drop for KillCustody {
    fn drop(&mut self) {
        if let Some(word) = self.word {
            word.fetch_sub(1, Ordering::Release);
        }
    }
}

impl Clone for Thread {
    fn clone(&self) -> Self {
        self.clone_named(self.name.clone())
    }
}

impl Thread {
    /// `clone`, refused when the thread's owned name cannot be copied: the
    /// form fork and fork-style clone snapshot the parent's thread with
    /// (E1-13).
    pub fn try_clone(&self) -> Result<Thread, super::fallible::NoMemory> {
        Ok(self.clone_named(super::fallible::try_string(&self.name)?))
    }

    /// A copy of this thread carrying `name`, which the caller has copied.
    fn clone_named(&self, name: alloc::string::String) -> Thread {
        Thread {
            id: self.id,
            wake: None,
            park: super::park::ParkState::new(),
            name,
            state: self.state,
            #[cfg(target_arch = "aarch64")]
            wait_site: WaitSite::default(),
            #[cfg(target_arch = "aarch64")]
            lockup_progress: Default::default(),
            #[cfg(target_arch = "aarch64")]
            io_park_epoch: AtomicU64::new(0),
            context: self.context.clone(),
            stack_top: self.stack_top,
            stack_bottom: self.stack_bottom,
            kernel_stack_top: self.kernel_stack_top,
            // Kernel stacks cannot be cloned. Use `publish_to_scheduler` when
            // publishing a process-table row so ownership moves to the copy.
            kernel_stack_allocation: None,
            #[cfg(target_arch = "x86_64")]
            fpu: None,
            #[cfg(target_arch = "aarch64")]
            fpsimd: self.fpsimd,
            tls_block: self.tls_block,
            sched: self.sched,
            time_slice: self.time_slice,
            entry_point: self.entry_point, // fn pointers can be copied
            privilege: self.privilege,
            has_started: self.has_started,
            blocked_in_syscall: self.blocked_in_syscall,
            uninterruptible_io: self.uninterruptible_io,
            saved_by_inline_schedule: false,
            inline_schedule_spsr: 0,
            inline_schedule_prev_elr: 0,
            inline_schedule_caller_lr: self.inline_schedule_caller_lr,
            inline_schedule_saved_sp: self.inline_schedule_saved_sp,
            saved_userspace_context: self.saved_userspace_context.clone(),
            wake_time_ns: self.wake_time_ns,
            realtime_sleep: false,
            timer_pop: self.timer_pop,
            run_start_ticks: self.run_start_ticks,
            cpu_ticks_total: self.cpu_ticks_total,
            resource_limits: self.resource_limits.clone(),
            cpu_account: self.cpu_account.clone(),
            signals: self.signals.clone(),
            signal_timers: self.signal_timers.clone(),
            address_space: self.address_space.clone(),
            owner_pid: self.owner_pid,
            ns_number: self.ns_number,
            cached_ttbr0: self.cached_ttbr0,
            // Carried, not reset: `publish_to_scheduler` clones a process-table
            // row into the scheduler for the SAME thread, and the dispatch mark
            // stamped before that publish is compared against the value after
            // it. Resetting here would make the next identical-frame save read
            // as a backwards jump.
            wait_loop_iters: AtomicU64::new(self.wait_loop_iters.load(Ordering::Relaxed)),
            kill_custody: AtomicU64::new(self.kill_custody.load(Ordering::Acquire)),
            // Looked up again by the copy's first futex call.
            futex_group: AtomicU64::new(0),
            cpu_affinity: self.cpu_affinity,
        }
    }
}

impl Thread {
    /// Clear the classification and diagnostics owned by an inline scheduler
    /// save. Call this whenever a fresh context replaces that saved context.
    ///
    /// The fields this clears are arch-neutral on `Thread` (aarch64 is the only
    /// arch that ever sets them — the ret-based inline-schedule dispatch this
    /// tracks has no x86_64 analogue, which always resumes via IRETQ), so this
    /// stays a no-op on x86_64 rather than a wrong one: #721 generalized its one
    /// caller, `ExecSchedCommit::apply`, off its original aarch64-only gate, and
    /// an exec'd thread's context was never saved by an inline schedule on
    /// either arch.
    pub(crate) fn clear_inline_schedule_state(&mut self) {
        self.saved_by_inline_schedule = false;
        self.inline_schedule_spsr = 0;
        self.inline_schedule_prev_elr = 0;
        self.inline_schedule_saved_sp = 0;
        self.inline_schedule_caller_lr = 0;
    }

    /// Produce the scheduler's publication copy of a process-table row thread,
    /// moving sole ownership of the kernel-stack allocation to that copy.
    ///
    /// `Thread::clone` cannot clone a `KernelStack`, so a naive publish would drop
    /// the allocation. Ownership therefore MOVES: the scheduler copy is the single
    /// owner and is freed only behind the scheduler's two-epoch retirement grace;
    /// the row's copy is left holding `None` because ownership moved, not because
    /// it leaked.
    ///
    /// The boot and test form of `try_publish_to_scheduler`: a refused copy
    /// of the name stops the kernel.
    pub fn publish_to_scheduler(&mut self) -> Thread {
        self.try_publish_to_scheduler().expect("boot: scheduler thread copy")
    }

    /// `publish_to_scheduler`, refused before the copy takes anything from
    /// the row when its name cannot be copied. Fork, clone and spawn make the
    /// copy before they publish the row (E1-13).
    pub fn try_publish_to_scheduler(&mut self) -> Result<Thread, super::fallible::NoMemory> {
        let published = self.try_clone()?;
        Ok(self.finish_publication(published))
    }

    fn finish_publication(&mut self, mut published: Thread) -> Thread {
        published.kernel_stack_allocation = self.kernel_stack_allocation.take();
        #[cfg(target_arch = "x86_64")]
        {
            published.fpu = self.fpu.take();
        }
        if let Some(allocation) = published.kernel_stack_allocation.as_mut() {
            allocation.set_owner_pid(self.owner_pid);
        }
        let ownership = crate::memory::kernel_stack::classify_kernel_stack_ownership(
            published.kernel_stack_top.map(|top| top.as_u64()),
            published.kernel_stack_allocation.is_some(),
            self.kernel_stack_allocation.is_some(),
        );
        crate::memory::kernel_stack::note_publication(ownership);
        published
    }

    // =========================================================================
    // x86 state backing moves with the scheduler publication, independently
    // of the process row's metadata copy.
    #[cfg(target_arch = "x86_64")]
    pub(crate) fn fpu_mut(&mut self) -> &mut crate::arch_impl::x86_64::fpu::FpuState {
        self.fpu.as_mut().expect("scheduler thread owns xstate backing")
    }

    // x86_64-specific constructors
    // =========================================================================

    /// Create a new kernel thread with an argument (x86_64)
    ///
    /// On x86_64, the argument is passed in RDI per System V ABI.
    #[cfg(target_arch = "x86_64")]
    pub fn new_kernel(
        name: alloc::string::String,
        entry_point: extern "C" fn(u64) -> !,
        arg: u64,
    ) -> Result<Self, &'static str> {
        let fpu = crate::arch_impl::x86_64::fpu::FpuState::allocate(false)?;
        let id = NEXT_THREAD_ID.fetch_add(1, Ordering::SeqCst);

        // Allocate a kernel stack
        const KERNEL_STACK_SIZE: usize = 16 * 1024; // 16 KiB (ignored by bitmap allocator)
        let stack = crate::memory::alloc_kernel_stack(KERNEL_STACK_SIZE)?;

        let stack_top = stack.top();
        let stack_bottom = stack.bottom();

        // Set up initial context for kernel thread
        let mut context = CpuContext::new(
            VirtAddr::new(entry_point as u64),
            stack_top,
            ThreadPrivilege::Kernel,
        );

        // Pass argument in RDI (System V ABI)
        context.rdi = arg;

        // Kernel threads don't need TLS
        let tls_block = VirtAddr::new(0);

        Ok(Self {
            id,
            wake: None,
            park: super::park::ParkState::new(),
            name,
            state: ThreadState::Ready,
            context,
            stack_top,
            stack_bottom,
            kernel_stack_top: Some(stack_top), // Kernel threads use their stack for everything
            fpu: Some(fpu),
            kernel_stack_allocation: Some(stack), // Keep allocation alive
            #[cfg(target_arch = "aarch64")]
            fpsimd: crate::signal::FpsimdContext::initial(),
            tls_block,
            sched: SchedPolicy::DEFAULT,
            time_slice: 20,    // Longer time slice
            entry_point: None, // Kernel threads use direct entry
            privilege: ThreadPrivilege::Kernel,
            has_started: false,        // New thread hasn't run yet
            blocked_in_syscall: false, // New thread is not blocked in syscall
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
            signals: super::fallible::try_arc(crate::signal::ThreadSignals::with_mask(0)).map_err(|_| "out of memory")?,
            signal_timers: None,
            address_space: None,
            owner_pid: None,
            ns_number: 0,
            cached_ttbr0: 0,
            wait_loop_iters: core::sync::atomic::AtomicU64::new(0),
            kill_custody: core::sync::atomic::AtomicU64::new(0),
            futex_group: core::sync::atomic::AtomicU64::new(0),
            cpu_affinity: None,
        })
    }

    /// Create a new kernel thread with an argument (AArch64)
    ///
    /// On AArch64, the argument is passed in X0 per AAPCS64.
    #[cfg(target_arch = "aarch64")]
    pub fn new_kernel(
        name: alloc::string::String,
        entry_point: extern "C" fn(u64) -> !,
        arg: u64,
    ) -> Result<Self, &'static str> {
        let id = NEXT_THREAD_ID.fetch_add(1, Ordering::SeqCst);

        // Allocate a kernel stack
        const KERNEL_STACK_SIZE: usize = 16 * 1024; // 16 KiB
        let stack = crate::memory::alloc_kernel_stack(KERNEL_STACK_SIZE)?;

        let stack_top = stack.top();
        let stack_bottom = stack.bottom();

        // Set up initial context for kernel thread
        // For AArch64, we create a context where the entry point is in X30 (LR)
        // and the argument will be passed in X0 when we set up a proper trampoline
        let mut context = CpuContext::new_kernel_thread(entry_point as u64, stack_top.as_u64());

        // ARM64: We can't directly set X0 in callee-saved context.
        // For kernel threads with arguments, we need the assembly trampoline
        // to load the argument from somewhere. For now, store it in x19 (callee-saved)
        // and have the entry point read it from there.
        context.x19 = arg;

        // Kernel threads don't need TLS
        let tls_block = VirtAddr::new(0);

        Ok(Self {
            id,
            wake: None,
            park: super::park::ParkState::new(),
            name,
            state: ThreadState::Ready,
            wait_site: WaitSite::default(),
            lockup_progress: Default::default(),
            io_park_epoch: AtomicU64::new(0),
            context,
            stack_top,
            stack_bottom,
            kernel_stack_top: Some(stack_top),
            kernel_stack_allocation: Some(stack),
            #[cfg(target_arch = "aarch64")]
            fpsimd: crate::signal::FpsimdContext::initial(),
            tls_block,
            sched: SchedPolicy::DEFAULT,
            time_slice: 20,
            entry_point: None,
            privilege: ThreadPrivilege::Kernel,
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
            signals: super::fallible::try_arc(crate::signal::ThreadSignals::with_mask(0)).map_err(|_| "out of memory")?,
            signal_timers: None,
            address_space: None,
            owner_pid: None,
            ns_number: 0,
            cached_ttbr0: 0,
            wait_loop_iters: core::sync::atomic::AtomicU64::new(0),
            kill_custody: core::sync::atomic::AtomicU64::new(0),
            futex_group: core::sync::atomic::AtomicU64::new(0),
            cpu_affinity: None,
        })
    }

    /// Create a new thread (x86_64)
    #[cfg(target_arch = "x86_64")]
    pub fn new(
        name: alloc::string::String,
        entry_point: fn(),
        stack_top: VirtAddr,
        stack_bottom: VirtAddr,
        tls_block: VirtAddr,
        privilege: ThreadPrivilege,
    ) -> Result<Self, &'static str> {
        Self::new_prepared(name, entry_point, stack_top, stack_bottom, tls_block, privilege, None)
    }

    #[cfg(target_arch = "x86_64")]
    pub(crate) fn new_prepared(
        name: alloc::string::String,
        entry_point: fn(),
        stack_top: VirtAddr,
        stack_bottom: VirtAddr,
        tls_block: VirtAddr,
        privilege: ThreadPrivilege,
        fpu: Option<crate::arch_impl::x86_64::fpu::FpuState>,
    ) -> Result<Self, &'static str> {
        let fpu = match fpu {
            Some(fpu) => fpu,
            None => crate::arch_impl::x86_64::fpu::FpuState::allocate(privilege == ThreadPrivilege::User)?,
        };

        let id = NEXT_THREAD_ID.fetch_add(1, Ordering::SeqCst);

        // Set up initial context
        // Stack grows down, so initial RSP should be at top
        let context = CpuContext::new(
            VirtAddr::new(thread_entry_trampoline as u64),
            stack_top,
            privilege,
        );

        Ok(Self {
            id,
            wake: None,
            park: super::park::ParkState::new(),
            name,
            state: ThreadState::Ready,
            context,
            stack_top,
            stack_bottom,
            kernel_stack_top: None, // Will be set separately for userspace threads
            fpu: Some(fpu),
            kernel_stack_allocation: None, // No kernel stack allocation for regular threads
            #[cfg(target_arch = "aarch64")]
            fpsimd: crate::signal::FpsimdContext::initial(),
            tls_block,
            sched: crate::task::thread::SchedPolicy::DEFAULT,  // Default medium priority
            time_slice: 10, // Default time slice
            entry_point: Some(entry_point),
            privilege,
            has_started: false,        // New thread hasn't run yet
            blocked_in_syscall: false, // New thread is not blocked in syscall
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
            signals: super::fallible::try_arc(crate::signal::ThreadSignals::with_mask(0)).map_err(|_| "out of memory")?,
            signal_timers: None,
            address_space: None,
            owner_pid: None,
            ns_number: 0,
            cached_ttbr0: 0,
            wait_loop_iters: core::sync::atomic::AtomicU64::new(0),
            kill_custody: core::sync::atomic::AtomicU64::new(0),
            futex_group: core::sync::atomic::AtomicU64::new(0),
            cpu_affinity: None,
        })
    }

    /// Create a new thread (AArch64)
    ///
    /// Note: Thread entry trampolines are not yet implemented for AArch64.
    /// This is a stub for future implementation.
    #[cfg(target_arch = "aarch64")]
    #[allow(dead_code)]
    pub fn new(
        name: alloc::string::String,
        entry_point: fn(),
        stack_top: VirtAddr,
        stack_bottom: VirtAddr,
        tls_block: VirtAddr,
        privilege: ThreadPrivilege,
    ) -> Result<Self, &'static str> {
        let id = NEXT_THREAD_ID.fetch_add(1, Ordering::SeqCst);

        // Set up initial context - entry point goes directly in X30 (LR)
        let context = CpuContext::new(VirtAddr::new(entry_point as u64), stack_top, privilege);

        Ok(Self {
            id,
            wake: None,
            park: super::park::ParkState::new(),
            name,
            state: ThreadState::Ready,
            wait_site: WaitSite::default(),
            lockup_progress: Default::default(),
            io_park_epoch: AtomicU64::new(0),
            context,
            stack_top,
            stack_bottom,
            kernel_stack_top: None,
            kernel_stack_allocation: None,
            #[cfg(target_arch = "aarch64")]
            fpsimd: crate::signal::FpsimdContext::initial(),
            tls_block,
            sched: crate::task::thread::SchedPolicy::DEFAULT,
            time_slice: 10,
            entry_point: Some(entry_point),
            privilege,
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
            signals: super::fallible::try_arc(crate::signal::ThreadSignals::with_mask(0)).map_err(|_| "out of memory")?,
            signal_timers: None,
            address_space: None,
            owner_pid: None,
            ns_number: 0,
            cached_ttbr0: 0,
            wait_loop_iters: core::sync::atomic::AtomicU64::new(0),
            kill_custody: core::sync::atomic::AtomicU64::new(0),
            futex_group: core::sync::atomic::AtomicU64::new(0),
            cpu_affinity: None,
        })
    }

    /// Create a new userspace thread (x86_64)
    #[cfg(target_arch = "x86_64")]
    #[allow(dead_code)]
    pub fn new_userspace(
        name: alloc::string::String,
        entry_point: VirtAddr,
        stack_top: VirtAddr,
        tls_block: VirtAddr,
    ) -> Result<Self, &'static str> {
        let fpu = crate::arch_impl::x86_64::fpu::FpuState::allocate(true)?;
        let id = NEXT_THREAD_ID.fetch_add(1, Ordering::SeqCst);

        // For userspace threads, we'll use a simple TLS setup for now
        // TODO: Properly integrate with the TLS allocation system
        let actual_tls_block = if tls_block.is_null() {
            // Allocate a simple TLS block address for this thread
            VirtAddr::new(0x10000 + id * 0x1000)
        } else {
            tls_block
        };

        // Register this thread with the TLS system
        if let Err(e) = crate::tls::register_thread_tls(id, actual_tls_block) {
            log::warn!("Failed to register thread {} with TLS system: {}", id, e);
        }

        // Calculate stack bottom (stack grows down)
        const USER_STACK_SIZE: usize = 128 * 1024;
        let stack_bottom = stack_top - USER_STACK_SIZE as u64;

        // Set up initial context for userspace
        let context = CpuContext::new(entry_point, stack_top, ThreadPrivilege::User);

        Ok(Self {
            id,
            wake: None,
            park: super::park::ParkState::new(),
            name,
            state: ThreadState::Ready,
            context,
            stack_top,
            stack_bottom,
            kernel_stack_top: None,        // Will be set separately
            fpu: Some(fpu),
            kernel_stack_allocation: None, // Will be set separately for userspace threads
            #[cfg(target_arch = "aarch64")]
            fpsimd: crate::signal::FpsimdContext::initial(),
            tls_block: actual_tls_block,
            sched: crate::task::thread::SchedPolicy::DEFAULT,     // Default medium priority
            time_slice: 10,    // Default time slice
            entry_point: None, // Userspace threads don't have kernel entry points
            privilege: ThreadPrivilege::User,
            has_started: false,        // New thread hasn't run yet
            blocked_in_syscall: false, // New thread is not blocked in syscall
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
            signals: super::fallible::try_arc(crate::signal::ThreadSignals::with_mask(0)).map_err(|_| "out of memory")?,
            signal_timers: None,
            address_space: None,
            owner_pid: None,
            ns_number: 0,
            cached_ttbr0: 0,
            wait_loop_iters: core::sync::atomic::AtomicU64::new(0),
            kill_custody: core::sync::atomic::AtomicU64::new(0),
            futex_group: core::sync::atomic::AtomicU64::new(0),
            cpu_affinity: None,
        })
    }

    /// Create a new userspace thread (AArch64)
    ///
    /// Note: TLS support is not yet implemented for AArch64.
    #[cfg(target_arch = "aarch64")]
    #[allow(dead_code)]
    pub fn new_userspace(
        name: alloc::string::String,
        entry_point: VirtAddr,
        stack_top: VirtAddr,
        tls_block: VirtAddr,
    ) -> Result<Self, &'static str> {
        let id = NEXT_THREAD_ID.fetch_add(1, Ordering::SeqCst);

        // For AArch64, use a simple TLS placeholder
        let actual_tls_block = if tls_block.is_null() {
            VirtAddr::new(0x10000 + id * 0x1000)
        } else {
            tls_block
        };

        // Calculate stack bottom (stack grows down)
        const USER_STACK_SIZE: usize = 128 * 1024;
        let stack_bottom = stack_top - USER_STACK_SIZE as u64;

        // Set up initial context for userspace
        let context = CpuContext::new(entry_point, stack_top, ThreadPrivilege::User);

        Ok(Self {
            id,
            wake: None,
            park: super::park::ParkState::new(),
            name,
            state: ThreadState::Ready,
            wait_site: WaitSite::default(),
            lockup_progress: Default::default(),
            io_park_epoch: AtomicU64::new(0),
            context,
            stack_top,
            stack_bottom,
            kernel_stack_top: None,
            kernel_stack_allocation: None,
            #[cfg(target_arch = "aarch64")]
            fpsimd: crate::signal::FpsimdContext::initial(),
            tls_block: actual_tls_block,
            sched: crate::task::thread::SchedPolicy::DEFAULT,
            time_slice: 10,
            entry_point: None,
            privilege: ThreadPrivilege::User,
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
            signals: super::fallible::try_arc(crate::signal::ThreadSignals::with_mask(0)).map_err(|_| "out of memory")?,
            signal_timers: None,
            address_space: None,
            owner_pid: None,
            ns_number: 0,
            cached_ttbr0: 0,
            wait_loop_iters: core::sync::atomic::AtomicU64::new(0),
            kill_custody: core::sync::atomic::AtomicU64::new(0),
            futex_group: core::sync::atomic::AtomicU64::new(0),
            cpu_affinity: None,
        })
    }

    /// Get the thread ID
    pub fn id(&self) -> u64 {
        self.id
    }

    /// The number by which the kernel, and programs of the first PID namespace, know the
    /// thread: its row's. It is the scheduler's ID too, until the thread executes
    /// another program for a process that another thread began: it then has
    /// the process's number (`ProcessManager::exec_take_over_group`).
    pub fn number(&self) -> u64 {
        self.owner_pid.unwrap_or(self.id)
    }

    /// `number` as the thread itself reads it, in its own PID namespace.
    #[inline(always)]
    pub fn own_number(&self) -> u64 {
        if self.ns_number == 0 { self.number() } else { self.ns_number }
    }

    /// Check if thread can be scheduled
    pub fn is_runnable(&self) -> bool {
        self.state == ThreadState::Ready
    }

    #[cfg(target_arch = "aarch64")]
    pub(crate) fn publish_wait(&mut self, pc: u64, queue: u64) {
        let pid = self.owner_pid.unwrap_or(0);
        let name = if pid == 0 {
            super::lockup::name_words(&self.name)
        } else {
            self.signals.lockup_name.words()
        };
        self.wait_site.publish(self.id, pid, pc, queue, name);
    }

    /// Mark thread as running
    pub fn set_running(&mut self) {
        #[cfg(target_arch = "aarch64")]
        self.wait_site.clear();
        self.signals.usage.blocked_out.store(false, Ordering::Relaxed);
        self.set_load(true);
        self.signals
            .usage
            .processor
            .store(super::scheduler::current_cpu() as u64, Ordering::Relaxed);
        self.state = ThreadState::Running;
        // The run interval opens; its split between user and system mode
        // comes from the kernel-mode ticks counted from here on
        // (`ThreadSignals::start_run`).
        crate::arch_without_interrupts(|| self.signals.start_run(false));
        // A fresh userspace thread may already have in_user set, in
        // which case resume_user_time has no transition to perform.
        self.account_mode(self.signals.in_user.load(Ordering::Relaxed));
    }

    /// Mark thread as ready
    pub fn set_ready(&mut self) {
        self.stop_timer_cpu();
        if self.state != ThreadState::Terminated {
            if self.state != ThreadState::Ready {
                self.await_processor();
            }
            #[cfg(target_arch = "aarch64")]
            self.wait_site.clear();
            self.state = ThreadState::Ready;
        }
    }

    /// Mark thread as terminated
    pub fn set_terminated(&mut self) {
        self.set_load(false);
        super::scheduler::pressure::ended(&self.signals.usage);
        self.set_copy_terminated();
    }

    /// Mark a process row's copy of its main thread as terminated. The scheduler's thread, whose load
    /// record the copy shares, may still have the rest of its exit to run.
    pub fn set_copy_terminated(&mut self) {
        self.stop_timer_cpu();
        self.realtime_sleep = false;
        #[cfg(target_arch = "x86_64")]
        if self.state != ThreadState::Terminated {
            crate::task::scheduler::note_thread_terminated(self);
        }
        #[cfg(target_arch = "aarch64")]
        {
            self.wait_site.clear();
            if let Some(wake) = &self.wake {
                wake.terminated.store(true, Ordering::Release);
            }
        }
        self.state = ThreadState::Terminated;
        // After the state, which a pass that takes this reads.
        #[cfg(target_arch = "aarch64")]
        crate::task::scheduler::leave_to_reclaim();
    }

    /// Create a new thread with a specific ID (used for fork) - x86_64 only
    #[cfg(target_arch = "x86_64")]
    #[allow(dead_code)]
    pub fn new_with_id(
        id: u64,
        name: alloc::string::String,
        entry_point: fn(),
        stack_top: VirtAddr,
        stack_bottom: VirtAddr,
        tls_block: VirtAddr,
        privilege: ThreadPrivilege,
    ) -> Result<Self, &'static str> {
        let fpu = crate::arch_impl::x86_64::fpu::FpuState::allocate(privilege == ThreadPrivilege::User)?;
        // Set up initial context
        let context = CpuContext::new(
            VirtAddr::new(thread_entry_trampoline as u64),
            stack_top,
            privilege,
        );

        Ok(Self {
            id,
            wake: None,
            park: super::park::ParkState::new(),
            name,
            state: ThreadState::Ready,
            context,
            stack_top,
            stack_bottom,
            kernel_stack_top: None, // Will be set separately for userspace threads
            fpu: Some(fpu),
            kernel_stack_allocation: None, // No kernel stack allocation for regular threads
            #[cfg(target_arch = "aarch64")]
            fpsimd: crate::signal::FpsimdContext::initial(),
            tls_block,
            sched: crate::task::thread::SchedPolicy::DEFAULT,  // Default medium priority
            time_slice: 10, // Default time slice
            entry_point: Some(entry_point),
            privilege,
            has_started: false,        // New thread hasn't run yet
            blocked_in_syscall: false, // New thread is not blocked in syscall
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
            signals: super::fallible::try_arc(crate::signal::ThreadSignals::with_mask(0)).map_err(|_| "out of memory")?,
            signal_timers: None,
            address_space: None,
            owner_pid: None,
            ns_number: 0,
            cached_ttbr0: 0,
            wait_loop_iters: core::sync::atomic::AtomicU64::new(0),
            kill_custody: core::sync::atomic::AtomicU64::new(0),
            futex_group: core::sync::atomic::AtomicU64::new(0),
            cpu_affinity: None,
        })
    }

    /// Create a new thread with a specific ID (used for fork) - AArch64
    #[cfg(target_arch = "aarch64")]
    #[allow(dead_code)]
    pub fn new_with_id(
        id: u64,
        name: alloc::string::String,
        entry_point: fn(),
        stack_top: VirtAddr,
        stack_bottom: VirtAddr,
        tls_block: VirtAddr,
        privilege: ThreadPrivilege,
    ) -> Result<Self, &'static str> {
        // Set up initial context - entry point goes directly in X30 (LR)
        let context = CpuContext::new(VirtAddr::new(entry_point as u64), stack_top, privilege);

        Ok(Self {
            id,
            wake: None,
            park: super::park::ParkState::new(),
            name,
            state: ThreadState::Ready,
            wait_site: WaitSite::default(),
            lockup_progress: Default::default(),
            io_park_epoch: AtomicU64::new(0),
            context,
            stack_top,
            stack_bottom,
            kernel_stack_top: None,
            kernel_stack_allocation: None,
            #[cfg(target_arch = "aarch64")]
            fpsimd: crate::signal::FpsimdContext::initial(),
            tls_block,
            sched: crate::task::thread::SchedPolicy::DEFAULT,
            time_slice: 10,
            entry_point: Some(entry_point),
            privilege,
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
            signals: super::fallible::try_arc(crate::signal::ThreadSignals::with_mask(0)).map_err(|_| "out of memory")?,
            signal_timers: None,
            address_space: None,
            owner_pid: None,
            ns_number: 0,
            cached_ttbr0: 0,
            wait_loop_iters: core::sync::atomic::AtomicU64::new(0),
            kill_custody: core::sync::atomic::AtomicU64::new(0),
            futex_group: core::sync::atomic::AtomicU64::new(0),
            cpu_affinity: None,
        })
    }
}

/// Thread entry point trampoline (x86_64)
///
/// This function is called when a thread starts for the first time.
/// It retrieves the actual entry point from per-CPU data and calls it.
#[cfg(target_arch = "x86_64")]
extern "C" fn thread_entry_trampoline() -> ! {
    // Get current thread from per-CPU data
    let entry_point = crate::per_cpu::current_thread().and_then(|t| t.entry_point.take());

    if let Some(entry_fn) = entry_point {
        log::debug!("Thread starting execution via trampoline");

        // Call the actual entry point
        entry_fn();

        // If the entry point returns, the thread is done
        log::debug!("Thread entry point returned");
    } else {
        log::error!("Thread has no entry point!");
    }

    // Thread finished (or had no entry point), call exit
    let _ = crate::syscall::handlers::sys_exit(0);

    // Should never reach here
    unreachable!("Thread exit failed");
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
pub(crate) fn arm_current_thread_ptr() -> *const Thread {
    use crate::arch_impl::{aarch64::percpu::Aarch64PerCpu, traits::PerCpuOps};
    Aarch64PerCpu::current_thread_ptr().cast()
}

pub(crate) fn current_cpu_thread() -> Option<&'static Thread> {
    #[cfg(target_arch = "x86_64")]
    let thread = crate::per_cpu::current_thread();
    #[cfg(target_arch = "aarch64")]
    let thread = crate::per_cpu_aarch64::current_thread();
    thread.map(|t| &*t)
}

/// Identity carried by the running thread, without taking the scheduler lock.
pub(crate) fn current_owner_pid() -> Option<u64> {
    crate::arch_without_interrupts(|| current_cpu_thread().and_then(|thread| thread.owner_pid))
}

/// The running thread's `Thread::own_number`, without a lock.
pub(crate) fn current_number() -> Option<u64> {
    crate::arch_without_interrupts(|| current_cpu_thread().map(Thread::own_number))
}

/// The running process's PID namespace, without a lock: one load and one branch until
/// another than the first is made.
#[inline]
pub(crate) fn current_pid_ns() -> crate::process::pid_ns::PidNs {
    if !crate::process::pid_ns::PidNs::any() {
        return crate::process::pid_ns::PidNs::FIRST;
    }
    made_pid_ns()
}

fn made_pid_ns() -> crate::process::pid_ns::PidNs {
    crate::arch_without_interrupts(|| {
        let account = current_cpu_thread().and_then(|thread| thread.cpu_account.as_ref());
        account.map(|account| account.pid_ns.clone())
    })
    .unwrap_or_default()
}

/// Honor pending kill at waits that can unwind. Nested custody can finish.
pub(crate) fn current_wait_must_unwind() -> bool {
    current_cpu_thread().is_some_and(Thread::must_not_sleep)
}

/// Fatal cancellation check for waits that must unwind their kernel owners.
pub(crate) fn current_kill_pending() -> bool {
    current_cpu_thread().is_some_and(Thread::kill_pending)
}
