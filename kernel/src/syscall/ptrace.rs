//! ptrace(2), process_vm_readv(2), and process_vm_writev(2): the requests, and
//! the stops a traced thread makes. `process::ptrace` has what a row holds and
//! the rules; `docs/users/ptrace.md` says what is there and what is not.
//!
//! A thread stops in two places. On its way back to user mode (`report`) it
//! tells its tracer of events, of the end of a system call, of a stopped
//! process, and of signals; before a system call runs (`before_call`), and
//! inside a few (`during_call`), of that. In each it holds no lock, as in a
//! wait. It is blocked until its tracer lets it go on, its tracer ends, or
//! SIGKILL is pending, whichever comes first.

use super::errno::{EFAULT, EINVAL, EIO, ENOMEM, ENOSYS, EPERM, ESRCH};
use super::iovec_range::{snapshot_vectors, IoVec};
use super::userptr::{copy_from_user, copy_to_user, read_user_bytes, write_user_bytes, write_user_prefix};
use super::SyscallResult;
use crate::memory::address_space::AddressSpace;
use crate::memory::foreign;
use crate::process::process::Process;
use crate::process::ptrace::{
    self, event, option, request, Access, Call, Ended as StepEnded, How, Kind, Own, Refused, Registers, Trace, What, Work,
    FLOAT_WORDS, WORDS,
};
use crate::process::manager::{TraceEnd, TraceEnded};
use crate::process::{with_process_manager, ProcessId, ProcessManager};
use crate::signal::constants::{sig_mask, CLD_TRAPPED, NSIG, SA_NOCLDSTOP, SIGCHLD, SIGKILL, SIGSTOP, SIGTRAP};
use crate::signal::origin::Origin;
use crate::signal::{SigInfo, ThreadSignals};
use crate::task::thread::current_pid_ns;
#[cfg(target_arch = "aarch64")]
use crate::arch_impl::aarch64::debug;
use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;

// ---------------------------------------------------------------------------
// Registers
// ---------------------------------------------------------------------------

/// The user registers of the running thread, where a stop finds them.
pub trait UserContext {
    fn registers(&self) -> Registers;
    /// Only what user mode may set takes effect.
    fn set_registers(&mut self, registers: &Registers);
    /// Whether the thread stops after one instruction.
    fn set_step(&mut self, step: bool);
}

/// Where a register set keeps the program counter, the stack pointer, and a
/// system call's result; and the number of a call that is not run.
#[cfg(target_arch = "aarch64")]
mod place {
    pub const PC: usize = 32;
    pub const SP: usize = 31;
    pub const RESULT: usize = 0;
    pub const RESTART: u64 = 128;
    pub const AUDIT_ARCH: u32 = 0xc000_00b7;
}
#[cfg(target_arch = "x86_64")]
mod place {
    pub const PC: usize = 16;
    pub const SP: usize = 19;
    pub const RESULT: usize = 10;
    /// orig_rax: the call's number.
    pub const NUMBER: usize = 15;
    pub const RESTART: u64 = 219;
    pub const AUDIT_ARCH: u32 = 0xc000_003e;
}

/// The number that no call has: what a stop outside a call shows, and what a
/// tracer sets so that a call does not run.
const NO_CALL: u64 = u64::MAX;

fn arguments(r: &Registers) -> [u64; 6] {
    #[cfg(target_arch = "aarch64")]
    return [r[0], r[1], r[2], r[3], r[4], r[5]];
    #[cfg(target_arch = "x86_64")]
    return [r[14], r[13], r[12], r[7], r[9], r[8]];
}

#[cfg(target_arch = "aarch64")]
macro_rules! general {
    ($run:ident) => {
        $run!(x0 x1 x2 x3 x4 x5 x6 x7 x8 x9 x10 x11 x12 x13 x14 x15 x16 x17 x18 x19 x20 x21 x22 x23 x24 x25 x26 x27
            x28 x29 x30)
    };
}

#[cfg(target_arch = "aarch64")]
impl UserContext for crate::arch_impl::aarch64::exception_frame::Aarch64ExceptionFrame {
    fn registers(&self) -> Registers {
        macro_rules! read {
            ($($x:ident)*) => {
                [$(self.$x,)* crate::arch_impl::aarch64::context::read_sp_el0(), self.elr, self.spsr & !debug::SPSR_STEP]
            };
        }
        general!(read)
    }

    fn set_registers(&mut self, registers: &Registers) {
        let mut from = registers.iter().copied();
        macro_rules! write {
            ($($x:ident)*) => { $(self.$x = from.next().unwrap_or(0);)* };
        }
        general!(write);
        // SAFETY: the running thread's own user stack pointer, set in task
        // context before its return to EL0.
        unsafe { crate::arch_impl::aarch64::context::write_sp_el0(registers[place::SP]) };
        self.elr = registers[place::PC];
        self.spsr = registers[33] & super::signal::USER_PSTATE_MASK;
    }

    fn set_step(&mut self, step: bool) {
        self.spsr = self.spsr & !debug::SPSR_STEP | if step { debug::SPSR_STEP } else { 0 };
    }
}

/// The registers of the running thread, from which the context of a new one
/// was taken (`fork_context`).
pub fn of_context(c: &crate::task::thread::CpuContext) -> Registers {
    #[cfg(target_arch = "aarch64")]
    {
        macro_rules! read {
            ($($x:ident)*) => { [$(c.$x,)* c.sp_el0, c.elr_el1, c.spsr_el1] };
        }
        general!(read)
    }
    #[cfg(target_arch = "x86_64")]
    [
        c.r15, c.r14, c.r13, c.r12, c.rbp, c.rbx, c.r11, c.r10, c.r9, c.r8, c.rax, c.rcx, c.rdx, c.rsi, c.rdi, NO_CALL,
        c.rip, c.cs, c.rflags, c.rsp, c.ss, crate::tls::user_fs_base(), 0, 0, 0, 0, 0,
    ]
}

/// The registers of an x86-64 frame whose general registers are in `$regs`.
#[cfg(target_arch = "x86_64")]
macro_rules! x86_context {
    ($frame:ty, $($regs:ident)?) => {
        impl $crate::syscall::ptrace::UserContext for $frame {
            fn registers(&self) -> $crate::process::ptrace::Registers {
                let g = &self$(.$regs)?;
                [
                    g.r15, g.r14, g.r13, g.r12, g.rbp, g.rbx, g.r11, g.r10, g.r9, g.r8, g.rax, g.rcx, g.rdx, g.rsi,
                    g.rdi, u64::MAX, self.rip, self.cs, self.rflags, self.rsp, self.ss,
                    $crate::tls::user_fs_base(), 0, 0, 0, 0, 0,
                ]
            }

            fn set_registers(&mut self, r: &$crate::process::ptrace::Registers) {
                {
                    let g = &mut (*self)$(.$regs)?;
                    [g.r15, g.r14, g.r13, g.r12, g.rbp, g.rbx, g.r11, g.r10] = [r[0], r[1], r[2], r[3], r[4], r[5], r[6], r[7]];
                    [g.r9, g.r8, g.rax, g.rcx, g.rdx, g.rsi, g.rdi] = [r[8], r[9], r[10], r[11], r[12], r[13], r[14]];
                }
                self.rip = r[16];
                self.rflags = $crate::syscall::signal::user_rflags(r[18]);
                self.rsp = r[19];
                if r[21] != $crate::tls::user_fs_base() {
                    let _ = $crate::tls::set_user_fs_base(r[21]);
                }
            }

            fn set_step(&mut self, step: bool) {
                const TRAP: u64 = x86_64::registers::rflags::RFlags::TRAP_FLAG.bits();
                self.rflags = self.rflags & !TRAP | if step { TRAP } else { 0 };
            }
        }
    };
}
#[cfg(target_arch = "x86_64")]
pub(crate) use x86_context;
#[cfg(target_arch = "x86_64")]
x86_context!(super::handler::SyscallFrame,);

