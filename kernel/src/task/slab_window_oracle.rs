//! The slab magazine hit's interleaving test (docs/plans/
//! phase3-gap-plan-20261201.md section 24.7(2)), driven through the
//! production IRQ path on a private fixture cache (`memory/slab_fixture.rs`)
//! that runs the kernel's own take and give code.
//!
//! Latency order. A thread T on CPU A, with interrupts enabled, takes the
//! fixture's class while A's loaded magazine holds a0, a1, a2. At the hit's
//! cut point, before it commits, T raises the test SGI, whose armed action
//! takes one object on A in hard IRQ context, and records whether DAIF masks
//! delivery there. The case requires the handler to take A's old top (a2)
//! and T the next round (a1), each object with one owner: the interrupt is
//! taken before the hit commits. A hit that runs under the mask takes a2
//! itself and the handler gets a1 after the bracket, which fails the case.
//!
//! Window boundaries. Where the hits run in restartable windows
//! (`slab_fixture::windows`), T masks DAIF, leaves an interrupt pending on A,
//! loads the registers the window's first k instructions would have left
//! (with their flags in SPSR), writes ELR to the boundary and enters the
//! vector slot the interrupt is pending as, as `preempt_window_oracle.rs`
//! does. From there the code is the kernel's own: the rewind at
//! `handle_irq`'s entry, the dispatch, the switch decision and T's
//! resumption. Each of the pop's 37 boundaries and the push's 39, through the
//! return after the commit, is injected with each partner:
//! - Irq: the test SGI's action takes one object on A in hard IRQ context.
//! - Migrate: `SGI_RESCHEDULE` with T's pin moved to CPU B; T finishes on B.
//!   U, on A, reads T's saved ELR; V holds B until U has. V's hold is
//!   bounded: a read that ends after V's hold ran out, or that U gave up on
//!   before T injected (U's stop ends V's hold), places T on neither CPU
//!   (`task/slab_window_witness.rs`), and the boundary is injected again.
//! - Preempt: `SGI_RESCHEDULE` with a runnable W on A, which reads T's saved
//!   ELR and takes one object on A before T resumes there.
//! - Drain (pop only): a requester R on CPU B asks A to drain through the
//!   production request (`Kmem::drain_others`), whose kick raises
//!   `SGI_SLAB_DRAIN` on A; T injects that interrupt, and A's production
//!   handler (`kmem::drain_interrupt`) moves A's magazines into the depot
//!   and acknowledges in hard IRQ context. No switch is involved. The drain
//!   counts only when it acknowledged in the injected IRQ entry
//!   (`task/slab_drain_entry.rs`): if another pending interrupt took that
//!   entry and the drain SGI ran later, the boundary is injected again.
//!
//! Before the commit, the partner's operation comes first and T's runs from
//! the window's start on the CPU it resumes on; after the commit T's comes
//! first. The case checks each object's owner, the order, the CPU and the
//! magazines' exact contents. A switch that did not happen at the injected
//! interrupt (the switch decision may give a reschedule up) is deferred and
//! the boundary injected again; one with no switched injection in
//! `ATTEMPTS` tries fails.
//!
//! Reentry. T's saved ELR inside the window says T was switched in its own
//! window only while that window has not returned: `kthread_entry` frees
//! T's closure box through the same push window once the closure returns,
//! and a switch there leaves the ELR at the
//! window's start after T's own push committed. The reentry check commits
//! T's push first and injects into a later push window; W must find the
//! order T's first.

use core::ptr::NonNull;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::memory::slab_fixture::{self, Action, Windows, PEEK};
use crate::task::slab_drain_entry::{drain_entry, DrainEntry};
use crate::task::slab_window_witness::{self, Order, Read};
use crate::test_framework::registry::TestResult;

const CPU_A: usize = 1;
const CPU_B: usize = 2;
const WAIT_NS: u64 = 2_000_000_000;
const SPSR_EL1H_UNMASKED: u64 = 0x5;
const VECTOR_CURR_EL_SPX_IRQ: u64 = 0x280;
const VECTOR_CURR_EL_SPX_FIQ: u64 = 0x300;
const ISR_I: u64 = 1 << 7;
const ISR_F: u64 = 1 << 6;
const DAIF_I: u64 = 1 << 7;
/// Rounds seeded on each CPU a case uses.
const SEED: usize = 3;
const ATTEMPTS: u32 = 5;
/// How long a drain case waits for the handler's record to catch up with
/// CPU A's mailbox (`slab_fixture::settle_drain`); 250 times the
/// requester's own 200 µs wait.
const DRAIN_SETTLE_NS: u64 = 50_000_000;

/// The registers the trampoline loads (x0 to x15), then the frame.
#[repr(C)]
struct Injection {
    x: [u64; 16],
    elr: u64,
    spsr: u64,
    result: u64,
    vector: u64,
}

core::arch::global_asm!(
    ".pushsection .text.slab_window_oracle, \"ax\"",
    ".balign 4",
    ".global slab_window_oracle_inject",
    ".global slab_window_oracle_landing",
    ".type slab_window_oracle_inject, %function",
    // x0 = &Injection. Entered with IRQ and FIQ masked.
    "slab_window_oracle_inject:",
    "    stp x29, x30, [sp, #-32]!",
    "    mov x29, sp",
    "    str x19, [sp, #16]",
    "    mov x19, x0",
    "    ldr x16, [x19, #128]",
    "    msr elr_el1, x16",
    "    ldr x16, [x19, #136]",
    "    msr spsr_el1, x16",
    "    ldr x16, [x19, #152]",
    "    mrs x17, vbar_el1",
    "    add x16, x16, x17",
    "    adr x30, slab_window_oracle_landing",
    "    ldp x14, x15, [x19, #112]",
    "    ldp x12, x13, [x19, #96]",
    "    ldp x10, x11, [x19, #80]",
    "    ldp x8, x9, [x19, #64]",
    "    ldp x6, x7, [x19, #48]",
    "    ldp x4, x5, [x19, #32]",
    "    ldp x2, x3, [x19, #16]",
    "    ldp x0, x1, [x19, #0]",
    "    msr daifset, #0xf",
    "    br x16",
    // The window returns here, on whichever CPU T resumed.
    "slab_window_oracle_landing:",
    "    str x0, [x19, #144]",
    "    ldr x19, [sp, #16]",
    "    ldp x29, x30, [sp], #32",
    "    ret",
    ".size slab_window_oracle_inject, . - slab_window_oracle_inject",
    ".popsection",
);

extern "C" {
    fn slab_window_oracle_inject(injection: *mut Injection);
}

// ---------------------------------------------------------------------------
// The windows' instructions, as `tests/arm64_slab_magazine_structure.rs`
// pins them, for loading the registers a boundary would hold.

