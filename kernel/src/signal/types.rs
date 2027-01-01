//! Signal-related data structures

use super::constants::*;
use crate::memory::slab::{SlabBox, SIGNAL_HANDLERS_SLAB};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicI8, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};

/// Alternate signal stack configuration (matches Linux stack_t)
///
/// This structure represents the alternate signal stack that can be
/// configured per-process for handling signals like SIGSEGV that may
/// occur due to stack overflow.
#[derive(Debug, Clone, Copy)]
#[repr(C)]
pub struct StackT {
    /// Base address of the alternate stack
    pub ss_sp: u64,
    /// Flags (SS_ONSTACK, SS_DISABLE)
    pub ss_flags: i32,
    /// Padding for alignment
    pub _pad: i32,
    /// Size of the alternate stack in bytes
    pub ss_size: usize,
}

impl Default for StackT {
    fn default() -> Self {
        StackT {
            ss_sp: 0,
            ss_flags: SS_DISABLE as i32,
            _pad: 0,
            ss_size: 0,
        }
    }
}

/// Per-process alternate signal stack state: the configured stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AltStack {
    /// Base address of the alternate stack
    pub base: u64,
    /// Size of the alternate stack in bytes
    pub size: usize,
    /// Flags (SS_DISABLE if disabled)
    pub flags: u32,
}

impl Default for AltStack {
    fn default() -> Self {
        Self { base: 0, size: 0, flags: SS_DISABLE }
    }
}

impl AltStack {
    /// Whether a thread whose stack pointer is `sp` runs on this stack
    /// (sigaltstack(2), SS_ONSTACK). The stack grows down from `base + size`,
    /// which is therefore the empty stack's pointer, while `base` is also the
    /// top of whatever lies below. No thread runs on a disabled stack.
    pub fn contains_sp(&self, sp: u64) -> bool {
        self.flags & SS_DISABLE == 0 && sp > self.base && sp - self.base <= self.size as u64
    }

    /// The `stack_t` sigaltstack and a handler's `uc_stack` report for a
    /// thread whose stack pointer is `sp`.
    pub fn stack_t(&self, sp: u64) -> StackT {
        StackT {
            ss_sp: self.base,
            ss_flags: if self.contains_sp(sp) {
                SS_ONSTACK as i32
            } else if self.flags & SS_DISABLE != 0 {
                SS_DISABLE as i32
            } else {
                0
            },
            _pad: 0,
            ss_size: self.size,
        }
    }
}

/// Default action for a signal
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignalDefaultAction {
    /// Terminate the process
    Terminate,
    /// Ignore the signal
    Ignore,
    /// Terminate with core dump
    CoreDump,
    /// Stop (pause) the process
    Stop,
    /// Continue a stopped process
    Continue,
}

/// Get the default action for a signal
pub fn default_action(sig: u32) -> SignalDefaultAction {
    match sig {
        // Terminate
        SIGHUP | SIGINT | SIGKILL | SIGPIPE | SIGALRM | SIGTERM | SIGUSR1 | SIGUSR2 | SIGIO
        | SIGPWR | SIGSTKFLT => SignalDefaultAction::Terminate,

        // Core dump
        SIGQUIT | SIGILL | SIGTRAP | SIGABRT | SIGBUS | SIGFPE | SIGSEGV | SIGXCPU | SIGXFSZ
        | SIGSYS => SignalDefaultAction::CoreDump,

        // Ignore
        SIGCHLD | SIGURG | SIGWINCH => SignalDefaultAction::Ignore,

        // Stop
        SIGSTOP | SIGTSTP | SIGTTIN | SIGTTOU => SignalDefaultAction::Stop,

        // Continue
        SIGCONT => SignalDefaultAction::Continue,

        // Default for unknown/realtime signals
        _ => SignalDefaultAction::Terminate,
    }
}

// SIGCONT's resume effect is applied at generation by send_signal_to_process.
// Its default disposition has no remaining delivery work after that effect.
const DEFAULT_IGNORED_SIGNALS: u64 =
    sig_mask(SIGCHLD) | sig_mask(SIGURG) | sig_mask(SIGWINCH) | sig_mask(SIGCONT);

/// The signal of `deliverable` to deliver first. POSIX (2.4.1) and signal(7)
/// fix only that the lowest-numbered realtime signal goes first; standard
/// signals go before realtime ones here, as signal(7) says Linux has it. Two
/// kinds go before the rest: SIGKILL, after which nothing else matters, and
/// then a fault's signal, because the context saved for its handler has to be
/// that of the faulting instruction and not the start of another handler.
fn first_to_deliver(deliverable: u64) -> Option<u32> {
    [sig_mask(SIGKILL), FAULT_SIGNALS, u64::MAX]
        .into_iter()
        .map(|kind| deliverable & kind)
        .find(|&set| set != 0)
        .map(|set| set.trailing_zeros() + 1)
}

/// The signal of `due` whose turn is first, when those of `own` were sent to the
/// thread and the rest to its process: SIGKILL, then the thread's own, then the
/// process's, each in the order of `first_to_deliver`. Handlers, sigwaitinfo(2),
/// and signalfd(2) all take signals in this order, as on Linux.
fn first_in_turn(own: u64, due: u64) -> Option<u32> {
    let first = [due & sig_mask(SIGKILL), due & own, due].into_iter().find(|&set| set != 0)?;
    first_to_deliver(first)
}

/// Signal handler configuration: the Linux ABI's `struct sigaction` for
/// rt_sigaction, on x86-64 and ARM64 alike (handler, flags, restorer, mask).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub struct SignalAction {
    /// Handler address (SIG_DFL, SIG_IGN, or user function pointer)
    pub handler: u64,
    /// Flags (SA_RESTART, SA_SIGINFO, etc.)
    pub flags: u64,
    /// Restorer function for sigreturn (provided by libc or kernel)
    pub restorer: u64,
    /// Signals to block during handler execution
    pub mask: u64,
}

impl Default for SignalAction {
    fn default() -> Self {
        SignalAction {
            handler: SIG_DFL,
            flags: 0,
            restorer: 0,
            mask: 0,
        }
    }
}

impl SignalAction {
    /// Check if handler is the default action
    #[inline]
    pub fn is_default(&self) -> bool {
        self.handler == SIG_DFL
    }

    /// Check if handler ignores the signal
    #[inline]
    pub fn is_ignore(&self) -> bool {
        self.handler == SIG_IGN
    }

    /// Check if handler is a user function
    #[inline]
    pub fn is_handler(&self) -> bool {
        self.handler > SIG_IGN
    }
}

/// What a pending signal carries for its handler's `siginfo_t` besides its
/// number: the si_code, si_errno and the first 16 bytes of the Linux siginfo union,
/// which hold si_pid and si_uid then si_value or si_status, or si_addr.
#[derive(Debug, Clone, Copy, Default)]
#[repr(C)]
pub struct SigInfo {
    pub code: i32,
    /// si_errno: zero except where a sender gave one (sigqueue).
    pub errno: i32,
    /// Bytes 16..32 of the Linux `siginfo_t`.
    pub fields: [u64; 2],
    /// For a fault, what the handler's machine context reports about the
    /// exception besides si_addr: on x86-64 the vector (`trapno`) and error
    /// code (`err`), on ARM64 the ESR (its `esr_context` record). Zero for
    /// any other signal.
    pub trap: Trap,
}

/// The exception a fault signal came from, as its sigcontext reports it.
#[derive(Debug, Clone, Copy, Default)]
#[repr(C)]
pub struct Trap {
    /// x86-64 exception vector; unused on ARM64.
    pub number: u64,
    /// x86-64 error code, or the ARM64 ESR.
    pub error: u64,
}

impl SigInfo {
    /// A signal the kernel generated with no sender (SI_KERNEL).
    pub const fn kernel() -> Self {
        Self { code: SI_KERNEL, errno: 0, fields: [0, 0], trap: Trap { number: 0, error: 0 } }
    }

    /// A signal sent by a process: `code` SI_USER or SI_TKILL, with the
    /// sender's PID and real user ID, as the receiver's namespaces have them.
    pub const fn sender(code: i32, pid: u32, uid: u32) -> Self {
        Self::from_process(code, pid, uid, 0)
    }

    /// `sender`, with bytes 24..32 of the siginfo.
    pub(super) const fn from_process(code: i32, pid: u32, uid: u32, word: u64) -> Self {
        Self { fields: [pid as u64 | (uid as u64) << 32, word], ..Self::with_code(code) }
    }

    /// A fault at `addr` (si_addr).
    pub const fn fault(code: i32, addr: u64) -> Self {
        Self { fields: [addr, 0], ..Self::with_code(code) }
    }

    /// This fault's siginfo, raised by exception `number` with error code
    /// (or ESR) `error`.
    pub const fn from_trap(self, number: u64, error: u64) -> Self {
        Self { trap: Trap { number, error }, ..self }
    }

    /// A POSIX timer's signal (SI_TIMER): the timer's ID, then its overrun
    /// count, which delivery fills in (`SignalState::take`), then sigev_value.
    pub const fn timer(id: i32, value: u64) -> Self {
        Self { fields: [id as u32 as u64, value], ..Self::with_code(super::timers::SI_TIMER) }
    }

    /// This timer siginfo with `overrun` as its si_overrun.
    pub(crate) fn with_overrun(self, overrun: i32) -> Self {
        Self { fields: [self.fields[0] & 0xffff_ffff | (overrun as u32 as u64) << 32, self.fields[1]], ..self }
    }

    const fn with_code(code: i32) -> Self {
        Self { code, ..Self::kernel() }
    }

    /// What a `siginfo_t` in that layout says.
    pub fn from_linux(words: &[u64; 16]) -> Self {
        Self { errno: (words[0] >> 32) as i32, fields: [words[2], words[3]], ..Self::with_code(words[1] as i32) }
    }

    /// The `siginfo_t` for signal `sig` in the Linux ABI's 128-byte layout.
    pub fn to_linux(&self, sig: u32) -> LinuxSigInfo {
        let mut words = [0u64; 16];
        words[0] = sig as u64 | (self.errno as u32 as u64) << 32;
        words[1] = self.code as u32 as u64;
        words[2] = self.fields[0];
        words[3] = self.fields[1];
        LinuxSigInfo(words)
    }
}

/// A Linux `siginfo_t`: si_signo, si_errno and si_code as ints, then the
/// union from byte 16. 128 bytes on x86-64 and ARM64.
#[derive(Debug, Clone, Copy)]
#[repr(C)]
pub struct LinuxSigInfo(pub [u64; 16]);

/// The si_code and si_status of the SIGCHLD a child's exit raises, from the
/// exit code the kernel records: a negative code is the signal that ended it.
pub fn child_exit_code_status(exit_code: i32) -> (i32, i32) {
    if exit_code < 0 {
        (CLD_KILLED, (-exit_code) & 0x7f)
    } else {
        (CLD_EXITED, exit_code & 0xff)
    }
}

/// A process's signal dispositions, and two slots for each signal, one for the
/// thread's and one for the process's (`SCOPES`): a standard signal is pending in
/// its slot, which is there already, so making it pending needs no memory. One
/// already pending keeps the information it was first generated with, as on Linux.
/// A realtime signal is in its slot when there was no memory for an instance
/// (`SignalState::pend_unqueued`). `SignalState::slots` says which are in use.
#[derive(Clone)]
pub struct SignalTable {
    actions: [SignalAction; 64],
    info: [[SigInfo; 64]; 2],
    /// The place of a signal pending in its slot in the order signals were
    /// generated, as `Instance::seq`.
    seq: [[u64; 64]; 2],
}

/// Whom a signal was sent to: false for the thread, and true for its process. As
/// a number it is the index of the signal's slot in `SignalTable`.
const SCOPES: [bool; 2] = [false, true];

impl SignalTable {
    const fn new() -> Self {
        SignalTable {
            actions: [SignalAction {
                handler: SIG_DFL,
                flags: 0,
                restorer: 0,
                mask: 0,
            }; 64],
            info: [[SigInfo::kernel(); 64]; 2],
            seq: [[0; 64]; 2],
        }
    }
}

/// `ThreadSignals::kernel_mark`'s flag: a kernel-mode stretch is open.
const KERNEL_OPEN: u64 = 1 << 63;

/// The scheduler and process table share this single-writer row. Atomic
/// loads let procfs sample it without taking the scheduler lock.
#[derive(Default)]
#[repr(align(64))]
pub struct ThreadUsage {
    pub counts: [AtomicU64; 6],
    pub io: [AtomicU64; 6],
    pub processor: AtomicU64,
    /// The thread's nice value: its user time counts as nice time above 0,
    /// and it sets the quantum a CPU gives the thread (`task::nice_quantum`).
    nice: AtomicI8,
    /// The thread's rank (`SchedPolicy::rank`) less that of SCHED_OTHER, as the
    /// scheduler last published it (`scheduler::publish_rank`).
    rank: AtomicI8,
    pub idle: AtomicBool,
    pub admitted: AtomicBool,
    pub blocked_out: AtomicBool,
    /// Whether the thread is a load, and was at the load samples just past (`usage::set_active`).
    pub load: AtomicU64,
    /// What keeps the thread from getting further, by the bits of `scheduler::pressure::Resource`.
    pub stall: AtomicU8,
    /// How often, and for how many ticks of the counter, it waited for a processor, and then by
    /// `scheduler::pressure::Delay`.
    pub delays: [[AtomicU64; 2]; 4],
    /// The counter when the thread began to wait for a processor, or 0.
    pub ready_at: AtomicU64,
}
impl ThreadUsage {
    /// The thread runs from counter value `now` on.
    #[inline]
    fn dispatched(&self, now: u64) {
        let since = self.ready_at.load(Ordering::Relaxed);
        if since != 0 {
            self.ready_at.store(0, Ordering::Relaxed);
            let [count, total] = &self.delays[0];
            count.store(count.load(Ordering::Relaxed) + 1, Ordering::Relaxed);
            total.store(total.load(Ordering::Relaxed) + now.saturating_sub(since), Ordering::Relaxed);
        }
    }