/// The running thread's registers that are not in its frame.
#[cfg(target_arch = "aarch64")]
fn own_registers(_: u64) -> Own {
    let state = crate::arch_impl::aarch64::fpsimd::capture();
    let mut own = Own { tls: crate::arch_impl::aarch64::context::read_tls(), ..Own::default() };
    for (words, register) in own.float.chunks_exact_mut(2).zip(state.vregs) {
        (words[0], words[1]) = (register as u64, (register >> 64) as u64);
    }
    own.float[64] = u64::from(state.fpsr) | u64::from(state.fpcr) << 32;
    own
}

#[cfg(target_arch = "aarch64")]
fn set_own_registers(_: u64, own: &Own) {
    let mut state = crate::signal::types::FpsimdContext::initial();
    for (register, words) in state.vregs.iter_mut().zip(own.float.chunks_exact(2)) {
        *register = u128::from(words[0]) | u128::from(words[1]) << 64;
    }
    (state.fpsr, state.fpcr) = (own.float[64] as u32, (own.float[64] >> 32) as u32);
    crate::arch_impl::aarch64::fpsimd::restore(&state);
    crate::arch_impl::aarch64::context::write_tls(own.tls);
}

#[cfg(target_arch = "x86_64")]
fn own_registers(tid: u64) -> Own {
    let float = crate::arch_impl::x86_64::fpu::legacy_of(tid).unwrap_or([0; FLOAT_WORDS]);
    Own { float, ..Own::default() }
}

#[cfg(target_arch = "x86_64")]
fn set_own_registers(tid: u64, own: &Own) {
    crate::arch_impl::x86_64::fpu::set_legacy(tid, &own.float);
}

/// Whether a thread may be sent to user mode with these: on x86-64 a return
/// to an address outside user space faults in the kernel (Intel SDM vol. 2,
/// IRET).
fn may_return_with(_registers: &Registers) -> bool {
    #[cfg(target_arch = "x86_64")]
    return [place::PC, place::SP].iter().all(|&at| _registers[at] < crate::memory::layout::USER_STACK_REGION_END);
    #[cfg(target_arch = "aarch64")]
    true
}

// ---------------------------------------------------------------------------
// The stop
// ---------------------------------------------------------------------------

/// A stop the running thread is to make, as `stop` finds out with its row.
struct Chosen {
    kind: Kind,
    what: What,
    call: Call,
    /// Registers to show in place of the ones given.
    registers: Option<Registers>,
    /// The signal's own information, with what the ABI's record leaves out.
    info: Option<SigInfo>,
}

/// How a stop ended.
struct Ended {
    kind: Kind,
    /// The registers that the tracer has set.
    registers: Option<Registers>,
    /// The others, if it has set them.
    own: Option<Own>,
    call: Call,
}

/// Whom to wake for a stop, once PROCESS_MANAGER is released.
#[derive(Default)]
pub(crate) struct Told {
    signal: Option<u64>,
    waiters: Option<crate::process::manager::ChildWaiters>,
}

impl Told {
    pub(crate) fn wake(self, about: ProcessId) {
        if let Some(tid) = self.signal {
            crate::task::scheduler::wake_for_signal(tid, true);
        }
        crate::task::process_task::wake_child_waiters(self.waiters, about);
    }
}

/// Block the running thread, or say that it has been terminated.
fn block_self() -> bool {
    crate::task::scheduler::with_current(|scheduler| match scheduler.current_thread_mut() {
        Some(thread) if thread.state != crate::task::thread::ThreadState::Terminated => {
            scheduler.block_current_in_syscall();
            true
        }
        _ => false,
    })
    .unwrap_or(false)
}

fn unblock_self() -> bool {
    crate::task::scheduler::with_current(|scheduler| match scheduler.current_thread_mut() {
        Some(thread) if thread.state != crate::task::thread::ThreadState::Terminated => {
            thread.blocked_in_syscall = false;
            thread.set_ready();
            true
        }
        _ => false,
    })
    .unwrap_or(false)
}

fn killed(row: &Process) -> bool {
    row.signals.pending() & sig_mask(SIGKILL) != 0
}

/// Make the stop that `choose` picks, if it picks one, and wait until the
/// tracer ends it. Called with no lock held and one level of
/// preemption_hold(), as a system call's wait is; both hold on return.
///
/// As in `hold_stopped_thread_on_syscall_return`, the thread is marked blocked
/// first and looks at its row after, so what is done to it in between wakes
/// it. A thread that a kill has terminated never returns.
fn stop(registers: Registers, choose: impl FnOnce(&mut Process) -> Option<Chosen>) -> Option<Ended> {
    enum Next {
        Wait,
        GoOn(Option<Ended>),
    }
    let thread_id = crate::task::scheduler::current_thread_id()?;
    let own = own_registers(thread_id);
    let mut choose = Some(choose);
    let mut given = None;
    let mut dropped = None;
    let ended = loop {
        if !block_self() {
            crate::signal::delivery::abandon_syscall_return();
        }
        let mut told = None;
        let next = with_process_manager(|manager| {
            let (pid, row) = manager.find_process_by_thread_mut(thread_id)?;
            if row.is_terminated() {
                return None;
            }
            let Some(choose) = choose.take() else {
                return Some(match end_stop(row, given) {
                    Some((ended, trace)) => {
                        dropped = trace;
                        Next::GoOn(Some(ended))
                    }
                    None => Next::Wait,
                });
            };
            if killed(row) || !row.signals.is_traced() {
                return Some(Next::GoOn(None));
            }
            let Some(chosen) = choose(row) else {
                return Some(Next::GoOn(None));
            };
            let sender = (row.pid_ns.number(row.id) as u32, row.cred.user_ns.uid(row.cred.uid));
            let stopped = row.job.stopped;
            let Some(trace) = row.trace.as_mut() else {
                return Some(Next::GoOn(None));
            };
            given = chosen.info;
            #[allow(unused_mut)] // Only x86-64 keeps the number with the registers.
            let mut shown = chosen.registers.unwrap_or(registers);
            #[cfg(target_arch = "x86_64")]
            {
                shown[place::NUMBER] = chosen.call.number;
            }
            trace.enter(chosen.kind, chosen.what, stopped, sender, shown, chosen.call);
            trace.own = own;
            row.note_trace();
            if chosen.kind == Kind::Group {
                crate::signal::delivery::note_thread_held(manager, pid);
            }
            told = Some((pid, tell_tracer(manager, pid)));
            Some(Next::Wait)
        })
        .flatten();
        if let Some((pid, told)) = told {
            told.wake(pid);
        }
        match next {
            None => crate::signal::delivery::abandon_syscall_return(),
            Some(Next::GoOn(ended)) => break ended,
            Some(Next::Wait) => {
                crate::per_cpu::preemption_release();
                crate::task::scheduler::yield_current();
                crate::arch_halt_while_blocked();
                crate::per_cpu::preemption_hold();
            }
        }
    };
    drop(dropped);
    if !unblock_self() {
        crate::signal::delivery::abandon_syscall_return();
    }
    if let Some(own) = ended.as_ref().and_then(|ended| ended.own.as_ref()) {
        set_own_registers(thread_id, own);
    }
    ended
}

type RowTrace = alloc::boxed::Box<Trace<ProcessId>>;