#[derive(Clone, Copy)]
enum I {
    MrsTpidr(usize),
    Ldr(usize, usize, u64),
    LdrIdx(usize, usize, usize),
    LdrLsl3(usize, usize, usize),
    Ldar(usize, usize),
    LdarW(usize, usize),
    LdrW(usize, usize, u64),
    Sub(usize, usize, usize),
    SubW1(usize),
    AddW1(usize),
    AddImm(usize, usize, u64),
    Add(usize, usize, usize),
    AddLsl(usize, usize, usize, u32),
    Mul(usize, usize, usize),
    Cmp(usize, usize),
    CmpW(usize, usize),
    Tst63(usize),
    Branch,
    StrLsl3(usize, usize, usize),
    StlrW(usize, usize),
    Mov(usize, usize),
    MovImm(usize, u64),
    Ret,
}

/// Instructions before the pop's commit, and before the push's.
const POP_WINDOW: usize = 34;
const PUSH_WINDOW: usize = 36;

const fn resolve(r: usize) -> [I; 28] {
    [
        I::MrsTpidr(9),
        I::Ldr(10, r, 0),
        I::Sub(10, 9, 10),
        I::Ldr(11, r, 8),
        I::Cmp(10, 11),
        I::Branch,
        I::Tst63(10),
        I::Branch,
        I::Ldr(11, 9, 0),
        I::Ldr(12, r, 16),
        I::Mul(12, 11, 12),
        I::Cmp(12, 10),
        I::Branch,
        I::Ldr(12, r, 32),
        I::Cmp(11, 12),
        I::Branch,
        I::Ldr(12, r, 24),
        I::AddLsl(12, 12, 11, 3),
        I::Ldar(12, 12),
        I::Branch,
        I::Ldr(13, r, 48),
        I::LdrIdx(13, 12, 13),
        I::Branch,
        I::Ldr(13, r, 40),
        I::Add(12, 12, 13),
        I::AddLsl(12, 12, 0, 4),
        I::Ldr(12, 12, 0),
        I::Branch,
    ]
}

fn pop_program() -> [I; POP_WINDOW + 3] {
    let head = resolve(1);
    let tail = [
        I::AddImm(13, 12, 8),
        I::LdarW(14, 13),
        I::Branch,
        I::SubW1(14),
        I::AddImm(15, 12, 16),
        I::LdrLsl3(15, 15, 14),
        I::StlrW(14, 13),
        I::Mov(0, 15),
        I::Ret,
    ];
    let mut program = [I::Ret; POP_WINDOW + 3];
    program[..28].copy_from_slice(&head);
    program[28..].copy_from_slice(&tail);
    program
}

fn push_program() -> [I; PUSH_WINDOW + 3] {
    let head = resolve(2);
    let tail = [
        I::AddImm(13, 12, 8),
        I::LdarW(14, 13),
        I::LdrW(15, 12, 12),
        I::CmpW(14, 15),
        I::Branch,
        I::AddImm(15, 12, 16),
        I::StrLsl3(1, 15, 14),
        I::AddW1(14),
        I::StlrW(14, 13),
        I::MovImm(0, 1),
        I::Ret,
    ];
    let mut program = [I::Ret; PUSH_WINDOW + 3];
    program[..28].copy_from_slice(&head);
    program[28..].copy_from_slice(&tail);
    program
}

const fn flags64(n: u64, m: u64) -> u64 {
    let r = n.wrapping_sub(m);
    let neg = (r >> 63) & 1;
    let zero = (r == 0) as u64;
    let carry = (n >= m) as u64;
    let overflow = (((n ^ m) & (n ^ r)) >> 63) & 1;
    (neg << 31) | (zero << 30) | (carry << 29) | (overflow << 28)
}

const fn flags32(n: u32, m: u32) -> u64 {
    let r = n.wrapping_sub(m);
    let neg = ((r >> 31) & 1) as u64;
    let zero = (r == 0) as u64;
    let carry = (n >= m) as u64;
    let overflow = ((((n ^ m) & (n ^ r)) >> 31) & 1) as u64;
    (neg << 31) | (zero << 30) | (carry << 29) | (overflow << 28)
}

/// Run the first `k` instructions of `program` on this CPU, as the window
/// would have: its loads, and its stores where the boundary follows them.
///
/// # Safety
/// The caller is on the window's CPU with IRQ and FIQ masked, and `x` holds
/// the window's arguments.
unsafe fn simulate(program: &[I], k: usize, x: &mut [u64; 16], nzcv: &mut u64) {
    for &op in &program[..k] {
        // SAFETY: the addresses are the ones the window itself would form
        // from the fixture's root, on its owner, with interrupts masked.
        unsafe {
            match op {
                I::MrsTpidr(d) => x[d] = crate::arch_impl::aarch64::percpu::percpu_base(),
                I::Ldr(d, n, off) => x[d] = core::ptr::read_volatile((x[n] + off) as *const u64),
                I::LdrIdx(d, n, m) => x[d] = core::ptr::read_volatile((x[n] + x[m]) as *const u64),
                I::LdrLsl3(d, n, m) => x[d] = core::ptr::read_volatile((x[n] + (x[m] << 3)) as *const u64),
                I::Ldar(d, n) => {
                    x[d] = (*(x[n] as *const core::sync::atomic::AtomicU64)).load(Ordering::Acquire)
                }
                I::LdarW(d, n) => {
                    x[d] = (*(x[n] as *const core::sync::atomic::AtomicU32)).load(Ordering::Acquire) as u64
                }
                I::LdrW(d, n, off) => x[d] = core::ptr::read_volatile((x[n] + off) as *const u32) as u64,
                I::Sub(d, n, m) => x[d] = x[n].wrapping_sub(x[m]),
                I::SubW1(d) => x[d] = (x[d] as u32).wrapping_sub(1) as u64,
                I::AddW1(d) => x[d] = (x[d] as u32).wrapping_add(1) as u64,
                I::AddImm(d, n, imm) => x[d] = x[n].wrapping_add(imm),
                I::Add(d, n, m) => x[d] = x[n].wrapping_add(x[m]),
                I::AddLsl(d, n, m, s) => x[d] = x[n].wrapping_add(x[m] << s),
                I::Mul(d, n, m) => x[d] = x[n].wrapping_mul(x[m]),
                I::Cmp(n, m) => *nzcv = flags64(x[n], x[m]),
                I::CmpW(n, m) => *nzcv = flags32(x[n] as u32, x[m] as u32),
                I::Tst63(n) => *nzcv = if x[n] & 63 == 0 { 1 << 30 } else { 0 },
                I::Branch | I::Ret => {}
                I::StrLsl3(s, n, m) => core::ptr::write_volatile((x[n] + (x[m] << 3)) as *mut u64, x[s]),
                I::StlrW(s, n) => {
                    (*(x[n] as *const core::sync::atomic::AtomicU32)).store(x[s] as u32, Ordering::Release)
                }
                I::Mov(d, n) => x[d] = x[n],
                I::MovImm(d, v) => x[d] = v,
            }
        }
    }
}

// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    Pop,
    Push,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Partner {
    Irq,
    Migrate,
    Preempt,
    Drain,
}

impl Partner {
    /// Whether the partner acts in another thread after a switch at the
    /// injected interrupt, rather than in the interrupt itself.
    fn switches(self) -> bool {
        matches!(self, Partner::Migrate | Partner::Preempt)
    }

    fn name(self) -> &'static str {
        match self {
            Partner::Irq => "irq",
            Partner::Migrate => "migrate",
            Partner::Preempt => "preempt",
            Partner::Drain => "drain",
        }
    }
}

#[derive(Clone, Copy)]
struct Boundary {
    op: Op,
    partner: Partner,
    k: usize,
    windows: Windows,
}

impl Boundary {
    fn window(self) -> (u64, u64) {
        match self.op {
            Op::Pop => self.windows.pop,
            Op::Push => self.windows.push,
        }
    }

    fn commit_k(self) -> usize {
        match self.op {
            Op::Pop => POP_WINDOW,
            Op::Push => PUSH_WINDOW,
        }
    }

    fn elr(self) -> u64 {
        self.window().0 + 4 * self.k as u64
    }

    fn precommit(self) -> bool {
        self.k <= self.commit_k()
    }
}

static SEEDS: [[AtomicU64; SEED]; 2] = [const { [const { AtomicU64::new(0) }; SEED] }; 2];
static PUSHED: AtomicU64 = AtomicU64::new(0);

static PARTNER_READY: AtomicBool = AtomicBool::new(false);
static V_HOLDING: AtomicBool = AtomicBool::new(false);
/// Set by V, before it lets CPU B schedule again, when its hold ran out of
/// time before U read and before T recorded its result.
static V_RELEASED: AtomicBool = AtomicBool::new(false);
/// `V_RELEASED` once U had read T's saved ELR.
static V_RELEASED_AT_READ: AtomicBool = AtomicBool::new(false);
static U_READ: AtomicBool = AtomicBool::new(false);
/// U stopped waiting before T injected, without reading T's ELR (its stop
/// ends V's hold through `U_READ`).
static U_GAVE_UP: AtomicBool = AtomicBool::new(false);
static INJECTED: AtomicBool = AtomicBool::new(false);
static T_DONE: AtomicBool = AtomicBool::new(false);
static T_TID: AtomicU64 = AtomicU64::new(0);
static T_SWITCHED_AT: AtomicU64 = AtomicU64::new(u64::MAX);
static T_FAILED: AtomicU64 = AtomicU64::new(0);
static T_RESULT: AtomicU64 = AtomicU64::new(0);
static T_SLOW: AtomicBool = AtomicBool::new(false);
static T_CPU: AtomicU64 = AtomicU64::new(u64::MAX);
static W_RESULT: AtomicU64 = AtomicU64::new(0);
static W_RAN: AtomicBool = AtomicBool::new(false);
/// Set by T once its injected window has returned.
static T_RETURNED: AtomicBool = AtomicBool::new(false);
/// `T_RETURNED` when U or W read T's saved ELR.
static T_RETURNED_AT_READ: AtomicBool = AtomicBool::new(false);
/// The reentry check: T's own push commits uninterrupted, then T, returned,
/// runs the push window again on `EXTRA` with the injected interrupt.
static REENTRY: AtomicBool = AtomicBool::new(false);
/// How long W waits for T's injection; the give-up check sets 0.
static W_WAIT_NS: AtomicU64 = AtomicU64::new(2 * WAIT_NS);
/// W stopped waiting before T injected.
static W_GAVE_UP: AtomicBool = AtomicBool::new(false);
static EXTRA: AtomicU64 = AtomicU64::new(0);
/// The CPU that read T's saved ELR (failure line only).
static READ_CPU: AtomicU64 = AtomicU64::new(u64::MAX);
/// T is masked on A and waits for R's kick (Drain).
static T_ASK: AtomicBool = AtomicBool::new(false);
/// R's wait: 0 not asked, 1 acknowledged, 2 deadline passed.
static R_END: AtomicU64 = AtomicU64::new(0);
/// CPU A's IRQ entry count just before T injects (Drain).
static T_ENTRY_BEFORE: AtomicU64 = AtomicU64::new(0);

const T_OK: u64 = 0;
const T_NOT_ON_A: u64 = 1;
const T_PARTNERS_LATE: u64 = 2;
const T_PIN_REFUSED: u64 = 3;
const T_NOT_PENDING: u64 = 4;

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

fn pending_vector() -> Option<u64> {
    let isr: u64;
    // SAFETY: reads a status register.
    unsafe { core::arch::asm!("mrs {}, isr_el1", out(reg) isr, options(nomem, nostack, preserves_flags)) };
    if isr & ISR_I != 0 {
        Some(VECTOR_CURR_EL_SPX_IRQ)
    } else if isr & ISR_F != 0 {
        Some(VECTOR_CURR_EL_SPX_FIQ)
    } else {
        None
    }
}

fn daif_masks_irq() -> bool {
    let daif: u64;
    // SAFETY: reads a status register.
    unsafe { core::arch::asm!("mrs {}, daif", out(reg) daif, options(nomem, nostack, preserves_flags)) };
    daif & DAIF_I != 0
}

/// Run `f` on `cpu` and wait for it.
fn on_cpu(cpu: usize, name: &str, f: impl FnOnce() + Send + 'static) -> Result<(), &'static str> {
    let thread = crate::task::kthread::kthread_run_on_cpu(f, name, cpu).map_err(|_| "could not start a fixture thread")?;
    crate::task::kthread::kthread_join(&thread).map_err(|_| "could not join a fixture thread")?;
    Ok(())
}

/// Empty CPUs A and B's fixture magazines and the depot, then give `count`
/// fresh objects on A (and on B with `both`), recorded bottom first.
fn reset_and_seed(both: bool) -> Result<(), &'static str> {
    on_cpu(CPU_A, "swo_reset_a", slab_fixture::drain_local)?;
    on_cpu(CPU_B, "swo_reset_b", slab_fixture::drain_local)?;
    slab_fixture::shrink();
    for (index, cpu) in [CPU_A, CPU_B].into_iter().enumerate() {
        for seed in &SEEDS[index] {
            seed.store(0, Ordering::SeqCst);
        }
        if index == 1 && !both {
            continue;
        }
        on_cpu(cpu, "swo_seed", move || {
            for seed in &SEEDS[index] {
                if let Some(object) = slab_fixture::shared_take() {
                    seed.store(object.as_ptr() as u64, Ordering::SeqCst);
                    slab_fixture::give(object);
                }
            }
        })?;
        if SEEDS[index].iter().any(|seed| seed.load(Ordering::SeqCst) == 0) {
            return Err("the fixture's slabs gave no object to seed");
        }
    }
    let mut out = [0usize; PEEK];
    if slab_fixture::contents(CPU_A, &mut out).loaded != SEED {
        return Err("seeding did not leave A's loaded magazine with the seeded rounds");
    }
    Ok(())
}

