use core::sync::atomic::{AtomicI32, AtomicU64, Ordering};

use crate::signal::constants::{SIGTRAP, SI_KERNEL, TRAP_TRACE};

pub(crate) const fn from_userspace(cs: u64) -> bool {
    cs & 3 == 3
}

/// A trap that the thread took, handed to the signal return path without
/// PROCESS_MANAGER. Only the thread itself records one, and takes it.
#[derive(Default)]
pub(crate) struct PendingTrap {
    /// The SIGTRAP's si_code, or 0 when there is none.
    code: AtomicI32,
    address: AtomicU64,
}

impl PendingTrap {
    /// An INT3. Its SIGTRAP names no address, and the program goes on behind
    /// it, where the processor left the program counter.
    pub(crate) fn breakpoint(&self) {
        self.record(SI_KERNEL, 0);
    }

    /// The instruction before `next` ran with the program's own trap flag set.
    pub(crate) fn trace(&self, next: u64) {
        self.record(TRAP_TRACE, next);
    }

    fn record(&self, code: i32, address: u64) {
        self.address.store(address, Ordering::Relaxed);
        self.code.store(code, Ordering::Release);
    }

    pub(crate) fn is_pending(&self) -> bool {
        self.code.load(Ordering::Acquire) != 0
    }

    pub(crate) fn take(&self) -> Option<(u32, i32, u64)> {
        let code = self.code.swap(0, Ordering::AcqRel);
        (code != 0).then(|| (SIGTRAP, code, self.address.load(Ordering::Relaxed)))
    }
}