    #[inline]
    pub fn nice(&self) -> i8 {
        self.nice.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn niced(&self) -> bool {
        self.nice() > 0
    }

    #[inline]
    pub fn set_nice(&self, nice: i8) {
        self.nice.store(nice, Ordering::Relaxed);
    }

    /// Where the thread stands among others: the higher goes first. Ranks are
    /// compared under `scheduler::with_ranks_held`.
    #[inline]
    pub fn rank(&self) -> i8 {
        self.rank.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn set_rank(&self, rank: i8) {
        self.rank.store(rank, Ordering::Relaxed);
    }

    #[inline]
    pub fn bump(&self, index: usize) {
        let count = &self.counts[index];
        count.store(count.load(Ordering::Relaxed).wrapping_add(1), Ordering::Relaxed);
    }
}

/// What the processor does for a thread that a debugger steps or watches, where a
/// dispatch, a trap, and a return to user mode find it without a lock. The row's
/// trace says what is asked for (`Trace::step`), and `Process::note_trace`
/// brings it here with PROCESS_MANAGER held.
#[derive(Default)]
pub struct Debugged {
    /// STEP, FLAGGED, and SLOTS, or 0: all that a thread without a debugger ever reads.
    on: AtomicU32,
    /// How a step ended (`process::ptrace::Ended`), until the thread itself
    /// looks at its row.
    ended: AtomicU32,
    /// Where the processor stops the thread, once a tracer has asked for that.
    slots: spin::Once<alloc::boxed::Box<Slots>>,
    /// Why it last did (DR6), less what it is before that (`watch::QUIET`).
    #[cfg(target_arch = "x86_64")]
    status: AtomicU64,
}

/// The addresses that stop a thread.
#[cfg(target_arch = "aarch64")]
pub use crate::process::ptrace::slots::Slots;
#[cfg(target_arch = "x86_64")]
pub use crate::process::ptrace::watch::Watch as Slots;

impl Debugged {
    const STEP: u32 = 1;
    const FLAGGED: u32 = 2;
    const SLOTS: u32 = 4;
    /// Whether there is anything to do for the thread.
    #[inline(always)]
    pub fn any(&self) -> bool {
        self.on.load(Ordering::Relaxed) != 0
    }

    /// Whether the thread is to stop after one instruction.
    pub fn stepped(&self) -> bool {
        self.on.load(Ordering::Relaxed) & Self::STEP != 0
    }

    pub fn set_step(&self, step: bool) {
        self.set(Self::STEP, step);
    }

    /// Why the processor last stopped the thread, as DR6 has it.
    #[cfg(target_arch = "x86_64")]
    pub fn status(&self) -> u64 {
        self.status.load(Ordering::Relaxed) ^ crate::process::ptrace::watch::QUIET
    }

    #[cfg(target_arch = "x86_64")]
    pub fn set_status(&self, status: u64) {
        self.status.store(status ^ crate::process::ptrace::watch::QUIET, Ordering::Relaxed);
    }

    /// Whether the trap flag in the thread's registers is there for the step,
    /// and not the program's own. Only the thread itself uses this.
    pub fn flagged(&self) -> bool {
        self.on.load(Ordering::Relaxed) & Self::FLAGGED != 0
    }

    pub fn set_flagged(&self, flagged: bool) {
        self.set(Self::FLAGGED, flagged);
    }

    /// The addresses that stop the thread, when there are any.
    pub fn slots(&self) -> Option<&Slots> {
        self.slots.get().filter(|_| self.on.load(Ordering::Relaxed) & Self::SLOTS != 0).map(|slots| &**slots)
    }

    /// The addresses as its tracer last left them.
    pub fn all_slots(&self) -> Option<&Slots> {
        self.slots.get().map(|slots| &**slots)
    }

    /// Change them, with PROCESS_MANAGER held, while the thread is in a stop.
    /// `room` is for the first change.
    pub fn change_slots<T>(&self, room: alloc::boxed::Box<Slots>, change: impl FnOnce(&Slots) -> T) -> T {
        let slots = self.slots.call_once(|| room);
        let result = change(slots);
        self.set(Self::SLOTS, slots.any());
        result
    }

    /// Nobody watches the thread any more.
    pub fn clear_slots(&self) {
        self.set(Self::SLOTS, false);
        if let Some(slots) = self.slots.get() {
            slots.clear();
        }
    }

    fn set(&self, bit: u32, on: bool) {
        // The word is written only on a change, so that a row's other changes
        // cost a load.
        if (self.on.load(Ordering::Relaxed) & bit != 0) != on {
            self.on.fetch_xor(bit, Ordering::Relaxed);
        }
    }
}

/// State owned by one thread, shared by its scheduler and process-table copies.
/// Dispositions remain under the process manager; these words never take its lock.
#[derive(Default)]
pub struct ThreadSignals {
    pub usage: ThreadUsage,
    #[cfg(target_arch = "aarch64")]
    pub(crate) lockup_name: crate::task::lockup::CommandName,
    /// Conservative notification for PM-owned pending signals and job stops.
    /// Generation sets it before releasing PM; only a quiet return check clears it.
    pub return_work: AtomicBool,
    #[cfg(target_arch = "x86_64")]
    pub(crate) breakpoint: crate::arch_impl::x86_64::breakpoint::PendingTrap,
    pub blocked: AtomicU64,
    /// The process's READ_IMPLIES_EXEC (`Process::set_persona`), which a new
    /// mapping reads without PROCESS_MANAGER.
    pub read_implies_exec: AtomicBool,
    saved_mask: AtomicU64,
    saved_mask_valid: AtomicBool,
    /// The signals that the thread waits to take, in sigtimedwait(2): one sent to
    /// its process may be given to it as to a thread that does not block it.
    pub wait_set: AtomicU64,
    /// The signals that the thread waits to be told of, in poll(2), epoll_wait(2),
    /// or a read, for a signalfd. That claims none of them: whoever may take one
    /// does, and this thread is woken to look besides (`wait_to_be_told`).
    told_set: AtomicU64,
    pub timer_pending: AtomicU64,
    /// Counter value (`time::tsc::read_tsc`) at the start of the uncharged
    /// run interval, shifted left with the low bit set, or 0 while the thread
    /// is not dispatched. Written under `charging`.
    pub cpu_clock: AtomicU64,
    pub in_user: AtomicBool,
    /// This thread's kernel-mode counter ticks, as one word written by the
    /// CPU running the thread, with plain stores, at its user/kernel
    /// transitions. With `KERNEL_OPEN` set, a kernel-mode stretch is open and
    /// the rest is its start less the ticks of the stretches before it, so
    /// the total at counter value `t` is `t` less the rest; clear, it is the
    /// total. One load reads a whole total (`kernel_ticks_at`).
    kernel_mark: AtomicU64,
    /// `kernel_ticks_at` the start of the uncharged run interval: set when
    /// the interval opens and advanced by each charge, under `charging`.
    kernel_charged: AtomicU64,
    /// Held by the one charger of this thread's run interval
    /// (`charge_run`, `start_run`), with interrupts masked.
    charging: AtomicBool,
    /// ARM64 syscall lifetime, distinct from IRQ and EL0 fault accounting.
    pub in_syscall: AtomicBool,
    /// This thread's CPU time in user and in system mode, in nanoseconds:
    /// CLOCK_THREAD_CPUTIME_ID and getrusage(RUSAGE_THREAD).
    pub user_ns: AtomicU64,
    pub system_ns: AtomicU64,
    /// Bytes of kernel output this thread has committed (`crate::output_accounting`),
    /// read as /proc/<pid>/task/<tid>/kernel_output.
    pub kernel_output_bytes: AtomicU64,
    /// Nonzero while the thread is in a GPU path (`tracing::providers::gpu::GpuPath`): the
    /// IRQ-masking primitives time the intervals they open for `gpu_irq_masked_max_us`.
    pub gpu_path: core::sync::atomic::AtomicU32,
    /// Signals of POSIX timers the scheduler expired with this thread as the
    /// recipient, not yet queued (`SignalState::collect_timer_signals`).
    pub posix_pending: AtomicU64,
    /// A POSIX timer signal is due here that the last signal check had no
    /// memory to queue; the next check tries again.
    pub posix_retry: AtomicBool,
    /// The last WNOHANG wait this thread made that found nothing to report:
    /// which wait it was, and `process::process_manager_mutations()` just after
    /// its scan. Zero when there is none.
    pub quiet_wait_query: AtomicU64,
    pub quiet_wait_mutations: AtomicU64,
    pub debug: Debugged,
    /// The PROCESS_MANAGER-owned signal state of this thread's row, copied
    /// where a wait loop or an interrupt return can read it without that lock.
    pub mirror: SignalMirror,
    /// Standard signals kill and tgkill generated for this thread without
    /// PROCESS_MANAGER (#1650), not yet queued on its row
    /// (`SignalState::collect_timer_signals`), as `timer_pending` holds the
    /// timers'. Each has its sender in `sent_info` (si_pid, si_uid), and a
    /// bit in `sent_to_thread` when tgkill named this thread.
    pub sent: AtomicU64,
    /// Exec removed this thread from process-signal selection. Writers check
    /// before and after posting, paired with exec's fence before its drain.
    pub exec_victim: AtomicBool,
    /// Signals a sender is filling in (`post_sent`).
    sent_claim: AtomicU64,
    sent_to_thread: AtomicU64,
    sent_info: [AtomicU64; 32],
    /// The descriptor table of this thread's row, as the row last published
    /// it (`Process::publish_fd_table`): what read and write look a
    /// descriptor up in without PROCESS_MANAGER (#1650).
    pub fd_table: spin::Mutex<Option<crate::ipc::fd::FdTableRef>>,
    /// This thread's row has ended (`Process::terminate`), and has been
    /// reaped (`Process::claim_reap`): what a PIDFD_THREAD pidfd reads
    /// without PROCESS_MANAGER.
    pub row_ended: AtomicBool,
    pub row_reaped: AtomicBool,
    /// How often `syscall::signal::signal_survivors` was called on this thread since the
    /// call began that sends for them all, or 0. Only the thread itself uses this.
    pub survivor_asks: AtomicU32,
    /// What system call entry does for this thread before the call runs: its
    /// seccomp filters. They are the thread's own, and only it adds one.
    pub entry: crate::process::seccomp::EntryHook,
    /// Where the system call ends that this thread was sent back to make once
    /// more (`send_back`), or 0. It stands until a handler is entered or a
    /// return check finds nothing to deliver, so until user mode runs. Only
    /// the thread itself uses it.
    sent_back: AtomicU64,
    /// How the call that `sent_back` tells of is made once more (`Again`).
    again: AtomicU32,
    /// `again`, for the call that the wait has said is to be made once more.
    next_again: AtomicU32,
    /// What a traced thread's wait keeps for itself while it is made once more:
    /// the time it ends at, or began at, and where it is made. Only the thread
    /// itself uses it.
    kept: Kept,
    /// How many handlers the thread is in: those entered less those it returned
    /// from with sigreturn. Only the thread itself uses this and `ended_calls`.
    handlers: AtomicU32,
    /// How many of its calls that can be made once more have ended, for each
    /// number of handlers it was in, modulo the length: those that a handler
    /// made fail with EINTR, and those that called `end_call`.
    ended_calls: [AtomicU32; 4],
}

/// How a wait that a stop or a signal ended is made once more, for the wait of a
/// traced thread: it ends before anyone knows whether a handler will run. The
/// numbers in the comments are what its tracer sees as the call's error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Again {
    /// As it is, unless a handler without SA_RESTART runs (512).
    Restart = 0,
    /// As it is, unless any handler runs (514).
    NoHandler = 1,
    /// As restart_syscall(2), which waits for the rest of the time, unless any
    /// handler runs (516).
    Rest = 2,
}

/// `ThreadSignals::kept`.
#[derive(Default)]
struct Kept {
    valid: AtomicBool,
    time: AtomicU64,
    /// The address after the call's instruction, once it is known.
    end: AtomicU64,
    /// `ThreadSignals::place`, in one word.
    place: AtomicU64,
}

/// The bytes of a system call instruction: SYSCALL (0F 05) and INT n (CD ib)
/// on x86-64 (Intel SDM vol. 2), and SVC on ARM64 (Arm ARM).
pub const CALL_BYTES: u64 = if cfg!(target_arch = "x86_64") { 2 } else { 4 };

/// A system call that fails with EINTR, because the handler chosen for the
/// signal that interrupted it was installed without SA_RESTART
/// (POSIX.1-2024 sigaction).
#[derive(Clone, Copy)]
pub struct FailedCall {
    /// The address after its instruction.
    end: u64,
}

impl FailedCall {
    /// The program counter and the result register for a handler's frame, over
    /// code interrupted at `pc` with `result` there. sigreturn, a jump out of
    /// the handler, and a handler that reads or moves the saved program
    /// counter then all see a call that has returned, or one not yet made.
    pub fn resume(failed: Option<Self>, pc: u64, result: u64) -> (u64, u64) {
        match failed {
            Some(call) if call.end == pc.wrapping_add(CALL_BYTES) => {
                (call.end, (-i64::from(crate::syscall::errno::EINTR)) as u64)
            }
            _ => (pc, result),
        }
    }
}

/// Lock-free copies, which the row's `SignalState` keeps current under
/// PROCESS_MANAGER, of what deciding on and delivering a signal reads: the
/// pending and ignored sets, whether the process is stopped, the
/// dispositions and the alternate stack. A thread whose signal comes due
/// while the CPU holding PROCESS_MANAGER has stopped is then not held up
/// behind it (#1635).
pub struct SignalMirror {
    pending: AtomicU64,
    /// Those of `pending` that were sent to the thread itself.
    own: AtomicU64,
    ignored: AtomicU64,
    job_stopped: AtomicBool,
    /// The thread is traced: its tracer sees each signal first, so the row
    /// alone says what is delivered.
    traced: AtomicBool,
    /// Odd while the dispositions or the alternate stack are being rewritten.
    seq: AtomicU64,
    /// Per signal: handler, flags, restorer, mask.
    actions: [[AtomicU64; 4]; 64],
    /// Base, size, flags.
    alt_stack: [AtomicU64; 3],
    /// The row's identity as a signal sender and target (`Identity`): real
    /// and effective user ID, saved set-user-ID, session, thread group,
    /// process group; and whether it is published. Unpublished, a signal
    /// sender takes the process-manager path.
    identity: [AtomicU64; 4],
}

/// What a signal's permission check (`kill`'s, POSIX) and its siginfo read of
/// a process: published by the row under PROCESS_MANAGER whenever one of
/// them changes (`Process::publish_identity`), read without it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Identity {
    pub uid: u32,
    pub euid: u32,
    /// The effective capabilities.
    pub capabilities: u64,
    pub suid: u32,
    pub sid: u32,
    pub tgid: u32,
    pub pgid: u32,
}