fn seeds(index: usize) -> [u64; SEED] {
    core::array::from_fn(|i| SEEDS[index][i].load(Ordering::SeqCst))
}

/// Names an object for the failure line: a seed, the pushed object, or a
/// result code.
fn object_name(object: u64, a_seeds: &[u64; SEED], b_seeds: &[u64; SEED], pushed: u64) -> &'static str {
    const A_NAMES: [&str; SEED] = ["a0", "a1", "a2"];
    const B_NAMES: [&str; SEED] = ["b0", "b1", "b2"];
    match object {
        0 => "none",
        1 => "one",
        _ if object == pushed => "pushed",
        _ if object == EXTRA.load(Ordering::SeqCst) => "extra",
        _ => {
            if let Some(i) = a_seeds.iter().position(|&seed| seed == object) {
                A_NAMES[i]
            } else if let Some(i) = b_seeds.iter().position(|&seed| seed == object) {
                B_NAMES[i]
            } else {
                "other"
            }
        }
    }
}

fn give_back(object: u64) {
    if let Some(object) = NonNull::new(object as *mut u8) {
        slab_fixture::shared_put(object);
    }
}

/// The latency-order case.
fn latency() -> Result<(), &'static str> {
    reset_and_seed(false)?;
    static MASKED_AT_CUT: AtomicBool = AtomicBool::new(false);
    static OUTER: AtomicU64 = AtomicU64::new(0);
    OUTER.store(0, Ordering::SeqCst);
    on_cpu(CPU_A, "swo_latency", || {
        slab_fixture::arm(Action::Pop);
        let outer = slab_fixture::take_with_cut(|| {
            let masked = daif_masks_irq();
            MASKED_AT_CUT.store(masked, Ordering::SeqCst);
            crate::arch_impl::aarch64::gic::send_sgi(
                crate::arch_impl::aarch64::constants::SGI_TEST_ACTION as u8,
                CPU_A as u8,
            );
            spin_until(now_ns() + 50_000_000, || {
                slab_fixture::record().0 != 0 || (masked && pending_vector().is_some())
            });
        });
        OUTER.store(outer.map_or(0, |object| object.as_ptr() as u64), Ordering::SeqCst);
        spin_until(now_ns() + 50_000_000, || slab_fixture::record().0 != 0);
    })?;
    let a = seeds(0);
    let (ran, handler, ran_on, hardirq) = slab_fixture::record();
    let outer = OUTER.load(Ordering::SeqCst);
    let masked = MASKED_AT_CUT.load(Ordering::SeqCst);
    crate::serial_println!(
        "[SLAB_WINDOW:latency:masked_at_cut={}:ran={}:on={}:hardirq={}:handler_got_top={}:outer_got_next={}]",
        masked as u8,
        ran,
        ran_on,
        hardirq as u8,
        (handler == a[SEED - 1]) as u8,
        (outer == a[SEED - 2]) as u8,
    );
    give_back(outer);
    give_back(handler);
    if ran != 1 || ran_on != CPU_A as u64 || !hardirq {
        return Err("latency: the test SGI's action did not run once on CPU A in hard IRQ context");
    }
    if handler == outer {
        return Err("latency: the handler and the hit returned the same object");
    }
    if handler != a[SEED - 1] || outer != a[SEED - 2] {
        return Err("latency: the interrupt was taken only after the hit committed: the hit holds IRQs masked at its cut point");
    }
    Ok(())
}

