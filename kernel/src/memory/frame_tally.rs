//! A per-operation frame tally for the boot oracles (DEV-242(3a)).
//!
//! The process oracles used to compare the global frames-in-use count before
//! and after an operation. Since the slab layer took its pages from the frame
//! allocator (#3302), heap growth moves that count, and the oracles that run
//! beside other test threads also see those threads' frames. A tally counts
//! the operation's own frames instead: each frame the arming thread claims,
//! outside interrupt context and outside the kernel heap's layers, goes into
//! the tally's set, and leaves it when it is returned, by any thread. What is
//! left in the set when the oracle reads it is a frame the operation took and
//! kept.
//!
//! Excluded sites are the heap's own layers (slab pages, spans, vmap blocks
//! and the emergency reserve, which `kmem::heap_frames` accounts for) and the
//! kernel VA windows' table and extent-node pages, which a window keeps for
//! the next map (`kva::table_stamp`): 4 source files. Frames from the
//! other sites count: a page-table frame, a leaf, a kernel stack.
//!
//! One tally at a time; `arm` refuses while another is armed.

use core::sync::atomic::{AtomicUsize, Ordering};

pub use super::frame_tally_core::Reading;
use super::frame_tally_core::TallySet;

/// Slots in the set: at least four times the frames one oracle holds at its
/// peak (the 64-cycle retire oracle holds about 3,300 before its drain).
const SLOTS: usize = 16384;

static SET: TallySet<SLOTS> = TallySet::new();

/// 0: no tally. `BUSY`: one is being armed. Otherwise the owner's key.
static OWNER: AtomicUsize = AtomicUsize::new(0);
const BUSY: usize = 1;
/// Hooks between their armed check and their last touch of the set.
static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);

/// The owner classes a tally counts frames by (`FrameOwner`'s numbering;
/// 0 is a site the census does not name).
pub const KERNEL_STACKS: usize = super::frame_allocator::FrameOwner::KernelStacks as usize;

/// The source files whose frames belong to the heap's or the VA windows' own
/// accounting.
const EXCLUDED_FILES: [&str; 4] = [
    "memory/kmem.rs",
    "memory/heap.rs",
    "memory/large.rs",
    "memory/kva.rs",
];

/// Whether frames allocated in `file` (as the frame census names it) are
/// outside a tally.
pub(super) fn excluded(file: Option<&str>) -> bool {
    file.is_some_and(|file| EXCLUDED_FILES.contains(&file))
}

/// The running thread, as a key: its thread object's address on ARM64, its
/// id offset past the sentinels on x86. Read with no lock.
fn current_key() -> usize {
    #[cfg(target_arch = "aarch64")]
    return crate::per_cpu_aarch64::current_thread_ptr() as usize;
    #[cfg(target_arch = "x86_64")]
    return crate::per_cpu::current_thread_id_lock_free().map_or(0, |id| id as usize + 2);
}

fn in_interrupt() -> bool {
    crate::per_cpu::is_initialized() && crate::per_cpu::in_interrupt()
}

/// An armed tally. Dropping it disarms.
pub struct FrameTally {
    _private: (),
}

impl FrameTally {
    /// Arm a tally for the running thread.
    pub fn arm() -> Result<FrameTally, &'static str> {
        let key = current_key();
        if key <= BUSY {
            return Err("frame tally: no current thread");
        }
        OWNER
            .compare_exchange(0, BUSY, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| "frame tally: another tally is armed")?;
        while IN_FLIGHT.load(Ordering::Acquire) != 0 {
            core::hint::spin_loop();
        }
        SET.clear();
        OWNER.store(key, Ordering::Release);
        Ok(FrameTally { _private: () })
    }

    pub fn reading(&self) -> Reading {
        SET.reading()
    }

    /// Up to `out.len()` frames claimed under the tally and still held.
    pub fn live_frames(&self, out: &mut [(u64, usize)]) -> usize {
        SET.live_frames(out)
    }
}

impl Drop for FrameTally {
    fn drop(&mut self) {
        OWNER.store(0, Ordering::Release);
    }
}

/// Whether a tally is armed, so the allocator reads a returned frame's site
/// only when one is.
#[inline]
pub(super) fn armed() -> bool {
    OWNER.load(Ordering::Acquire) > BUSY
}

