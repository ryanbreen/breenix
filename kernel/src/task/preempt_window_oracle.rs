//! S1 fix 3's interleaving test (docs/plans/phase3-gap-plan-20261201.md
//! section 23.7(2)): an interrupt taken inside a preempt-count window, a
//! switch, and the thread's resumption on another CPU, driven through the
//! production IRQ path.
//!
//! A thread T, pinned to CPU A, masks DAIF, moves its pin to CPU B, leaves
//! `SGI_RESCHEDULE` pending on A, loads the registers the routine's first k
//! instructions would have left, writes `ELR_EL1` (the boundary) and
//! `SPSR_EL1` (EL1h, interrupts enabled), and branches to the vector slot of
//! the signal the SGI is pending as: `curr_el_spx_irq` for IRQ, or
//! `curr_el_spx_fiq` for FIQ, which is how a platform that puts its GIC
//! interrupts in Group 0 delivers it (VMware Fusion; see `cpu.rs`). That is what
//! the CPU does when it takes that exception at the boundary (Arm ARM D1:
//! entry writes ELR and SPSR and masks DAIF). From there the code is the kernel's own: `irq_handler`, `handle_irq`
//! and any rewind in it, the guard-mask switch decision, the switch's save of
//! the frame's ELR and T's resumption on B at that address.
//!
//! Partners, ordered by flags and not by timing:
//! - U, pinned to A, takes depth 1 once T has left A and holds it until T has
//!   its result, so A's word differs from T's depth while T could read or
//!   write it. U reads its own count before releasing; anything but 1 means
//!   T wrote A's word. A hold that times out before T has its result fails
//!   the case, because A's word was released while T could still read it.
//! - U is also the first thread to run on A after T leaves it, so before it
//!   takes depth 1 it reads the ELR the switch saved for T. A migrating case
//!   passes only if that ELR lies between the boundary's window start and the
//!   boundary and T had not yet returned to the landing when U read it
//!   (`preempt_window_witness`): T was switched out by the injected
//!   interrupt, not by a later one after the window had already run on A,
//!   such as one in a `context_count()` T calls after the landing, which is
//!   rewound to the same window start (#3568). The switch decision may give
//!   up a pending reschedule when A's dispatch lock is busy, so an injection
//!   that was not switched, and whose values held, is reported as deferred
//!   and the boundary is injected again with new threads. A boundary with no
//!   switched injection in `ATTEMPTS` tries fails the case.
//! - V, pinned to B, holds B at depth 1 from before the injection until U
//!   holds, so T cannot resume on B before A's word is U's.
//!
//! Cases (section 23.7(2)):
//! - R1: `context_count()` from depth 0, interrupted before its commit
//!   (`ldr`). It must return 0 on B.
//! - U1: `preemption_hold` from depth 0, interrupted at the routine's entry
//!   and at each window boundary. T's count on B must be 1.
//! - U2: `preemption_hold` from depth 0, interrupted after its commit. The
//!   guard mask must refuse the switch: T stays on A with count exactly 1.
//! - U3: `preemption_release` from depth 1, interrupted after its commit. T must
//!   resume on B with count 0, and the routine must return the old value 1.
//! - R2 (DEV-278): the current-thread read `breenix_current_thread_read`
//!   from depth 0, interrupted before its commit (`ldr`). It must return T's
//!   own thread pointer on B; CPU A's pointer, U's, is the wrong thread.
//!
//! The update window's interior boundaries exist only where the kernel has
//! an update routine (`percpu::preempt_update_window`). Where updates mask
//! instead, U1 to U3 run at the entry of `preemption_hold` and after the
//! update returns, the only boundaries an interrupt can take there.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::arch_impl::aarch64::percpu::{
    current_thread_read_window, percpu_base, preempt_read_window, preempt_update_window,
};
use crate::task::preempt_window_witness::{switched_back, Read};
use crate::test_framework::registry::TestResult;