/// T: one injection at `boundary`.
fn subject(boundary: Boundary) {
    T_FAILED.store(T_OK, Ordering::SeqCst);
    let finish = |code: u64| {
        T_FAILED.store(code, Ordering::SeqCst);
        T_DONE.store(true, Ordering::SeqCst);
    };
    if crate::task::scheduler::current_cpu() != CPU_A {
        return finish(T_NOT_ON_A);
    }
    let partnered = boundary.partner != Partner::Irq;
    let deadline = now_ns() + WAIT_NS;
    if partnered
        && !wait_until(deadline, || {
            PARTNER_READY.load(Ordering::SeqCst)
                && (boundary.partner != Partner::Migrate || V_HOLDING.load(Ordering::SeqCst))
        })
    {
        return finish(T_PARTNERS_LATE);
    }
    let Some(tid) = crate::task::scheduler::current_thread_id() else {
        return finish(T_NOT_ON_A);
    };
    let reentry = REENTRY.load(Ordering::SeqCst);
    if reentry {
        // T's own push, through the same window with no injection,
        // commits first; the window entered below is a later one, as the
        // free of T's closure box after T returns is.
        if let Some(object) = NonNull::new(PUSHED.load(Ordering::SeqCst) as *mut u8) {
            slab_fixture::give(object);
        }
        T_RETURNED.store(true, Ordering::SeqCst);
    }
    // SAFETY: the injected interrupt's return restores SPSR's unmasked state.
    unsafe { core::arch::asm!("msr daifset, #3", options(nomem, nostack, preserves_flags)) };
    crate::arch_impl::aarch64::irq_mask_account::opened();
    let restore = || {
        crate::arch_impl::aarch64::irq_mask_account::closing();
        // SAFETY: T ran with interrupts enabled before masking.
        unsafe { core::arch::asm!("msr daifclr, #3", options(nomem, nostack, preserves_flags)) };
    };
    if crate::arch_impl::aarch64::cpu::cpu_id() as usize != CPU_A {
        restore();
        return finish(T_NOT_ON_A);
    }
    let sgi = match boundary.partner {
        Partner::Irq => {
            slab_fixture::arm(Action::Pop);
            Some(crate::arch_impl::aarch64::constants::SGI_TEST_ACTION)
        }
        Partner::Migrate => {
            super::window_pin::SLAB.begin(tid, CPU_A, CPU_B);
            if !crate::task::scheduler::set_user_affinity(
                tid,
                Some(crate::task::thread::CpuPin::per_cpu_worker(CPU_B)),
            ) {
                restore();
                return finish(T_PIN_REFUSED);
            }
            Some(crate::arch_impl::aarch64::constants::SGI_RESCHEDULE)
        }
        Partner::Preempt => Some(crate::arch_impl::aarch64::constants::SGI_RESCHEDULE),
        // R's request raises SGI_SLAB_DRAIN on A through the production
        // kick, right after it publishes the request: wait for the request,
        // so the interrupt found pending below is the drain's and not an
        // earlier one.
        Partner::Drain => {
            let before = slab_fixture::requested(CPU_A);
            T_ASK.store(true, Ordering::SeqCst);
            if !spin_until(now_ns() + 50_000_000, || slab_fixture::requested(CPU_A) != before) {
                restore();
                return finish(T_NOT_PENDING);
            }
            None
        }
    };
    if let Some(sgi) = sgi {
        crate::arch_impl::aarch64::gic::send_sgi(sgi as u8, CPU_A as u8);
    }
    let mut vector = None;
    if !spin_until(now_ns() + 50_000_000, || {
        vector = pending_vector();
        vector.is_some()
    }) {
        restore();
        return finish(T_NOT_PENDING);
    }

    let mut injection = Injection {
        x: [0; 16],
        elr: boundary.elr(),
        spsr: 0,
        result: 0,
        vector: vector.unwrap_or(VECTOR_CURR_EL_SPX_IRQ),
    };
    let mut nzcv = 0u64;
    let object = if reentry { EXTRA.load(Ordering::SeqCst) } else { PUSHED.load(Ordering::SeqCst) };
    injection.x[0] = slab_fixture::CLASS as u64;
    match boundary.op {
        Op::Pop => {
            injection.x[1] = boundary.windows.root;
            // SAFETY: on A, masked, with the window's arguments.
            unsafe { simulate(&pop_program(), boundary.k, &mut injection.x, &mut nzcv) };
        }
        Op::Push => {
            injection.x[1] = object;
            injection.x[2] = boundary.windows.root;
            // SAFETY: as above.
            unsafe { simulate(&push_program(), boundary.k, &mut injection.x, &mut nzcv) };
        }
    }
    injection.spsr = SPSR_EL1H_UNMASKED | nzcv;
    // A is masked from here to the vector, so the injected interrupt is A's
    // next IRQ entry (Drain counts the drain only from that entry).
    T_ENTRY_BEFORE.store(slab_fixture::irq_entries(CPU_A), Ordering::SeqCst);
    T_TID.store(tid, Ordering::SeqCst);
    INJECTED.store(true, Ordering::SeqCst);
    // SAFETY: the trampoline enters the vector with the state built above
    // and returns once the window reaches its return.
    unsafe { slab_window_oracle_inject(&mut injection) };
    T_RETURNED.store(true, Ordering::SeqCst);

    // The hit's caller: a miss goes to the slow path.
    let mut result = injection.result;
    let slow = result == 0;
    if slow {
        match boundary.op {
            Op::Pop => result = slab_fixture::take_slow(true).map_or(0, |o| o.as_ptr() as u64),
            Op::Push => {
                if let Some(object) = NonNull::new(object as *mut u8) {
                    slab_fixture::give_slow(object);
                }
                result = 1;
            }
        }
    }
    T_RESULT.store(result, Ordering::SeqCst);
    T_SLOW.store(slow, Ordering::SeqCst);
    T_CPU.store(crate::task::scheduler::current_cpu() as u64, Ordering::SeqCst);
    T_DONE.store(true, Ordering::SeqCst);
}

fn read_switched_elr() {
    T_RETURNED_AT_READ.store(T_RETURNED.load(Ordering::SeqCst), Ordering::SeqCst);
    READ_CPU.store(crate::task::scheduler::current_cpu() as u64, Ordering::SeqCst);
    let elr = crate::task::scheduler::with_thread_mut(T_TID.load(Ordering::SeqCst), |thread| thread.context.elr_el1);
    T_SWITCHED_AT.store(elr.unwrap_or(u64::MAX), Ordering::SeqCst);
}

/// U (Migrate): on A once T has left it, read T's saved ELR.
fn reader_a() {
    PARTNER_READY.store(true, Ordering::SeqCst);
    let deadline = now_ns() + 2 * WAIT_NS;
    while !INJECTED.load(Ordering::SeqCst) {
        if T_DONE.load(Ordering::SeqCst) || now_ns() >= deadline {
            U_GAVE_UP.store(true, Ordering::SeqCst);
            U_READ.store(true, Ordering::SeqCst);
            return;
        }
        crate::test_framework::registry::sleep_current_thread_ms(1);
    }
    read_switched_elr();
    // After the read: a timed-out V sets its flag before B can schedule T,
    // so a flag still clear here means T had not run on B before the read
    // ended.
    V_RELEASED_AT_READ.store(V_RELEASED.load(Ordering::SeqCst), Ordering::SeqCst);
    U_READ.store(true, Ordering::SeqCst);
}

/// V (Migrate): keep T off B until U has read its ELR.
fn holder_b() {
    crate::per_cpu_aarch64::preemption_hold();
    V_HOLDING.store(true, Ordering::SeqCst);
    // A hold that ends on U's read or on T's record leaves B to T only
    // after the read, or after T's window ran off B: only a hold that ran
    // out of time frees B for T before U reads.
    if !spin_until(now_ns() + WAIT_NS, || U_READ.load(Ordering::SeqCst) || T_DONE.load(Ordering::SeqCst)) {
        V_RELEASED.store(true, Ordering::SeqCst);
    }
    crate::per_cpu_aarch64::preemption_release();
}

/// W (Preempt): runnable on A until T is switched out, then read T's saved
/// ELR and take one object on A.
fn worker_a() {
    PARTNER_READY.store(true, Ordering::SeqCst);
    let deadline = now_ns() + W_WAIT_NS.load(Ordering::SeqCst);
    while !INJECTED.load(Ordering::SeqCst) {
        if T_DONE.load(Ordering::SeqCst) || now_ns() >= deadline {
            W_GAVE_UP.store(true, Ordering::SeqCst);
            return;
        }
        crate::task::scheduler::yield_current();
        core::hint::spin_loop();
    }
    // The read and the action are one stretch T cannot run inside: a switch
    // to T between them would let T's window run first while the saved ELR
    // says W went first.
    crate::per_cpu_aarch64::preemption_hold();
    read_switched_elr();
    W_RESULT.store(slab_fixture::take(true).map_or(0, |o| o.as_ptr() as u64), Ordering::SeqCst);
    W_RAN.store(true, Ordering::SeqCst);
    crate::per_cpu_aarch64::preemption_release();
}

/// R (Drain): on B, once T is masked on A, ask A to drain through the
/// production request and kick, and wait for the acknowledgement.
fn requester_b() {
    PARTNER_READY.store(true, Ordering::SeqCst);
    let deadline = now_ns() + 2 * WAIT_NS;
    while !T_ASK.load(Ordering::SeqCst) {
        if T_DONE.load(Ordering::SeqCst) || now_ns() >= deadline {
            return;
        }
        core::hint::spin_loop();
    }
    R_END.store(if slab_fixture::drain_others() { 1 } else { 2 }, Ordering::SeqCst);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Exercised,
    Deferred,
}

