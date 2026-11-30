//! Fixed points for the E2.9 synchronous-exception return kernel tests
//! (docs/plans/e2-sleepable-contexts.md, the E2.9 section): the effect under
//! test is the sync epilogue in `boot.S` and the hardware's `eret`, so the
//! tests take a real EL1 synchronous exception and return through it.
//!
//! A kernel test thread has no user address space to take a user-copy fault
//! in, so the exception is a `brk` with one of the immediates below, which
//! the testing kernel's BRK arm hands to [`on_brk`]. The epilogue it returns
//! through is the one a user-copy fault returns through.
//!
//! * [`PARK`]: what a fault that sleeps does to the epilogue. The probe
//!   unmasks interrupts as the fault path does, then points this CPU's
//!   `user_rsp_scratch` at a decoy stack, as an IRQ nested after the unmask
//!   writes that slot, then parks until the test releases it. The thread may
//!   be resumed on another CPU, whose slot names someone else's stack.
//! * [`MASKED`]: the exception is taken with DAIF.I and DAIF.F set, and the
//!   probe returns at once.
use crate::task::park::{self, WaitEnd, WaitMode};
use crate::task::waitqueue::WaitQueueHead;
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

/// The `brk` immediate of the sleeping case.
pub(crate) const PARK: u32 = 0xE29;
/// The `brk` immediate of the masked case.
pub(crate) const MASKED: u32 = 0xE2A;

static QUEUE: WaitQueueHead = WaitQueueHead::new();
static PARKED: AtomicBool = AtomicBool::new(false);
static RELEASE: AtomicBool = AtomicBool::new(false);
/// 0 not ended, 1 woken or condition, 2 another end, 3 refused.
static ENDED: AtomicU8 = AtomicU8::new(0);

/// The stack a misdirected return would land on: zeroed, 16-byte aligned.
#[repr(C, align(16))]
struct Decoy([u8; 4096]);
static mut DECOY: Decoy = Decoy([0; 4096]);

fn decoy_top() -> u64 {
    // Only the address is taken.
    core::ptr::addr_of_mut!(DECOY) as u64 + 4096
}

/// The testing kernel's BRK arm for an EL1 `brk #imm`: true when `imm` is
/// one of this probe's and the exception is handled (the `brk` stepped over).
pub(crate) fn on_brk(frame: &mut super::exception_frame::Aarch64ExceptionFrame, imm: u32) -> bool {
    match imm {
        PARK => {
            let unmask = frame.spsr & (1 << 7) == 0;
            if unmask {
                // SAFETY: the interrupted context had interrupts enabled.
                unsafe { super::cpu::enable_interrupts() };
            }
            // SAFETY: as an IRQ taken here would: its entry writes this slot.
            unsafe { super::percpu::Aarch64PerCpu::set_user_rsp_scratch(decoy_top()) };
            PARKED.store(true, Ordering::SeqCst);
            let end = park::wait(&QUEUE, || RELEASE.load(Ordering::SeqCst), None, WaitMode::Uninterruptible);
            ENDED.store(
                match end {
                    Ok(WaitEnd::Woken | WaitEnd::Condition) => 1,
                    Ok(_) => 2,
                    Err(_) => 3,
                },
                Ordering::SeqCst,
            );
            if unmask {
                // SAFETY: the epilogue restores the frame's DAIF.
                unsafe { super::cpu::disable_interrupts() };
            }
            frame.elr += 4;
            true
        }
        MASKED => {
            frame.elr += 4;
            true
        }
        _ => false,
    }
}

fn read_sp() -> u64 {
    let sp: u64;
    // SAFETY: reads the stack pointer.
    unsafe { core::arch::asm!("mov {}, sp", out(reg) sp, options(nomem, nostack)) };
    sp
}

/// The sleeping case's thread: locals on its stack across the exception.
/// 0 not run, 1 intact, 2 SP moved, 3 a local changed.
static RESUMED: AtomicU8 = AtomicU8::new(0);