const CPU_A: usize = 1;
const CPU_B: usize = 2;
/// Bound on each flag wait; a wait that runs out fails the case.
const WAIT_NS: u64 = 2_000_000_000;
/// SPSR for an EL1h context with D, A, I and F clear.
const SPSR_EL1H_UNMASKED: u64 = 0x5;
/// `curr_el_spx_irq`'s offset in the vector table (Arm ARM D1, the vector
/// table: current EL with SP_ELx, IRQ).
const VECTOR_CURR_EL_SPX_IRQ: u64 = 0x280;
/// `curr_el_spx_fiq`'s offset in the same table (current EL with SP_ELx, FIQ).
const VECTOR_CURR_EL_SPX_FIQ: u64 = 0x300;
/// `ISR_EL1.I`: an IRQ is pending.
const ISR_I: u64 = 1 << 7;
/// `ISR_EL1.F`: an FIQ is pending.
const ISR_F: u64 = 1 << 6;

/// The register state the trampoline loads before it enters the vector.
#[repr(C)]
struct Injection {
    x0: u64,
    x1: u64,
    x9: u64,
    x10: u64,
    x11: u64,
    elr: u64,
    spsr: u64,
    /// x0 when the subject returned to the landing.
    result: u64,
    /// The vector slot's offset from `VBAR_EL1`.
    vector: u64,
}

core::arch::global_asm!(
    ".pushsection .text.preempt_window_oracle, \"ax\"",
    ".balign 4",
    ".global preempt_window_oracle_inject",
    ".global preempt_window_oracle_landing",
    ".type preempt_window_oracle_inject, %function",
    // x0 = &Injection. Entered with IRQ and FIQ masked.
    "preempt_window_oracle_inject:",
    "    stp x29, x30, [sp, #-32]!",
    "    mov x29, sp",
    "    str x19, [sp, #16]",
    "    mov x19, x0",
    "    ldr x9, [x19, #16]",
    "    ldr x10, [x19, #24]",
    "    ldr x11, [x19, #32]",
    "    ldr x2, [x19, #40]",
    "    msr elr_el1, x2",
    "    ldr x2, [x19, #48]",
    "    msr spsr_el1, x2",
    "    adr x30, preempt_window_oracle_landing",
    "    ldr x1, [x19, #8]",
    "    ldr x0, [x19, #0]",
    "    ldr x2, [x19, #64]",
    "    mrs x3, vbar_el1",
    "    add x2, x2, x3",
    "    msr daifset, #0xf",
    "    br x2",
    // The subject returns here, on whichever CPU T resumed. x19 and the
    // frame were restored by the exception return.
    "preempt_window_oracle_landing:",
    "    str x0, [x19, #56]",
    "    ldr x19, [sp, #16]",
    "    ldp x29, x30, [sp], #32",
    "    ret",
    ".size preempt_window_oracle_inject, . - preempt_window_oracle_inject",
    ".popsection",
);

extern "C" {
    fn preempt_window_oracle_inject(injection: *mut Injection);
    fn preempt_window_oracle_landing();
}

/// U1's entry boundary: the kernel's own `preemption_hold`, entered as a call.
extern "C" fn subject_preempt_disable() -> u32 {
    crate::per_cpu_aarch64::preemption_hold();
    0
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Case {
    R1,
    R2,
    U1,
    U2,
    U3,
}

impl Case {
    fn name(self) -> &'static str {
        match self {
            Case::R1 => "R1",
            Case::R2 => "R2",
            Case::U1 => "U1",
            Case::U2 => "U2",
            Case::U3 => "U3",
        }
    }

    /// Whether the case expects the interrupt to switch T to B.
    fn migrates(self) -> bool {
        self != Case::U2
    }
}

#[derive(Clone, Copy)]
enum Stage {
    /// Before instruction k of `breenix_preempt_read`.
    Read(u64),
    /// Before instruction k of `breenix_current_thread_read`.
    ThreadRead(u64),
    /// Before instruction k of `breenix_preempt_update` (k = 7 and 8 follow
    /// the commit).
    Update(u64),
    /// At the entry of `subject_preempt_disable`.
    Entry,
    /// After the update returned, at the landing.
    Returned,
}