/// A list of objects, bottom first.
#[derive(Clone, Copy, PartialEq, Eq)]
struct List {
    items: [u64; SEED + 1],
    len: usize,
}

impl List {
    fn of(seeds: &[u64]) -> Self {
        let mut list = List { items: [0; SEED + 1], len: 0 };
        for &seed in seeds {
            list.put(seed);
        }
        list
    }
    /// Add `object` on top. A fixed array: no allocation.
    fn put(&mut self, object: u64) {
        self.items[self.len] = object;
        self.len += 1;
    }
    fn pop(&mut self) -> u64 {
        self.len -= 1;
        self.items[self.len]
    }
    fn matches(&self, cpu: usize) -> (bool, usize, usize) {
        let mut out = [0usize; PEEK];
        let contents = slab_fixture::contents(cpu, &mut out);
        let same = contents.loaded == self.len && (0..self.len).all(|i| out[i] as u64 == self.items[i]);
        (same, contents.loaded, contents.depot)
    }
}

fn run_one(boundary: Boundary, attempt: u32) -> Result<Outcome, &'static str> {
    use crate::task::kthread::{kthread_join, kthread_run_on_cpu};

    let migrate = boundary.partner == Partner::Migrate;
    reset_and_seed(migrate)?;
    PUSHED.store(0, Ordering::SeqCst);
    if boundary.op == Op::Push {
        let object = slab_fixture::shared_take().ok_or("the fixture's slabs gave no object to push")?;
        PUSHED.store(object.as_ptr() as u64, Ordering::SeqCst);
    }
    EXTRA.store(0, Ordering::SeqCst);
    if REENTRY.load(Ordering::SeqCst) {
        let object = slab_fixture::shared_take().ok_or("the fixture's slabs gave no second object to push")?;
        EXTRA.store(object.as_ptr() as u64, Ordering::SeqCst);
    }
    let mut out = [0usize; PEEK];
    let depot_before = slab_fixture::contents(CPU_A, &mut out).depot;
    for flag in [&PARTNER_READY, &V_HOLDING, &V_RELEASED, &V_RELEASED_AT_READ, &U_READ, &U_GAVE_UP, &INJECTED, &T_DONE, &T_SLOW, &W_RAN, &T_ASK, &T_RETURNED, &T_RETURNED_AT_READ, &W_GAVE_UP] {
        flag.store(false, Ordering::SeqCst);
    }
    READ_CPU.store(u64::MAX, Ordering::SeqCst);
    R_END.store(0, Ordering::SeqCst);
    slab_fixture::clear_drain_record();
    T_TID.store(0, Ordering::SeqCst);
    T_SWITCHED_AT.store(u64::MAX, Ordering::SeqCst);
    T_RESULT.store(0, Ordering::SeqCst);
    T_CPU.store(u64::MAX, Ordering::SeqCst);
    W_RESULT.store(0, Ordering::SeqCst);

    let partner = boundary.partner;
    let first = match partner {
        Partner::Irq => None,
        Partner::Migrate => Some(kthread_run_on_cpu(reader_a, "swo_read_a", CPU_A).map_err(|_| "could not start U")?),
        Partner::Preempt => Some(kthread_run_on_cpu(worker_a, "swo_work_a", CPU_A).map_err(|_| "could not start W")?),
        Partner::Drain => Some(kthread_run_on_cpu(requester_b, "swo_ask_b", CPU_B).map_err(|_| "could not start R")?),
    };
    let t = kthread_run_on_cpu(move || subject(boundary), "swo_subject", CPU_A).map_err(|_| "could not start T")?;
    let v = if migrate {
        Some(kthread_run_on_cpu(holder_b, "swo_hold_b", CPU_B).map_err(|_| "could not start V")?)
    } else {
        None
    };
    kthread_join(&t).map_err(|_| "could not join T")?;
    super::window_pin::SLAB.end();
    if let Some(first) = first {
        kthread_join(&first).map_err(|_| "could not join a partner")?;
    }
    if let Some(v) = v {
        kthread_join(&v).map_err(|_| "could not join V")?;
    }

    let failed = T_FAILED.load(Ordering::SeqCst);
    let t_result = T_RESULT.load(Ordering::SeqCst);
    let t_slow = T_SLOW.load(Ordering::SeqCst);
    let t_cpu = T_CPU.load(Ordering::SeqCst);
    let (ran, handler, ran_on, hardirq) = slab_fixture::record();
    // R can return on the acknowledgement before the handler records it, or
    // time out before a late drain interrupt arrives: let the record catch
    // up with the mailbox before reading it (review of #3537, round 3).
    if partner == Partner::Drain {
        let _ = slab_fixture::settle_drain(CPU_A, DRAIN_SETTLE_NS);
    }
    let drain = slab_fixture::drain_record();
    let drain_at = drain_entry(drain.acks, T_ENTRY_BEFORE.load(Ordering::SeqCst), drain.entry);
    let partner_result = if partner == Partner::Irq { handler } else { W_RESULT.load(Ordering::SeqCst) };
    let (start, _) = boundary.window();
    let switched_at = T_SWITCHED_AT.load(Ordering::SeqCst);
    let switch_lo = if boundary.precommit() { start } else { boundary.elr() };
    let in_window = (switch_lo..=boundary.elr()).contains(&switched_at);
    let returned_at_read = T_RETURNED_AT_READ.load(Ordering::SeqCst);
    let b_free = migrate && V_RELEASED_AT_READ.load(Ordering::SeqCst);
    let u_gave_up = migrate && U_GAVE_UP.load(Ordering::SeqCst);
    // An ELR in the window is T's own suspension only while T's injected
    // window has not returned: after it, the window holding T is a later
    // one (the closure box's free), whose ELR does not order T's push. And
    // only while T could not have run on B: once V's hold ran out, U's read does
    // not say which CPU T's window ran on (`task/slab_window_witness.rs`).
    let order = slab_window_witness::order(Read {
        elr: switched_at,
        lo: switch_lo,
        hi: boundary.elr(),
        returned: returned_at_read,
        b_free,
        gave_up: u_gave_up,
    });
    let switched = order == Order::PartnerFirst;
    // A drain that ran in a later entry than the injected one (the injected
    // entry served another pending interrupt) did not interrupt T at the
    // boundary: its order against T's window is not the case's, so the
    // boundary is injected again.
    let drain_late = partner == Partner::Drain && drain_at == DrainEntry::Later;
    let deferred = (partner.switches() && !switched) || drain_late;
    // Before the commit the partner goes first; after it, or when deferred,
    // T does.
    let partner_first = boundary.precommit() && !deferred;

    let a_seeds = seeds(0);
    let b_seeds = seeds(1);
    let pushed = PUSHED.load(Ordering::SeqCst);
    let mut a = List::of(&a_seeds);
    let mut b = List::of(&b_seeds);
    let mut expect_t = 0u64;
    let mut expect_partner = 0u64;
    let mut expect_depot = depot_before;
    let mut expect_slow = false;
    let t_on_b = migrate;
    let partner_op = |a: &mut List, expect_partner: &mut u64, expect_depot: &mut usize| match partner {
        Partner::Irq | Partner::Preempt => *expect_partner = a.pop(),
        Partner::Drain => {
            *expect_depot += a.len;
            *a = List::of(&[]);
        }
        Partner::Migrate => {}
    };
    let t_op = |list: &mut List, expect_t: &mut u64, expect_depot: &mut usize, expect_slow: &mut bool| match boundary.op {
        Op::Pop => {
            if list.len == 0 && partner == Partner::Drain {
                // The window misses on the drained CPU; the slow path
                // refills from the depot with the drained magazine.
                *expect_slow = true;
                *list = List::of(&a_seeds);
                *expect_depot -= SEED;
            }
            *expect_t = list.pop();
        }
        Op::Push => {
            list.put(pushed);
            *expect_t = 1;
        }
    };
    if partner_first {
        partner_op(&mut a, &mut expect_partner, &mut expect_depot);
        let list = if t_on_b { &mut b } else { &mut a };
        t_op(list, &mut expect_t, &mut expect_depot, &mut expect_slow);
    } else {
        t_op(&mut a, &mut expect_t, &mut expect_depot, &mut expect_slow);
        partner_op(&mut a, &mut expect_partner, &mut expect_depot);
    }
    let reentry = REENTRY.load(Ordering::SeqCst);
    if reentry {
        // T's later push, restarted after the partner's pop.
        a.put(EXTRA.load(Ordering::SeqCst));
    }
    let (a_ok, a_loaded, depot) = a.matches(CPU_A);
    let (b_ok, b_loaded, _) = if migrate { b.matches(CPU_B) } else { (true, 0, 0) };

    let verdict: Result<(), &'static str> = (|| {
        match failed {
            T_OK => {}
            T_NOT_ON_A => return Err("T did not start on CPU A: the case did not reach its boundary"),
            T_PARTNERS_LATE => return Err("the partners did not reach their posts: the case did not reach its boundary"),
            T_PIN_REFUSED => return Err("T's pin could not move to CPU B"),
            _ => return Err("the interrupt never became pending on CPU A: no interrupt was injected"),
        }
        if partner == Partner::Irq && (ran != 1 || ran_on != CPU_A as u64 || !hardirq) {
            return Err("the test SGI's action did not run once on CPU A in hard IRQ context");
        }
        if partner == Partner::Preempt && W_GAVE_UP.load(Ordering::SeqCst) {
            // W stopped waiting before T injected, so the injection found no
            // W: the case did not reach its boundary and is injected again
            // (W did not read T's ELR, so `deferred` holds).
            return Ok(());
        }
        if order == Order::Unplaced {
            // V's hold on CPU B ran out before U's read ended, or U gave up
            // before T injected and its stop ended V's hold, so T may have
            // run its window on B or on A, and the read says neither: the
            // case did not reach its boundary and is injected again
            // (`switched` is false, so `deferred` holds).
            return Ok(());
        }
        if partner == Partner::Preempt && !W_RAN.load(Ordering::SeqCst) {
            return Err("W did not run on CPU A while T was suspended");
        }
        if reentry && switched {
            return Err("reentry: a window T entered after its own returned was read as T suspended in its own");
        }
        if reentry && !in_window {
            // The injected interrupt did not switch T out in the later
            // window, so W's pop may follow both of T's pushes: the attempt
            // did not reach the check's state and is injected again.
            return Ok(());
        }
        if partner == Partner::Drain {
            if R_END.load(Ordering::SeqCst) == 0 {
                return Err("R did not ask CPU A to drain");
            }
            if drain_at == DrainEntry::Wrong || drain.on != CPU_A as u64 || !drain.hardirq {
                return Err("the drain SGI's production handler did not acknowledge R's request once on CPU A in hard IRQ context");
            }
            if drain_late {
                // Deferred: the drain ran after T's window went on, in an
                // order the case does not set.
                return Ok(());
            }
        }
        let expected_cpu = if t_on_b { CPU_B } else { CPU_A };
        if !deferred && t_cpu != expected_cpu as u64 {
            return Err("T did not finish on the CPU the case schedules it to");
        }
        if boundary.op == Op::Pop && t_result != 0 && t_result == partner_result {
            return Err("T and its partner took the same object");
        }
        if t_result != expect_t {
            return Err("T's window did not return the object or result its order requires");
        }
        if partner_result != expect_partner {
            return Err("the partner did not get the object its order requires");
        }
        if t_slow != expect_slow {
            return Err("T's window hit or missed against what its order requires");
        }
        if !a_ok || !b_ok || depot != expect_depot {
            return Err("the magazines' contents or the depot's rounds are not what the order leaves");
        }
        Ok(())
    })();

    if verdict.is_err() || deferred {
        crate::serial_println!(
            "[SLAB_WINDOW:op={}:partner={}{}:k={}:attempt={}:cpu={}:slow={}:a_loaded={}:b_loaded={}:depot={}:switched={}:elr_off={}:returned_at_read={}:b_free={}:u_gave_up={}:read_cpu={}:t_got={}:partner_got={}:partner_want={}:r_end={}:acks={}:ack_entry={}:verdict={}]",
            if boundary.op == Op::Pop { "pop" } else { "push" },
            partner.name(),
            if reentry { ":reentry" } else { "" },
            boundary.k,
            attempt,
            t_cpu,
            t_slow as u8,
            a_loaded,
            b_loaded,
            depot,
            switched as u8,
            // T's saved ELR read by U or W, as an offset from the window's
            // start (u64::MAX when T could not be found).
            switched_at.wrapping_sub(start) as i64,
            returned_at_read as u8,
            b_free as u8,
            u_gave_up as u8,
            READ_CPU.load(Ordering::SeqCst) as i64,
            object_name(t_result, &a_seeds, &b_seeds, pushed),
            object_name(partner_result, &a_seeds, &b_seeds, pushed),
            object_name(expect_partner, &a_seeds, &b_seeds, pushed),
            R_END.load(Ordering::SeqCst),
            drain.acks,
            // The acknowledging entry's offset from the injected one (1).
            drain.entry.wrapping_sub(T_ENTRY_BEFORE.load(Ordering::SeqCst)) as i64,
            if verdict.is_err() { "FAIL" } else { "deferred" },
        );
    }
    if boundary.op == Op::Pop {
        give_back(t_result);
    }
    if partner_result != 0 {
        give_back(partner_result);
    }
    if reentry {
        // Exercised only when W read T's ELR inside the later window, the
        // state the check sets up; otherwise inject again.
        return verdict.map(|()| if in_window && returned_at_read { Outcome::Exercised } else { Outcome::Deferred });
    }
    verdict.map(|()| if deferred { Outcome::Deferred } else { Outcome::Exercised })
}

