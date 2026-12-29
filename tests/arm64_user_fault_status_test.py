"""How an ARM64 program ends when it jumps where it cannot run, and when delivery ends it.

Compiled on the host from the tree:
- `queue_el0_fault_signal` and `raise_el0_fault_signal` (exception.rs), which every fault from
  EL0 goes through;
- `sys_sigreturn_with_frame_aarch64` (signal.rs), whole, which every return of a handler goes
  through;
- the return's check of the PC, `resume_pc_is_user_dispatchable` (context_switch.rs) and, on an
  ARM64 host, its assembly twin `RESUME_PC_EL0_OK` (resume_pc_guard.inc);
- `deliver_on_syscall_return` (syscall_entry.rs) and `aarch64_user_work` (user_work.rs), which
  act on what signal delivery left.

Cases:
- a jump to a misaligned address, to a null pointer, or into the kernel's half, with the process
  table free or held by another CPU, and with no handler, one that exits, and one that puts the
  default action back and returns. The status is Linux's in each: SIGBUS for a misaligned address
  wherever it points, SIGSEGV otherwise, and the handler's own when it exits. The fault went back
  to EL0 to happen again when the table was held, and the check on that return, like the one
  after a handler, ended a misaligned jump by SIGSEGV and a null jump with its handler unrun. The
  system call that ends a handler refused each address in the kernel's half too, by SIGSEGV;
- a handler that returns to a stack pointer which a program can set itself, in the kernel's half: the
  system call refused it, and the program's next use of it is what gives the signal;
- a thread whose signal frame has no stack: neither return goes on to the switch decision, which
  another CPU's hold of the run queue can put off. The thread ran on in user mode then, and could
  exit with a status of its own.
"""
from pathlib import Path
import re
import unittest

from arm64_lean_return_test import item
from suite_collection_test import run_rust

ROOT = Path(__file__).resolve().parents[1]
ARM = 'kernel/src/arch_impl/aarch64/'


def read(rel):
    return (ROOT / rel).read_text(encoding='utf-8')