#[derive(Clone, Copy)]
struct Boundary {
    case: Case,
    stage: Stage,
}

/// Instructions in `breenix_preempt_read` before its commit.
const READ_WINDOW_LEN: u64 = 2;
/// Instructions in `breenix_current_thread_read` before its commit.
const THREAD_READ_WINDOW_LEN: u64 = 2;
/// Instructions in `breenix_preempt_update` before its commit.
const UPDATE_WINDOW_LEN: u64 = 6;

// Flags shared by T, U and V for one injection.
static U_READY: AtomicBool = AtomicBool::new(false);
static U_HOLDING: AtomicBool = AtomicBool::new(false);
static V_HOLDING: AtomicBool = AtomicBool::new(false);
static INJECTED: AtomicBool = AtomicBool::new(false);
static T_DONE: AtomicBool = AtomicBool::new(false);
static U_SAW: AtomicU32 = AtomicU32::new(0);
static U_TIMED_OUT: AtomicBool = AtomicBool::new(false);
static V_TIMED_OUT: AtomicBool = AtomicBool::new(false);
/// T's thread id, published before `INJECTED`.
static T_TID: AtomicU64 = AtomicU64::new(0);
/// The ELR the switch saved for T when it left A, as U read it on arrival.
static T_SWITCHED_AT: AtomicU64 = AtomicU64::new(0);
/// Set by T once the injected window returned to the landing.
static T_RETURNED: AtomicBool = AtomicBool::new(false);
/// `T_RETURNED` as U read it, after the ELR.
static T_RETURNED_AT_READ: AtomicBool = AtomicBool::new(false);

// T's record for one injection.
static T_FAILED: AtomicU64 = AtomicU64::new(0);
static T_CPU: AtomicU64 = AtomicU64::new(0);
static T_COUNT: AtomicU32 = AtomicU32::new(0);
static T_RESULT: AtomicU64 = AtomicU64::new(0);
/// T's own thread pointer, read on A with interrupts masked.
static T_SELF: AtomicU64 = AtomicU64::new(0);

const T_OK: u64 = 0;
const T_NOT_ON_A: u64 = 1;
const T_PARTNERS_LATE: u64 = 2;
const T_PIN_REFUSED: u64 = 3;
const T_SGI_NOT_PENDING: u64 = 4;

fn now_ns() -> u64 {
    crate::arch_ticks_to_nanos(crate::arch_read_timestamp())
}

fn wait_until(deadline: u64, done: impl Fn() -> bool) -> bool {
    while !done() {
        if now_ns() >= deadline {
            return false;
        }
        crate::test_framework::registry::sleep_current_thread_ms(1);
    }
    true
}

fn spin_until(deadline: u64, mut done: impl FnMut() -> bool) -> bool {
    while !done() {
        if now_ns() >= deadline {
            return false;
        }
        core::hint::spin_loop();
    }
    true
}

/// The vector slot of the interrupt pending on this CPU: IRQ's when an IRQ is
/// pending, else FIQ's when an FIQ is. Neither pending gives no slot.
fn pending_vector() -> Option<u64> {
    let isr: u64;
    // SAFETY: reads a status register.
    unsafe {
        core::arch::asm!("mrs {}, isr_el1", out(reg) isr, options(nomem, nostack, preserves_flags));
    }
    if isr & ISR_I != 0 {
        Some(VECTOR_CURR_EL_SPX_IRQ)
    } else if isr & ISR_F != 0 {
        Some(VECTOR_CURR_EL_SPX_FIQ)
    } else {
        None
    }
}