impl Identity {
    /// Whether the thread has `capability` (`process::capability`).
    pub fn has(&self, capability: u32) -> bool {
        crate::process::capability::holds(self.capabilities, capability)
    }
}

impl Default for SignalMirror {
    fn default() -> Self {
        Self {
            pending: AtomicU64::new(0),
            own: AtomicU64::new(0),
            ignored: AtomicU64::new(0),
            job_stopped: AtomicBool::new(false),
            traced: AtomicBool::new(false),
            seq: AtomicU64::new(0),
            actions: [const { [const { AtomicU64::new(0) }; 4] }; 64],
            alt_stack: [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(SS_DISABLE as u64)],
            identity: [const { AtomicU64::new(0) }; 4],
        }
    }
}

impl SignalMirror {
    /// The row's pending set (`SignalState::pending`).
    pub fn pending(&self) -> u64 {
        self.pending.load(Ordering::Acquire)
    }

    /// The signals the row's dispositions ignore.
    pub fn ignored(&self) -> u64 {
        self.ignored.load(Ordering::Acquire)
    }

    /// Whether the process is stopped (`job.stopped`).
    pub fn job_stopped(&self) -> bool {
        self.job_stopped.load(Ordering::Acquire)
    }

    /// Whether the thread is traced (`process::ptrace`).
    pub fn traced(&self) -> bool {
        self.traced.load(Ordering::Acquire)
    }

    /// Record whether the process is stopped. PM held.
    pub fn set_job_stopped(&self, stopped: bool) {
        self.job_stopped.store(stopped, Ordering::Release);
    }

    /// The action for signal `sig`, as `SignalState::get_handler` returns it.
    /// None while the row's PM holder is rewriting the dispositions
    /// (`try_read`): the caller reads the row instead.
    pub fn action(&self, sig: u32) -> Option<SignalAction> {
        if !is_valid_signal(sig) {
            return Some(SignalAction::default());
        }
        let slot = &self.actions[(sig - 1) as usize];
        self.try_read(|| SignalAction {
            handler: slot[0].load(Ordering::Relaxed),
            flags: slot[1].load(Ordering::Relaxed),
            restorer: slot[2].load(Ordering::Relaxed),
            mask: slot[3].load(Ordering::Relaxed),
        })
    }

    /// How many times the dispositions and the alternate stack have been
    /// rewritten, doubled; None while the row's PM holder is rewriting them.
    /// A reader that reads the same count again saw no rewrite in between.
    pub fn generation(&self) -> Option<u64> {
        let seq = self.seq.load(Ordering::SeqCst);
        (seq & 1 == 0).then_some(seq)
    }

    /// The row's identity, None while it is unpublished or being rewritten, and for a
    /// row in a user or a PID namespace of its own, whose IDs only its row can explain.
    pub fn identity(&self) -> Option<Identity> {
        let words = self.try_read(|| {
            [
                self.identity[0].load(Ordering::Relaxed),
                self.identity[1].load(Ordering::Relaxed),
                self.identity[2].load(Ordering::Relaxed),
                self.identity[3].load(Ordering::Relaxed),
            ]
        })?;
        (words[2] & 1 << 63 != 0).then(|| Identity {
            uid: words[0] as u32,
            euid: (words[0] >> 32) as u32,
            capabilities: words[3],
            suid: words[1] as u32,
            sid: (words[1] >> 32) as u32,
            tgid: words[2] as u32,
            pgid: (words[2] >> 32) as u32 & 0x7fff_ffff,
        })
    }

    /// The row has no identity to read without PM. PM held: one writer.
    pub fn withhold_identity(&self) {
        self.write(|| self.identity[2].store(0, Ordering::Relaxed));
    }

    /// Publish the row's identity. PM held: one writer.
    pub fn set_identity(&self, identity: &Identity) {
        self.write(|| {
            self.identity[0].store(identity.uid as u64 | (identity.euid as u64) << 32, Ordering::Relaxed);
            self.identity[1].store(identity.suid as u64 | (identity.sid as u64) << 32, Ordering::Relaxed);
            self.identity[3].store(identity.capabilities, Ordering::Relaxed);
            self.identity[2].store(
                identity.tgid as u64 | (identity.pgid as u64 & 0x7fff_ffff) << 32 | 1 << 63,
                Ordering::Relaxed,
            );
        });
    }

    /// The row's alternate stack. None while it is being rewritten.
    pub fn alt_stack(&self) -> Option<AltStack> {
        self.try_read(|| AltStack {
            base: self.alt_stack[0].load(Ordering::Relaxed),
            size: self.alt_stack[1].load(Ordering::Relaxed) as usize,
            flags: self.alt_stack[2].load(Ordering::Relaxed) as u32,
        })
    }

    /// A consistent read of the dispositions or the alternate stack, or None
    /// when the single writer, the row's PM holder, is still rewriting them
    /// after `READ_ATTEMPTS` tries. A writer runs a handful of stores, but
    /// its vCPU can stop in the middle of them, and a reader on an interrupt
    /// return that waited for it would be held for as long as the holder is
    /// (#1635): a reader that gets None declines and takes the PM path.
    fn try_read<T>(&self, read: impl Fn() -> T) -> Option<T> {
        const READ_ATTEMPTS: usize = 64;
        for _ in 0..READ_ATTEMPTS {
            let before = self.seq.load(Ordering::Acquire);
            if before & 1 != 0 {
                core::hint::spin_loop();
                continue;
            }
            let value = read();
            core::sync::atomic::fence(Ordering::Acquire);
            if self.seq.load(Ordering::Relaxed) == before {
                return Some(value);
            }
        }
        None
    }

    /// Rewrite the dispositions or the alternate stack. PM held: one writer.
    fn write(&self, write: impl FnOnce()) {
        self.seq.fetch_add(1, Ordering::AcqRel);
        core::sync::atomic::fence(Ordering::Release);
        write();
        self.seq.fetch_add(1, Ordering::Release);
    }

    fn set_action(&self, sig: u32, action: &SignalAction) {
        self.write(|| self.store_action(sig, action));
    }

    fn set_alt_stack(&self, alt: &AltStack) {
        self.write(|| self.store_alt_stack(alt));
    }

    /// Rewrite all of the dispositions and the alternate stack, as one write.
    fn set_all(&self, actions: &[SignalAction], alt: &AltStack) {
        self.write(|| {
            for (sig, action) in (1..=NSIG).zip(actions) {
                self.store_action(sig, action);
            }
            self.store_alt_stack(alt);
        });
    }

    /// Within `write`.
    fn store_action(&self, sig: u32, action: &SignalAction) {
        let slot = &self.actions[(sig - 1) as usize];
        slot[0].store(action.handler, Ordering::Relaxed);
        slot[1].store(action.flags, Ordering::Relaxed);
        slot[2].store(action.restorer, Ordering::Relaxed);
        slot[3].store(action.mask, Ordering::Relaxed);
    }

    /// Within `write`.
    fn store_alt_stack(&self, alt: &AltStack) {
        self.alt_stack[0].store(alt.base, Ordering::Relaxed);
        self.alt_stack[1].store(alt.size as u64, Ordering::Relaxed);
        self.alt_stack[2].store(u64::from(alt.flags), Ordering::Relaxed);
    }

    /// Whether a signal this thread can take is pending, from the copies:
    /// `SignalState::has_deliverable_signals`.
    pub fn interrupting(&self, thread: &ThreadSignals) -> bool {
        self.deliverable(thread) != 0
    }

    /// The pending, unblocked, unignored signals, timer signals not yet
    /// collected included: `SignalState::pending_set` less the blocked and
    /// ignored ones.
    pub fn deliverable(&self, thread: &ThreadSignals) -> u64 {
        let ignored = self.ignored();
        let expired = thread.timer_pending.load(Ordering::Acquire)
            | thread.posix_pending.load(Ordering::Acquire)
            | thread.sent.load(Ordering::Acquire);
        (self.pending() | (expired & !ignored)) & !thread.blocked.load(Ordering::Relaxed) & !ignored
    }

    /// The signal delivery takes next once those not yet queued on the row are,
    /// from the copies: `SignalState::next_deliverable_signal` after
    /// `SignalState::collect_timer_signals`. A POSIX timer's counts as the
    /// process's here, whomever it is for.
    pub fn next_deliverable(&self, thread: &ThreadSignals) -> Option<u32> {
        let sent = thread.sent.load(Ordering::Acquire) & thread.sent_to_thread.load(Ordering::Acquire);
        first_in_turn(self.own.load(Ordering::Acquire) | sent, self.deliverable(thread))
    }

    /// Whether a stop is in force or a stop signal is pending: what makes a
    /// wait or a return to user mode hold the thread, which reads the row.
    pub fn stop_possible(&self) -> bool {
        self.job_stopped() || self.pending() & STOP_SIGNALS != 0
    }
}

/// How many threads wait to be told of a signal (`ThreadSignals::told_set`): while
/// there are none, no sender looks for one.
static TOLD: AtomicUsize = AtomicUsize::new(0);

/// Whether any thread waits to be told of a signal.
pub fn any_waits_to_be_told() -> bool {
    TOLD.load(Ordering::SeqCst) != 0
}

impl ThreadSignals {
    /// The signals the thread takes when they are sent to its process: those it
    /// does not block, and those it waits for.
    pub fn accepts(&self) -> u64 {
        !self.blocked.load(Ordering::Relaxed) | self.wait_set.load(Ordering::Acquire)
    }

    /// The signals the thread waits to be told of.
    pub fn told(&self) -> u64 {
        self.told_set.load(Ordering::Acquire)
    }

    /// The thread itself: wait to be told of the signals of `set`, or with 0 no
    /// more. A look at the pending signals after this misses none: a sender looks
    /// for the threads to tell after its signal is pending.
    pub fn wait_to_be_told(&self, set: u64) {
        if set != 0 {
            TOLD.fetch_add(1, Ordering::SeqCst);
        }
        let before = self.told_set.swap(set, Ordering::SeqCst);
        if before != 0 {
            TOLD.fetch_sub(1, Ordering::SeqCst);
        }
        core::sync::atomic::fence(Ordering::SeqCst);
    }

    /// Generate standard signal `sig`, from the process `pid` of real user
    /// `uid`, for this thread without PROCESS_MANAGER (`sent`): sent to the
    /// process, or with `to_thread` to this thread (tkill, tgkill). False, with
    /// nothing generated, when the signal is already pending here, on the row,
    /// in `sent` or from an interval timer (`timer_pending`): only the row knows
    /// whether that one stands for this one too, being sent to the same of the two.
    pub fn post_sent(&self, sig: u32, pid: u32, uid: u32, to_thread: bool) -> bool {
        let bit = sig_mask(sig);
        if is_realtime(sig) || !is_valid_signal(sig) || sig > 32 {
            return false;
        }
        if (self.mirror.pending() | self.sent.load(Ordering::Acquire) | self.timer_pending.load(Ordering::Acquire))
            & bit
            != 0
            || self.sent_claim.fetch_or(bit, Ordering::AcqRel) & bit != 0
        {
            return false;
        }
        let posted = self.sent.load(Ordering::Acquire) & bit == 0;
        if posted {
            self.sent_info[(sig - 1) as usize].store(pid as u64 | (uid as u64) << 32, Ordering::Relaxed);
            if to_thread {
                self.sent_to_thread.fetch_or(bit, Ordering::Relaxed);
            } else {
                self.sent_to_thread.fetch_and(!bit, Ordering::Relaxed);
            }
            // Acquire too: a discard that cleared `sent` before this post
            // (`SignalState::set_handler`) is then visible to the sender's
            // check that the dispositions did not change meanwhile.
            self.sent.fetch_or(bit, Ordering::AcqRel);
            self.return_work.store(true, Ordering::Release);
        }
        self.sent_claim.fetch_and(!bit, Ordering::Release);
        posted
    }