/// End `row`'s stop if its thread may go on, and carry out its tracer's
/// answer. The trace comes too when the tracer has let the thread go.
fn end_stop(row: &mut Process, given: Option<SigInfo>) -> Option<(Ended, Option<RowTrace>)> {
    let killed = killed(row);
    let Some(trace) = row.trace.as_mut() else {
        return Some((Ended { kind: Kind::Event, registers: None, own: None, call: Call::default() }, None));
    };
    if !killed && !trace.may_leave_stop() {
        return None;
    }
    let stop = trace.leave_stop()?;
    let gone = trace.gone;
    let own = trace.own.changed.then_some(trace.own);
    let answer = stop.answer.unwrap_or(0);
    if matches!(stop.kind, Kind::Signal | Kind::Step) && answer != 0 && !killed {
        // The signal the tracer saw, as it left it, or another in its place,
        // which then comes from the tracer (ptrace(2), PTRACE_CONT).
        let info = match (stop.info, given) {
            (Some(words), Some(given)) if answer == stop.code => {
                if given.to_linux(answer).0 == words { given } else { SigInfo::from_linux(&words) }
            }
            _ => SigInfo::sender(crate::signal::constants::SI_USER, stop.from.0, stop.from.1),
        };
        row.signals.pass(answer, info);
    }
    if matches!(stop.kind, Kind::Enter | Kind::Leave) && answer != 0 && !killed {
        // One given at a system call comes from the kernel, and has a stop of its own.
        row.signals.set_pending(answer);
    }
    let trace = if gone { row.trace.take() } else { None };
    row.note_trace();
    let registers = stop.changed.then_some(stop.registers);
    Some((Ended { kind: stop.kind, registers, own, call: stop.call }, trace))
}

/// Tell the tracer of `pid`'s row that its thread has stopped: SIGCHLD,
/// unless the tracer does not want it for stops, and its waits.
fn tell_tracer(manager: &mut ProcessManager, pid: ProcessId) -> Told {
    let Some((tracer, code, uid)) = manager.get_process(pid).and_then(|row| {
        let trace = row.trace.as_ref()?;
        Some((trace.tracer.thread, trace.reportable()?, row.cred.uid))
    }) else {
        return Told::default();
    };
    let wanted = manager
        .get_process(tracer)
        .is_some_and(|row| row.signals.get_handler(SIGCHLD).flags & SA_NOCLDSTOP == 0);
    let info = Origin::From { code: CLD_TRAPPED, process: pid, user: uid, word: u64::from(code & 0x7f) };
    let signal = if wanted { manager.queue_process_signal(tracer, SIGCHLD, info) } else { None };
    Told { signal, waiters: manager.child_waiters(tracer) }
}

/// Whether the running thread is traced: one load of its own.
fn traced() -> bool {
    crate::task::thread::current_thread_signals().is_some_and(|thread| thread.mirror.traced())
}

/// Before the running thread returns to user mode with `frame`: tell its
/// tracer of everything it is owed, one stop after another, up to a signal
/// that the tracer lets through, which the caller then delivers.
pub fn report(frame: &mut impl UserContext) {
    if let Some(thread) = crate::task::thread::current_thread_signals() {
        take_step_back(thread, frame);
        #[cfg(target_arch = "x86_64")]
        look(thread, frame);
    }
    while traced() {
        let registers = frame.registers();
        let mut shown = registers;
        let interrupted = crate::task::thread::current_thread_signals()
            .and_then(|thread| thread.interrupted_call(registers[place::PC]));
        if let Some((end, code)) = interrupted {
            shown[place::PC] = end;
            shown[place::RESULT] = (-i64::from(code)) as u64;
        }
        let ended = stop(registers, |row| choose_report(row, &shown));
        let Some(ended) = ended else { return };
        let Some(mut now) = ended.registers else { continue };
        if matches!(ended.kind, Kind::Leave | Kind::Step) && interrupted.is_some() {
            // The call is made once more, unless the tracer had it end.
            if [place::PC, place::RESULT].iter().all(|&at| now[at] == shown[at]) {
                now[place::PC] = registers[place::PC];
                now[place::RESULT] = registers[place::RESULT];
            } else if let Some(thread) = crate::task::thread::current_thread_signals() {
                thread.forget_call();
            }
        }
        frame.set_registers(&now);
    }
}

/// The trap flag of a step is not the program's: its registers are without it
/// for its tracer, a handler, and a child.
fn take_step_back(thread: &ThreadSignals, frame: &mut impl UserContext) {
    if thread.debug.flagged() {
        frame.set_step(false);
        thread.debug.set_flagged(false);
    }
}

/// A thread that is watched has run one instruction, or a call: it stops if that
/// changed something its tracer watches (`ptrace::watch`).
#[cfg(target_arch = "x86_64")]
fn look(thread: &ThreadSignals, frame: &impl UserContext) {
    let Some(watch) = thread.debug.slots().filter(|_| thread.debug.has_ended()) else { return };
    let read = |at: u64, bytes: &mut [u8]| read_user_bytes(bytes.as_mut_ptr(), at, bytes.len()).is_ok();
    if watch.look(frame.registers()[place::PC], read) {
        thread.step_ended(StepEnded::Watch as u32);
    }
}

/// The last thing before user mode, once nothing more is to be told: a thread
/// that its tracer steps gets the processor's trap after one instruction. A
/// program that has set the trap flag itself keeps it.
fn arm_step(frame: &mut impl UserContext) {
    let Some(thread) = crate::task::thread::current_thread_signals().filter(|thread| thread.debug.any()) else {
        return;
    };
    #[cfg(target_arch = "aarch64")]
    debug::load(thread);
    if thread.debug.stepped() {
        frame.set_step(true);
        thread.debug.set_flagged(true);
    }
}

/// The next stop of `row`'s thread on its return to user mode. `shown` is what
/// its registers are at the end of its call.
fn choose_report(row: &mut Process, shown: &Registers) -> Option<Chosen> {
    crate::signal::delivery::check_and_fire_alarm(row);
    crate::signal::delivery::collect_itimer_signals(row);
    let signal = row.signals.next_traced_signal();
    let step = StepEnded::from_word(row.signals.thread.take_step_end());
    // One SIGTRAP tells of a call's end: the one of an exec is there already.
    let trap = row.signals.pending() & sig_mask(SIGTRAP) != 0;
    let trace = row.trace.as_mut()?;
    if let Some(step) = step {
        trace.step_ended(step);
    }
    if trap && trace.stepped == Some(StepEnded::Call) {
        trace.stepped = None;
    }
    let trace = &*trace;
    let inside = |kind, what| Chosen { kind, what, call: trace.call, registers: None, info: None };
    let outside = |kind, what| Chosen { call: Call { number: NO_CALL, ..Call::default() }, ..inside(kind, what) };
    Some(match trace.work(signal.is_some())? {
        Work::Event(event, message) => inside(Kind::Event, What::Event(event, message)),
        Work::Leave => Chosen { registers: Some(*shown), ..inside(Kind::Leave, What::Call) },
        Work::Step(ended) => {
            Chosen { registers: Some(*shown), ..outside(Kind::Step, What::Step(ended, shown[place::PC])) }
        }
        Work::Group => outside(Kind::Group, What::Group),
        Work::Signal => {
            let signal = signal?;
            let info = row.signals.take(signal);
            Chosen { info: Some(info), ..outside(Kind::Signal, What::Signal(signal, info.to_linux(signal).0)) }
        }
    })
}

/// Whether `report` has more to tell once the caller has delivered what the
/// tracer let through. If not, `frame` is made ready for user mode.
pub fn owes_more(frame: &mut impl UserContext) -> bool {
    let owes = traced()
        && crate::task::scheduler::current_thread_id().is_some_and(|tid| {
            with_process_manager(|manager| {
                let (_, row) = manager.find_process_by_thread(tid)?;
                let signal = row.signals.next_traced_signal().is_some();
                Some(!row.is_terminated() && !killed(row) && row.trace.as_ref()?.work(signal).is_some())
            })
            .flatten()
            .unwrap_or(false)
        });
    if !owes {
        arm_step(frame);
    }
    owes
}

/// What becomes of a system call whose thread has filters or a tracer.
pub enum Entry {
    /// Run the call with this number; the frame has its arguments.
    Run(u64),
    /// Do not run it, and return this.
    Return(u64),
    /// End the thread with this exit code.
    End(i32),
}

