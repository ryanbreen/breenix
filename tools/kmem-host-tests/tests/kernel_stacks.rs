//! E1-10: kernel stacks (E1 plan 1.3 and 11, "kernel stacks from the buddy"),
//! driven through the kernel's own `kstack_core.rs`.

// The pool's `free` is the kernel's; this file only allocates.
#[allow(dead_code)]
#[path = "../../../kernel/src/memory/kstack_core.rs"]
mod kstack_core;

/// The kernel's stack allocator on the 512 MiB rig: one stack per call, or
/// `None` when it refuses. Today that is ARM64's 32 MiB pool.
fn rig_allocator() -> impl FnMut() -> Option<usize> {
    let mut pool = kstack_core::Pool::new();
    move || pool.allocate()
}

/// The thread limit is memory, not a pool: 1,000 stacks (64 MiB of a 512 MiB
/// machine) are each given.
#[test]
fn a_thousand_kernel_stacks_fit_on_the_rig() {
    let mut allocate = rig_allocator();
    for n in 1..=1000 {
        assert!(allocate().is_some(), "the kernel refused stack {n} of 1000");
    }
}