    /// Take `sig` out of `sent`: its siginfo, and whether it was sent to the
    /// process. None when it is not there, or another taker had it first.
    /// A sender does not refill a signal's information while it is in
    /// `sent`, so what is read before the take is that signal's.
    pub fn take_sent(&self, sig: u32) -> Option<(SigInfo, bool)> {
        let bit = sig_mask(sig);
        if !is_valid_signal(sig) || sig > 32 || self.sent.load(Ordering::Acquire) & bit == 0 {
            return None;
        }
        let word = self.sent_info[(sig - 1) as usize].load(Ordering::Acquire);
        let to_thread = self.sent_to_thread.load(Ordering::Acquire) & bit != 0;
        if self.sent.fetch_and(!bit, Ordering::AcqRel) & bit == 0 {
            return None;
        }
        let code = if to_thread { super::constants::SI_TKILL } else { super::constants::SI_USER };
        Some((SigInfo::sender(code, word as u32, (word >> 32) as u32), !to_thread))
    }

    /// Put back a signal `take_sent` took and could not hand over.
    pub fn restore_sent(&self, sig: u32, info: &SigInfo, process: bool) {
        let word = info.fields[0];
        let _ = self.post_sent(sig, word as u32, (word >> 32) as u32, !process);
    }

    /// Have the thread make the system call that ends at `end` once more: the
    /// address it resumes at. A return check follows, whatever ended the wait,
    /// and settles it.
    pub fn send_back(&self, end: u64) -> u64 {
        self.sent_back.store(end, Ordering::Relaxed);
        self.again.store(self.next_again.swap(Again::Restart as u32, Ordering::Relaxed), Ordering::Relaxed);
        self.kept.end.store(end, Ordering::Relaxed);
        self.return_work.store(true, Ordering::Release);
        end.wrapping_sub(CALL_BYTES)
    }

    /// The call that fails if the thread enters a handler installed with
    /// `action` now.
    pub fn call_failed_by(&self, action: &SignalAction) -> Option<FailedCall> {
        let end = self.sent_back.load(Ordering::Relaxed);
        if self.again.load(Ordering::Relaxed) != Again::Restart as u32 {
            return (end != 0).then_some(FailedCall { end });
        }
        (end != 0 && action.flags & SA_RESTART == 0).then_some(FailedCall { end })
    }

    /// How the call under way is to be made once more, said as its wait ends. A
    /// wait that says nothing means `Again::Restart`.
    pub fn set_again(&self, again: Again) {
        self.next_again.store(again as u32, Ordering::Relaxed);
    }

    /// The end of the call that the thread was sent back to make once more, and
    /// the error its tracer sees, while it is to resume there at `pc`.
    pub fn interrupted_call(&self, pc: u64) -> Option<(u64, i32)> {
        let end = self.sent_back.load(Ordering::Relaxed);
        (end != 0 && pc == end.wrapping_sub(CALL_BYTES))
            .then(|| (end, 512 + 2 * self.again.load(Ordering::Relaxed) as i32))
    }

    fn place_word(&self) -> u64 {
        let (depth, ended) = self.place();
        u64::from(depth) << 32 | u64::from(ended)
    }

    /// Keep `time` for the call the thread is in, to be made once more.
    pub fn keep_time(&self, time: u64) {
        self.kept.time.store(time, Ordering::Relaxed);
        self.kept.place.store(self.place_word(), Ordering::Relaxed);
        self.kept.valid.store(true, Ordering::Relaxed);
    }

    /// What `keep_time` kept, if this is that call made once more.
    pub fn kept_time(&self) -> Option<u64> {
        (self.kept.valid.load(Ordering::Relaxed)
            && self.kept.valid.swap(false, Ordering::Relaxed)
            && self.kept.place.load(Ordering::Relaxed) == self.place_word())
        .then(|| self.kept.time.load(Ordering::Relaxed))
    }

    /// Whether the call that ends at `end` is one that is made once more as
    /// restart_syscall. Anything else that the thread calls instead ends that.
    pub fn made_again(&self, end: u64) -> bool {
        let kept = self.kept.valid.load(Ordering::Relaxed)
            && self.kept.end.load(Ordering::Relaxed) == end
            && self.kept.place.load(Ordering::Relaxed) == self.place_word();
        if !kept {
            self.kept.valid.store(false, Ordering::Relaxed);
        }
        kept && self.again.load(Ordering::Relaxed) == Again::Rest as u32
    }

    /// User mode runs next, where it was.
    pub fn leave_call(&self) {
        self.sent_back.store(0, Ordering::Relaxed);
    }

    /// The call is not made once more after all: a tracer moved the thread.
    pub fn forget_call(&self) {
        self.leave_call();
        self.kept.valid.store(false, Ordering::Relaxed);
    }

    /// User mode runs next, in a handler installed with `action`.
    pub fn begin_handler(&self, action: &SignalAction) {
        let depth = self.handlers.load(Ordering::Relaxed);
        if self.call_failed_by(action).is_some() {
            self.end_call();
        }
        self.handlers.store(depth.wrapping_add(1), Ordering::Relaxed);
        self.leave_call();
    }

    /// sigreturn: user mode runs next where the last handler interrupted it.
    pub fn end_handler(&self) {
        self.handlers.fetch_sub(1, Ordering::Relaxed);
    }

    fn ended_calls_at(&self, depth: u32) -> &AtomicU32 {
        &self.ended_calls[depth as usize % self.ended_calls.len()]
    }

    /// The call that the thread makes now ends, and is not made once more. A
    /// call that keeps something for itself under its `place` ends with this
    /// whatever its result, so that no later call finds it there.
    pub fn end_call(&self) {
        self.ended_calls_at(self.handlers.load(Ordering::Relaxed)).fetch_add(1, Ordering::Relaxed);
    }

    /// Tells a call that the thread was sent back to make once more from its
    /// other calls: it is made at the place where it was made first. Calls in a
    /// handler that runs in between are made at another place, and so are those
    /// after a handler that made the call fail, or that was left by a jump, and
    /// those after the call has ended (`end_call`).
    pub fn place(&self) -> (u32, u32) {
        let depth = self.handlers.load(Ordering::Relaxed);
        (depth, self.ended_calls_at(depth).load(Ordering::Relaxed))
    }

    /// The thread's step has ended as `how` says (`process::ptrace::Ended`). It
    /// tells its tracer before it returns to user mode.
    pub fn step_ended(&self, how: u32) {
        self.debug.ended.store(how, Ordering::Relaxed);
        self.return_work.store(true, Ordering::Release);
    }

    /// How the thread's step ended, once.
    pub fn take_step_end(&self) -> u32 {
        self.debug.ended.swap(0, Ordering::Relaxed)
    }

    pub fn needs_return_check(&self) -> bool {
        let pending = self.return_work.load(Ordering::Acquire)
            || self.timer_pending.load(Ordering::Acquire) != 0
            || self.sent.load(Ordering::Acquire) != 0
            || self.posix_pending.load(Ordering::Acquire) != 0
            || self.posix_retry.load(Ordering::Acquire);
        #[cfg(target_arch = "x86_64")]
        let pending = pending || self.breakpoint.is_pending();
        pending
    }

    pub fn with_mask(mask: u64) -> Self {
        Self {
            blocked: AtomicU64::new(mask),
            in_user: AtomicBool::new(true),
            ..Self::default()
        }
    }

    /// The running thread's entry to kernel mode from user mode: a load, one
    /// counter read and one store to its own word (gap plan M3).
    #[inline]
    pub(crate) fn enter_kernel_mode(&self) {
        let mark = self.kernel_mark.load(Ordering::Relaxed);
        if mark & KERNEL_OPEN == 0 {
            self.open_kernel_stretch(mark, crate::time::tsc::read_tsc());
        }
    }

    /// Open a kernel-mode stretch at counter value `now` over the closed
    /// total `mark`.
    #[inline]
    fn open_kernel_stretch(&self, mark: u64, now: u64) {
        self.kernel_mark.store(now.saturating_sub(mark) | KERNEL_OPEN, Ordering::Release);
    }

    /// The running thread's return to user mode: the open kernel-mode
    /// stretch joins the total, by one store.
    #[inline]
    pub(crate) fn leave_kernel_mode(&self) {
        let mark = self.kernel_mark.load(Ordering::Relaxed);
        if mark & KERNEL_OPEN != 0 {
            let now = crate::time::tsc::read_tsc();
            self.kernel_mark.store(now.saturating_sub(mark & !KERNEL_OPEN), Ordering::Release);
        }
    }

    /// The thread's kernel-mode ticks by counter value `now`, from one load.
    /// A stretch stays open while its thread is off the CPU; that time is in
    /// no run interval, since each interval starts from this total at its
    /// own start (`start_run`).
    #[inline]
    fn kernel_ticks_at(&self, now: u64) -> u64 {
        let mark = self.kernel_mark.load(Ordering::Acquire);
        if mark & KERNEL_OPEN != 0 {
            now.saturating_sub(mark & !KERNEL_OPEN)
        } else {
            mark
        }
    }

    /// Become the one charger of this thread's run interval. The caller
    /// masks interrupts, so an interrupt on the holder's CPU waits until the
    /// holder lets go; it holds for the few loads and stores of
    /// `charge_run` or `start_run` and takes no other lock. A charge that finds another charger
    /// at work returns false (`wait` false): that charger covers the interval
    /// up to about now. Ending or starting the interval (`wait` true) waits
    /// for it.
    fn begin_charge(&self, wait: bool) -> bool {
        loop {
            if !self.charging.swap(true, Ordering::Acquire) {
                return true;
            }
            if !wait {
                return false;
            }
            while self.charging.load(Ordering::Relaxed) {
                core::hint::spin_loop();
            }
        }
    }

    fn end_charge(&self) {
        self.charging.store(false, Ordering::Release);
    }

    /// Open the run interval: at the thread's dispatch, or (`only_if_stopped`)
    /// at the first transition of a thread made current without one. A
    /// thread dispatched inside the kernel with no kernel-mode stretch open (a
    /// new thread) opens one here. Interrupts masked by the caller.
    pub(crate) fn start_run(&self, only_if_stopped: bool) {
        self.begin_charge(true);
        if !only_if_stopped || self.cpu_clock.load(Ordering::Relaxed) == 0 {
            let now = crate::time::tsc::read_tsc();
            let mark = self.kernel_mark.load(Ordering::Relaxed);
            if !self.in_user.load(Ordering::Relaxed) && mark & KERNEL_OPEN == 0 {
                self.open_kernel_stretch(mark, now);
            }
            self.kernel_charged.store(self.kernel_ticks_at(now), Ordering::Relaxed);
            self.cpu_clock.store((now << 1) | 1, Ordering::Release);
            self.usage.dispatched(now);
        }
        self.end_charge();
    }

    /// Charge the run interval up to now and end it (`stop`) or start the
    /// next one there, returning its user and system nanoseconds if this
    /// call charged an open interval. One counter value ends the interval
    /// and reads the kernel-mode ticks, both in counter ticks, so the system
    /// part is the kernel-mode ticks inside the interval and at most its
    /// length. Interrupts masked by the caller.
    pub(crate) fn charge_run(&self, stop: bool) -> Option<(u64, u64)> {
        if !self.begin_charge(stop) {
            return None;
        }
        let stamp = self.cpu_clock.load(Ordering::Acquire);
        let split = if stamp == 0 {
            None
        } else {
            let start = stamp >> 1;
            let now = crate::time::tsc::read_tsc().max(start);
            let charged = self.kernel_charged.load(Ordering::Relaxed);
            let ran = now - start;
            let kernel = self.kernel_ticks_at(now).saturating_sub(charged).min(ran);
            self.kernel_charged.store(charged + kernel, Ordering::Relaxed);
            self.cpu_clock.store(if stop { 0 } else { (now << 1) | 1 }, Ordering::Release);
            if stop {
                // For a thread that is still ready. Another's wait begins when it is woken.
                self.usage.ready_at.store(now, Ordering::Relaxed);
            }
            let hz = crate::time::tsc::frequency_hz();
            // Nanoseconds as differences of whole-count conversions, so
            // rounding is not lost charge by charge.
            let ran_ns = Self::ticks_ns(now, hz) - Self::ticks_ns(start, hz);
            let system_ns = if kernel == ran {
                ran_ns
            } else {
                (Self::ticks_ns(charged + kernel, hz) - Self::ticks_ns(charged, hz)).min(ran_ns)
            };
            Some((ran_ns - system_ns, system_ns))
        };
        self.end_charge();
        split
    }