/// The ELR the injection names for `stage`.
fn injected_elr(stage: Stage) -> u64 {
    match stage {
        Stage::Read(k) => preempt_read_window().0 + 4 * k,
        Stage::ThreadRead(k) => current_thread_read_window().0 + 4 * k,
        Stage::Update(k) => preempt_update_window().unwrap_or((0, 0)).0 + 4 * k,
        Stage::Entry => subject_preempt_disable as usize as u64,
        Stage::Returned => preempt_window_oracle_landing as usize as u64,
    }
}

/// The ELRs a switch at the injected interrupt can save for T: from the start
/// of the window that holds the boundary (where a rewind sends it) through
/// the boundary itself. A boundary outside a window has only itself.
fn switch_elr_range(stage: Stage) -> (u64, u64) {
    let elr = injected_elr(stage);
    match stage {
        Stage::Read(_) => (preempt_read_window().0, elr),
        Stage::ThreadRead(_) => (current_thread_read_window().0, elr),
        Stage::Update(k) if k <= UPDATE_WINDOW_LEN => {
            (preempt_update_window().unwrap_or((0, 0)).0, elr)
        }
        _ => (elr, elr),
    }
}

/// Load the registers, ELR and count a CPU would hold at `boundary`.
///
/// `base` is A's per-CPU base and `word` A's count, which is T's own, read
/// with interrupts masked. A boundary after the commit has already stored;
/// this stores for it.
fn prepare(boundary: Boundary, base: u64, word: u32, injection: &mut Injection) {
    let (add, keep) = match boundary.case {
        Case::U3 => (u32::MAX, u32::MAX),
        _ => (1u32, u32::MAX),
    };
    let new = (word & keep).wrapping_add(add);
    let store = |value: u32| {
        // SAFETY: A's own word, written by A with interrupts masked, as the
        // update's commit would have written it.
        unsafe { core::ptr::write_volatile((base + 32) as *mut u32, value) };
    };
    injection.spsr = SPSR_EL1H_UNMASKED;
    injection.elr = injected_elr(boundary.stage);
    match boundary.stage {
        Stage::Read(k) | Stage::ThreadRead(k) => {
            if k >= 1 {
                injection.x9 = base;
            }
        }
        Stage::Update(k) => {
            injection.x0 = add as u64;
            injection.x1 = keep as u64;
            if k >= 1 {
                injection.x9 = base;
            }
            if k >= 3 {
                injection.x9 = base + 32;
            }
            if k >= 4 {
                injection.x10 = word as u64;
            }
            if k >= 5 {
                injection.x11 = (word & keep) as u64;
            }
            if k >= 6 {
                injection.x11 = new as u64;
            }
            if k >= 7 {
                store(new);
            }
            if k >= 8 {
                injection.x0 = word as u64;
            }
        }
        Stage::Entry => {}
        Stage::Returned => {
            store(new);
            injection.x0 = word as u64;
        }
    }
}