FAULTS = r'''
#![allow(dead_code)]
use std::cell::Cell;

const KERNEL: u64 = 0xFFFF_0000_0000_0000;
const HANDLER: u64 = 0x40_0000;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Action { Default, Exits, ReturnsOnce }

thread_local! {
    static ACTION: Cell<Action> = const { Cell::new(Action::Default) };
    /// How many more tries find the process table held by another CPU.
    static HELD: Cell<u32> = const { Cell::new(0) };
    static RAISED: Cell<bool> = const { Cell::new(false) };
    static UNMASKED: Cell<bool> = const { Cell::new(false) };
    static LEVEL: Cell<u32> = const { Cell::new(0) };
    static SP: Cell<u64> = const { Cell::new(0) };
    /// The PC and the stack pointer in the frame of the running handler.
    static SAVED: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
    static REFUSED: Cell<bool> = const { Cell::new(false) };
}

#[derive(Default)]
pub struct Aarch64ExceptionFrame { elr: u64, spsr: u64, @REGS@ }

mod log {
    macro_rules! quiet { ($($arg:tt)*) => { { let _ = format_args!($($arg)*); } } }
    pub(crate) use {quiet as debug, quiet as error};
}
mod arch_impl {
    pub mod aarch64 {
        pub mod exception_frame { pub use crate::Aarch64ExceptionFrame; }
        pub mod context_switch { pub fn resume_pc_is_user_dispatchable(pc: u64) -> bool { crate::resume_pc_is_user_dispatchable(pc) } }
        pub mod context {
            pub fn read_sp_el0() -> u64 { crate::SP.get() }
            pub unsafe fn write_sp_el0(sp: u64) { crate::SP.set(sp) }
        }
        pub mod fpsimd { pub fn restore(_: &crate::signal::types::FpsimdContext) {} }
    }
}
mod signal {
    #[path = "@ROOT@/kernel/src/signal/constants.rs"]
    pub mod constants;
    pub mod types {
        pub struct SigInfo;
        #[derive(Clone, Copy)]
        pub struct FpsimdContext { pub magic: u32, pub size: u32 }
        impl FpsimdContext { pub const MAGIC: u32 = 1; pub const SIZE: u32 = 8; }
        #[derive(Clone, Copy)]
        #[repr(align(16))]
        pub struct Reserved(pub [u32; 4]);
        #[derive(Clone, Copy)]
        pub struct Mcontext { pub regs: [u64; 31], pub sp: u64, pub pc: u64, pub pstate: u64, pub reserved: Reserved }
        #[derive(Clone, Copy)]
        pub struct Ucontext { pub uc_mcontext: Mcontext, pub uc_sigmask: u64, pub uc_stack: () }
        #[derive(Clone, Copy)]
        pub struct SignalFrame { pub uc: Ucontext }
    }
    pub mod delivery {
        pub fn raise_fault_signal(_: &mut crate::process::Row, _: u32, _: super::types::SigInfo) -> bool {
            crate::RAISED.set(true);
            crate::ACTION.get() != crate::Action::Default
        }
    }
    pub mod user_work {
        #[derive(PartialEq)]
        pub enum WorkEnd { Return, Abandon }
        pub fn continue_to_user_arm64(frame: &mut crate::Aarch64ExceptionFrame) -> WorkEnd {
            assert!(crate::RAISED.take(), "the handler's signal is pending");
            frame.elr = crate::HANDLER;
            WorkEnd::Return
        }
    }
}
mod process {
    pub struct Signals;
    impl Signals { pub fn set_blocked(&mut self, _: u64) {} }
    pub struct Row { pub signals: Signals }
    pub struct Manager(Row);
    impl Manager {
        pub fn route_pending_signals_to(&mut self, _: u64) {}
        pub fn find_process_by_thread_mut(&mut self, _: u64) -> Option<(u64, &mut Row)> { Some((1, &mut self.0)) }
    }
    pub struct Guard(Option<Manager>);
    impl std::ops::Deref for Guard { type Target = Option<Manager>; fn deref(&self) -> &Self::Target { &self.0 } }
    impl std::ops::DerefMut for Guard { fn deref_mut(&mut self) -> &mut Self::Target { &mut self.0 } }
    pub fn try_manager() -> Option<Guard> {
        let held = crate::HELD.get();
        crate::HELD.set(held.saturating_sub(1));
        (held == 0).then_some(Guard(Some(Manager(Row { signals: Signals }))))
    }
    /// Waits, which is allowed in task context alone.
    pub fn manager() -> Guard {
        assert!(crate::UNMASKED.get() && crate::LEVEL.get() == 1, "waited with interrupts masked");
        crate::HELD.set(0);
        Guard(Some(Manager(Row { signals: Signals })))
    }
}
mod task {
    pub mod scheduler { pub fn current_thread_id() -> Option<u64> { Some(7) } }
    pub mod park {
        pub struct Braked;
        impl Braked { pub fn new() -> Self { crate::LEVEL.set(crate::LEVEL.get() + 1); Braked } }
        impl Drop for Braked { fn drop(&mut self) { crate::LEVEL.set(crate::LEVEL.get() - 1) } }
    }
}
mod syscall { pub mod memory_common { pub fn get_current_thread_id() -> Option<u64> { Some(7) } } }
mod cpu {
    pub unsafe fn enable_interrupts() { crate::UNMASKED.set(true) }
    pub unsafe fn disable_interrupts() { crate::UNMASKED.set(false) }
}
mod exception {
    use super::Aarch64ExceptionFrame;
    fn abandon_el0_return(_: &mut Aarch64ExceptionFrame) { unreachable!() }
    @QUEUE@
    pub @RAISE@
}

@PREDICATE@

#[derive(Debug, PartialEq)]
pub enum SyscallResult { Ok(u64), Err(u64) }
fn copy_from_user(_: *const signal::types::SignalFrame) -> Result<signal::types::SignalFrame, u64> {
    use signal::types::*;
    let (pc, sp) = SAVED.get();
    let reserved = Reserved([FpsimdContext::MAGIC, FpsimdContext::SIZE, 0, 0]);
    let uc_mcontext = Mcontext { regs: [0; 31], sp, pc, pstate: 0, reserved };
    Ok(SignalFrame { uc: Ucontext { uc_mcontext, uc_sigmask: 0, uc_stack: () } })
}
/// The signal it raises ends the program before user mode, whatever its handlers.
fn force_sigreturn_segv(_: u64) { REFUSED.set(true) }
fn note_handler_return() {}
@PSTATE_MASK@
fn apply_frame_alt_stack(_: &mut process::Row, _: &(), _: u64) {}
@SIGRETURN@

/// The handler's return to `pc` with the stack pointer `sp`. False when it ends the program.
fn handler_returns(frame: &mut Aarch64ExceptionFrame, pc: u64, sp: u64) -> bool {
    SAVED.set((pc, sp));
    // A system call's context: it may wait, and it holds its CPU.
    UNMASKED.set(true);
    LEVEL.set(1);
    let result = sys_sigreturn_with_frame_aarch64(frame);
    UNMASKED.set(false);
    LEVEL.set(0);
    let refused = REFUSED.take();
    assert_eq!(result, if refused { SyscallResult::Err(14) } else { SyscallResult::Ok(0) });
    assert!(refused || (frame.elr, SP.get()) == (pc, sp));
    !refused
}

#[cfg(target_arch = "aarch64")]
std::arch::global_asm!(
    ".equ KERNEL_VIRT_BASE, 0xFFFF000000000000",
    include_str!("@ROOT@/kernel/src/arch_impl/aarch64/resume_pc_guard.inc"),
    ".globl _pc_admitted", ".globl pc_admitted", ".p2align 2",
    "_pc_admitted:", "pc_admitted:",
    "RESUME_PC_EL0_OK x0, x1, 1f",
    "mov x0, #0", "ret",
    "1: mov x0, #1", "ret",
);
#[cfg(target_arch = "aarch64")]
extern "C" { fn pc_admitted(pc: u64) -> u64; }

/// The check that each return to EL0 makes.
fn admitted(pc: u64) -> bool {
    let answer = resume_pc_is_user_dispatchable(pc);
    #[cfg(target_arch = "aarch64")]
    assert_eq!(unsafe { pc_admitted(pc) } == 1, answer, "the two spellings of the check, at {pc:#x}");
    answer
}

/// What waitpid gives for a program that jumps to `pc`: the signal, or 256 times the exit status.
fn status(pc: u64, action: Action, held: u32) -> u32 {
    use signal::constants::{SIGBUS, SIGSEGV};
    ACTION.set(action);
    HELD.set(held);
    let mut frame = Aarch64ExceptionFrame { elr: pc, ..Default::default() };
    for _ in 0..8 {
        // The fetch at EL0: the alignment of the address is checked before its translation.
        let sig = if pc % 4 != 0 { SIGBUS } else { SIGSEGV };
        if !exception::raise_el0_fault_signal(&mut frame, sig, signal::types::SigInfo) {
            return sig;
        }
        assert!(!UNMASKED.get() && LEVEL.get() == 0, "the exception returns as it came");
        if frame.elr == HANDLER {
            assert!(admitted(HANDLER));
            if ACTION.get() == Action::Exits { return 42 << 8; }
            ACTION.set(Action::Default);
            if !handler_returns(&mut frame, pc, 0x7000_0000_0000) { return SIGSEGV; }
        }
        // `aarch64_resume_pc_refused_el0`
        if !admitted(frame.elr) { return SIGSEGV; }
    }
    panic!("the program neither ran nor ended");
}

#[test]
fn a_bad_jump_ends_as_on_linux() {
    let mut wrong = String::new();
    for (pc, sig) in [(0x40_1002, 7), (0x40_1001, 7), (2, 7), (KERNEL + 0x1002, 7), (!0, 7), (0, 11), (0x800, 11), (KERNEL, 11)] {
        for held in [0, 1, 3] {
            for (action, expected) in [(Action::Default, sig), (Action::Exits, 42 << 8), (Action::ReturnsOnce, sig)] {
                let got = status(pc, action, held);
                if got != expected {
                    wrong += &format!("jump to {pc:#x}, handler {action:?}, table held {held} times: status {got:#x}, not {expected:#x}\n");
                }
            }
        }
    }
    assert!(wrong.is_empty(), "\n{wrong}");
}

#[test]
fn a_handler_returns_to_any_stack_pointer() {
    // The third would be SIGBUS at its first use, and the last SIGSEGV.
    for sp in [0, 0x7000_0000_0008, KERNEL + 8, KERNEL] {
        assert!(handler_returns(&mut Aarch64ExceptionFrame::default(), 0x40_1000, sp), "{sp:#x}");
    }
}

#[test]
fn a_sound_address_is_admitted() {
    for pc in [0x1000, 0x40_1000, 0x7000_0000_0000, KERNEL - 4] { assert!(admitted(pc), "{pc:#x}"); }
}
'''