    fn ticks_ns(ticks: u64, hz: u64) -> u64 {
        if hz == 0 {
            return 0;
        }
        (u128::from(ticks) * 1_000_000_000 / u128::from(hz)) as u64
    }

    /// User and system nanoseconds charged to this thread so far.
    pub fn cpu_split_ns(&self) -> (u64, u64) {
        (self.user_ns.load(Ordering::Relaxed), self.system_ns.load(Ordering::Relaxed))
    }

    pub fn save_wait_mask(&self, mask: u64) {
        self.saved_mask.store(mask, Ordering::Relaxed);
        self.saved_mask_valid.store(true, Ordering::Release);
    }

    pub fn wait_mask(&self) -> Option<u64> {
        self.saved_mask_valid
            .load(Ordering::Acquire)
            .then(|| self.saved_mask.load(Ordering::Relaxed))
    }

    pub fn take_wait_mask(&self) -> Option<u64> {
        self.saved_mask_valid
            .swap(false, Ordering::AcqRel)
            .then(|| self.saved_mask.load(Ordering::Relaxed))
    }
}

/// Per-process signal state
///
/// Note: the dispositions and siginfo are boxed to avoid stack overflow. The
/// table is 8 KiB, which causes stack overflow during process creation if
/// stored inline.
pub struct SignalState {
    /// The signals pending for the thread: in a slot, queued, or let through by
    /// the tracer. Every change of this and of `process_pending` follows from
    /// those places and is published to the thread's `mirror` (`settle`).
    own: u64,
    /// The signals pending for the process, of those that this row keeps: any of
    /// the process's threads may take them.
    pub process_pending: u64,
    /// Which signals are pending in their slots, for each of the `SCOPES`.
    slots: [u64; 2],
    /// The executing thread's masks and wait state, shared with its scheduler row.
    pub thread: Arc<ThreadSignals>,
    /// Signal handlers and pending siginfo (one each per signal, indices 0-63
    /// for signals 1-64). Slab-allocated for O(1) alloc/free, falls back to heap.
    handlers: SlabBox<SignalTable>,
    /// Cached disposition mask, maintained alongside the private handler table.
    ignored: u64,
    /// Alternate signal stack configuration, published to the thread's
    /// `mirror` by `set_alt_stack`.
    alt_stack: AltStack,
    /// Signals whose SA_RESETHAND action delivery reset in this row and not
    /// yet in the other rows of its thread group (`mark_group_reset`).
    group_resets: u64,
    /// Pending instances of realtime signals, and those that a POSIX timer sent,
    /// in the order of their `seq`, oldest first (`enqueue`).
    queued: Vec<Instance>,
    /// The thread is traced (`process::ptrace`): every signal but SIGKILL is
    /// shown to the tracer before it is acted on, one that is ignored too.
    traced: bool,
    /// It has something to report to the tracer that is not a signal, so its
    /// waits end and it looks before it returns to user mode.
    owes: bool,
    /// The signal that the tracer has let through, pending for the thread: the
    /// next to act on.
    passed: Option<(u32, SigInfo)>,
    /// The process is the first of a PID namespace that was made: "only signals for
    /// which the "init" process has established a signal handler can be sent" to it
    /// (pid_namespaces(7)), so one with its default action is ignored, but for
    /// SIGKILL and SIGSTOP, which `syscall::signal` looks at.
    first_of_namespace: bool,
}

/// Where a pending signal is kept.
#[derive(Clone, Copy)]
enum Place {
    /// `SignalState::passed`.
    Passed,
    /// Its slot in the table.
    Slot,
    /// `SignalState::queued`, at this index.
    Queued(usize),
}

/// One pending instance of a realtime signal, or of any signal a POSIX timer
/// sent.
#[derive(Clone)]
struct Instance {
    sig: u32,
    info: SigInfo,
    /// Its place in the order signals were generated (`next_seq`). It is
    /// given once, when the signal is generated, and stays with the signal
    /// wherever it is kept: in its slot, here, or on another thread.
    seq: u64,
    /// Sent to the process, so it may move to another of its threads; else
    /// sent to this row's thread (tkill, tgkill), where it stays.
    process: bool,
    /// The POSIX timer that sent it: delivery reads its overrun count, and a
    /// discard tells the timer its signal is no longer pending.
    timer: Option<Arc<super::timers::TimerSignal>>,
}

impl Instance {
    /// The thread has the signal: its siginfo, with a timer's overrun count.
    fn accept(self) -> SigInfo {
        match self.timer {
            Some(timer) => self.info.with_overrun(timer.deliver()),
            None => self.info,
        }
    }
}

/// A process-directed instance taken off one thread's queue to move to
/// another: its siginfo, generation order and timer.
pub type MovedSignal = (SigInfo, u64, Option<Arc<super::timers::TimerSignal>>);

/// The place of a signal generated now in the order signals are generated.
fn next_seq() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Whether `sig` is a realtime signal, whose instances are queued rather than
/// coalesced.
pub const fn is_realtime(sig: u32) -> bool {
    sig >= SIGRTMIN && sig <= SIGRTMAX
}

/// Set when a row has group resets the process manager has not yet copied
/// to the rest of its thread group (`ProcessManager::finish_group_resets`).
/// Set and cleared with the process manager held.
pub static GROUP_RESETS_PENDING: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

impl Default for SignalState {
    /// The boot and test form of `try_new`: a refusal stops the kernel.
    fn default() -> Self {
        Self::try_new().expect("boot: signal state")
    }
}

impl SignalState {
    /// A new process's signal state: default dispositions, no signal pending
    /// or blocked. Refused before the process is published when its table or
    /// thread words cannot be allocated (E1-13).
    pub fn try_new() -> Result<Self, alloc::alloc::AllocError> {
        let handlers = if let Some(raw) = SIGNAL_HANDLERS_SLAB.alloc() {
            let table = raw as *mut SignalTable;
            unsafe {
                core::ptr::write(table, SignalTable::new());
                SlabBox::from_slab(table, &SIGNAL_HANDLERS_SLAB)
            }
        } else {
            let table = alloc::boxed::Box::<SignalTable>::try_new_uninit()?;
            SlabBox::from_box(alloc::boxed::Box::write(table, SignalTable::new()))
        };
        let state = SignalState {
            own: 0,
            process_pending: 0,
            slots: [0; 2],
            thread: Arc::try_new(ThreadSignals::with_mask(0))?,
            handlers,
            ignored: DEFAULT_IGNORED_SIGNALS,
            alt_stack: AltStack::default(),
            group_resets: 0,
            queued: Vec::new(),
            traced: false,
            owes: false,
            passed: None,
            first_of_namespace: false,
        };
        state.publish_mirror();
        Ok(state)
    }
}

impl SignalState {
    pub fn blocked(&self) -> u64 {
        self.thread.blocked.load(Ordering::Relaxed)
    }

    /// The pending set: signals waiting to be delivered.
    pub fn pending(&self) -> u64 {
        self.own | self.process_pending
    }

    /// The alternate signal stack.
    pub fn alt_stack(&self) -> &AltStack {
        &self.alt_stack
    }

    /// Configure the alternate signal stack.
    pub fn set_alt_stack(&mut self, alt: AltStack) {
        self.alt_stack = alt;
        self.thread.mirror.set_alt_stack(&alt);
    }

    /// Publish the pending and ignored sets to the thread's mirror, after
    /// either changed.
    fn sync_mirror(&self) {
        // What a traced thread owes its tracer ends a wait as a stop signal
        // does, and as there the row says what is to be done.
        let owed = if self.owes { sig_mask(SIGSTOP) } else { 0 };
        self.thread.mirror.own.store(self.own, Ordering::Release);
        self.thread.mirror.pending.store(self.pending() | owed, Ordering::Release);
        self.thread.mirror.ignored.store(self.skipped(), Ordering::Release);
        self.thread.mirror.traced.store(self.traced, Ordering::Release);
    }

    /// The signals that need no look: the ignored ones, unless a tracer is to
    /// see them.
    fn skipped(&self) -> u64 {
        if self.traced {
            0
        } else {
            self.ignored
        }
    }

    pub fn is_traced(&self) -> bool {
        self.traced
    }

    /// Begin or end tracing of this row's thread. At the end, a signal that is
    /// ignored and was kept for the tracer goes.
    pub fn set_traced(&mut self, traced: bool) {
        self.traced = traced;
        self.owes = false;
        if !traced {
            let mut kept = self.pending() & self.ignored;
            while kept != 0 {
                let sig = kept.trailing_zeros() + 1;
                kept &= !sig_mask(sig);
                if self.discards(sig) {
                    self.clear_pending(sig);
                }
            }
        }
        self.thread.return_work.store(true, Ordering::Release);
        self.sync_mirror();
    }

    /// Record whether the thread owes its tracer a stop that is not a
    /// signal's.
    pub fn set_owes(&mut self, owes: bool) {
        self.owes = owes;
        if owes {
            self.thread.return_work.store(true, Ordering::Release);
        }
        self.sync_mirror();
    }

    /// The next signal to show the tracer, when the one before it is settled.
    pub fn next_traced_signal(&self) -> Option<u32> {
        if self.pending() & sig_mask(SIGKILL) != 0 || self.passed_signal().is_some() {
            return None;
        }
        self.next_in(self.takeable(self.pending()))
    }

    /// The signal the tracer let through, while it can be delivered.
    fn passed_signal(&self) -> Option<u32> {
        self.passed.map(|(sig, _)| sig).filter(|&sig| !self.is_blocked(sig))
    }

    /// The tracer lets `sig` through with `info`: it is the next this thread
    /// acts on. One that is ignored has no effect, and one that is blocked
    /// waits as if it had been sent now.
    pub fn pass(&mut self, sig: u32, info: SigInfo) {
        let bit = sig_mask(sig);
        if sig != SIGKILL && self.ignored & bit != 0 {
            return;
        }
        if sig == SIGKILL || self.is_blocked(sig) {
            self.generate(sig, info, false);
            return;
        }
        if let Some((before, info)) = self.passed.replace((sig, info)) {
            // It was blocked before the thread acted on it.
            self.generate(before, info, false);
        }
        self.thread.return_work.store(true, Ordering::Release);
        self.settle();
    }

    /// Publish all of the mirrored state, for a newly made state.
    fn publish_mirror(&self) {
        self.sync_mirror();
        self.thread.mirror.set_all(&self.handlers.actions, &self.alt_stack);
    }

    /// The pending signals that were sent to this row's thread; those of
    /// `process_pending` were sent to its process. A signal can be both.
    pub fn thread_pending(&self) -> u64 {
        self.own
    }

    /// Make `sig`, which `discards` does not discard, pending in its slot for the
    /// thread or for the process, each of which has it there at most once: one
    /// that it has already stands for this one too, and of the two the information
    /// of the older one stays.
    fn pend_in_slot(&mut self, sig: u32, info: SigInfo, seq: u64, process: bool) {
        let pending = if process { self.process_pending } else { self.own };
        let older = self.slots[process as usize] & sig_mask(sig) != 0
            && seq < self.handlers.seq[process as usize][(sig - 1) as usize];
        if pending & sig_mask(sig) == 0 || older {
            self.fill_slot(sig, info, seq, process);
        }
    }

    /// Where the oldest pending `sig` of the thread, or of the process, is kept.
    fn place(&self, sig: u32, process: bool) -> Option<Place> {
        if !process && self.passed.is_some_and(|(passed, _)| passed == sig) {
            return Some(Place::Passed);
        }
        let queued = self.queued.iter().position(|i| i.sig == sig && i.process == process);
        if self.slots[process as usize] & sig_mask(sig) == 0 {
            return queued.map(Place::Queued);
        }
        let seq = self.handlers.seq[process as usize][(sig - 1) as usize];
        Some(queued.filter(|&at| self.queued[at].seq < seq).map_or(Place::Slot, Place::Queued))
    }

    /// The oldest pending `sig` of the thread, or of the process, left pending: its
    /// siginfo and its place in the order signals were generated.
    fn look(&self, sig: u32, process: bool) -> Option<(SigInfo, u64)> {
        Some(match self.place(sig, process)? {
            Place::Passed => (self.passed?.1, 0),
            Place::Slot => {
                let at = (sig - 1) as usize;
                (self.handlers.info[process as usize][at], self.handlers.seq[process as usize][at])
            }
            Place::Queued(at) => {
                let instance = &self.queued[at];
                let info = instance.timer.as_ref().map(|timer| instance.info.with_overrun(timer.overrun()));
                (info.unwrap_or(instance.info), instance.seq)
            }
        })
    }

    /// Take the oldest pending `sig` of the thread, or of the process, out of its
    /// place.
    fn remove(&mut self, sig: u32, process: bool) -> Option<Instance> {
        let (info, seq) = self.look(sig, process)?;
        let instance = match self.place(sig, process)? {
            Place::Queued(at) => self.queued.remove(at),
            kept => {
                if matches!(kept, Place::Passed) {
                    self.passed = None;
                } else {
                    self.slots[process as usize] &= !sig_mask(sig);
                }
                Instance { sig, info, seq, process, timer: None }
            }
        };
        self.settle();
        Some(instance)
    }