/// T: one injection at `boundary`.
fn subject(boundary: Boundary) {
    let partners = boundary.case.migrates();
    T_FAILED.store(T_OK, Ordering::SeqCst);
    let finish = |code: u64| {
        T_FAILED.store(code, Ordering::SeqCst);
        T_DONE.store(true, Ordering::SeqCst);
    };
    if crate::task::scheduler::current_cpu() != CPU_A {
        return finish(T_NOT_ON_A);
    }
    let deadline = now_ns() + WAIT_NS;
    if partners
        && !wait_until(deadline, || U_READY.load(Ordering::SeqCst) && V_HOLDING.load(Ordering::SeqCst))
    {
        return finish(T_PARTNERS_LATE);
    }
    let Some(tid) = crate::task::scheduler::current_thread_id() else {
        return finish(T_NOT_ON_A);
    };
    if boundary.case == Case::U3 {
        crate::per_cpu_aarch64::preemption_hold();
    }

    // SAFETY: masks IRQ and FIQ; the exception return of the injected
    // interrupt restores SPSR's unmasked state.
    unsafe {
        core::arch::asm!("msr daifset, #3", options(nomem, nostack, preserves_flags));
    }
    crate::arch_impl::aarch64::irq_mask_account::opened();
    let restore = || {
        crate::arch_impl::aarch64::irq_mask_account::closing();
        // SAFETY: T ran with interrupts enabled before masking.
        unsafe { core::arch::asm!("msr daifclr, #3", options(nomem, nostack, preserves_flags)) };
        if boundary.case == Case::U3 {
            crate::per_cpu_aarch64::preemption_release();
        }
    };
    if crate::arch_impl::aarch64::cpu::cpu_id() as usize != CPU_A {
        restore();
        return finish(T_NOT_ON_A);
    }
    super::window_pin::PREEMPT.begin(tid, CPU_A, CPU_B);
    if !crate::task::scheduler::set_user_affinity(
        tid,
        Some(crate::task::thread::CpuPin::per_cpu_worker(CPU_B)),
    ) {
        restore();
        return finish(T_PIN_REFUSED);
    }
    crate::arch_impl::aarch64::gic::send_sgi(
        crate::arch_impl::aarch64::constants::SGI_RESCHEDULE as u8,
        CPU_A as u8,
    );
    // IRQ and FIQ stay masked, so a signal seen pending stays pending.
    let mut vector = None;
    if !spin_until(now_ns() + 50_000_000, || {
        vector = pending_vector();
        vector.is_some()
    }) {
        restore();
        return finish(T_SGI_NOT_PENDING);
    }
    let base = percpu_base();
    // SAFETY: A's word, read on A with interrupts masked.
    let word = unsafe { core::ptr::read_volatile((base + 32) as *const u32) };
    // SAFETY: A's current-thread pointer, T's own, read on A with interrupts
    // masked.
    T_SELF.store(unsafe { core::ptr::read_volatile((base + 8) as *const u64) }, Ordering::SeqCst);
    let mut injection = Injection {
        x0: 0,
        x1: 0,
        x9: 0,
        x10: 0,
        x11: 0,
        elr: 0,
        spsr: 0,
        result: 0,
        vector: vector.unwrap_or(VECTOR_CURR_EL_SPX_IRQ),
    };
    prepare(boundary, base, word, &mut injection);
    T_TID.store(tid, Ordering::SeqCst);
    INJECTED.store(true, Ordering::SeqCst);
    // SAFETY: the trampoline enters the IRQ vector with the state `prepare`
    // built and returns once the subject reaches the landing.
    unsafe { preempt_window_oracle_inject(&mut injection) };
    // First, before anything that can run a preempt-count window again.
    T_RETURNED.store(true, Ordering::SeqCst);

    // The whole register for R2's pointer; the count cases compare its low
    // 32 bits, the routines' and the subject's `w0`.
    T_RESULT.store(injection.result, Ordering::SeqCst);
    T_CPU.store(crate::task::scheduler::current_cpu() as u64, Ordering::SeqCst);
    T_COUNT.store(crate::per_cpu_aarch64::context_count(), Ordering::SeqCst);
    T_DONE.store(true, Ordering::SeqCst);
    if matches!(boundary.case, Case::U1 | Case::U2) {
        crate::per_cpu_aarch64::preemption_release();
    }
}

/// U: hold A at depth 1 once T has left it, until T has its result.
fn holder_a() {
    U_READY.store(true, Ordering::SeqCst);
    let deadline = now_ns() + 2 * WAIT_NS;
    while !INJECTED.load(Ordering::SeqCst) {
        if T_DONE.load(Ordering::SeqCst) || now_ns() >= deadline {
            return;
        }
        crate::test_framework::registry::sleep_current_thread_ms(1);
    }
    // U runs on A only once T has left it, and T cannot run again until U
    // holds (V keeps B), so T's saved ELR is the one its first switch off A
    // stored.
    let switched_at =
        crate::task::scheduler::with_thread_mut(T_TID.load(Ordering::SeqCst), |thread| {
            thread.context.elr_el1
        });
    T_SWITCHED_AT.store(switched_at.unwrap_or(u64::MAX), Ordering::SeqCst);
    // Read after the ELR: a T that had returned may have been switched out
    // again in a later window (`preempt_window_witness`).
    T_RETURNED_AT_READ.store(T_RETURNED.load(Ordering::SeqCst), Ordering::SeqCst);
    crate::per_cpu_aarch64::preemption_hold();
    U_HOLDING.store(true, Ordering::SeqCst);
    let held = spin_until(now_ns() + WAIT_NS, || T_DONE.load(Ordering::SeqCst));
    U_TIMED_OUT.store(!held, Ordering::SeqCst);
    U_SAW.store(crate::per_cpu_aarch64::context_count(), Ordering::SeqCst);
    crate::per_cpu_aarch64::preemption_release();
}

