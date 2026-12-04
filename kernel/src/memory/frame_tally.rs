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
//! and the emergency reserve, which `kmem::heap_frames` accounts for): 3
//! source files. The kernel VA windows' table and extent-node pages (kva.rs)
//! are counted in a class of their own, `KVA_STRUCTURE`: a window keeps them
//! across unmaps, so a window may keep as many as the windows' installed
//! structure grew, and no more. Frames from the other sites count as kept: a
//! page-table frame, a leaf, a kernel stack.
//!
//! Frames the owner returns that the tally did not claim are counted by class
//! as foreign returns.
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
///
/// The armer and the hooks follow a store-then-load handshake on `OWNER` and
/// `IN_FLIGHT`, the 4 accesses `SeqCst`: a hook raises `IN_FLIGHT` and then
/// reads `OWNER`, and `arm` writes `BUSY` and then reads `IN_FLIGHT`. In the
/// single total order of `SeqCst` operations one of the two sees the other's
/// write, so a hook that still sees the previous owner is counted in
/// `IN_FLIGHT` before `arm` clears the set.
static OWNER: AtomicUsize = AtomicUsize::new(0);
const BUSY: usize = 1;
/// Hooks between their armed check and their last touch of the set.
static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);

/// The owner classes a tally counts frames by (`FrameOwner`'s numbering;
/// 0 is a site the census does not name).
pub const KERNEL_STACKS: usize = super::frame_allocator::FrameOwner::KernelStacks as usize;
/// The VA windows' table and extent-node pages (kva.rs).
pub const KVA_STRUCTURE: usize = 8;

/// The source files whose frames belong to the heap's own accounting.
const HEAP_FILES: [&str; 3] = ["memory/kmem.rs", "memory/heap.rs", "memory/large.rs"];
/// The source file whose frames are the VA windows' own structure.
const KVA_FILE: &str = "memory/kva.rs";

/// The class a frame from `file` with owner class `class` is counted in, or
/// no class for a heap frame, which a tally does not count.
pub(super) fn tally_class(file: Option<&str>, class: usize) -> Option<usize> {
    match file {
        Some(file) if HEAP_FILES.contains(&file) => None,
        Some(KVA_FILE) => Some(KVA_STRUCTURE),
        _ => Some(class),
    }
}

/// The running thread as a key (its thread object's address on ARM64, its id
/// offset past the sentinels on x86), and whether this CPU is in interrupt
/// context. Read with interrupts masked, so the per-CPU base and the values
/// read through it belong to one CPU: no interrupt can switch or migrate the
/// thread between the two reads.
fn current_key() -> (usize, bool) {
    crate::arch_without_interrupts(|| {
        #[cfg(target_arch = "aarch64")]
        let key = crate::per_cpu_aarch64::current_thread_ptr() as usize;
        #[cfg(target_arch = "x86_64")]
        let key = crate::per_cpu::current_thread_id_lock_free().map_or(0, |id| id as usize + 2);
        let interrupt = crate::per_cpu::is_initialized() && crate::per_cpu::in_interrupt();
        (key, interrupt)
    })
}

/// An armed tally. Dropping it disarms.
pub struct FrameTally {
    _private: (),
}

impl FrameTally {
    /// Arm a tally for the running thread.
    pub fn arm() -> Result<FrameTally, &'static str> {
        let (key, interrupt) = current_key();
        if key <= BUSY || interrupt {
            return Err("frame tally: no current thread");
        }
        OWNER
            .compare_exchange(0, BUSY, Ordering::SeqCst, Ordering::SeqCst)
            .map_err(|_| "frame tally: another tally is armed")?;
        while IN_FLIGHT.load(Ordering::SeqCst) != 0 {
            core::hint::spin_loop();
        }
        SET.clear();
        OWNER.store(key, Ordering::SeqCst);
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
        OWNER.store(0, Ordering::SeqCst);
    }
}

/// Whether a tally is armed, so the allocator does per-frame tally work only
/// when one is.
#[inline]
pub(super) fn armed() -> bool {
    OWNER.load(Ordering::SeqCst) > BUSY
}

