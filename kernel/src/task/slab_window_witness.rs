//! What a partner's read of T's saved ELR says about the order in
//! `slab_window_oracle`'s switching cases (Migrate and Preempt).
//!
//! U (Migrate) or W (Preempt) runs on CPU A once T has left it and reads the
//! ELR T's context holds. An ELR inside the injected window, read before T's
//! window returned, says the injected interrupt switched T out there: the
//! partner goes first and T reruns the window from its start on the CPU it
//! resumes on. Otherwise the injected reschedule did not switch T, and T's
//! window ran on A first.
//!
//! Dependency-free: a pure function of what the partner read, so the host
//! test `tools/kmem-host-tests/tests/slab_window_witness.rs` checks it.

/// What the partner read for T on CPU A.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Read {
    /// The ELR T's context held.
    pub elr: u64,
    /// The start of the window a rewind sends T to (or the boundary itself
    /// after the commit) and the boundary: an ELR in `lo..=hi` is T suspended
    /// in its injected window.
    pub lo: u64,
    pub hi: u64,
    /// T had returned from the injected window to the landing.
    pub returned: bool,
    /// Migrate: V had stopped holding CPU B by the end of U's read, so T was
    /// free to run on B. Always false for Preempt.
    pub b_free: bool,
}

/// The order a read sets for the case's expectation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    /// The injected interrupt switched T out inside its window.
    PartnerFirst,
    /// The injected reschedule did not switch T: T's window ran on A first.
    TFirstOnA,
}

/// The order `read` sets.
pub fn order(read: Read) -> Order {
    if !read.returned && (read.lo..=read.hi).contains(&read.elr) {
        Order::PartnerFirst
    } else {
        Order::TFirstOnA
    }
}
