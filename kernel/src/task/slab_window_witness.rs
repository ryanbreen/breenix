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
//! That holds only while T cannot have run anywhere else. Preempt keeps T
//! pinned to A. Migrate moves T's pin to CPU B, and V holds B (preemption
//! off) until U has read, for a bounded wait: when that wait passes first
//! (other boot tests can keep U off CPU A that long), T may run its window
//! on B before U reads, and then neither the ELR nor T's returned flag says
//! which CPU the window used (#3579's merge gate: T ran it on B, and the
//! read gave "T first on A"). U records whether V's hold had run out of
//! time by the end of its read; such a read places T on neither CPU, and
//! the attempt is injected again. A hold that ends because T recorded its
//! result does not count: T's window then ran while V still held B, so on
//! A. U can also stop waiting before T injects; it then does not read T's
//! ELR, and its stop ends V's hold, so that read places T on neither CPU.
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
    /// Migrate: V's hold on CPU B had run out of time by the end of U's
    /// read, so T was free to run on B. False for Preempt, which has no
    /// holder.
    pub b_free: bool,
    /// Migrate: U stopped waiting for T's injection without reading T's
    /// ELR. Its stop ends V's hold, so T was free to run on B whenever it
    /// then injected. False for Preempt, whose give-up the oracle handles before
    /// the order.
    pub gave_up: bool,
}

/// The order a read sets for the case's expectation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    /// The injected interrupt switched T out inside its window.
    PartnerFirst,
    /// The injected reschedule did not switch T: T's window ran on A first.
    TFirstOnA,
    /// T was free to run on CPU B before the read ended: the read does not
    /// say where T's window ran, so the case did not reach its boundary.
    Unplaced,
}

/// The order `read` sets.
pub fn order(read: Read) -> Order {
    if read.b_free || read.gave_up {
        Order::Unplaced
    } else if !read.returned && (read.lo..=read.hi).contains(&read.elr) {
        Order::PartnerFirst
    } else {
        Order::TFirstOnA
    }
}