/// Before the running thread's system call `number` runs, at `frame`: tell the
/// tracer that asked for the thread's calls, then ask the thread's filters,
/// whose verdict may ask the tracer (seccomp(2)). Either may change the call.
/// Called as `stop` is, inside kill custody.
#[cold]
pub fn before_call(thread: &ThreadSignals, frame: &mut impl UserContext, number: u64) -> Entry {
    let entry = admit(thread, frame, number);
    if !matches!(entry, Entry::Run(now) if now == number) {
        // The time that a wait kept is for that wait made once more, and not
        // for the next call from the same place.
        thread.forget_call();
    }
    entry
}

fn admit(thread: &ThreadSignals, frame: &mut impl UserContext, number: u64) -> Entry {
    let mut number = number;
    if thread.debug.stepped() {
        take_step_back(thread, frame);
        thread.step_ended(StepEnded::Call as u32);
    }
    if thread.entry.traced() {
        // A wait with a deadline is made again as restart_syscall(2), which
        // has no arguments of its own here: the call itself goes on.
        let again = thread.made_again(frame.registers()[place::PC]);
        let shown = if again { place::RESTART } else { number };
        match ask(frame, shown, Kind::Enter, What::Call) {
            Ok(now) if now == shown => {}
            Ok(now) => {
                if again {
                    thread.forget_call();
                }
                number = now;
            }
            Err(result) => return Entry::Return(result.unwrap_or(NOT_THERE)),
        }
    }
    // After a stop for a filter the filters look again, at what may be another
    // call (seccomp(2), SECCOMP_RET_TRACE), and a second request to ask the
    // tracer lets it run.
    for round in 0..2 {
        if thread.entry.count() == 0 {
            break;
        }
        let registers = frame.registers();
        match super::seccomp::refusal(thread, number, registers[place::PC], arguments(&registers)) {
            None => break,
            Some(super::seccomp::Refusal::Return(value)) => return Entry::Return(value),
            Some(super::seccomp::Refusal::End(code)) => return Entry::End(code),
            Some(super::seccomp::Refusal::Trace(_)) if round == 1 => break,
            Some(super::seccomp::Refusal::Trace(data)) => {
                if !wants(event::SECCOMP) {
                    return Entry::Return(NOT_THERE);
                }
                match ask(frame, number, Kind::Filter(data), What::Event(event::SECCOMP, u64::from(data))) {
                    Ok(now) => number = now,
                    // Its result register stays as it is, unless the tracer sets it.
                    Err(result) => return Entry::Return(result.unwrap_or(frame.registers()[place::RESULT])),
                }
            }
        }
    }
    Entry::Run(number)
}

/// ENOSYS, as a call returns it.
const NOT_THERE: u64 = (-(ENOSYS as i64)) as u64;

/// Stop before a call runs. The number to run, or, for a call that the tracer
/// said is not to be run, the result it set, if any. A call at which the thread
/// was killed is not run either: the thread ends on its way back.
fn ask(frame: &mut impl UserContext, number: u64, kind: Kind, what: What) -> Result<u64, Option<u64>> {
    let registers = frame.registers();
    let call = Call { number, args: arguments(&registers) };
    // On x86-64 the result register held the number: it shows the result of a
    // call that is not run, until the tracer sets one.
    let mut shown = registers;
    if cfg!(target_arch = "x86_64") {
        shown[place::RESULT] = NOT_THERE;
    }
    let ended = stop(shown, |row| {
        if let Some(trace) = row.trace.as_mut() {
            trace.call = call;
        }
        Some(Chosen { kind, what, call, registers: None, info: None })
    });
    if crate::syscall::fatal_signal_pending() {
        return Err(None);
    }
    let Some(ended) = ended else { return Ok(number) };
    let mut number = ended.call.number;
    let mut result = None;
    if let Some(now) = ended.registers {
        #[cfg(target_arch = "x86_64")]
        let now = {
            result = Some(now[place::RESULT]);
            let mut now = now;
            now[place::RESULT] = registers[place::RESULT];
            now
        };
        #[cfg(target_arch = "aarch64")]
        if now[place::RESULT] != registers[place::RESULT] {
            // x0 is the first argument too: it is a result only for a call
            // that does not run.
            result = Some(now[place::RESULT]);
        }
        frame.set_registers(&now);
    }
    // The number is an int: -1 in its low 32 bits is no call.
    number = if number as u32 == u32::MAX { NO_CALL } else { number };
    if number == NO_CALL { Err(result) } else { Ok(number) }
}

/// Whether the running thread's tracer asked for `event`.
fn wants(event: u32) -> bool {
    traced()
        && crate::task::scheduler::current_thread_id().is_some_and(|tid| {
            with_process_manager(|manager| {
                let (_, row) = manager.find_process_by_thread(tid)?;
                row.trace.as_ref().map(|trace| !trace.gone && trace.wants(event))
            })
            .flatten()
            .unwrap_or(false)
        })
}

/// Tell the running thread's tracer of `event` where it happens, inside a
/// system call or an exit, if it asked for it. Registers that the tracer sets
/// at this stop have no effect. Called as `stop` is.
pub fn during_call(event: u32, message: u64, registers: impl FnOnce() -> Registers) {
    if !traced() {
        return;
    }
    let _ = stop(registers(), |row| {
        let trace = row.trace.as_ref().filter(|trace| trace.wants(event))?;
        Some(Chosen {
            kind: Kind::Event,
            what: What::Event(event, message),
            call: trace.call,
            registers: None,
            info: None,
        })
    });
}

/// The registers in `context`, those of the running thread, if it is traced.
pub fn traced_registers(context: &crate::task::thread::CpuContext) -> Option<Registers> {
    traced().then(|| of_context(context))
}

/// The running thread has made `child` with vfork(2), and `wait`s for it: its
/// tracer hears of the child before the wait, and of the end of the wait after.
/// `registers` are the thread's, if it was traced when it made the child.
pub fn vforked(registers: Option<Registers>, child: u64, wait: impl FnOnce()) {
    if let Some(registers) = registers {
        during_call(event::VFORK, child, || registers);
    }
    wait();
    if !traced() {
        return;
    }
    if let Some(tid) = crate::task::scheduler::current_thread_id() {
        with_process_manager(|manager| {
            if let Some((_, row)) = manager.find_process_by_thread_mut(tid) {
                row.note_event(event::VFORK_DONE, child);
            }
        });
    }
}

/// The running thread is about to end with `code` (negative: killed by signal
/// -`code`): PTRACE_EVENT_EXIT, with its wait status.
pub fn exiting(code: i32, frame: &impl UserContext) {
    during_call(event::EXIT, super::wait::exit_wait_status(code) as u64, || frame.registers());
}

// ---------------------------------------------------------------------------
// The requests
// ---------------------------------------------------------------------------

fn errno(e: i32) -> u64 {
    e as u64
}

fn refused(r: Refused) -> u64 {
    match r {
        Refused::NotStopped => errno(ESRCH),
        Refused::Wrong => errno(EIO),
    }
}

fn result(r: Result<u64, u64>) -> SyscallResult {
    match r {
        Ok(v) => SyscallResult::Ok(v),
        Err(e) => SyscallResult::Err(e),
    }
}

/// The calling thread's row.
fn caller(manager: &ProcessManager) -> Result<ProcessId, u64> {
    crate::task::scheduler::current_thread_id()
        .and_then(|tid| manager.find_process_by_thread(tid))
        .map(|(pid, _)| pid)
        .ok_or(errno(ESRCH))
}

/// The process of the caller and its real user, by the numbers that `reader` knows them by: the
/// sender of the signals that it sends.
fn sender(manager: &ProcessManager, reader: ProcessId) -> Result<(u32, u32), u64> {
    let caller = caller(manager)?;
    let row = manager.get_process(caller).ok_or(errno(ESRCH))?;
    let reader = manager.get_process(reader).ok_or(errno(ESRCH))?;
    let process = row.thread_group_id.map_or(caller, ProcessId::new);
    Ok((reader.pid_ns.number(process) as u32, reader.cred.user_ns.uid(row.cred.uid)))
}