    /// Work out anew which signals are pending, after one was put in its place or
    /// taken out of it.
    fn settle(&mut self) {
        let passed = self.passed.map_or(0, |(sig, _)| sig_mask(sig));
        let mut pending = [self.slots[0] | passed, self.slots[1]];
        for instance in &self.queued {
            pending[instance.process as usize] |= sig_mask(instance.sig);
        }
        [self.own, self.process_pending] = pending;
        self.sync_mirror();
    }

    pub fn pending_set(&self) -> u64 {
        let expired = self.thread.timer_pending.load(Ordering::Acquire)
            | self.thread.posix_pending.load(Ordering::Acquire)
            | self.thread.sent.load(Ordering::Acquire);
        self.pending() | (expired & !self.skipped())
    }

    /// The signals of `set` this thread can take now: neither blocked nor
    /// ignored.
    fn takeable(&self, set: u64) -> u64 {
        set & !self.blocked() & !self.skipped()
    }

    /// Queue the signals of the process's timers the scheduler expired with
    /// this row's thread as recipient: the interval timers' (`timers`, which
    /// is the process's), and the POSIX timers' due here, in expiry order.
    /// The kills generated without PROCESS_MANAGER go first: a kill does not
    /// generate a signal an interval timer already has due (`post_sent`), so
    /// when both have one, the kill's came first and keeps its siginfo.
    pub fn collect_timer_signals(&mut self, timers: &IntervalTimers) {
        self.collect_sent_signals();
        let mut pending = self.thread.timer_pending.swap(0, Ordering::AcqRel);
        while pending != 0 {
            let sig = pending.trailing_zeros() + 1;
            pending &= !sig_mask(sig);
            self.set_process_pending(sig);
        }
        let due = self.thread.posix_pending.swap(0, Ordering::AcqRel) != 0;
        if due || self.thread.posix_retry.swap(false, Ordering::AcqRel) {
            loop {
                // Room first, so that a signal taken off its timer is always
                // queued; without memory it stays due for the next check.
                if !self.reserve_timer_signal() {
                    self.thread.posix_retry.store(true, Ordering::Release);
                    break;
                }
                let Some((sig, info, process, timer)) = timers.posix.take_next_due(&self.thread) else {
                    break;
                };
                self.queue_timer_signal(sig, info, process, timer);
            }
        }
    }

    /// Queue the standard signals kill and tgkill generated for this row's
    /// thread without PROCESS_MANAGER (`ThreadSignals::sent`), with their
    /// senders.
    pub fn collect_sent_signals(&mut self) {
        let mut sent = self.thread.sent.load(Ordering::Acquire);
        while sent != 0 {
            let sig = sent.trailing_zeros() + 1;
            sent &= !sig_mask(sig);
            if let Some((info, process)) = self.thread.take_sent(sig) {
                self.generate(sig, info, process);
            }
        }
    }

    /// Make room for the instances `queue_timer_signal` queues, so that it
    /// allocates nothing. False when there is no memory for them.
    pub fn reserve_timer_signal(&mut self) -> bool {
        self.queued.try_reserve(1).is_ok()
    }

    /// Queue a POSIX timer's signal, as an instance that holds the timer
    /// whatever the signal's number, so delivery can read its overrun count;
    /// `reserve_timer_signal` must have made room first. A signal discarded
    /// here is given back to the timer, whose next expiry generates another.
    /// An ordinary standard signal of the same number that is pending already
    /// keeps its place ahead of it, in its slot.
    pub fn queue_timer_signal(&mut self, sig: u32, info: SigInfo, process: bool, timer: Arc<super::timers::TimerSignal>) {
        if self.discards(sig) {
            timer.discard();
            return;
        }
        self.enqueue(Instance { sig, info, seq: next_seq(), process, timer: Some(timer) });
        self.thread.return_work.store(true, Ordering::Release);
        self.settle();
    }

    /// Put `sig`, generated as number `seq`, in its slot, to be pending there.
    fn fill_slot(&mut self, sig: u32, info: SigInfo, seq: u64, process: bool) {
        let at = (sig - 1) as usize;
        self.handlers.info[process as usize][at] = info;
        self.handlers.seq[process as usize][at] = seq;
        self.slots[process as usize] |= sig_mask(sig);
    }

    /// Queue `instance`, for which there must be room, in the order the
    /// signals were generated. One generated now goes last.
    fn enqueue(&mut self, instance: Instance) {
        let at = self.queued.iter().rposition(|i| i.seq < instance.seq).map_or(0, |older| older + 1);
        self.queued.insert(at, instance);
    }

    /// Drop every queued signal a POSIX timer sent and every one due here:
    /// exec, which deletes the timers.
    pub fn drop_timer_signals(&mut self) {
        self.thread.posix_pending.store(0, Ordering::Release);
        self.thread.posix_retry.store(false, Ordering::Release);
        self.drop_instances(|i| i.timer.is_some());
        self.settle();
    }

    /// Create a new signal state with default handlers
    #[allow(dead_code)] // Used by Default trait, part of public API
    pub fn new() -> Self {
        Self::default()
    }

    /// Pending, unblocked signals with an observable disposition.
    /// The cached mask makes this O(1), including on syscall/interrupt return.
    #[inline]
    pub fn has_deliverable_signals(&self) -> bool {
        self.owes || self.takeable(self.pending_set()) != 0
    }

    /// The signal delivery takes next: pending on the row, neither blocked nor
    /// ignored, and first in `first_to_deliver`'s order. A timer can expire on
    /// another CPU, and a kill can be sent, after `collect_timer_signals` ran;
    /// that signal has no siginfo here yet and is left for the next
    /// collection, which `needs_return_check` asks for.
    pub fn next_deliverable_signal(&self) -> Option<u32> {
        if self.traced && self.pending() & sig_mask(SIGKILL) == 0 {
            return self.passed_signal();
        }
        let takeable = self.takeable(self.pending());
        self.passed_signal().filter(|_| takeable & sig_mask(SIGKILL) == 0).or_else(|| self.next_in(takeable))
    }

    /// Of the pending signals in `set`, the one whose turn is first
    /// (`first_in_turn`).
    fn next_in(&self, set: u64) -> Option<u32> {
        first_in_turn(self.own, set & self.pending())
    }

    /// Make standard signal `sig`, with `info`, the next `sig` this thread
    /// acts on: its instruction faulted, or its signal frame is unusable, so
    /// it cannot run on before it has. POSIX (sigaction, sigprocmask) leaves
    /// the outcome undefined when `sig` is ignored or blocked. Only a handler
    /// that can be entered now is kept; anything else ends in the default
    /// action.
    ///
    /// The fault takes the place of the `sig` that `take` would take next, as POSIX
    /// (2.4.1) allows for a signal generated again while it is pending, and those
    /// behind it stay. It is before them in the thread's slot, so it needs no
    /// memory, and no other thread can accept it.
    pub fn raise_unavoidable(&mut self, sig: u32, info: SigInfo) {
        let bit = sig_mask(sig);
        let action = *self.get_handler(sig);
        let enterable = action.is_handler() && self.blocked() & bit == 0;
        if !enterable {
            self.set_first_of_namespace(false);
        }
        if !enterable && !action.is_default() {
            self.set_handler(sig, SignalAction::default());
            self.mark_group_reset(sig);
        }
        self.thread.blocked.fetch_and(!bit, Ordering::Relaxed);

        if self.slots[0] & bit == 0 {
            let process = self.own & bit == 0;
            if let Some(timer) = self.remove(sig, process).and_then(|displaced| displaced.timer) {
                timer.discard();
            }
        }
        self.fill_slot(sig, info, 0, false);
        self.thread.return_work.store(true, Ordering::Release);
        self.settle();
    }

    /// Mark a signal the kernel generated as pending (si_code SI_KERNEL).
    #[inline]
    pub fn set_pending(&mut self, sig: u32) {
        self.set_pending_info(sig, SigInfo::kernel());
    }

    /// PM held and the row is not stopped: a false hint is published only
    /// after checking all PM-owned pending state. A pending signal the mask
    /// blocks is no return work; every mask change that unblocks one sets
    /// the hint again. Timer writers have their own atomics and never rely
    /// on this hint.
    pub fn clear_quiet_return_hint(&self) {
        if self.pending() & !self.blocked() == 0 && !self.owes {
            self.thread.leave_call();
            self.thread.return_work.store(false, Ordering::Release);
        }
    }

    /// A mask change left a pending signal unblocked: the next return to
    /// user mode must check it.
    ///
    /// A pending signal is ignored only when it was generated blocked
    /// (`discards`). Unblocked, it is
    /// delivered, which has no effect, so it is discarded here: delivery skips
    /// ignored signals (`next_deliverable_signal`), and one left pending kept
    /// `clear_quiet_return_hint` from clearing the hint, so each return to
    /// user mode came straight back to deliver it and the thread ran no user
    /// code again (a SIGCONT `timeout` forwarded to a shell blocking it).
    fn note_unblocked_pending(&mut self) {
        let unblocked = self.pending() & !self.blocked();
        let ignored = unblocked & self.skipped();
        if ignored != 0 {
            self.discard_pending(ignored);
        }
        if unblocked & !ignored != 0 {
            self.thread.return_work.store(true, Ordering::Release);
        }
    }

    /// Put back the mask from before a wait that no handler ended
    /// (`save_wait_mask`). Returns whether that lets a signal in.
    pub fn restore_wait_mask(&mut self) -> bool {
        let Some(mask) = self.thread.take_wait_mask() else {
            return false;
        };
        self.set_blocked(mask);
        self.has_deliverable_signals()
    }

    /// Whether generating `sig` here discards it: it is ignored, unless it is
    /// blocked, when it is kept for synchronous acceptance (sigtimedwait(2),
    /// signalfd(2)), as Linux does.
    pub fn discards(&self, sig: u32) -> bool {
        !is_valid_signal(sig) || self.skipped() & sig_mask(sig) != 0 && !self.is_blocked(sig)
    }

    /// Mark a signal as pending for this row's thread with the siginfo its
    /// handler is to be given (`generate`).
    #[inline]
    pub fn set_pending_info(&mut self, sig: u32, info: SigInfo) {
        self.generate(sig, info, false);
    }

    /// Mark a signal the kernel generated as pending for this row's process,
    /// which any of its threads may accept (si_code SI_KERNEL).
    #[inline]
    pub fn set_process_pending(&mut self, sig: u32) {
        self.generate(sig, SigInfo::kernel(), true);
    }

    /// Generate `sig` with `info` for this row's thread or, when `process`,
    /// for its process. A standard signal already pending there is not queued
    /// again and keeps its first information; each instance of a realtime
    /// signal is queued after those already pending. Returns false,
    /// generating nothing, when there is no memory for a realtime instance.
    /// The caller bounds the queue (RLIMIT_SIGPENDING).
    pub fn try_generate(&mut self, sig: u32, info: SigInfo, process: bool) -> bool {
        if self.discards(sig) {
            return true;
        }
        if is_realtime(sig) {
            if !self.reserve_instance() {
                return false;
            }
            self.enqueue(Instance { sig, info, seq: next_seq(), process, timer: None });
        } else {
            self.pend_in_slot(sig, info, next_seq(), process);
        }
        self.thread.return_work.store(true, Ordering::Release);
        self.settle();
        true
    }

    /// `try_generate`, for a sender that cannot be told of a failure: with no
    /// memory for a realtime instance, the signal becomes pending without one.
    pub fn generate(&mut self, sig: u32, info: SigInfo, process: bool) {
        if !self.try_generate(sig, info, process) {
            self.pend_unqueued(sig, info, process);
        }
    }

    /// Make realtime signal `sig`, which `discards` does not discard, pending
    /// without queuing an instance. As with a standard signal, one already
    /// pending for the same of the thread and the process stands for this one too.
    pub fn pend_unqueued(&mut self, sig: u32, info: SigInfo, process: bool) {
        self.pend_in_slot(sig, info, next_seq(), process);
        self.thread.return_work.store(true, Ordering::Release);
        self.settle();
    }

    /// The siginfo of the pending signal `sig` that `take` would take next, and its
    /// place in the order signals are generated, which tells it from another `sig`
    /// that is next later.
    pub fn next_info(&self, sig: u32) -> (SigInfo, u64) {
        SCOPES.into_iter().find_map(|process| self.look(sig, process)).unwrap_or((SigInfo::kernel(), 0))
    }

    /// The latest place, in the order signals are generated, of the pending
    /// signals in `set`, or with `process` of those sent to the process.
    pub fn newest(&self, set: u64, process: bool) -> u64 {
        let queued = self.queued.iter().filter(|i| sig_mask(i.sig) & set != 0 && (i.process || !process));
        let mut newest = queued.map(|i| i.seq).max().unwrap_or(0);
        for scope in SCOPES.into_iter().filter(|&scope| scope || !process) {
            let mut slots = self.slots[scope as usize] & set;
            while slots != 0 {
                newest = newest.max(self.handlers.seq[scope as usize][slots.trailing_zeros() as usize]);
                slots &= slots - 1;
            }
        }
        newest
    }

    /// Take one pending signal `sig`, the thread's before the process's and of
    /// these the oldest, and return its siginfo.
    pub fn take(&mut self, sig: u32) -> SigInfo {
        if let Some((info, process)) = self.thread.take_sent(sig) {
            self.generate(sig, info, process);
        }
        let taken = SCOPES.into_iter().find_map(|process| self.remove(sig, process));
        taken.map_or(SigInfo::kernel(), Instance::accept)
    }