fn injection_cases(windows: Windows) -> Result<(), &'static str> {
    if windows.pop.1 != windows.pop.0 + 4 * POP_WINDOW as u64 {
        return Err("breenix_slab_pop's window is not the modeled instruction list");
    }
    if windows.push.1 != windows.push.0 + 4 * PUSH_WINDOW as u64 {
        return Err("breenix_slab_push's window is not the modeled instruction list");
    }
    let mut first = None;
    let plans: [(Op, Partner, usize); 7] = [
        (Op::Pop, Partner::Irq, POP_WINDOW),
        (Op::Pop, Partner::Migrate, POP_WINDOW),
        (Op::Pop, Partner::Preempt, POP_WINDOW),
        (Op::Pop, Partner::Drain, POP_WINDOW),
        (Op::Push, Partner::Irq, PUSH_WINDOW),
        (Op::Push, Partner::Migrate, PUSH_WINDOW),
        (Op::Push, Partner::Preempt, PUSH_WINDOW),
    ];
    for (op, partner, commit) in plans {
        let mut exercised = 0;
        let mut deferrals = 0;
        // Each boundary through the return after the commit.
        for k in 0..=commit + 2 {
            let boundary = Boundary { op, partner, k, windows };
            let mut done = false;
            for attempt in 1..=ATTEMPTS {
                match run_one(boundary, attempt) {
                    Ok(Outcome::Exercised) => {
                        exercised += 1;
                        done = true;
                        break;
                    }
                    Ok(Outcome::Deferred) => deferrals += 1,
                    Err(failure) => {
                        first.get_or_insert(failure);
                        done = true;
                        break;
                    }
                }
            }
            if !done {
                first.get_or_insert(
                    "the injected interrupt never switched T, or never served the drain, at one boundary: the case did not exercise it",
                );
            }
        }
        crate::serial_println!(
            "[SLAB_WINDOW:op={}:partner={}:boundaries={}:exercised={}:deferrals={}]",
            if op == Op::Pop { "pop" } else { "push" },
            partner.name(),
            commit + 3,
            exercised,
            deferrals,
        );
    }
    if let Err(failure) = reentry_check(windows) {
        first.get_or_insert(failure);
    }
    if let Err(failure) = give_up_check(windows) {
        first.get_or_insert(failure);
    }
    match first {
        Some(failure) => Err(failure),
        None => Ok(()),
    }
}