/// Run `f` with the process manager held; ESRCH without one.
fn locked<T>(f: impl FnOnce(&mut ProcessManager) -> Result<T, u64>) -> Result<T, u64> {
    with_process_manager(f).unwrap_or(Err(errno(ESRCH)))
}

/// `pid`'s row, traced by the calling thread: ESRCH otherwise, and for a
/// thread that has ended.
fn tracee(manager: &mut ProcessManager, pid: ProcessId) -> Result<&mut Process, u64> {
    let caller = caller(manager)?;
    manager
        .get_process_mut(pid)
        .filter(|row| {
            !row.is_terminated()
                && row.trace.as_ref().is_some_and(|trace| !trace.gone && trace.tracer.thread == caller)
        })
        .ok_or(errno(ESRCH))
}

/// Look at the stop of `pid`, a tracee of the caller's.
fn at_stop<T>(pid: ProcessId, f: impl FnOnce(&mut ptrace::Stop) -> Result<T, u64>) -> Result<T, u64> {
    locked(|manager| {
        let row = tracee(manager, pid)?;
        let trace = row.trace.as_mut().ok_or(errno(ESRCH))?;
        f(trace.stopped().map_err(refused)?)
    })
}

/// ptrace(request, pid, addr, data).
pub fn sys_ptrace(request: u64, pid: u64, addr: u64, data: u64) -> SyscallResult {
    result(perform(request, current_pid_ns().process(u64::from(pid as u32)), addr, data))
}

fn perform(request: u64, pid: ProcessId, addr: u64, data: u64) -> Result<u64, u64> {
    match request {
        request::TRACEME => trace_me(),
        request::ATTACH => attach(pid, None),
        request::SEIZE if addr != 0 || data & !u64::from(option::KNOWN) != 0 => Err(errno(EIO)),
        request::SEIZE => attach(pid, Some(data as u32)),
        request::INTERRUPT => ask_for_trap(pid),
        request::KILL => kill(pid),
        request::CONT => resume(pid, How::On, data),
        request::SYSCALL => resume(pid, How::Calls, data),
        request::SINGLESTEP => resume(pid, How::Step, data),
        request::DETACH => detach(pid, data),
        request::LISTEN => locked(|manager| {
            let row = tracee(manager, pid)?;
            row.trace.as_mut().map_or(Err(errno(ESRCH)), |trace| trace.listen().map_err(refused))?;
            // What came during the stop is told at once.
            let tid = row.main_thread.as_ref().map(|thread| thread.id);
            Ok(tid)
        })
        .map(wake),
        request::SETOPTIONS => locked(|manager| {
            let trace = tracee(manager, pid)?.trace.as_mut().ok_or(errno(ESRCH))?;
            trace.stopped().map_err(refused)?;
            if data & !u64::from(option::KNOWN) != 0 {
                return Err(errno(EINVAL));
            }
            trace.options = data as u32;
            Ok(0)
        }),
        request::GETEVENTMSG => locked(|manager| {
            let trace = tracee(manager, pid)?.trace.as_mut().ok_or(errno(ESRCH))?;
            let event = trace.stopped().map_err(refused)?.code >> 8;
            let names_a_process = matches!(
                event,
                event::FORK | event::VFORK | event::CLONE | event::EXEC | event::VFORK_DONE
            );
            // A process or thread is told of by the tracer's own number for it.
            let own = names_a_process.then(current_pid_ns);
            Ok(own.map_or(trace.message, |own| own.number(ProcessId::new(trace.message))))
        })
        .and_then(|message| put(data, &message)),
        request::GETSIGINFO => {
            at_stop(pid, |stop| stop.info.ok_or(errno(EINVAL))).and_then(|info| put(data, &info))
        }
        request::SETSIGINFO => copy_from_user(data as *const crate::signal::LinuxSigInfo).and_then(|info| {
            at_stop(pid, |stop| {
                let held = stop.info.as_mut().ok_or(errno(EINVAL))?;
                *held = info.0;
                Ok(0)
            })
        }),
        request::GETSIGMASK | request::SETSIGMASK if addr != 8 => {
            at_stop(pid, |_| Err(errno(EINVAL)))
        }
        request::GETSIGMASK => locked(|manager| {
            let row = stopped_row(manager, pid)?;
            Ok(row.signals.thread.wait_mask().unwrap_or_else(|| row.signals.blocked()))
        })
        .and_then(|mask| put(data, &mask)),
        request::SETSIGMASK => at_stop(pid, |_| Ok(())).and_then(|()| {
            let mask = copy_from_user(data as *const u64)?;
            locked(|manager| {
                let row = stopped_row(manager, pid)?;
                row.signals.thread.take_wait_mask();
                row.signals.set_blocked(mask);
                Ok(0)
            })
        }),
        request::GET_SYSCALL_INFO => syscall_info(pid, addr, data),
        request::GETREGSET => register_set(pid, addr, data, false),
        request::SETREGSET => register_set(pid, addr, data, true),
        #[cfg(target_arch = "x86_64")]
        GETREGS => at_stop(pid, |stop| Ok(stop.registers)).and_then(|registers| put(data, &registers)),
        #[cfg(target_arch = "x86_64")]
        SETREGS => at_stop(pid, |_| Ok(())).and_then(|()| {
            let registers = copy_from_user(data as *const Registers)?;
            at_stop(pid, |stop| set_registers(stop, registers))
        }),
        #[cfg(target_arch = "x86_64")]
        GETFPREGS => own_of(pid, |own| own.float).and_then(|float| put(data, &float)),
        #[cfg(target_arch = "x86_64")]
        SETFPREGS => at_stop(pid, |_| Ok(())).and_then(|()| {
            let words = copy_from_user(data as *const [u64; FLOAT_WORDS])?;
            change_set(pid, NT_PRFPREG, &words, 8 * FLOAT_WORDS)
        }),
        #[cfg(target_arch = "x86_64")]
        PEEKUSER => user_word(pid, addr, None).and_then(|word| put(data, &word)),
        #[cfg(target_arch = "x86_64")]
        POKEUSER => user_word(pid, addr, Some(data)),
        request::PEEKTEXT | request::PEEKDATA => peek(pid, addr).and_then(|word| put(data, &word)),
        request::POKETEXT | request::POKEDATA => {
            let space = memory_of(pid)?;
            word_spans(addr)
                .into_iter()
                .flatten()
                .all(|(at, from, length)| foreign::write_any(&space, at, &data.to_ne_bytes()[from..from + length]))
                .then_some(0)
                .ok_or(errno(EIO))
        }
        _ => at_stop(pid, |_| Err(errno(EIO))),
    }
}

#[cfg(target_arch = "x86_64")]
const PEEKUSER: u64 = 3;
#[cfg(target_arch = "x86_64")]
const POKEUSER: u64 = 6;
#[cfg(target_arch = "x86_64")]
const GETFPREGS: u64 = 14;
#[cfg(target_arch = "x86_64")]
const SETFPREGS: u64 = 15;
#[cfg(target_arch = "x86_64")]
const GETREGS: u64 = 12;
#[cfg(target_arch = "x86_64")]
const SETREGS: u64 = 13;

fn put<T: Copy>(at: u64, value: &T) -> Result<u64, u64> {
    copy_to_user(at as *mut T, value).map(|()| 0)
}

/// Wake a thread that is to look at its row, with PROCESS_MANAGER released.
fn wake(tid: Option<u64>) -> u64 {
    if let Some(tid) = tid {
        crate::task::scheduler::wake_for_signal(tid, true);
    }
    0
}