/// V: keep T off B until U holds A.
fn holder_b() {
    crate::per_cpu_aarch64::preemption_hold();
    V_HOLDING.store(true, Ordering::SeqCst);
    let held = spin_until(now_ns() + WAIT_NS, || {
        U_HOLDING.load(Ordering::SeqCst) || T_DONE.load(Ordering::SeqCst)
    });
    V_TIMED_OUT.store(!held, Ordering::SeqCst);
    crate::per_cpu_aarch64::preemption_release();
}

fn stage_text(stage: Stage) -> (&'static str, u64) {
    match stage {
        Stage::Read(k) => ("read", k),
        Stage::ThreadRead(k) => ("thread_read", k),
        Stage::Update(k) => ("update", k),
        Stage::Entry => ("entry", 0),
        Stage::Returned => ("returned", 0),
    }
}

/// How one injection ended when no check failed.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// The case exercised its boundary and its checks held.
    Exercised,
    /// The injected interrupt did not switch T off A, and T's values held.
    /// The switch decision may give up a pending reschedule when this CPU's
    /// dispatch lock is busy (`check_need_resched_and_switch_arm64`,
    /// `Dispatch::try_local`), so the boundary was not exercised and is
    /// injected again.
    Deferred,
}

/// Injections per boundary. A boundary that is still unexercised after them
/// fails.
const ATTEMPTS: u32 = 5;

