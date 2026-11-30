//! The profiling instrument's capture gate: who may write a capture's samples
//! and counters, and when a stopped capture is quiet. It depends only on
//! `core`, so `tests/profile_gate.rs` runs it on the host.
//!
//! - A capture has a generation, nonzero, new at each open. A writer enters
//!   for one generation (`enter`) and is refused unless that capture is live,
//!   so work that began in one capture does not count into a later one.
//! - A writer holds its CPU's count until it leaves. Writers run with local
//!   IRQs masked, so a writer stays on the CPU whose count it raised.
//! - Closing clears the live flag and then waits until each CPU's count is
//!   zero. The count is raised before the flag is read and the flag is
//!   cleared before the counts are read, all sequentially consistent: either
//!   the writer sees the capture closed and leaves, or the closer sees it
//!   inside and waits. After `close` returns no writer touches the capture
//!   until the next `open` (claim-lint:ok: tests/profile_gate.rs drives this
//!   interleaving).
//! - One control operation runs at a time (`control`); a second is refused
//!   rather than made to spin, because control runs in preemptible syscall
//!   context.
//! - The capture's contents have a number that each open, close and clear
//!   changes. A dump read in several operations pins the number it began on,
//!   and a read of other contents is refused (`Control::dump`): a dump that
//!   spans a reset or a new capture fails instead of mixing the two
//!   (claim-lint:ok: tests/profile_gate.rs drives that interleaving).
//! - Image records (which file each process had mapped where) stay open
//!   longer than samples. Stop closes the capture to samples and counters and
//!   waits for their writers, then takes the image snapshot of the processes
//!   still running, and only then closes image recording (`Control::stop`).
//!   Each sample is then older than the snapshot, and a mapping removed
//!   before the snapshot was read is recorded by its own change.
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

pub struct Gate<const CPUS: usize> {
    active: AtomicBool,
    generation: AtomicU64,
    control: AtomicBool,
    /// The contents' number; only the control token's holder changes it.
    contents: AtomicU64,
    /// The generation whose image records may still be added, or 0. It
    /// outlives the capture's close until stop's image snapshot is taken.
    images: AtomicU64,
    writers: [AtomicU32; CPUS],
}

/// Why a dump read is refused.
#[derive(Debug, PartialEq, Eq)]
pub enum DumpRefusal {
    /// A capture is live, so its contents are still changing.
    Live,
    /// The contents changed since the dump pinned them.
    Stale,
}

impl<const CPUS: usize> Gate<CPUS> {
    pub const fn new() -> Self {
        Self {
            active: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            control: AtomicBool::new(false),
            contents: AtomicU64::new(0),
            images: AtomicU64::new(0),
            writers: [const { AtomicU32::new(0) }; CPUS],
        }
    }

    /// Whether a capture is live: the one relaxed load a hook pays while the
    /// instrument is stopped.
    #[inline(always)]
    pub fn active(&self) -> bool {
        self.active.load(Ordering::Relaxed)
    }

    /// The live capture's generation, or 0 when no capture is live.
    #[inline(always)]
    pub fn live(&self) -> u64 {
        if self.active() {
            self.generation.load(Ordering::Relaxed)
        } else {
            0
        }
    }

    /// The generation whose image records may be added, or 0. Image writers
    /// check it under the image table's lock.
    #[inline(always)]
    pub fn images(&self) -> u64 {
        self.images.load(Ordering::Acquire)
    }

    /// Enter capture `generation` as a writer on `cpu`; no writer is returned
    /// when that capture is not live. The caller has local IRQs masked until the writer
    /// drops.
    #[inline(always)]
    pub fn enter(&self, cpu: usize, generation: u64) -> Option<Writer<'_>> {
        let count = self.writers.get(cpu)?;
        if generation == 0 {
            return None;
        }
        count.fetch_add(1, Ordering::SeqCst);
        if self.active.load(Ordering::SeqCst) && self.generation.load(Ordering::SeqCst) == generation {
            Some(Writer { count })
        } else {
            count.fetch_sub(1, Ordering::Release);
            None
        }
    }

    /// The control token, unless another control operation holds it.
    pub fn control(&self) -> Option<Control<'_, CPUS>> {
        self.control
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .ok()
            .map(|_| Control { gate: self })
    }
}

