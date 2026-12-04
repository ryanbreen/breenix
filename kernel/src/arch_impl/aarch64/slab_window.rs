//! The ARM64 slab magazine hit without the interrupt mask
//! (docs/plans/phase3-gap-plan-20261201.md section 24), as a restartable
//! sequence after B. N. Bershad, D. D. Redell and J. R. Ellis, "Fast Mutual
//! Exclusion for Uniprocessors", ASPLOS 1992.
//!
//! A CPU's magazines are its own: only the owner edits them, and another CPU
//! asks the owner to drain them (`memory::kmem::drain_interrupt`). Each of
//! the two routines below has a window, from its first instruction through
//! its commit (the count's `stlr`), that resolves the executing CPU from
//! `TPIDR_EL1`, finds its loaded magazine of the class and makes at most one
//! store before the commit, to a slot past the published count. An IRQ or
//! FIQ taken inside a window resumes at the window's start
//! (`percpu::rewind_preempt_window`, `handle_irq`'s first statement), so an
//! interrupted hit runs again from the start on the CPU the thread resumes
//! on, after anything the interrupt did to that CPU's magazines. Neither
//! routine masks interrupts.
//!
//! The routines read their layout from a root (`FastRoot`), so the kernel's
//! caches and a test fixture run the same instructions:
//! `[0]` the per-CPU array's first entry, `[8]` its span in bytes, `[16]` its
//! stride, `[24]` the cache's slot table, `[32]` the slot count, `[40]` the
//! offset of the class pairs in a CPU's block and `[48]` the offset of its
//! frozen word. A CPU that cannot be resolved, a null slot, a frozen owner,
//! a null magazine and an empty (pop) or full (push) magazine miss; the
//! caller then takes the owner's slow path with interrupts masked.
//!
//! `breenix_slab_pop(class: x0, root: x1) -> object: x0`, 0 on a miss.
//! `breenix_slab_push(class: x0, object: x1, root: x2) -> x0`, 1 when
//! pushed, 0 on a miss. The windows' instructions are pinned by
//! `tests/arm64_slab_magazine_structure.rs`, and the kernel test
//! `task/slab_window_oracle.rs` interrupts them at each boundary.

use core::sync::atomic::{AtomicU64, Ordering};

/// A window root: see the module comment for its words.
#[repr(C)]
pub struct FastRoot {
    first: AtomicU64,
    span: AtomicU64,
    stride: AtomicU64,
    slots: AtomicU64,
    slot_count: AtomicU64,
    pairs_off: AtomicU64,
    frozen_off: AtomicU64,
}

impl FastRoot {
    /// A root whose slot count is 0, so each window misses.
    pub const fn new() -> Self {
        Self {
            first: AtomicU64::new(0),
            span: AtomicU64::new(0),
            stride: AtomicU64::new(0),
            slots: AtomicU64::new(0),
            slot_count: AtomicU64::new(0),
            pairs_off: AtomicU64::new(0),
            frozen_off: AtomicU64::new(0),
        }
    }

    /// Point the root at a slot table of `count` entries, with the per-CPU
    /// array's layout and the block offsets. The slot count is stored last,
    /// with release, so a window that reads it nonzero reads the rest.
    pub fn install(&self, slots: u64, count: u64, pairs_off: u64, frozen_off: u64) {
        let (first, stride, cpus) = crate::per_cpu_aarch64::cpu_data_array();
        self.first.store(first, Ordering::Relaxed);
        self.span.store(stride * cpus as u64, Ordering::Relaxed);
        self.stride.store(stride, Ordering::Relaxed);
        self.slots.store(slots, Ordering::Relaxed);
        self.pairs_off.store(pairs_off, Ordering::Relaxed);
        self.frozen_off.store(frozen_off, Ordering::Relaxed);
        self.slot_count.store(count, Ordering::Release);
    }

    pub fn as_u64(&self) -> u64 {
        self as *const Self as u64
    }
}

impl Default for FastRoot {
    fn default() -> Self {
        Self::new()
    }
}

// The per-CPU entry's `cpu_id` is its first word (`PerCpuData`), and each
// entry is 64-byte aligned, which the resolve's alignment test relies on.
const _: () = assert!(
    core::mem::align_of::<crate::per_cpu_aarch64::PerCpuData>() == 64
        && core::mem::offset_of!(crate::per_cpu_aarch64::PerCpuData, cpu_id) == 0
);