/// Run one injection and judge it. `Err` names the first failed check.
fn run_one(boundary: Boundary, attempt: u32) -> Result<Outcome, &'static str> {
    use crate::task::kthread::{kthread_join, kthread_run_on_cpu};

    for flag in [
        &U_READY,
        &U_HOLDING,
        &V_HOLDING,
        &INJECTED,
        &T_DONE,
        &U_TIMED_OUT,
        &V_TIMED_OUT,
        &T_RETURNED,
        &T_RETURNED_AT_READ,
    ] {
        flag.store(false, Ordering::SeqCst);
    }
    U_SAW.store(u32::MAX, Ordering::SeqCst);
    T_TID.store(0, Ordering::SeqCst);
    T_SWITCHED_AT.store(u64::MAX, Ordering::SeqCst);
    T_CPU.store(u64::MAX, Ordering::SeqCst);
    T_COUNT.store(u32::MAX, Ordering::SeqCst);
    T_RESULT.store(u64::MAX, Ordering::SeqCst);
    T_SELF.store(0, Ordering::SeqCst);
    let underflows = crate::per_cpu_aarch64::preempt_underflow_count();

    // V starts last: once it holds B, a coordinator that happens to run on B
    // would not run again until V lets go, so V is the last thread started.
    let partners = boundary.case.migrates();
    let u = if partners {
        Some(kthread_run_on_cpu(holder_a, "pwo_hold_a", CPU_A).map_err(|_| "could not start U")?)
    } else {
        None
    };
    let t = kthread_run_on_cpu(move || subject(boundary), "pwo_subject", CPU_A)
        .map_err(|_| "could not start T")?;
    let v = if partners {
        Some(kthread_run_on_cpu(holder_b, "pwo_hold_b", CPU_B).map_err(|_| "could not start V")?)
    } else {
        None
    };
    kthread_join(&t).map_err(|_| "could not join T")?;
    super::window_pin::PREEMPT.end();
    if let Some(u) = u {
        kthread_join(&u).map_err(|_| "could not join U")?;
    }
    if let Some(v) = v {
        kthread_join(&v).map_err(|_| "could not join V")?;
    }

    let failed = T_FAILED.load(Ordering::SeqCst);
    let cpu = T_CPU.load(Ordering::SeqCst);
    let count = T_COUNT.load(Ordering::SeqCst);
    let result64 = T_RESULT.load(Ordering::SeqCst);
    let result = result64 as u32;
    let own_thread = result64 != 0 && result64 == T_SELF.load(Ordering::SeqCst);
    let u_saw = U_SAW.load(Ordering::SeqCst);
    let underflowed = crate::per_cpu_aarch64::preempt_underflow_count() != underflows;
    let read = Read {
        elr: T_SWITCHED_AT.load(Ordering::SeqCst),
        returned: T_RETURNED_AT_READ.load(Ordering::SeqCst),
    };
    let (switch_lo, switch_hi) = switch_elr_range(boundary.stage);
    // Instructions between the saved ELR and the boundary (a rewind shows as
    // the boundary's k), when the save is the injection's switch.
    let distance = switched_back(read, switch_lo, switch_hi);
    let switched_at_injection = distance.is_some();
    let switched_back: i64 = distance.map_or(-1, |instructions| instructions as i64);
    let (stage, k) = stage_text(boundary.stage);
    let deferred = partners && !switched_at_injection;

    let verdict: Result<(), &'static str> = (|| {
        match failed {
            T_OK => {}
            T_NOT_ON_A => return Err("T did not start on CPU A: the case did not reach its boundary"),
            T_PARTNERS_LATE => return Err("U and V did not reach their posts: the case did not reach its boundary"),
            T_PIN_REFUSED => return Err("T's pin could not move to CPU B"),
            _ => return Err("SGI_RESCHEDULE never became pending on CPU A: no interrupt was injected"),
        }
        if partners && U_TIMED_OUT.load(Ordering::SeqCst) {
            return Err("U's hold on CPU A timed out before T had its result: A's word was released while T could read it");
        }
        // A deferred injection leaves T wherever later switches put it; its
        // values are still judged below.
        let expected_cpu = if boundary.case.migrates() { CPU_B } else { CPU_A };
        if !deferred && cpu != expected_cpu as u64 {
            return Err(if boundary.case.migrates() {
                "T did not resume on CPU B: the injected interrupt did not switch it out"
            } else {
                "T left CPU A: the interrupt switched a thread out after its depth was committed"
            });
        }
        if partners && V_TIMED_OUT.load(Ordering::SeqCst) {
            return Err("U never held CPU A: T resumed with A's word still its own");
        }
        if partners && u_saw != 1 {
            return Err("CPU A's word is not U's depth: T's resumed window wrote the CPU it left");
        }
        if underflowed {
            return Err("a preempt_enable underflowed during the case");
        }
        match boundary.case {
            Case::R1 if result != 0 => {
                Err("R1: the read did not return T's depth 0 (on CPU B, a nonzero result is CPU A's word)")
            }
            Case::R2 if !own_thread => Err(
                "R2: the current-thread read did not return T (on CPU B, another pointer is CPU A's current thread)",
            ),
            Case::U1 if count != 1 => Err("U1: T's count is not 1 after preempt_disable"),
            Case::U2 if count != 1 => {
                Err("U2: T's count is not exactly 1: the update ran again after its commit")
            }
            Case::U2 if result != 0 && !matches!(boundary.stage, Stage::Entry) => {
                Err("U2: the update did not return the old count 0")
            }
            Case::U3 if count != 0 => Err("U3: T's count is not 0 after preempt_enable"),
            Case::U3 if result != 1 => Err("U3: the update did not return the old count 1"),
            _ => Ok(()),
        }
    })();

    crate::serial_println!(
        "[PREEMPT_WINDOW:case={}:at={}:{}:attempt={}:cpu={}:count={}:result={}:thread={}:u_saw={}:switched_back={}:returned_at_read={}:verdict={}]",
        boundary.case.name(),
        stage,
        k,
        attempt,
        cpu,
        count,
        result,
        match (boundary.case, own_thread) {
            (Case::R2, true) => "own",
            (Case::R2, false) => "other",
            _ => "-",
        },
        u_saw,
        switched_back,
        read.returned as u8,
        match (verdict, deferred) {
            (Err(_), _) => "FAIL",
            (Ok(()), true) => "deferred",
            (Ok(()), false) => "pass",
        },
    );
    verdict.map(|()| if deferred { Outcome::Deferred } else { Outcome::Exercised })
}