/// The allocator claimed frame `pfn`; `describe` gives its site's census file
/// and its owner class.
#[inline]
pub(super) fn note_claim(pfn: u64, describe: impl FnOnce() -> (Option<&'static str>, usize)) {
    if !armed() {
        return;
    }
    IN_FLIGHT.fetch_add(1, Ordering::SeqCst);
    let owner = OWNER.load(Ordering::SeqCst);
    if owner > BUSY && current_key() == (owner, false) {
        let (file, class) = describe();
        if let Some(class) = tally_class(file, class) {
            SET.insert(pfn, class);
        }
    }
    IN_FLIGHT.fetch_sub(1, Ordering::SeqCst);
}

/// The allocator took frame `pfn` back; `describe` gives its site's census
/// file and its owner class.
#[inline]
pub(super) fn note_return(pfn: u64, describe: impl FnOnce() -> (Option<&'static str>, usize)) {
    if !armed() {
        return;
    }
    IN_FLIGHT.fetch_add(1, Ordering::SeqCst);
    let owner = OWNER.load(Ordering::SeqCst);
    if owner > BUSY && SET.remove(pfn).is_none() && current_key() == (owner, false) {
        let (file, class) = describe();
        if let Some(class) = tally_class(file, class) {
            SET.note_foreign(class);
        }
    }
    IN_FLIGHT.fetch_sub(1, Ordering::SeqCst);
}

/// The global frames in use, as the old oracles read them: after the stack
/// window gives back the frames of stacks already freed (x86 keeps them on
/// a pending list until a flush; ARM64 flushes at each release).
fn used_frames() -> usize {
    super::kva::flush(super::kva::WindowId::Stack);
    let stats = super::frame_allocator::memory_stats();
    stats.managed_frames.saturating_sub(stats.free_frames)
}

/// The VA windows' installed table pages plus their node pages, read while
/// no window is growing its tables (`kva::table_stamp`), so a table page
/// reserved for a map in flight is not counted. Unread when growth did not
/// settle within 1,000,000 tries.
fn kva_structure() -> Option<u64> {
    for _ in 0..1_000_000 {
        if let Some((_, tables)) = super::kva::table_stamp() {
            return Some(tables + super::kva::node_pages() as u64);
        }
        core::hint::spin_loop();
    }
    None
}

/// One oracle window: a tally armed for it, and the global counts that
/// explain the used-frame count's movement across it.
pub struct OracleWindow {
    tally: FrameTally,
    used: usize,
    heap: usize,
    kva: Option<u64>,
}

/// What an oracle window ended with.
pub struct ClosedWindow {
    pub reading: Reading,
    /// The global frames-in-use count's movement, which the oracles compared
    /// before this tally (diagnostic only).
    pub used_delta: i64,
    /// Of that movement: heap frames (`kmem::heap_frames`).
    pub heap_delta: i64,
    /// The VA windows' installed structure growth, when both readings settled.
    pub kva_delta: Option<i64>,
    live: [(u64, usize); 4],
    listed: usize,
}

impl OracleWindow {
    pub fn open() -> Result<OracleWindow, &'static str> {
        let used = used_frames();
        let heap = super::kmem::heap_frames().0;
        let kva = kva_structure();
        let tally = FrameTally::arm()?;
        Ok(OracleWindow {
            tally,
            used,
            heap,
            kva,
        })
    }

    /// Read the tally and disarm it. The stack window's flush (in
    /// `used_frames`) runs first, so x86 stacks the window freed are back.
    pub fn close(self) -> ClosedWindow {
        let used = used_frames();
        let kva = kva_structure();
        let reading = self.tally.reading();
        let mut live = [(0, 0); 4];
        let listed = self.tally.live_frames(&mut live);
        drop(self.tally);
        let heap = super::kmem::heap_frames().0;
        ClosedWindow {
            reading,
            used_delta: used as i64 - self.used as i64,
            heap_delta: heap as i64 - self.heap as i64,
            kva_delta: self
                .kva
                .zip(kva)
                .map(|(before, after)| after as i64 - before as i64),
            live,
            listed,
        }
    }
}

impl ClosedWindow {
    /// The frames the operation claimed and kept that it may not keep: each
    /// kept frame outside the VA windows' structure, and the structure pages
    /// it kept beyond the windows' installed structure growth (each of them
    /// when that growth could not be read settled).
    pub fn kept(&self) -> u64 {
        let structure = self.reading.kept(KVA_STRUCTURE);
        let allowed = self.kva_delta.map_or(0, |delta| delta.max(0) as u64);
        self.reading.live() - structure + structure.saturating_sub(allowed)
    }

    /// The operation kept 0 frames it may not keep (`kept`), and the set did
    /// not overflow (an overflowed set misses claims).
    pub fn kept_nothing(&self) -> bool {
        self.kept() == 0 && !self.reading.overflowed
    }

    /// Frames the owner returned that the window did not claim, other than
    /// kernel stacks. The scheduler's deferred reclamation and the process
    /// reclaim drains run on the oracle's thread and free other threads'
    /// stacks and other processes' resources; the oracles that drain judge
    /// the classes those drains do not free.
    pub fn foreign_beyond_stacks(&self) -> u64 {
        self.reading.foreign.iter().sum::<u64>() - self.reading.foreign[KERNEL_STACKS]
    }

    /// Print the window's reading and up to four frames it kept, with the code
    /// that allocated each.
    pub fn print(&self, label: &str) {
        let reading = &self.reading;
        crate::serial_println!(
            "[FRAME_TALLY:{}:taken={}:returned={}:live={}:kva_kept={}:kva_delta={}:foreign={}:foreign_stacks={}:overflowed={}:kstack_returned={}:used_delta={}:heap_delta={}]",
            label,
            reading.taken.iter().sum::<u64>(),
            reading.returned.iter().sum::<u64>(),
            reading.live(),
            reading.kept(KVA_STRUCTURE),
            self.kva_delta.unwrap_or(i64::MIN),
            reading.foreign.iter().sum::<u64>(),
            reading.foreign[KERNEL_STACKS],
            u8::from(reading.overflowed),
            reading.returned[KERNEL_STACKS],
            self.used_delta,
            self.heap_delta,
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