/// `pid`'s row, a tracee of the caller's that is in a stop.
fn stopped_row(manager: &mut ProcessManager, pid: ProcessId) -> Result<&mut Process, u64> {
    let row = tracee(manager, pid)?;
    row.trace.as_mut().ok_or(errno(ESRCH))?.stopped().map_err(refused)?;
    Ok(row)
}

/// PTRACE_TRACEME: the parent traces the caller, from its next stop on.
fn trace_me() -> Result<u64, u64> {
    let tracer = locked(|manager| {
        let pid = caller(manager)?;
        manager.tracer_of(manager.get_process(pid).and_then(|row| row.parent), pid, Access::Accept)
    })?;
    let fresh = Trace::try_new(tracer, false, 0).map_err(|_| errno(ENOMEM))?;
    let spare = locked(|manager| {
        let pid = caller(manager)?;
        // The parent can have ended meanwhile, or changed who it is.
        let parent = manager.get_process(pid).and_then(|row| row.parent);
        let now = manager.tracer_of(parent, pid, Access::Accept)?;
        let row = manager.get_process_mut(pid).ok_or(errno(ESRCH))?;
        let mut fresh = fresh;
        fresh.tracer = now;
        Ok(row.begin_tracing(fresh))
    })?;
    drop(spare);
    Ok(0)
}

/// PTRACE_ATTACH, and PTRACE_SEIZE with its options.
fn attach(pid: ProcessId, seize: Option<u32>) -> Result<u64, u64> {
    let allowed = |manager: &ProcessManager| {
        let caller = caller(manager)?;
        manager.get_process(pid).ok_or(errno(ESRCH))?;
        manager.tracer_of(Some(caller), pid, Access::Attach)
    };
    let tracer = locked(|manager| allowed(manager))?;
    let mut fresh = Trace::try_new(tracer, seize.is_some(), seize.unwrap_or(0)).map_err(|_| errno(ENOMEM))?;
    let (spare, tid) = locked(|manager| {
        // Decided again in the hold that attaches: this is what holds.
        fresh.tracer = allowed(manager)?;
        let row = manager.get_process_mut(pid).ok_or(errno(ESRCH))?;
        let spare = row.begin_tracing(fresh);
        // A stop of its process that found the thread on its way to user mode
        // parked it there. It is its tracer's to stop now, so it goes on to
        // tell of that stop, as it does when SIGCONT ends one.
        if core::mem::take(&mut row.job.parked) {
            if let Some(thread) = row.main_thread.as_ref() {
                let _ = crate::task::scheduler::unblock_thread(thread.id);
            }
        }
        if seize.is_none() {
            row.signals.generate(SIGSTOP, SigInfo::kernel(), false);
        }
        Ok((spare, row.main_thread.as_ref().map(|thread| thread.id)))
    })?;
    drop(spare);
    Ok(wake(tid))
}

/// PTRACE_INTERRUPT.
fn ask_for_trap(pid: ProcessId) -> Result<u64, u64> {
    locked(|manager| {
        let row = tracee(manager, pid)?;
        row.trace.as_mut().ok_or(errno(ESRCH))?.interrupt().map_err(refused)?;
        row.note_trace();
        Ok(row.main_thread.as_ref().map(|thread| thread.id))
    })
    .map(wake)
}

/// PTRACE_KILL: SIGKILL.
fn kill(pid: ProcessId) -> Result<u64, u64> {
    locked(|manager| tracee(manager, pid).map(|_| ()))?;
    super::signal::signal_process_from_kernel(pid, SIGKILL);
    Ok(0)
}

/// Whether `signal` is one, or 0 for none: EIO otherwise.
fn signal_or_none(signal: u64) -> Result<u32, u64> {
    if signal <= u64::from(NSIG) { Ok(signal as u32) } else { Err(errno(EIO)) }
}

/// PTRACE_CONT, PTRACE_SYSCALL, and PTRACE_SINGLESTEP.
fn resume(pid: ProcessId, how: How, signal: u64) -> Result<u64, u64> {
    #[cfg(target_arch = "x86_64")]
    remember(pid)?;
    locked(|manager| {
        let from = sender(manager, pid)?;
        let row = stopped_row(manager, pid)?;
        let signal = signal_or_none(signal)?;
        row.trace.as_mut().ok_or(errno(ESRCH))?.resume(how, signal, from).map_err(refused)?;
        row.note_trace();
        Ok(row.main_thread.as_ref().map(|thread| thread.id))
    })
    .map(wake)
}

impl TraceEnded {
    pub(crate) fn settle(self) {
        drop(self.trace);
        if let Some(thread) = self.signal_wake {
            crate::task::scheduler::wake_for_signal(thread, true);
        }
        if let Some(told) = self.told {
            crate::task::process_task::wake_group_parent(told, self.pid);
        }
        for waiters in self.waiters {
            crate::task::process_task::wake_child_waiters(waiters, self.pid);
        }
        if let Some(thread) = self.thread {
            crate::task::scheduler::wake_for_signal(thread, true);
        }
    }
}

/// PTRACE_DETACH.
fn detach(pid: ProcessId, signal: u64) -> Result<u64, u64> {
    let ended = locked(|manager| {
        let from = sender(manager, pid)?;
        stopped_row(manager, pid)?;
        manager.end_trace(pid, TraceEnd::LetGo(signal_or_none(signal)?, from)).ok_or(errno(ESRCH))
    })?;
    ended.settle();
    Ok(0)
}

/// One step of what the end of a thread leaves to do for ptrace: let go a
/// thread whose tracer has ended, which is killed if that was asked for
/// (PTRACE_O_EXITKILL), or tell the tracer of one that has ended. False when
/// there is neither. No lock is held.
pub(crate) fn release_one() -> bool {
    if !ptrace::any() {
        return false;
    }
    let abandoned = with_process_manager(|manager| {
        let (pid, options) = manager.abandoned_tracee()?;
        Some((pid, options & option::EXITKILL != 0, manager.end_trace(pid, TraceEnd::LetGo(0, (0, 0)))?))
    })
    .flatten();
    if let Some((pid, exit_kill, mut ended)) = abandoned {
        let kill = exit_kill && ended.thread.take().is_some();
        ended.settle();
        if kill {
            super::signal::signal_process_from_kernel(pid, SIGKILL);
        }
        return true;
    }
    let Some((pid, told)) = with_process_manager(|manager| manager.take_traced_end()).flatten() else {
        return false;
    };
    crate::task::process_task::wake_group_parent(told, pid);
    true
}

/// PTRACE_GET_SYSCALL_INFO: `struct ptrace_syscall_info`, as much of it as
/// there is room for. Returns how much there is.
fn syscall_info(pid: ProcessId, room: u64, at: u64) -> Result<u64, u64> {
    let (bytes, length) = at_stop(pid, |stop| {
        let mut bytes = [0u8; 88];
        let mut word = |at: usize, value: u64| bytes[at..at + 8].copy_from_slice(&value.to_ne_bytes());
        word(8, stop.registers[place::PC]);
        word(16, stop.registers[place::SP]);
        let mut entry = || {
            word(24, stop.call.number);
            for (n, &argument) in stop.call.args.iter().enumerate() {
                word(32 + 8 * n, argument);
            }
        };
        // Without PTRACE_O_TRACESYSGOOD the stop is a SIGTRAP like others.
        let good = stop.code & 0x80 != 0;
        let (op, length) = match stop.kind {
            Kind::Enter | Kind::Leave if !good => (0, 24),
            Kind::Enter => {
                entry();
                (1, 80)
            }
            Kind::Filter(data) => {
                entry();
                bytes[80..84].copy_from_slice(&data.to_ne_bytes());
                (3, 84)
            }
            Kind::Leave => {
                let value = stop.registers[place::RESULT];
                word(24, value);
                bytes[32] = u8::from((-4095..0).contains(&(value as i64)));
                (2, 33)
            }
            Kind::Event | Kind::Signal | Kind::Step | Kind::Group => (0, 24),
        };
        bytes[0] = op;
        bytes[4..8].copy_from_slice(&place::AUDIT_ARCH.to_ne_bytes());
        Ok((bytes, length))
    })?;
    let fits = length.min(room as usize);
    write_user_bytes(at, bytes.as_ptr(), fits)?;
    Ok(length as u64)
}