ENDED = r'''
#![allow(dead_code)]
use std::cell::Cell;

thread_local! { static LEVEL: Cell<i32> = const { Cell::new(0) }; }
pub struct Aarch64ExceptionFrame { spsr: u64 }
type Frame = Aarch64ExceptionFrame;

mod arch_impl { pub mod aarch64 { pub mod exception_frame { pub use crate::Aarch64ExceptionFrame; } } }
mod per_cpu_aarch64 { pub fn is_initialized() -> bool { true } }
mod per_cpu { pub fn preemption_hold() { crate::LEVEL.set(crate::LEVEL.get() + 1) } }
mod task { pub mod scheduler { pub fn set_resched_wanted() {} } }
mod signal {
    pub mod delivery {
        /// Gives up the level it is called with, and waits for the switch.
        pub fn abandon_syscall_return() -> ! {
            assert_eq!(crate::LEVEL.get(), 1, "the level that the wait gives up");
            std::panic::panic_any("kept in the kernel")
        }
    }
    pub mod user_work {
        #[derive(PartialEq)]
        pub enum WorkEnd { Return, Abandon }
        pub fn continue_to_user_arm64(_: &mut crate::Frame) -> WorkEnd { WorkEnd::Abandon }
        @IRQ@
    }
}
fn check_and_deliver_signals_aarch64(_: &mut Frame) -> signal::user_work::WorkEnd { signal::user_work::WorkEnd::Abandon }
@SYSCALL@

fn ends(level: i32, path: fn(&mut Frame)) {
    LEVEL.set(level);
    let end = std::panic::catch_unwind(|| path(&mut Frame { spsr: 0 }));
    let kept = end.err().and_then(|end| end.downcast_ref::<&str>().copied());
    assert_eq!(kept, Some("kept in the kernel"), "it went on to user mode");
}
#[test]
fn after_a_system_call() { ends(1, deliver_on_syscall_return) }
#[test]
fn after_an_interrupt() { ends(0, |frame| signal::user_work::aarch64_user_work(frame)) }
'''