/// The reentry check. `kthread_entry` frees T's closure box through the
/// same push window once the closure returns, so T can be switched out inside
/// the window after its own push committed, and the rewind leaves its saved
/// ELR at the window's start. W reading that ELR must not take it for T
/// suspended in its own window. Here T's own push commits first and the
/// injected interrupt lands in a later push window at a boundary before the
/// commit: W must find T's window returned and the order T's first.
fn reentry_check(windows: Windows) -> Result<(), &'static str> {
    const REENTRY_K: usize = PUSH_WINDOW / 2;
    let boundary = Boundary { op: Op::Push, partner: Partner::Preempt, k: REENTRY_K, windows };
    REENTRY.store(true, Ordering::SeqCst);
    let mut outcome = Err("reentry: W never read T's ELR inside the later window: the check did not reach its state");
    let mut deferrals = 0;
    for attempt in 1..=ATTEMPTS {
        match run_one(boundary, attempt) {
            Ok(Outcome::Exercised) => {
                outcome = Ok(());
                break;
            }
            Ok(Outcome::Deferred) => deferrals += 1,
            Err(failure) => {
                outcome = Err(failure);
                break;
            }
        }
    }
    REENTRY.store(false, Ordering::SeqCst);
    crate::serial_println!(
        "[SLAB_WINDOW:reentry:k={}:exercised={}:deferrals={}]",
        REENTRY_K,
        outcome.is_ok() as u8,
        deferrals,
    );
    outcome
}

/// The give-up check. W waits for T's injection for `W_WAIT_NS`; when it
/// stops waiting first (other boot tests can hold CPU A that long), T's
/// injection finds no W, and the case did not reach its boundary. With a
/// wait of 0, W stops before T injects: the attempt must be a deferral, not
/// a failure.
fn give_up_check(windows: Windows) -> Result<(), &'static str> {
    let boundary = Boundary { op: Op::Pop, partner: Partner::Preempt, k: 0, windows };
    W_WAIT_NS.store(0, Ordering::SeqCst);
    let outcome = run_one(boundary, 1);
    W_WAIT_NS.store(2 * WAIT_NS, Ordering::SeqCst);
    let gave_up = W_GAVE_UP.load(Ordering::SeqCst);
    crate::serial_println!(
        "[SLAB_WINDOW:give_up:w_gave_up={}:outcome={}]",
        gave_up as u8,
        match outcome {
            Ok(Outcome::Deferred) => "deferred",
            Ok(Outcome::Exercised) => "exercised",
            Err(_) => "FAIL",
        },
    );
    match outcome {
        Ok(Outcome::Deferred) if gave_up => Ok(()),
        Ok(Outcome::Deferred) => Err("give-up: W did not stop waiting with a wait of 0: the check did not reach its state"),
        Ok(Outcome::Exercised) => Err("give-up: a case whose W stopped waiting counted as exercised"),
        Err(failure) => Err(failure),
    }
}

/// The registry entry.
pub fn run() -> TestResult {
    if crate::task::scheduler::online_cpus() <= CPU_B {
        return TestResult::Fail("slab_window_oracle needs CPUs 1 and 2 online");
    }
    if !slab_fixture::install() {
        return TestResult::Fail("the slab fixture could not be installed");
    }
    let mut first = latency().err();
    match slab_fixture::windows() {
        Some(windows) => {
            if let Err(failure) = injection_cases(windows) {
                first.get_or_insert(failure);
            }
        }
        None => {
            crate::serial_println!("[SLAB_WINDOW:windows=absent]");
            first.get_or_insert("the slab hits have no restartable window");
        }
    }
    let _ = on_cpu(CPU_A, "swo_clean_a", slab_fixture::drain_local);
    let _ = on_cpu(CPU_B, "swo_clean_b", slab_fixture::drain_local);
    slab_fixture::shrink();
    let (refused, held, delivered) = super::window_pin::SLAB.counts();
    crate::serial_println!(
        "[WINDOW_PIN:slab:migration_refused={}:held={}:delivered={}]",
        refused, held, delivered
    );
    crate::serial_println!("[SLAB_WINDOW:verdict={}]", if first.is_some() { "FAIL" } else { "pass" });
    match first {
        Some(failure) => TestResult::Fail(failure),
        None => TestResult::Pass,
    }
}