    /// Take the pending signal of `set` whose turn is first, for sigtimedwait(2)
    /// and signalfd(2).
    pub fn take_first(&mut self, set: u64) -> Option<(u32, SigInfo)> {
        let sig = self.next_in(set)?;
        Some((sig, self.take(sig)))
    }

    /// The signal of `set`, of those pending here for the process, whose turn is
    /// first, and what compares its turn with that of one on another row.
    pub fn first_of_process(&self, set: u64) -> Option<((bool, u32, u64), u32)> {
        let sig = first_to_deliver(set & self.process_pending)?;
        let (_, seq) = self.look(sig, true)?;
        Some(((sig_mask(sig) & FAULT_SIGNALS == 0, sig, seq), sig))
    }

    /// Take the oldest `sig` pending here for the process, for a thread of another
    /// row that accepts it at once.
    pub fn take_of_process(&mut self, sig: u32) -> Option<SigInfo> {
        self.remove(sig, true).map(Instance::accept)
    }

    /// Take the oldest `sig` pending here for the process, for another row to keep
    /// (`accept_moved`), with its generation order and the timer that sent it, if
    /// one did.
    pub fn take_process_directed(&mut self, sig: u32) -> Option<MovedSignal> {
        self.remove(sig, true).map(|instance| (instance.info, instance.seq, instance.timer))
    }

    /// Whether `accept_moved` needs room for what `take_process_directed` would
    /// take: not for a standard signal, which has its slot, unless a timer sent it.
    pub fn moves_queued(&self, sig: u32) -> bool {
        is_realtime(sig) || matches!(self.place(sig, true), Some(Place::Queued(_)))
    }

    /// Upper bound for moving this row's process signals during exec,
    /// including standard signals a concurrent lockless sender can post.
    pub(crate) fn exec_pending_capacity(&self) -> usize {
        self.queued.len().saturating_add(NSIG as usize)
    }

    pub(crate) fn reserve_exec_pending(&mut self, count: usize) -> bool {
        self.queued.try_reserve(count).is_ok()
    }

    /// Make room for the instance that `try_generate` or `accept_moved` will
    /// queue, so that it allocates nothing. False when there is no memory for it.
    pub fn reserve_instance(&mut self) -> bool {
        self.queued.try_reserve(1).is_ok()
    }

    /// Accept process-directed `sig`, which `take_process_directed` took from
    /// another thread of this process, in its generation order `seq` among
    /// the instances queued here. When `moves_queued` said so, `reserve_instance`
    /// must have made room first, so a realtime instance, or one a POSIX timer
    /// sent, is queued with its timer and never lost.
    pub fn accept_moved(&mut self, (info, seq, timer): MovedSignal, sig: u32) {
        if self.discards(sig) {
            if let Some(timer) = timer {
                timer.discard();
            }
            return;
        }
        if is_realtime(sig) || timer.is_some() {
            self.enqueue(Instance { sig, info, seq, process: true, timer });
        } else {
            self.pend_in_slot(sig, info, seq, true);
        }
        self.thread.return_work.store(true, Ordering::Release);
        self.settle();
    }

    /// How many realtime signal instances are queued, other than those a
    /// POSIX timer sent, which count against RLIMIT_SIGPENDING as the timer
    /// itself (`PosixTimers::count`).
    pub fn queued_count(&self) -> usize {
        self.queued.iter().filter(|i| i.timer.is_none() && is_realtime(i.sig)).count()
    }

    /// Discard every pending realtime signal and free the queue, for a row
    /// that has exited: what it held no longer counts against its user.
    pub fn release_queued(&mut self) {
        self.discard_pending(REALTIME_SIGNALS);
        self.drop_instances(|_| true);
        self.queued = Vec::new();
        self.settle();
    }

    /// Discard every pending signal in `mask`, every queued instance included.
    #[inline]
    pub fn discard_pending(&mut self, mask: u64) {
        self.thread.timer_pending.fetch_and(!mask, Ordering::AcqRel);
        self.discard_kept(mask);
    }

    /// `discard_pending`, but for an interval timer's signal not yet collected.
    fn discard_kept(&mut self, mask: u64) {
        self.slots = self.slots.map(|slots| slots & !mask);
        self.passed = self.passed.filter(|&(sig, _)| sig_mask(sig) & mask == 0);
        self.thread.sent.fetch_and(!mask, Ordering::AcqRel);
        self.drop_instances(|i| sig_mask(i.sig) & mask != 0);
        self.settle();
    }

    /// Remove the queued instances `doomed` selects, telling the timers of
    /// those a timer sent that their signals are no longer pending.
    fn drop_instances(&mut self, doomed: impl Fn(&Instance) -> bool) {
        if !self.queued.iter().any(&doomed) {
            return;
        }
        for instance in self.queued.iter().filter(|i| doomed(i)) {
            if let Some(timer) = &instance.timer {
                timer.discard();
            }
        }
        self.queued.retain(|i| !doomed(i));
    }

    /// Discard pending signal `sig`, every queued instance included.
    #[inline]
    pub fn clear_pending(&mut self, sig: u32) {
        if is_valid_signal(sig) {
            self.discard_pending(sig_mask(sig));
        }
    }

    /// Check if a signal is pending
    #[inline]
    #[allow(dead_code)] // Part of complete signal API, will be used for debugging/diagnostics
    pub fn is_pending(&self, sig: u32) -> bool {
        (self.pending() & sig_mask(sig)) != 0
    }

    /// Check if a signal is blocked
    #[inline]
    #[allow(dead_code)] // Part of complete signal API, will be used for debugging/diagnostics
    pub fn is_blocked(&self, sig: u32) -> bool {
        (self.blocked() & sig_mask(sig)) != 0
    }

    /// Get handler for a signal
    ///
    /// Returns the default handler for invalid signal numbers
    pub fn get_handler(&self, sig: u32) -> &SignalAction {
        if sig == 0 || sig > NSIG {
            // Return a static default for invalid signals
            static DEFAULT: SignalAction = SignalAction {
                handler: SIG_DFL,
                flags: 0,
                restorer: 0,
                mask: 0,
            };
            &DEFAULT
        } else {
            &self.handlers.actions[(sig - 1) as usize]
        }
    }

    /// Set handler for a signal
    ///
    /// Does nothing for invalid signal numbers
    pub fn set_handler(&mut self, sig: u32, action: SignalAction) {
        if is_valid_signal(sig) && sig_mask(sig) & UNCATCHABLE_SIGNALS == 0 {
            let bit = sig_mask(sig);
            self.handlers.actions[(sig - 1) as usize] = action;
            self.thread.mirror.set_action(sig, &action);
            if self.no_effect(sig) {
                self.ignored |= bit;
                // POSIX 2.4.3: installing ignore discards a pending signal,
                // whether blocked or unblocked.
                self.discard_kept(bit);
            } else {
                self.ignored &= !bit;
            }
            self.sync_mirror();
        }
    }

    /// Whether the action of `sig` is to ignore it.
    fn no_effect(&self, sig: u32) -> bool {
        let action = &self.handlers.actions[(sig - 1) as usize];
        let default = if self.first_of_namespace { !UNCATCHABLE_SIGNALS } else { DEFAULT_IGNORED_SIGNALS };
        action.is_ignore() || action.is_default() && default & sig_mask(sig) != 0
    }

    pub fn ignores(&self, sig: u32) -> bool {
        self.ignored & sig_mask(sig) != 0
    }

    /// The process is the first of a PID namespace, or, for a fault that ends it all
    /// the same, no longer guarded as one.
    pub fn set_first_of_namespace(&mut self, first: bool) {
        if self.first_of_namespace != first {
            self.first_of_namespace = first;
            self.ignored = (1..=NSIG).filter(|&sig| self.no_effect(sig)).fold(0, |set, sig| set | sig_mask(sig));
            self.sync_mirror();
        }
    }

    pub fn is_first_of_namespace(&self) -> bool {
        self.first_of_namespace
    }

    /// Block additional signals
    #[inline]
    pub fn block_signals(&mut self, mask: u64) {
        // Cannot block SIGKILL or SIGSTOP
        self.thread
            .blocked
            .fetch_or(mask & !UNCATCHABLE_SIGNALS, Ordering::Relaxed);
    }

    /// Unblock signals
    #[inline]
    pub fn unblock_signals(&mut self, mask: u64) {
        self.thread.blocked.fetch_and(!mask, Ordering::Relaxed);
        self.note_unblocked_pending();
    }

    /// Set the blocked signal mask
    #[inline]
    pub fn set_blocked(&mut self, mask: u64) {
        // Cannot block SIGKILL or SIGSTOP
        self.thread
            .blocked
            .store(mask & !UNCATCHABLE_SIGNALS, Ordering::Relaxed);
        self.note_unblocked_pending();
    }

    /// Fork the signal state for a child process
    ///
    /// Pending signals are NOT inherited, but handlers, mask, and alt stack
    /// are. Refused before the child is published when its table copy or
    /// thread words cannot be allocated (E1-13).
    pub fn try_fork(&self) -> Result<Self, alloc::alloc::AllocError> {
        let mut state = SignalState {
            own: 0, // Child starts with no pending signals
            process_pending: 0,
            slots: [0; 2],
            // Fork and clone both start a thread here, so neither can make
            // one without its creator's filters.
            thread: Arc::try_new(ThreadSignals {
                entry: self.thread.entry.for_child(),
                read_implies_exec: AtomicBool::new(self.thread.read_implies_exec.load(Ordering::Relaxed)),
                ..ThreadSignals::with_mask(self.blocked())
            })?,
            handlers: self.handlers.try_clone()?,
            ignored: self.ignored,
            alt_stack: self.alt_stack, // Alt stack is inherited per POSIX
            group_resets: 0,
            queued: Vec::new(),
            traced: false,
            owes: false,
            passed: None,
            first_of_namespace: false,
        };
        // The child of the first process of a namespace is as any other.
        state.first_of_namespace = self.first_of_namespace;
        state.publish_mirror();
        state.set_first_of_namespace(false);
        Ok(state)
    }

    /// Take the dispositions `parent` has now, for a fork's child that is not
    /// published yet. The fork makes the child's state first (`try_fork`) and
    /// lets the process manager go before it copies the descriptors, and
    /// another thread of the parent can change both in between: a child with
    /// the new descriptors has the new dispositions too.
    pub fn follow_dispositions(&mut self, parent: &Self) {
        if self.handlers.actions != parent.handlers.actions {
            self.handlers.actions = parent.handlers.actions;
            let first = core::mem::replace(&mut self.first_of_namespace, parent.first_of_namespace);
            self.ignored = parent.ignored;
            self.publish_mirror();
            self.set_first_of_namespace(first);
        }
    }

    /// Record that delivery reset `sig`'s action to SIG_DFL in this row for
    /// SA_RESETHAND. Dispositions belong to the process, so the reset is
    /// copied to the group's other rows before the process manager is
    /// released (#1231). PM held.
    pub fn mark_group_reset(&mut self, sig: u32) {
        self.group_resets |= sig_mask(sig);
        GROUP_RESETS_PENDING.store(true, core::sync::atomic::Ordering::Relaxed);
    }

    /// The signals `mark_group_reset` recorded, cleared.
    pub fn take_group_resets(&mut self) -> u64 {
        core::mem::take(&mut self.group_resets)
    }

    /// Signal state for a new thread of this one's thread group: the creating
    /// thread's dispositions and mask, nothing pending and no alternate stack
    /// (POSIX pthread_create).
    pub fn try_new_thread(&self) -> Result<Self, alloc::alloc::AllocError> {
        let mut state = self.try_fork()?;
        state.set_alt_stack(AltStack::default());
        Ok(state)
    }

    /// Reset signal handlers to default after exec
    ///
    /// Per POSIX, caught signals are reset to SIG_DFL, ignored signals stay ignored
    ///
    /// #721 m6: the `#[allow(dead_code)]` this carried ("Will be used when exec()
    /// implementation is complete") is stale on both architectures now — x86's
    /// production `exec_process`/`exec_process_with_argv` call this unconditionally,
    /// same as aarch64's already did.
    ///
    /// The blocked mask and the entire pending set survive exec, including a
    /// SIGKILL queued while the old image was reading from ext2.
    pub fn exec_reset(&mut self) {
        self.set_alt_stack(AltStack::default());
        self.reset_caught();
    }

    /// Give each caught signal its default action. SIG_IGN stays.
    pub fn reset_caught(&mut self) {
        for sig in 1..=NSIG {
            if self.get_handler(sig).is_handler() {
                self.set_handler(sig, SignalAction::default());
            }
        }
    }
}

/// x86-64 `struct sigcontext`, the machine context of a Linux `ucontext_t`.
#[cfg(target_arch = "x86_64")]
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct SigContext {
    pub r8: u64,
    pub r9: u64,
    pub r10: u64,
    pub r11: u64,
    pub r12: u64,
    pub r13: u64,
    pub r14: u64,
    pub r15: u64,
    pub rdi: u64,
    pub rsi: u64,
    pub rbp: u64,
    pub rbx: u64,
    pub rdx: u64,
    pub rax: u64,
    pub rcx: u64,
    pub rsp: u64,
    pub rip: u64,
    pub eflags: u64,
    pub cs: u16,
    pub gs: u16,
    pub fs: u16,
    pub ss: u16,
    pub err: u64,
    pub trapno: u64,
    pub oldmask: u64,
    pub cr2: u64,
    /// User address of the FXSAVE image saved with the frame, or 0.
    pub fpstate: u64,
    pub reserved: [u64; 8],
}

