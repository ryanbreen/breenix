//! Which switch `preempt_window_oracle`'s U read for T
//! (docs/plans/phase3-gap-plan-20261201.md section 23.7(2), the switch
//! witness).
//!
//! U is the first thread to run on CPU A after T leaves it, and it reads the
//! ELR T's context holds. The oracle counts a migrating case as exercised
//! only when that read is the switch the injected interrupt made.
//!
//! The ELR alone cannot say so (#3568). The windows are the kernel's own
//! preempt-count routines, which T runs again after its injected window
//! returns: its record reads `preempt_count()`, and `kthread_exit` reads it
//! again. When the switch decision gave the injected interrupt up, T stays on
//! A, and an interrupt that later switches it out inside one of those calls
//! is rewound to the window's start, the same ELR the injected switch saves.
//! So the read counts only while T had not yet returned to the landing: until
//! then the injected window is the only code T has run since the interrupt.
//!
//! Dependency-free: a pure function of what U read.

/// What U read for T when it first ran on CPU A after the injection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Read {
    /// The ELR T's context held.
    pub elr: u64,
    /// Whether T had returned from the injected window to the landing.
    pub returned: bool,
}

/// The instructions between the boundary `hi` and the ELR the injected
/// interrupt's switch saved for T, when the read is that switch: an ELR in
/// `lo..=hi`, read before T returned. `lo..=hi` runs from the start of the
/// window that holds the boundary, where a rewind sends it, through the
/// boundary itself.
pub fn switched_back(read: Read, lo: u64, hi: u64) -> Option<u64> {
    if read.returned || !(lo..=hi).contains(&read.elr) {
        return None;
    }
    Some((hi - read.elr) / 4)
}