const NT_PRSTATUS: u64 = 1;
const NT_PRFPREG: u64 = 2;
const NT_ARM_TLS: u64 = 0x401;
#[cfg(target_arch = "aarch64")]
const NT_ARM_HW_BREAK: u64 = 0x402;
#[cfg(target_arch = "aarch64")]
const NT_ARM_HW_WATCH: u64 = 0x403;
#[cfg(target_arch = "aarch64")]
const NT_ARM_SYSTEM_CALL: u64 = 0x404;

fn set_registers(stop: &mut ptrace::Stop, registers: Registers) -> Result<u64, u64> {
    if !may_return_with(&registers) {
        return Err(errno(EIO));
    }
    stop.registers = registers;
    stop.changed = true;
    if matches!(stop.kind, Kind::Enter | Kind::Filter(_)) {
        // They are the call that is to run. On ARM64 x0 is the result's register
        // too, and Linux goes on showing the first argument as the call gave it.
        let first = stop.call.args[0];
        stop.call.args = arguments(&registers);
        if cfg!(target_arch = "aarch64") {
            stop.call.args[0] = first;
        }
        #[cfg(target_arch = "x86_64")]
        {
            stop.call.number = registers[place::NUMBER];
        }
    }
    Ok(0)
}

/// PTRACE_GETREGSET and PTRACE_SETREGSET (`set`): the register set `kind`, as
/// much of it as the `struct iovec` at `at` has room for. The iovec then says
/// how much that was.
fn register_set(pid: ProcessId, kind: u64, at: u64, set: bool) -> Result<u64, u64> {
    at_stop(pid, |_| Ok(()))?;
    let mut vector: IoVec = copy_from_user(at as *const IoVec)?;
    let (unit, size) = match kind {
        NT_PRSTATUS => (8, WORDS * 8),
        NT_PRFPREG => (if cfg!(target_arch = "x86_64") { 8 } else { 4 }, FLOAT_WORDS * 8),
        #[cfg(target_arch = "aarch64")]
        NT_ARM_TLS => (8, 8),
        #[cfg(target_arch = "aarch64")]
        NT_ARM_SYSTEM_CALL => (4, 4),
        #[cfg(target_arch = "aarch64")]
        NT_ARM_HW_BREAK | NT_ARM_HW_WATCH => (4, hardware::BYTES),
        _ => return Err(errno(EINVAL)),
    };
    if vector.iov_len % unit != 0 {
        return Err(errno(EINVAL));
    }
    let mut words = get_set(pid, kind)?;
    let length = size.min(vector.iov_len as usize);
    if set {
        read_user_bytes(words.as_mut_ptr().cast(), vector.iov_base, length)?;
        change_set(pid, kind, &words, length)?;
    } else {
        write_user_bytes(vector.iov_base, words.as_ptr().cast(), length)?;
    }
    vector.iov_len = length as u64;
    put(at, &vector)
}

/// Room for any register set.
type AnySet = [u64; FLOAT_WORDS];

/// The register set `kind` of `pid`, which is in a stop.
fn get_set(pid: ProcessId, kind: u64) -> Result<AnySet, u64> {
    let mut words = [0; FLOAT_WORDS];
    #[cfg(target_arch = "aarch64")]
    if let Some(kind) = hardware::kind(kind) {
        return locked(|manager| {
            hardware::read(kind, stopped_row(manager, pid)?.signals.thread.debug.all_slots(), &mut words);
            Ok(words)
        });
    }
    if matches!(kind, NT_PRFPREG | NT_ARM_TLS) {
        return own_of(pid, |own| if kind == NT_PRFPREG { own.float } else { words[0] = own.tls; words });
    }
    at_stop(pid, |stop| {
        if kind == NT_PRSTATUS {
            words[..WORDS].copy_from_slice(&stop.registers);
        } else {
            words[0] = u64::from(stop.call.number as u32);
        }
        Ok(words)
    })
}

/// Set it, from `words`, of which the first `length` bytes are the tracer's.
fn change_set(pid: ProcessId, kind: u64, words: &AnySet, _length: usize) -> Result<u64, u64> {
    #[cfg(target_arch = "aarch64")]
    if let Some(kind) = hardware::kind(kind) {
        let slots = hardware::asked(kind, words, _length)?;
        let room = Box::try_new(crate::signal::types::Slots::default()).map_err(|_| errno(ENOMEM))?;
        return locked(|manager| {
            stopped_row(manager, pid)?.signals.thread.debug.change_slots(room, |all| {
                slots.iter().enumerate().for_each(|(n, slot)| slot.iter().for_each(|&slot| all.set(kind, n, slot)));
            });
            Ok(0)
        });
    }
    if matches!(kind, NT_PRFPREG | NT_ARM_TLS) {
        return own_of(pid, |own| {
            if kind == NT_PRFPREG {
                own.float = *words;
            } else {
                own.tls = words[0];
            }
            own.changed = true;
            0
        });
    }
    at_stop(pid, |stop| {
        if kind == NT_PRSTATUS {
            let mut registers = [0; WORDS];
            registers.copy_from_slice(&words[..WORDS]);
            return set_registers(stop, registers);
        }
        stop.call.number = words[0] as u32 as i32 as i64 as u64;
        Ok(0)
    })
}

/// Run `f` with the registers of `pid`, in a stop, that are not in its frame.
fn own_of<T>(pid: ProcessId, f: impl FnOnce(&mut Own) -> T) -> Result<T, u64> {
    locked(|manager| {
        let trace = tracee(manager, pid)?.trace.as_mut().ok_or(errno(ESRCH))?;
        trace.stopped().map_err(refused)?;
        Ok(f(&mut trace.own))
    })
}

/// NT_ARM_HW_BREAK and NT_ARM_HW_WATCH: `struct user_hwdebug_state`, a word
/// with how many addresses the processor has and which version of them, a word
/// of nothing, and an address and a control word for each.
#[cfg(target_arch = "aarch64")]
mod hardware {
    use super::{debug, errno, AnySet, EINVAL, FLOAT_WORDS};
    use crate::process::ptrace::slots::{checked, Kind, Slots, ROOM};
    use alloc::vec::Vec;

    pub const BYTES: usize = 8 + 16 * ROOM;
    const _: () = assert!(BYTES <= 8 * FLOAT_WORDS);

    pub fn kind(set: u64) -> Option<Kind> {
        match set {
            super::NT_ARM_HW_BREAK => Some(Kind::Break),
            super::NT_ARM_HW_WATCH => Some(Kind::Watch),
            _ => None,
        }
    }

    pub fn read(kind: Kind, slots: Option<&Slots>, words: &mut AnySet) {
        words[0] = debug::slots_of(kind) as u64 | u64::from(debug::version()) << 8;
        for (n, words) in words[1..].chunks_exact_mut(2).take(ROOM).enumerate() {
            words.copy_from_slice(&slots.map_or([0; 2], |slots| slots.get(kind, n)));
        }
    }

    /// What the tracer asks for in the first `length` bytes: EINVAL for more
    /// than there is, or an address that no program is stopped at.
    pub fn asked(kind: Kind, words: &AnySet, length: usize) -> Result<Vec<Option<[u64; 2]>>, u64> {
        let mut slots = crate::ipc::sysv::state::try_vec(ROOM, None).map_err(errno)?;
        for (n, pair) in words[1..].chunks_exact(2).take(ROOM).enumerate() {
            if 8 + 16 * n + 12 > length {
                break;
            }
            let slot = checked(kind, pair[0], pair[1] as u32, crate::memory::layout::USER_STACK_REGION_END);
            let slot = slot.filter(|slot| n < debug::slots_of(kind) || slot[1] == 0).ok_or(errno(EINVAL))?;
            slots[n] = (n < debug::slots_of(kind)).then_some(slot);
        }
        Ok(slots)
    }
}