fn park_body() {
    let canary = core::hint::black_box([0x5EED_0E29_u64, 0xA5A5_5A5A, 0x0123_4567_89AB_CDEF, 0xE29]);
    let before = read_sp();
    // SAFETY: the testing kernel's BRK arm returns past this instruction.
    unsafe { core::arch::asm!("brk #0xE29", options(nostack)) };
    let after = read_sp();
    let intact = core::hint::black_box(canary) == [0x5EED_0E29_u64, 0xA5A5_5A5A, 0x0123_4567_89AB_CDEF, 0xE29];
    RESUMED.store(
        if after != before {
            2
        } else if !intact {
            3
        } else {
            1
        },
        Ordering::SeqCst,
    );
}

/// An EL1 synchronous exception whose handler unmasked, had this CPU's
/// `user_rsp_scratch` overwritten and slept resumes on its own stack with
/// its locals intact. On the pre-E2.9 epilogue the return loads SP from
/// that slot and lands on the decoy.
pub fn slept_el1_exception_resumes_on_its_own_stack() -> crate::test_framework::registry::TestResult {
    use crate::test_framework::registry::TestResult;
    PARKED.store(false, Ordering::SeqCst);
    RELEASE.store(false, Ordering::SeqCst);
    ENDED.store(0, Ordering::SeqCst);
    RESUMED.store(0, Ordering::SeqCst);
    let handle = match crate::task::kthread::kthread_run(park_body, "e29_sync_return") {
        Ok(handle) => handle,
        Err(_) => return TestResult::Fail("could not start the probe thread"),
    };
    let deadline = now_ns().saturating_add(2_000_000_000);
    while !PARKED.load(Ordering::SeqCst) && now_ns() < deadline {
        crate::task::scheduler::yield_current();
    }
    let parked = PARKED.load(Ordering::SeqCst);
    RELEASE.store(true, Ordering::SeqCst);
    QUEUE.wake_up();
    if crate::task::kthread::kthread_join(&handle).is_err() {
        return TestResult::Fail("could not join the probe thread");
    }
    if !parked {
        return TestResult::Fail("the probe's exception did not reach its park");
    }
    match (ENDED.load(Ordering::SeqCst), RESUMED.load(Ordering::SeqCst)) {
        (3, _) => TestResult::Fail("the probe's park was refused: the exception was not sleepable"),
        (_, 1) => TestResult::Pass,
        (_, 2) => TestResult::Fail("the exception returned with a different SP: it took the per-CPU slot"),
        (_, 3) => TestResult::Fail("a local changed across the exception: it resumed on another stack"),
        _ => TestResult::Fail("the probe thread did not resume after the exception"),
    }
}

/// An EL1 synchronous exception taken with DAIF.I and DAIF.F set returns
/// with them set. The pre-E2.9 epilogue's one return sequence clears both.
pub fn masked_el1_exception_returns_masked() -> crate::test_framework::registry::TestResult {
    use crate::test_framework::registry::TestResult;
    let daif: u64;
    // SAFETY: masks this CPU for the exception and its return only, then
    // restores the state it found.
    unsafe {
        let was_enabled = crate::arch_interrupts_enabled();
        super::cpu::disable_interrupts();
        core::arch::asm!("brk #0xE2A", options(nostack));
        core::arch::asm!("mrs {}, daif", out(reg) daif, options(nomem, nostack));
        if was_enabled {
            super::cpu::enable_interrupts();
        }
    }
    if daif & (1 << 7) == 0 || daif & (1 << 6) == 0 {
        return TestResult::Fail("the exception return cleared DAIF.I or DAIF.F of a masked context");
    }
    TestResult::Pass
}

fn now_ns() -> u64 {
    let (secs, nanos) = crate::time::get_monotonic_time_ns();
    (secs as u64).saturating_mul(1_000_000_000).saturating_add(nanos as u64)
}
