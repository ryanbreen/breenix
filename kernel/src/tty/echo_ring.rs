//! A terminal's queued echo, written by its input path and read by its drain.
//!
//! The producer side and the consumer side take separate flags. A drain writes
//! echo out to the UART and the screen, which can take as long as that output
//! does; while it does so, input on another CPU keeps adding echo behind it,
//! and the drain writes that out too before it ends (DEV-381(1)). The earlier
//! queue was one lock held across the whole drain, and echo that found it held
//! was discarded.
//!
//! Producers are serialized among themselves by a short flag held with
//! interrupts masked. Both of `TtyDevice::echo_char`'s callers also hold the
//! line discipline lock, so that flag is contended only by a producer outside
//! it. Consumers (drains and flushes) are serialized by their own flag. A
//! producer does not take the consumer flag, and a consumer does not take the
//! producer flag.
use core::cell::UnsafeCell;
use core::sync::atomic::{fence, AtomicBool, AtomicU64, Ordering};

/// Echo bytes a terminal holds before it discards more. A canonical line is at
/// most 4096 bytes, so a stopped terminal keeps the echo of a whole line.
pub const ECHO_RING_BYTES: usize = 4096;

/// Attempts at the producer flag. Its holders copy at most two bytes with
/// interrupts masked; this is far longer.
const PRODUCER_SPINS: usize = 100_000;

/// The largest piece a drain hands to its sink at a time.
const DRAIN_CHUNK: usize = 256;

pub struct EchoRing {
    bytes: UnsafeCell<[u8; ECHO_RING_BYTES]>,
    /// Bytes ever queued. Advanced only by the producer holding `producing`.
    written: AtomicU64,
    /// Bytes ever consumed, read or discarded. Advanced only by the consumer
    /// holding `consuming`.
    read: AtomicU64,
    /// A flush discards the bytes queued before this count.
    discard_to: AtomicU64,
    producing: AtomicBool,
    consuming: AtomicBool,
}

// SAFETY: a slot is written only by the producer holding `producing`, and only
// at counts in [read, read + ECHO_RING_BYTES), which the consumer has finished
// with (it publishes `read` after copying). The consumer copies only slots at
// counts below `written`, which the producer published after writing them.
unsafe impl Sync for EchoRing {}

impl EchoRing {
    pub const fn new() -> Self {
        Self {
            bytes: UnsafeCell::new([0; ECHO_RING_BYTES]),
            written: AtomicU64::new(0),
            read: AtomicU64::new(0),
            discard_to: AtomicU64::new(0),
            producing: AtomicBool::new(false),
            consuming: AtomicBool::new(false),
        }
    }

    /// Queue `unit`, or as much of it as fits; returns the bytes queued.
    /// Callable from interrupt context: it does not wait on a drain.
    pub fn push(&self, unit: &[u8]) -> usize {
        crate::arch_without_interrupts(|| {
            let mut spins = 0;
            while self.producing
                .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_err()
            {
                spins += 1;
                if spins == PRODUCER_SPINS {
                    return 0;
                }
                core::hint::spin_loop();
            }
            let written = self.written.load(Ordering::Relaxed);
            let used = written.wrapping_sub(self.read.load(Ordering::Acquire)) as usize;
            let n = unit.len().min(ECHO_RING_BYTES.saturating_sub(used));
            for (offset, &byte) in unit[..n].iter().enumerate() {
                let slot = (written as usize).wrapping_add(offset) % ECHO_RING_BYTES;
                // SAFETY: see `impl Sync`; this slot is free for the producer.
                unsafe { (*self.bytes.get())[slot] = byte; }
            }
            // Pairs with `drain`'s release of `consuming` and its reread of
            // `written`: of the two, at least one side sees the other's
            // store, so a queued byte is left to a drain that will run.
            self.written.store(written.wrapping_add(n as u64), Ordering::SeqCst);
            self.producing.store(false, Ordering::Release);
            n
        })
    }

    /// Hand the queued bytes to `sink`, in order, including bytes queued while
    /// it runs, for as long as `ready` holds. `ready` is checked before each
    /// chunk, so output stopped during a drain leaves the rest queued for the
    /// drain that follows the resume. Returns without waiting when another
    /// consumer is draining: that drain takes these bytes too.
    pub fn drain(&self, ready: impl Fn() -> bool, mut sink: impl FnMut(&[u8])) {
        loop {
            // The fences pair a resume's store with this drain's release of
            // `consuming`: either the resume's drain takes `consuming`, or this
            // drain's `ready` check after the release sees the resume.
            fence(Ordering::SeqCst);
            if !ready()
                || self.consuming
                    .compare_exchange(false, true, Ordering::SeqCst, Ordering::Relaxed)
                    .is_err()
            {
                return;
            }
            let mut chunk = [0u8; DRAIN_CHUNK];
            while ready() {
                let n = self.take(&mut chunk);
                if n == 0 {
                    break;
                }
                sink(&chunk[..n]);
            }
            self.consuming.store(false, Ordering::SeqCst);
            fence(Ordering::SeqCst);
            if !ready() || !self.has_queued() {
                return;
            }
        }
    }

    /// Discard everything queued so far (TCOFLUSH).
    pub fn discard(&self) {
        self.discard_to.fetch_max(self.written.load(Ordering::Acquire), Ordering::AcqRel);
        if self.consuming
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
        {
            let read = self.read.load(Ordering::Relaxed);
            self.read.store(read.max(self.discard_to.load(Ordering::Acquire)), Ordering::Release);
            self.consuming.store(false, Ordering::Release);
        }
    }

    fn has_queued(&self) -> bool {
        let start = self.read.load(Ordering::Acquire).max(self.discard_to.load(Ordering::Acquire));
        self.written.load(Ordering::SeqCst) != start
    }

    /// Copy the oldest queued bytes into `out`. Only the holder of `consuming`.
    fn take(&self, out: &mut [u8]) -> usize {
        let start = self.read.load(Ordering::Relaxed).max(self.discard_to.load(Ordering::Acquire));
        let written = self.written.load(Ordering::Acquire);
        let n = (written.wrapping_sub(start) as usize).min(out.len());
        for (offset, byte) in out[..n].iter_mut().enumerate() {
            let slot = (start as usize).wrapping_add(offset) % ECHO_RING_BYTES;
            // SAFETY: see `impl Sync`; counts below `written` are published.
            *byte = unsafe { (*self.bytes.get())[slot] };
        }
        self.read.store(start.wrapping_add(n as u64), Ordering::Release);
        n
    }
}