/// The allocator claimed frame `pfn`; `describe` gives its site's census file
/// and its owner class.
#[inline]
pub(super) fn note_claim(pfn: u64, describe: impl FnOnce() -> (Option<&'static str>, usize)) {
    if OWNER.load(Ordering::Acquire) <= BUSY {
        return;
    }
    IN_FLIGHT.fetch_add(1, Ordering::AcqRel);
    let owner = OWNER.load(Ordering::Acquire);
    if owner > BUSY && owner == current_key() && !in_interrupt() {
        let (file, class) = describe();
        if !excluded(file) {
            SET.insert(pfn, class);
        }
    }
    IN_FLIGHT.fetch_sub(1, Ordering::Release);
}

/// The global frames in use, as the old oracles read them: after the stack
/// window gives back the frames of stacks already freed (x86 keeps them on
/// a pending list until a flush; ARM64 flushes at each release).
fn used_frames() -> usize {
    super::kva::flush(super::kva::WindowId::Stack);
    let stats = super::frame_allocator::memory_stats();
    stats.managed_frames.saturating_sub(stats.free_frames)
}

/// One oracle window: a tally armed for it, and the global counts that
/// explain the used-frame count's movement across it.
pub struct OracleWindow {
    tally: FrameTally,
    used: usize,
    heap: usize,
    tables: usize,
    nodes: usize,
}

/// What an oracle window ended with.
pub struct ClosedWindow {
    pub reading: Reading,
    /// The global frames-in-use count's movement, which the oracles compared
    /// before this tally (diagnostic only).
    pub used_delta: i64,
    /// Of that movement: heap frames (`kmem::heap_frames`), and the VA
    /// windows' table and node pages (`kva::structure_pages`).
    pub heap_delta: i64,
    pub kva_tables_delta: i64,
    pub kva_nodes_delta: i64,
    live: [(u64, usize); 4],
    listed: usize,
}

impl OracleWindow {
    pub fn open() -> Result<OracleWindow, &'static str> {
        let used = used_frames();
        let heap = super::kmem::heap_frames().0;
        let (tables, nodes) = super::kva::structure_pages();
        let tally = FrameTally::arm()?;
        Ok(OracleWindow {
            tally,
            used,
            heap,
            tables,
            nodes,
        })
    }

    /// Read the tally and disarm it. The stack window's flush (in
    /// `used_frames`) runs first, so x86 stacks the window freed are back.
    pub fn close(self) -> ClosedWindow {
        let used = used_frames();
        let reading = self.tally.reading();
        let mut live = [(0, 0); 4];
        let listed = self.tally.live_frames(&mut live);
        drop(self.tally);
        let heap = super::kmem::heap_frames().0;
        let (tables, nodes) = super::kva::structure_pages();
        ClosedWindow {
            reading,
            used_delta: used as i64 - self.used as i64,
            heap_delta: heap as i64 - self.heap as i64,
            kva_tables_delta: tables as i64 - self.tables as i64,
            kva_nodes_delta: nodes as i64 - self.nodes as i64,
            live,
            listed,
        }
    }
}

impl ClosedWindow {
    /// The operation kept 0 of the frames it claimed, and the set did not
    /// overflow (an overflowed set misses claims).
    pub fn kept_nothing(&self) -> bool {
        self.reading.live() == 0 && !self.reading.overflowed
    }

    /// The used-frame movement the heap and the VA windows do not explain.
    /// Other CPUs' threads move it too, so it is printed, not judged.
    pub fn unexplained(&self) -> i64 {
        self.used_delta - self.heap_delta - self.kva_tables_delta - self.kva_nodes_delta
    }

    /// Print the window's reading and up to four frames it kept, with the code
    /// that allocated each.
    pub fn print(&self, label: &str) {
        let reading = &self.reading;
        crate::serial_println!(
            "[FRAME_TALLY:{}:taken={}:returned={}:live={}:foreign={}:overflowed={}:kstack_returned={}:used_delta={}:heap_delta={}:kva_tables_delta={}:kva_nodes_delta={}:unexplained={}]",
            label,
            reading.taken.iter().sum::<u64>(),
            reading.returned.iter().sum::<u64>(),
            reading.live(),
            reading.foreign,
            u8::from(reading.overflowed),
            reading.returned[KERNEL_STACKS],
            self.used_delta,
            self.heap_delta,
            self.kva_tables_delta,
            self.kva_nodes_delta,
            self.unexplained()
        );
        for &(pfn, class) in &self.live[..self.listed] {
            match super::frame_allocator::allocated_site(pfn) {
                Some(site) => crate::serial_println!(
                    "[FRAME_TALLY_KEPT:{}:pfn={:#x}:class={}:site={}:{}]",
                    label,
                    pfn,
                    class,
                    site.file(),
                    site.line()
                ),
                None => crate::serial_println!(
                    "[FRAME_TALLY_KEPT:{}:pfn={:#x}:class={}:site=?]",
                    label,
                    pfn,
                    class
                ),
            }
        }
    }
}

/// The allocator took frame `pfn` back from a site in `file`.
#[inline]
pub(super) fn note_return(pfn: u64, file: impl FnOnce() -> Option<&'static str>) {
    if OWNER.load(Ordering::Acquire) <= BUSY {
        return;
    }
    IN_FLIGHT.fetch_add(1, Ordering::AcqRel);
    let owner = OWNER.load(Ordering::Acquire);
    if owner > BUSY
        && SET.remove(pfn).is_none()
        && owner == current_key()
        && !in_interrupt()
        && !excluded(file())
    {
        SET.note_foreign();
    }
    IN_FLIGHT.fetch_sub(1, Ordering::Release);
}