core::arch::global_asm!(
    ".pushsection .text.breenix_slab, \"ax\"",
    ".balign 4",
    ".global breenix_slab_pop",
    ".global breenix_slab_pop_commit",
    ".type breenix_slab_pop, %function",
    "breenix_slab_pop:",
    "    mrs x9, tpidr_el1",
    "    ldr x10, [x1]",
    "    sub x10, x9, x10",
    "    ldr x11, [x1, #8]",
    "    cmp x10, x11",
    "    b.hs 9f",
    "    tst x10, #63",
    "    b.ne 9f",
    "    ldr x11, [x9]",
    "    ldr x12, [x1, #16]",
    "    mul x12, x11, x12",
    "    cmp x12, x10",
    "    b.ne 9f",
    "    ldr x12, [x1, #32]",
    "    cmp x11, x12",
    "    b.hs 9f",
    "    ldr x12, [x1, #24]",
    "    add x12, x12, x11, lsl #3",
    "    ldar x12, [x12]",
    "    cbz x12, 9f",
    "    ldr x13, [x1, #48]",
    "    ldr x13, [x12, x13]",
    "    cbnz x13, 9f",
    "    ldr x13, [x1, #40]",
    "    add x12, x12, x13",
    "    add x12, x12, x0, lsl #4",
    "    ldr x12, [x12]",
    "    cbz x12, 9f",
    "    add x13, x12, #8",
    "    ldar w14, [x13]",
    "    cbz w14, 9f",
    "    sub w14, w14, #1",
    "    add x15, x12, #16",
    "    ldr x15, [x15, x14, lsl #3]",
    "breenix_slab_pop_commit:",
    "    stlr w14, [x13]",
    "    mov x0, x15",
    "    ret",
    "9:",
    "    mov x0, xzr",
    "    ret",
    ".size breenix_slab_pop, . - breenix_slab_pop",
    ".global breenix_slab_push",
    ".global breenix_slab_push_commit",
    ".type breenix_slab_push, %function",
    "breenix_slab_push:",
    "    mrs x9, tpidr_el1",
    "    ldr x10, [x2]",
    "    sub x10, x9, x10",
    "    ldr x11, [x2, #8]",
    "    cmp x10, x11",
    "    b.hs 9f",
    "    tst x10, #63",
    "    b.ne 9f",
    "    ldr x11, [x9]",
    "    ldr x12, [x2, #16]",
    "    mul x12, x11, x12",
    "    cmp x12, x10",
    "    b.ne 9f",
    "    ldr x12, [x2, #32]",
    "    cmp x11, x12",
    "    b.hs 9f",
    "    ldr x12, [x2, #24]",
    "    add x12, x12, x11, lsl #3",
    "    ldar x12, [x12]",
    "    cbz x12, 9f",
    "    ldr x13, [x2, #48]",
    "    ldr x13, [x12, x13]",
    "    cbnz x13, 9f",
    "    ldr x13, [x2, #40]",
    "    add x12, x12, x13",
    "    add x12, x12, x0, lsl #4",
    "    ldr x12, [x12]",
    "    cbz x12, 9f",
    "    add x13, x12, #8",
    "    ldar w14, [x13]",
    "    ldr w15, [x12, #12]",
    "    cmp w14, w15",
    "    b.hs 9f",
    "    add x15, x12, #16",
    "    str x1, [x15, x14, lsl #3]",
    "    add w14, w14, #1",
    "breenix_slab_push_commit:",
    "    stlr w14, [x13]",
    "    mov x0, #1",
    "    ret",
    "9:",
    "    mov x0, xzr",
    "    ret",
    ".size breenix_slab_push, . - breenix_slab_push",
    ".popsection",
);

extern "C" {
    fn breenix_slab_pop(class: usize, root: u64) -> u64;
    fn breenix_slab_pop_commit();
    fn breenix_slab_push(class: usize, object: u64, root: u64) -> u64;
    fn breenix_slab_push_commit();
}

/// One object of `class` from this CPU's loaded magazine; absent on a miss.
#[inline(always)]
pub fn pop(class: usize, root: &FastRoot) -> Option<core::ptr::NonNull<u8>> {
    // SAFETY: the routine reads the root and the owner's own block and
    // magazine, and restarts if interrupted before its commit.
    core::ptr::NonNull::new(unsafe { breenix_slab_pop(class, root.as_u64()) } as *mut u8)
}

/// Push `object` onto this CPU's loaded magazine of `class`; false on a miss.
#[inline(always)]
pub fn push(class: usize, object: core::ptr::NonNull<u8>, root: &FastRoot) -> bool {
    // SAFETY: as in `pop`; the one store before the commit is to a slot past
    // the published count, which only the owner reads.
    unsafe { breenix_slab_push(class, object.as_ptr() as u64, root.as_u64()) != 0 }
}

/// The pop's window: its first instruction and its commit, inclusive.
#[inline(always)]
pub fn pop_window() -> (u64, u64) {
    (breenix_slab_pop as usize as u64, breenix_slab_pop_commit as usize as u64)
}

/// The push's window.
#[inline(always)]
pub fn push_window() -> (u64, u64) {
    (breenix_slab_push as usize as u64, breenix_slab_push_commit as usize as u64)
}
