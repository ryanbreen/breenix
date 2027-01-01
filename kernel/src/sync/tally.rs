//! A count of the things there are of a kind, with a part for each processor, so that
//! one that comes or goes writes no cache line that another processor writes. Reading
//! it adds the parts.

use core::sync::atomic::{AtomicIsize, Ordering};

#[cfg(any(target_os = "none", target_os = "breenix"))]
const PARTS: usize = crate::task::scheduler::MAX_CPUS;
#[cfg(not(any(target_os = "none", target_os = "breenix")))]
const PARTS: usize = 1;

#[repr(align(128))]
struct Part(AtomicIsize);

pub struct Tally([Part; PARTS]);

impl Tally {
    pub const fn new() -> Self {
        Self([const { Part(AtomicIsize::new(0)) }; PARTS])
    }

    /// One more, or with `by` of -1 one less. Any context.
    #[inline]
    pub fn add(&self, by: isize) {
        #[cfg(any(target_os = "none", target_os = "breenix"))]
        let part = crate::task::scheduler::current_cpu();
        #[cfg(not(any(target_os = "none", target_os = "breenix")))]
        let part = 0;
        self.0[part].0.fetch_add(by, Ordering::Relaxed);
    }

    /// How many there are. The parts are read one after another, so what comes and
    /// goes meanwhile may be in the sum or not.
    pub fn total(&self) -> usize {
        let sum: isize = self.0.iter().map(|part| part.0.load(Ordering::Relaxed)).sum();
        sum.max(0) as usize
    }
}