/// PTRACE_PEEKUSER and PTRACE_POKEUSER of x86-64: a word of `struct user`, of
/// which there are the general registers and the debug registers.
#[cfg(target_arch = "x86_64")]
fn user_word(pid: ProcessId, at: u64, to: Option<u64>) -> Result<u64, u64> {
    use crate::process::ptrace::watch;
    /// offsetof(struct user, u_debugreg), and the size of the whole, as the libc
    /// crate's ABI bindings have them.
    const DEBUG: usize = 848;
    const SIZE: usize = 912;
    let at = at as usize;
    if at % 8 != 0 || at >= SIZE {
        return Err(errno(EIO));
    }
    if at < WORDS * 8 {
        return at_stop(pid, |stop| {
            let Some(value) = to else { return Ok(stop.registers[at / 8]) };
            let mut registers = stop.registers;
            registers[at / 8] = value;
            set_registers(stop, registers)
        });
    }
    let Some(n) = at.checked_sub(DEBUG).map(|at| at / 8) else {
        return at_stop(pid, |_| if to.is_some() { Err(errno(EIO)) } else { Ok(0) });
    };
    let Some(value) = to else {
        return locked(|manager| {
            let row = stopped_row(manager, pid)?;
            Ok(match row.signals.thread.debug.all_slots() {
                Some(watch) => watch.get(n).unwrap_or(0),
                None => watch::Watch::default().get(n).unwrap_or(0),
            })
        });
    };
    let room = Box::try_new(watch::Watch::default()).map_err(|_| errno(ENOMEM))?;
    locked(|manager| {
        let row = stopped_row(manager, pid)?;
        let set = |all: &watch::Watch| all.set(n, value, crate::memory::layout::USER_STACK_REGION_END);
        row.signals.thread.debug.change_slots(room, set).map_err(|refused| match refused {
            watch::Refused::Missing => errno(EIO),
            watch::Refused::Wrong => errno(EINVAL),
        })?;
        row.note_trace();
        Ok(0)
    })
}

/// `pid` is about to go on: what is now at the addresses that its tracer watches
/// is what the program had there.
#[cfg(target_arch = "x86_64")]
fn remember(pid: ProcessId) -> Result<(), u64> {
    let thread = locked(|manager| {
        let thread = &stopped_row(manager, pid)?.signals.thread;
        Ok(thread.debug.slots().is_some().then(|| thread.clone()))
    })?;
    if let Some(thread) = thread {
        let space = memory_of(pid)?;
        if let Some(watch) = thread.debug.slots() {
            watch.remember(|at, bytes| {
                let first = (foreign::PAGE - at as usize % foreign::PAGE).min(bytes.len());
                let (head, tail) = bytes.split_at_mut(first);
                foreign::read_any(&space, at, head) && (tail.is_empty() || foreign::read_any(&space, at + first as u64, tail))
            });
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Memory
// ---------------------------------------------------------------------------

/// The memory of `pid`, a tracee of the caller's that is in a stop. A program
/// that it started since may not be the tracer's to read.
fn memory_of(pid: ProcessId) -> Result<Arc<AddressSpace>, u64> {
    locked(|manager| {
        let caller = caller(manager)?;
        stopped_row(manager, pid)?;
        if !manager.may_access(caller, pid, Access::Look) {
            return Err(errno(EIO));
        }
        stopped_row(manager, pid)?.address_space.clone().ok_or(errno(EIO))
    })
}

/// The word at `addr` in each page it is in: address, offset in the word, and
/// length.
fn word_spans(addr: u64) -> [Option<(u64, usize, usize)>; 2] {
    let first = (foreign::PAGE - addr as usize % foreign::PAGE).min(8);
    [Some((addr, 0, first)), addr.checked_add(first as u64).filter(|_| first < 8).map(|next| (next, first, 8 - first))]
}

fn peek(pid: ProcessId, addr: u64) -> Result<u64, u64> {
    let space = memory_of(pid)?;
    let mut word = [0u8; 8];
    for (at, from, length) in word_spans(addr).into_iter().flatten() {
        if !foreign::read_any(&space, at, &mut word[from..from + length]) {
            return Err(errno(EIO));
        }
    }
    Ok(u64::from_ne_bytes(word))
}

/// What process_vm_readv and process_vm_writev take: a process, the buffers
/// here and how many, the buffers there and how many, and flags, of which
/// there is none.
#[derive(Clone, Copy)]
pub struct Transfer {
    pub pid: u64,
    pub local: (u64, u64),
    pub remote: (u64, u64),
    pub flags: u64,
}

/// process_vm_readv(2), or process_vm_writev(2) with `write`: copy between the
/// caller's buffers and another process's, in the order of the vectors, as far
/// as both can be reached. The access mode check is an attach's, made in the
/// hold that takes hold of the memory.
pub fn sys_process_vm(t: Transfer, write: bool) -> SyscallResult {
    result(transfer(t, write))
}

fn transfer(t: Transfer, write: bool) -> Result<u64, u64> {
    if t.flags != 0 {
        return Err(errno(EINVAL));
    }
    let vectors = |(at, count): (u64, u64)| {
        if count == 0 {
            return Ok((Vec::new(), 0));
        }
        snapshot_vectors(at, count, |addr| copy_from_user(addr as *const IoVec))
    };
    let (local, room) = vectors(t.local)?;
    if room == 0 {
        return Ok(0);
    }
    let (remote, _) = vectors(t.remote)?;
    if remote.is_empty() {
        return Ok(0);
    }
    let pid = current_pid_ns().process(u64::from(t.pid as u32));
    let space = locked(|manager| {
        let caller = caller(manager)?;
        let row = manager.get_process(pid).filter(|row| !row.is_terminated()).ok_or(errno(ESRCH))?;
        if !manager.may_access(caller, pid, Access::Look) {
            return Err(errno(EPERM));
        }
        row.address_space.clone().ok_or(errno(ESRCH))
    })?;
    let mut page = crate::ipc::sysv::state::try_vec(foreign::PAGE, 0u8).map_err(errno)?;
    let mut here = Spans { vectors: &local, index: 0, at: 0 };
    let mut there = Spans { vectors: &remote, index: 0, at: 0 };
    let mut done = 0;
    while let (Some((to, room)), Some((from, left))) = (here.next(), there.next()) {
        if crate::syscall::fatal_signal_pending() {
            break;
        }
        // One page of theirs at a time.
        let length = room.min(left).min(foreign::PAGE as u64 - from % foreign::PAGE as u64) as usize;
        let bytes = &mut page[..length];
        let copied = if write {
            if read_user_bytes(bytes.as_mut_ptr(), to, length).is_ok() && foreign::write(&space, from, bytes) {
                length
            } else {
                0
            }
        } else if foreign::read(&space, from, bytes) {
            write_user_prefix(to, bytes.as_ptr(), length)
        } else {
            0
        };
        done += copied as u64;
        if copied < length {
            break;
        }
        here.at += length as u64;
        there.at += length as u64;
    }
    if done == 0 && there.next().is_some() { Err(errno(EFAULT)) } else { Ok(done) }
}

/// A walk over the bytes a vector names.
struct Spans<'a> {
    vectors: &'a [IoVec],
    index: usize,
    at: u64,
}

impl Spans<'_> {
    /// The address of the next byte, and how many follow it in its buffer.
    fn next(&mut self) -> Option<(u64, u64)> {
        loop {
            let vector = self.vectors.get(self.index)?;
            if self.at < vector.iov_len {
                return Some((vector.iov_base.checked_add(self.at)?, vector.iov_len - self.at));
            }
            self.index += 1;
            self.at = 0;
        }
    }
}