/// x86-64 Linux `ucontext_t` as the kernel writes it (uc_sigmask is the
/// kernel's 8-byte sigset).
#[cfg(target_arch = "x86_64")]
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct UContext {
    pub uc_flags: u64,
    pub uc_link: u64,
    pub uc_stack: StackT,
    pub uc_mcontext: SigContext,
    pub uc_sigmask: u64,
}

/// The x86-64 signal frame, laid out as Linux's `rt_sigframe`. The handler is
/// entered with RSP at `return_address`, as after a call (System V x86-64
/// psABI 3.2.2), and its `ret` goes to the restorer or the trampoline, whose
/// rt_sigreturn finds the frame 8 bytes below RSP. The x87 and vector state
/// `uc_mcontext.fpstate` points to lies above the frame.
#[cfg(target_arch = "x86_64")]
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct SignalFrame {
    pub return_address: u64,
    pub uc: UContext,
    pub info: LinuxSigInfo,
}

#[cfg(target_arch = "x86_64")]
impl SignalFrame {
    /// Size of the signal frame in bytes
    pub const SIZE: usize = core::mem::size_of::<Self>();
}

/// ARM64 `__reserved` area of a `struct sigcontext`, in which the kernel
/// writes a sequence of records ending in an empty one.
#[cfg(target_arch = "aarch64")]
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy)]
pub struct SigContextReserved(pub [u8; 4096]);

/// ARM64 `struct sigcontext`.
#[cfg(target_arch = "aarch64")]
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct SigContext {
    pub fault_address: u64,
    pub regs: [u64; 31],
    pub sp: u64,
    pub pc: u64,
    pub pstate: u64,
    /// The alignment gap before the 16-byte-aligned `__reserved`, a field so
    /// that every byte of a frame written to user memory is initialized.
    pub _pad: u64,
    pub reserved: SigContextReserved,
}

/// ARM64 Linux `ucontext_t`: uc_sigmask is padded to the 1024-bit sigset
/// glibc reserves, then the machine context.
#[cfg(target_arch = "aarch64")]
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct UContext {
    pub uc_flags: u64,
    pub uc_link: u64,
    pub uc_stack: StackT,
    pub uc_sigmask: u64,
    pub unused: [u8; 120],
    /// The alignment gap before `uc_mcontext`, a field for the same reason
    /// as `SigContext::_pad`.
    pub _pad: u64,
    pub uc_mcontext: SigContext,
}

/// The FP/SIMD record in an ARM64 sigcontext's `__reserved` area.
#[cfg(target_arch = "aarch64")]
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct FpsimdContext {
    pub magic: u32,
    pub size: u32,
    pub fpsr: u32,
    pub fpcr: u32,
    pub vregs: [u128; 32],
}

#[cfg(target_arch = "aarch64")]
impl FpsimdContext {
    pub const MAGIC: u32 = 0x4650_8001;
    pub const SIZE: u32 = core::mem::size_of::<Self>() as u32;

    /// The state a program starts with: every register zero, and FPCR zero
    /// (round to nearest, no traps, no flush to zero).
    pub const fn initial() -> Self {
        Self { magic: Self::MAGIC, size: Self::SIZE, fpsr: 0, fpcr: 0, vregs: [0; 32] }
    }
}

/// The ESR record in an ARM64 sigcontext's `__reserved` area, which a
/// fault signal's frame carries after the FP/SIMD record.
#[cfg(target_arch = "aarch64")]
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct EsrContext {
    pub magic: u32,
    pub size: u32,
    pub esr: u64,
}

#[cfg(target_arch = "aarch64")]
impl EsrContext {
    pub const MAGIC: u32 = 0x4553_5201;
    pub const SIZE: u32 = core::mem::size_of::<Self>() as u32;
}

/// The ARM64 signal frame: Linux's `rt_sigframe` followed by the frame
/// record (saved x29, x30) the handler's x29 points to. The handler is
/// entered with SP at `info` and x30 at the restorer, which calls
/// rt_sigreturn with SP unchanged.
#[cfg(target_arch = "aarch64")]
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct SignalFrame {
    pub info: LinuxSigInfo,
    pub uc: UContext,
    pub frame_record: [u64; 2],
}

#[cfg(target_arch = "aarch64")]
impl SignalFrame {
    /// Size of the signal frame in bytes
    pub const SIZE: usize = core::mem::size_of::<Self>();
}

// Each size is also the sum of its fields' sizes: no frame type has a gap
// that would carry uninitialized kernel bytes to user memory.
#[cfg(target_arch = "x86_64")]
const _: () = {
    assert!(core::mem::size_of::<SigContext>() == 256);
    assert!(core::mem::size_of::<SigContext>() == 18 * 8 + 4 * 2 + 5 * 8 + 8 * 8);
    assert!(core::mem::size_of::<StackT>() == 8 + 4 + 4 + 8);
    assert!(core::mem::size_of::<UContext>() == 8 + 8 + 24 + 256 + 8);
    assert!(core::mem::size_of::<SignalFrame>() == 8 + 304 + 128);
    assert!(core::mem::size_of::<UContext>() == 304);
    assert!(core::mem::size_of::<SignalFrame>() == 440);
};

#[cfg(target_arch = "aarch64")]
const _: () = {
    assert!(core::mem::size_of::<SigContext>() == 4384);
    assert!(core::mem::size_of::<SigContext>() == 8 + 31 * 8 + 3 * 8 + 8 + 4096);
    assert!(core::mem::offset_of!(UContext, uc_mcontext) == 176);
    assert!(core::mem::size_of::<UContext>() == 8 + 8 + 24 + 8 + 120 + 8 + 4384);
    assert!(core::mem::size_of::<SignalFrame>() == 128 + 4560 + 16);
    assert!(core::mem::size_of::<EsrContext>() == 16);
    assert!(core::mem::size_of::<UContext>() == 4560);
    assert!(core::mem::offset_of!(SignalFrame, uc) == 128);
    assert!(core::mem::size_of::<FpsimdContext>() == 528);
    assert!(core::mem::size_of::<SignalFrame>() == 4704);
};

// ============================================================================
// Interval Timer Types (for setitimer/getitimer)
// ============================================================================

/// Interval timer types (which parameter to setitimer/getitimer)
pub mod itimer {
    /// Real time timer - decrements in real time, delivers SIGALRM
    pub const ITIMER_REAL: i32 = 0;

    /// Virtual timer - decrements in process virtual time, delivers SIGVTALRM
    /// Only counts time when process is executing in user mode
    pub const ITIMER_VIRTUAL: i32 = 1;

    /// Profiling timer - decrements in process time, delivers SIGPROF
    /// Counts time when process is executing in user or kernel mode
    pub const ITIMER_PROF: i32 = 2;
}

/// Time value structure for interval timers (matches POSIX struct timeval)
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Timeval {
    /// Seconds
    pub tv_sec: i64,
    /// Microseconds (must be < 1,000,000)
    pub tv_usec: i64,
}

impl Timeval {
    /// Create a zero timeval (represents "no time" or "timer disabled")
    pub const fn zero() -> Self {
        Timeval {
            tv_sec: 0,
            tv_usec: 0,
        }
    }

    /// Check if this timeval represents zero time
    pub fn is_zero(&self) -> bool {
        self.tv_sec == 0 && self.tv_usec == 0
    }

    /// Convert to microseconds
    pub fn to_micros(&self) -> u64 {
        if self.tv_sec < 0 || self.tv_usec < 0 {
            return 0;
        }
        (self.tv_sec as u64) * 1_000_000 + (self.tv_usec as u64)
    }

    /// Create from microseconds
    pub fn from_micros(micros: u64) -> Self {
        Timeval {
            tv_sec: (micros / 1_000_000) as i64,
            tv_usec: (micros % 1_000_000) as i64,
        }
    }
}

/// Interval timer value structure (matches POSIX struct itimerval)
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Itimerval {
    /// Timer interval for periodic timers (zero = one-shot)
    pub it_interval: Timeval,
    /// Time until next expiration (zero = timer disabled)
    pub it_value: Timeval,
}

impl Itimerval {
    /// Create an empty/disabled timer
    pub const fn empty() -> Self {
        Itimerval {
            it_interval: Timeval::zero(),
            it_value: Timeval::zero(),
        }
    }

    /// Check if timer is disabled (it_value is zero)
    #[allow(dead_code)] // Part of Itimerval public API, called by user code
    pub fn is_disabled(&self) -> bool {
        self.it_value.is_zero()
    }
}

/// An absolute deadline in the timer's clock domain. Syscalls and scheduler
/// expiry serialize on this small lock; the scheduler only ever tries it.
#[derive(Default)]
pub struct IntervalTimer {
    value: spin::Mutex<(u64, u64)>,
    active: AtomicBool,
}

impl IntervalTimer {
    fn set_active(&self, active: bool) {
        self.active.store(active, Ordering::Release);
    }

    /// Disarm the timer, unless a syscall holds it.
    fn try_disarm(&self) {
        if let Some(mut value) = self.value.try_lock() {
            *value = (0, 0);
            self.set_active(false);
        }
    }

    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    /// Physical wall-clock deadline publication, outside the interrupt path.
    pub fn deadline_micros(&self) -> Option<u64> {
        if !self.is_active() { return None; }
        Some(self.value.try_lock().map_or(0, |value| value.0))
    }

    pub fn get_value(&self, now: u64) -> Itimerval {
        let value = self.value.lock();
        Itimerval {
            it_interval: Timeval::from_micros(value.1),
            it_value: Timeval::from_micros(if value.0 == 0 { 0 } else { value.0.saturating_sub(now).max(1) }),
        }
    }

    pub fn set_value(&self, new: &Itimerval, now: u64) -> Itimerval {
        let mut value = self.value.lock();
        let old = Itimerval {
            it_interval: Timeval::from_micros(value.1),
            it_value: Timeval::from_micros(if value.0 == 0 { 0 } else { value.0.saturating_sub(now).max(1) }),
        };
        let delay = new.it_value.to_micros();
        *value = (
            if delay == 0 {
                0
            } else {
                now.saturating_add(delay)
            },
            new.it_interval.to_micros(),
        );
        self.set_active(delay != 0);
        old
    }

    /// Whether the deadline has passed at `now`, on this timer's clock: the
    /// caller then sends one signal. setitimer(2) reloads the timer with its
    /// interval, so the next deadline is the first one after `now` in step
    /// with the last; the periods passed over share the one signal, since a
    /// standard signal is pending once. Without an interval the timer is
    /// disarmed. A timer a syscall holds waits for the next pass.
    pub fn expire(&self, now: u64) -> bool {
        if !self.is_active() {
            return false;
        }
        let Some(mut value) = self.value.try_lock() else {
            return false;
        };
        let (deadline, interval) = *value;
        if deadline == 0 || now < deadline {
            return false;
        }
        value.0 = match (now - deadline).checked_div(interval) {
            Some(passed) => deadline.saturating_add((passed + 1).saturating_mul(interval)),
            None => 0,
        };
        self.set_active(value.0 != 0);
        true
    }
}

/// Clocks: monotonic microseconds, process user microseconds, process total
/// CPU microseconds. Thread-group rows share the same timers.
#[derive(Default)]
pub struct IntervalTimers {
    pub real: IntervalTimer,
    pub virtual_timer: IntervalTimer,
    pub prof: IntervalTimer,
    /// The process's POSIX timers, which the scheduler visits with these.
    pub posix: super::timers::PosixTimers,
    /// A thread of the process, by ID, which the scheduler's pass asks before
    /// it looks for one; 0 for none.
    pub member: AtomicU64,
    /// System calls that are about to arm one of the timers.
    pub arming: AtomicUsize,
}

impl IntervalTimers {
    /// Disarm every timer of a process whose threads have all exited. A timer
    /// a syscall holds is left for the scheduler's next pass.
    pub fn disarm_all(&self) {
        if !self.is_active() {
            return;
        }
        self.real.try_disarm();
        self.virtual_timer.try_disarm();
        self.prof.try_disarm();
        self.posix.try_disarm_all();
    }

    /// Whether a timer is armed, or about to be. `arming` is read first: a
    /// system call lowers it once its timer is armed, so one of the two shows.
    pub fn is_active(&self) -> bool {
        self.arming.load(Ordering::Acquire) != 0
            || self.real.is_active()
            || self.virtual_timer.is_active()
            || self.prof.is_active()
            || self.posix.is_active()
    }

    pub fn timer(&self, which: i32) -> &IntervalTimer {
        match which {
            itimer::ITIMER_REAL => &self.real,
            itimer::ITIMER_VIRTUAL => &self.virtual_timer,
            _ => &self.prof,
        }
    }
}

pub fn monotonic_micros() -> u64 {
    let (sec, ns) = crate::time::get_monotonic_time_ns();
    sec.saturating_mul(1_000_000).saturating_add(ns / 1000)
}

/// Nanosecond clock for relative waits, without rounding their start down.
pub fn monotonic_nanos() -> u64 {
    let (sec, ns) = crate::time::get_monotonic_time_ns();
    sec.saturating_mul(1_000_000_000).saturating_add(ns)
}