/// The boundaries this kernel has for each case.
fn boundaries() -> impl Iterator<Item = Boundary> {
    let update = preempt_update_window().is_some();
    let read = (1..=READ_WINDOW_LEN).map(|k| Boundary { case: Case::R1, stage: Stage::Read(k) });
    let thread_read =
        (1..=THREAD_READ_WINDOW_LEN).map(|k| Boundary { case: Case::R2, stage: Stage::ThreadRead(k) });
    let u1_entry = core::iter::once(Boundary { case: Case::U1, stage: Stage::Entry });
    let u1_window = (0..=UPDATE_WINDOW_LEN)
        .filter(move |_| update)
        .map(|k| Boundary { case: Case::U1, stage: Stage::Update(k) });
    let after = [Case::U2, Case::U3].into_iter().flat_map(move |case| {
        core::iter::once(Boundary { case, stage: Stage::Returned }).chain(
            (UPDATE_WINDOW_LEN + 1..=UPDATE_WINDOW_LEN + 2)
                .filter(move |_| update)
                .map(move |k| Boundary { case, stage: Stage::Update(k) }),
        )
    });
    read.chain(thread_read).chain(u1_entry).chain(u1_window).chain(after)
}

/// The registry entry: the boundaries `boundaries()` lists, each injected
/// with its own threads.
pub fn run() -> TestResult {
    if crate::task::scheduler::online_cpus() <= CPU_B {
        return TestResult::Fail("preempt_window_oracle needs CPUs 1 and 2 online");
    }
    let (read_start, read_commit) = preempt_read_window();
    if read_commit != read_start + 4 * READ_WINDOW_LEN {
        return TestResult::Fail("breenix_preempt_read's window is not the modeled instruction list");
    }
    let (thread_start, thread_commit) = current_thread_read_window();
    if thread_commit != thread_start + 4 * THREAD_READ_WINDOW_LEN {
        return TestResult::Fail("breenix_current_thread_read's window is not the modeled instruction list");
    }
    if let Some((start, commit)) = preempt_update_window() {
        if commit != start + 4 * UPDATE_WINDOW_LEN {
            return TestResult::Fail("breenix_preempt_update's window is not the modeled instruction list");
        }
    }
    let mut first = None;
    for boundary in boundaries() {
        let mut exercised = false;
        for attempt in 1..=ATTEMPTS {
            match run_one(boundary, attempt) {
                Ok(Outcome::Exercised) => {
                    exercised = true;
                    break;
                }
                Ok(Outcome::Deferred) => {}
                Err(failure) => {
                    first.get_or_insert(failure);
                    exercised = true;
                    break;
                }
            }
        }
        if !exercised {
            first.get_or_insert(
                "the injected interrupt never switched T off CPU A at one boundary: the case did not exercise it",
            );
        }
    }
    let (refused, held, delivered) = super::window_pin::PREEMPT.counts();
    crate::serial_println!(
        "[WINDOW_PIN:preempt:migration_refused={}:held={}:delivered={}]",
        refused, held, delivered
    );
    match first {
        Some(failure) => TestResult::Fail(failure),
        None => TestResult::Pass,
    }
}
