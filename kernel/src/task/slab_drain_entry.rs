//! Which interrupt entry served the slab window oracle's Drain partner
//! (`task/slab_window_oracle.rs`; review of #3537, fix-only round).
//!
//! T injects one interrupt on CPU A while R's `SGI_SLAB_DRAIN` is in flight.
//! The interrupt that entry dispatches need not be the drain SGI: a timer
//! pending at the same time can take it, and the SGI then runs later as an
//! ordinary IRQ, after T's window has already gone on. Such a late drain
//! leaves a postcommit boundary looking right and a precommit boundary
//! looking wrong, so the case counts the drain only when it ran on the
//! injected entry. T reads CPU A's IRQ entry count with A's interrupts
//! masked just before it enters the vector; the injected entry is the next
//! one. The drain's fixture hook reads the same count when it acknowledges.
//! Pure, so the host test `tools/kmem-host-tests/tests/slab_drain_entry.rs`
//! checks it.

/// How the drain SGI's acknowledgement of R's request relates to the
/// interrupt T injected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrainEntry {
    /// One acknowledgement, from the injected entry.
    Injected,
    /// One acknowledgement, from an entry after the injected one: the
    /// injected entry served another interrupt. The case did not exercise
    /// its boundary and is injected again.
    Later,
    /// No acknowledgement, more than one, or one recorded at or before the
    /// count T read.
    Wrong,
}

/// Classify the drain's record: `acks` acknowledgements, the last recorded
/// at CPU A's IRQ entry count `acked_at`, against the count `before` T read
/// before it injected.
pub fn drain_entry(acks: u32, before: u64, acked_at: u64) -> DrainEntry {
    let injected = before.wrapping_add(1);
    match acks {
        1 if acked_at == injected => DrainEntry::Injected,
        1 if acked_at > injected => DrainEntry::Later,
        _ => DrainEntry::Wrong,
    }
}