impl<const CPUS: usize> Default for Gate<CPUS> {
    fn default() -> Self {
        Self::new()
    }
}

/// A writer inside a live capture; leaving is dropping it.
pub struct Writer<'a> {
    count: &'a AtomicU32,
}

impl Drop for Writer<'_> {
    #[inline(always)]
    fn drop(&mut self) {
        self.count.fetch_sub(1, Ordering::Release);
    }
}

/// The one running control operation.
pub struct Control<'a, const CPUS: usize> {
    gate: &'a Gate<CPUS>,
}

impl<const CPUS: usize> Control<'_, CPUS> {
    /// Open a new capture and return its generation. The caller has reset the
    /// capture's state, with no capture live.
    pub fn open(&self) -> u64 {
        // Only the control token's holder changes the generation.
        let generation = self.gate.generation.load(Ordering::Relaxed).wrapping_add(1).max(1);
        self.gate.generation.store(generation, Ordering::SeqCst);
        self.changed();
        self.gate.images.store(generation, Ordering::Release);
        self.gate.active.store(true, Ordering::SeqCst);
        generation
    }

    /// Stop the live capture: close it to samples and counters and wait for
    /// their writers (`close`), run `snapshot` with the stopped generation
    /// while image recording is still open, then close image recording.
    /// False when no capture was live. The caller then excludes image writers
    /// that saw recording open (the table lock they check it under).
    pub fn stop(&self, spin: impl FnMut(), snapshot: impl FnOnce(u64)) -> bool {
        let generation = self.gate.generation.load(Ordering::Relaxed);
        if !self.close(spin) {
            return false;
        }
        snapshot(generation);
        self.gate.images.store(0, Ordering::Release);
        true
    }

    /// Close the live capture and wait until no writer is inside it, calling
    /// `spin` once per wait round. False when no capture was live.
    pub fn close(&self, mut spin: impl FnMut()) -> bool {
        if !self.gate.active.swap(false, Ordering::SeqCst) {
            return false;
        }
        for count in self.gate.writers.iter() {
            while count.load(Ordering::SeqCst) != 0 {
                spin();
            }
        }
        self.changed();
        true
    }

    /// The caller cleared the capture's state.
    pub fn clear(&self) {
        self.changed();
    }

    /// The contents' number, for a dump to pin.
    pub fn contents(&self) -> u64 {
        self.gate.contents.load(Ordering::Relaxed)
    }

    /// Whether a dump that pinned `pin` may read now.
    pub fn dump(&self, pin: u64) -> Result<(), DumpRefusal> {
        if self.gate.active.load(Ordering::SeqCst) {
            Err(DumpRefusal::Live)
        } else if self.contents() != pin {
            Err(DumpRefusal::Stale)
        } else {
            Ok(())
        }
    }

    fn changed(&self) {
        self.gate.contents.fetch_add(1, Ordering::Relaxed);
    }
}

impl<const CPUS: usize> Drop for Control<'_, CPUS> {
    fn drop(&mut self) {
        self.gate.control.store(false, Ordering::Release);
    }
}

/// Whether an EL0 sample at `pc` fired during the kernel's IRQ-masked return:
/// the CPU last returned to EL0 at `return_pc` at counter `return_at`, and the
/// timer that fired had compare value `deadline`. The generic timer's
/// condition is met once the counter reaches the compare value, so a deadline
/// at or before the return means the interrupt was pending while the kernel
/// returned with IRQs masked and was taken at the first user instruction. A
/// later deadline means user code ran until it, even at the same PC.
#[inline(always)]
pub fn masked_return(el1: bool, pc: u64, return_pc: u64, return_at: u64, deadline: u64) -> bool {
    !el1 && return_at != 0 && pc == return_pc && deadline <= return_at
}