class UserFaultStatus(unittest.TestCase):
    def test_a_bad_jump_ends_as_on_linux(self):
        exception = read(ARM + 'exception.rs')
        predicate = item(read(ARM + 'context_switch.rs'), 'pub(crate) fn resume_pc_is_user_dispatchable(')
        run_rust(self, FAULTS.replace('@ROOT@', str(ROOT))
                 .replace('@QUEUE@', item(exception, 'fn queue_el0_fault_signal('))
                 .replace('@RAISE@', item(exception, 'fn raise_el0_fault_signal('))
                 .replace('@REGS@', ', '.join(f'x{n}: u64' for n in range(31)))
                 .replace('@SIGRETURN@', item(read('kernel/src/syscall/signal.rs'), 'pub fn sys_sigreturn_with_frame_aarch64('))
                 .replace('@PSTATE_MASK@', next(line for line in read('kernel/src/syscall/signal.rs').splitlines()
                                                if line.startswith('pub const USER_PSTATE_MASK')))
                 .replace('@PREDICATE@', predicate))

    def test_a_thread_that_delivery_ended_stays_in_the_kernel(self):
        entry = read(ARM + 'syscall_entry.rs')
        # Each syscall return delivers through the one function that acts on the answer.
        self.assertEqual(len(re.findall(r'\bcheck_and_deliver_signals_aarch64\(frame\)', entry)), 1)
        self.assertEqual(entry.count('    deliver_on_syscall_return(frame);\n'), 3)
        # The model's wait ends by unwinding, which a C function may not.
        irq = item(read('kernel/src/signal/user_work.rs'), 'pub extern "C" fn aarch64_user_work(').replace('extern "C" ', '')
        run_rust(self, ENDED.replace('@SYSCALL@', item(entry, 'fn deliver_on_syscall_return(')).replace('@IRQ@', irq))


if __name__ == '__main__':
    unittest.main()
