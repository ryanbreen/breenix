//! The kernel's `signal` module as `types` sees it: its constants and types,
//! compiled unchanged, and the timers it names.

#[path = "../../../kernel/src/signal/constants.rs"]
pub mod constants;

// The kernel's CPU-time accounting, exec and lockup paths use items of this
// file that the host model does not.
#[allow(dead_code)]
#[path = "../../../kernel/src/signal/types.rs"]
pub mod types;

/// A signal's sender as its reader knows it. The rows here are all of the first
/// namespaces, where that is what the sender gave.
#[cfg(test)]
pub mod origin {
    pub struct Origin(pub super::types::SigInfo);
    impl Origin {
        pub fn read_by<Reader>(&self, _: &Reader) -> super::types::SigInfo {
            self.0
        }
    }
}

pub use crate::stubs::timers;
#[cfg(test)]
pub use types::{monotonic_micros, monotonic_nanos, IntervalTimers, SigInfo, ThreadSignals};
