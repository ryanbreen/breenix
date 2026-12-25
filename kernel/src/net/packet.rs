//! Bounded, DMA-addressable packet backing. A slot returns to its pool after
//! the final stream, packet or device reference has gone away.

use alloc::vec::Vec;
use core::ops::Range;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

#[cfg(not(any(target_os = "breenix", target_os = "none")))]
std::thread_local! {
    pub static FRAME_CLONES: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
}

pub const FRAME_SIZE: usize = 4096;
const RUN: usize = 16;

/// The first byte of a slot's memory.
struct Backing(*mut u8);

// SAFETY: a slot's memory stays mapped for the boot, and `Frame` hands out a
// writable view only to the sole reference of a slot.
unsafe impl Send for Backing {}
// SAFETY: as above; every shared view is read-only.
unsafe impl Sync for Backing {}

struct Slot {
    virt: Backing,
    #[cfg(any(target_arch = "aarch64", not(target_os = "none")))]
    bus: u64,
    refs: AtomicUsize,
}

/// Every byte value in turn, so that any one byte is a fragment of this page.
static BYTE_VALUES: [u8; FRAME_SIZE] = {
    let mut bytes = [0; FRAME_SIZE];
    let mut at = 0;
    while at < FRAME_SIZE {
        bytes[at] = at as u8;
        at += 1;
    }
    bytes
};

/// `BYTE_VALUES` as a slot of no pool. Its own reference never drops, so it is
/// never unique and nobody writes to it. It has no bus address: it holds
/// received bytes, which no device reads.
static BYTE_SLOT: Slot = Slot {
    virt: Backing((&raw const BYTE_VALUES).cast::<u8>().cast_mut()),
    #[cfg(any(target_arch = "aarch64", not(target_os = "none")))]
    bus: 0,
    refs: AtomicUsize::new(1),
};

/// Init grows this builder and consumes it to expose frame handles.
pub struct FramePoolBuilder<const N: usize> {
    slots: Vec<Slot>,
}

impl<const N: usize> FramePoolBuilder<N> {
    pub const fn new() -> Self {
        Self { slots: Vec::new() }
    }

    /// Keep the runs already reserved if the next run cannot be allocated.
    pub fn provision(&mut self, wanted: usize) -> usize {
        let target = wanted.min(N);
        if self.slots.len() >= target {
            return self.slots.len();
        }
        // VirtIO adds queue pairs and spare frames in separate calls.
        // Reserve the bounded slot array before the first DMA run.
        if self.slots.capacity() == 0 && self.slots.try_reserve_exact(N).is_err() {
            return 0;
        }
        while self.slots.len() < target {
            let run = (target - self.slots.len()).min(RUN);
            let Some(buffer) =
                crate::memory::dma::alloc(run * FRAME_SIZE, crate::memory::dma::Limit::Any)
            else {
                break;
            };
            let backing = buffer.leak();
            for i in 0..run {
                let offset = i * FRAME_SIZE;
                self.slots.push(Slot {
                    virt: Backing(backing.0.wrapping_add(offset)),
                    #[cfg(any(target_arch = "aarch64", not(target_os = "none")))]
                    bus: backing.1 + offset as u64,
                    refs: AtomicUsize::new(0),
                });
            }
        }
        self.slots.len()
    }

    pub fn finish<const PROGRESS: usize>(self) -> FramePool<PROGRESS> {
        // Slots stay at stable addresses for the boot, just like their DMA
        // backing. Frame references travel independently through TCP and DMA.
        // Keep the reserved allocation even if DMA provisioning stopped early.
        FramePool {
            slots: self.slots.leak(),
            ..FramePool::empty()
        }
    }
}

pub struct FramePool<const PROGRESS: usize = 0> {
    slots: &'static [Slot],
    progress_owners: [AtomicU64; PROGRESS],
    cursor: AtomicUsize,
}

impl<const PROGRESS: usize> FramePool<PROGRESS> {
    pub const fn empty() -> Self {
        Self {
            slots: &[],
            progress_owners: [const { AtomicU64::new(0) }; PROGRESS],
            cursor: AtomicUsize::new(0),
        }
    }

    pub fn take(&self) -> Option<Frame> {
        self.take_from(self.shared_slots())
    }

    #[cfg(not(any(target_os = "breenix", target_os = "none")))]
    pub fn take_any(&self) -> Option<Frame> {
        self.take_from(self.slots)
    }

    fn take_from(&self, slots: &'static [Slot]) -> Option<Frame> {
        let count = slots.len();
        if count == 0 {
            return None;
        }
        let start = self.cursor.fetch_add(1, Ordering::Relaxed) % count;
        slots[start..]
            .iter()
            .chain(&slots[..start])
            .find_map(|slot| {
                if slot.refs.load(Ordering::Relaxed) == 0
                    && slot
                        .refs
                        .compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed)
                        .is_ok()
                {
                    Some(Frame(slot))
                } else {
                    None
                }
            })
    }

    pub fn capacity(&self) -> usize {
        self.slots.len()
    }

    pub fn has_free(&self) -> bool {
        self.shared_slots()
            .iter()
            .any(|slot| slot.refs.load(Ordering::Acquire) == 0)
    }

    fn shared_slots(&self) -> &'static [Slot] {
        &self.slots[..self.progress_start(self.capacity())]
    }

    fn progress_start(&self, capacity: usize) -> usize {
        capacity - PROGRESS.min(capacity / 2)
    }

    // TCP serializes progress admissions and readiness checks with its
    // connection lock. Releases only decrement refs, so an owner's charge
    // survives until the last stream, copy or device reference drops.
    fn progress_slot(&self, owner: u64, limit: usize) -> Option<(&'static Slot, &AtomicU64)> {
        let capacity = self.capacity();
        let slots = &self.slots[self.progress_start(capacity)..capacity];
        let mut free = None;
        let mut charged = 0;
        for (slot, slot_owner) in slots.iter().zip(&self.progress_owners) {
            if slot.refs.load(Ordering::Acquire) == 0 {
                if free.is_none() {
                    free = Some((slot, slot_owner));
                }
            } else if slot_owner.load(Ordering::Relaxed) == owner {
                charged += 1;
                if charged >= limit {
                    return None;
                }
            }
        }
        free.filter(|_| charged < limit)
    }

    pub fn has_progress(&self, owner: u64, limit: usize) -> bool {
        self.progress_slot(owner, limit).is_some()
    }

    pub fn take_progress(&self, owner: u64, limit: usize) -> Option<Frame> {
        let (slot, slot_owner) = self.progress_slot(owner, limit)?;
        slot.refs.compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed).ok()?;
        slot_owner.store(owner, Ordering::Relaxed);
        Some(Frame(slot))
    }
}

/// The writable frame belongs to the caller until shared by cloning. Device
/// writers must complete before any CPU reference reads the backing.
pub struct Frame(&'static Slot);

impl Frame {
    #[cfg(any(target_arch = "aarch64", not(target_os = "none")))]
    pub fn bus(&self) -> u64 {
        self.0.bus
    }

    fn address(&self) -> *mut u8 {
        self.0.virt.0
    }

    pub fn bytes(&self) -> &[u8] {
        // SAFETY: a reference pins the slot and CPU access starts only
        // after device completion, if the frame was posted for DMA writes.
        unsafe { core::slice::from_raw_parts(self.address(), FRAME_SIZE) }
    }

    #[cfg(any(target_arch = "aarch64", not(target_os = "none")))]
    pub fn is_unique(&self) -> bool {
        self.0.refs.load(Ordering::Acquire) == 1
    }

    pub fn writable(&mut self) -> &mut [u8] {
        assert_eq!(self.0.refs.load(Ordering::Acquire), 1);
        // SAFETY: a unique reference has exclusive access to an unposted slot.
        unsafe { core::slice::from_raw_parts_mut(self.address(), FRAME_SIZE) }
    }

    pub fn fragment(&self, range: Range<usize>) -> Fragment {
        self.clone().into_fragment(range)
    }

    pub fn into_fragment(self, range: Range<usize>) -> Fragment {
        assert!(range.start <= range.end && range.end <= FRAME_SIZE);
        Fragment {
            frame: self,
            offset: range.start as u16,
            len: range.len() as u16,
        }
    }
}

impl Clone for Frame {
    fn clone(&self) -> Self {
        #[cfg(not(any(target_os = "breenix", target_os = "none")))]
        FRAME_CLONES.set(FRAME_CLONES.get() + 1);
        self.0.refs.fetch_add(1, Ordering::Relaxed);
        Self(self.0)
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        self.0.refs.fetch_sub(1, Ordering::Release);
    }
}

#[derive(Clone)]
pub struct Fragment {
    pub frame: Frame,
    offset: u16,
    len: u16,
}

impl Fragment {
    /// One byte that keeps no frame of a pool.
    pub fn of_byte(byte: u8) -> Self {
        BYTE_SLOT.refs.fetch_add(1, Ordering::Relaxed);
        Frame(&BYTE_SLOT).into_fragment(usize::from(byte)..usize::from(byte) + 1)
    }

    pub fn len(&self) -> usize {
        self.len as usize
    }

    pub fn bytes(&self) -> &[u8] {
        let start = self.offset as usize;
        &self.frame.bytes()[start..start + self.len()]
    }

    #[cfg(any(target_arch = "aarch64", not(target_os = "none")))]
    pub fn bus(&self) -> u64 {
        self.frame.bus() + u64::from(self.offset)
    }

    pub fn trim_front(&mut self, n: usize) {
        assert!(n <= self.len());
        self.offset += n as u16;
        self.len -= n as u16;
    }

    pub fn slice(&self, range: Range<usize>) -> Self {
        assert!(range.start <= range.end && range.end <= self.len());
        let base = self.offset as usize;
        self.frame.fragment(base + range.start..base + range.end)
    }
}

/// A local, writable head. Prepend from the transport outwards; downstream
/// owners do not mutate it after submission.
pub struct Head {
    storage: [u8; 128],
    start: usize,
}

impl Head {
    pub fn new() -> Self {
        Self {
            storage: [0; 128],
            start: 128,
        }
    }

    pub fn prepend(&mut self, len: usize) -> &mut [u8] {
        let old = self.start;
        self.start -= len;
        &mut self.storage[self.start..old]
    }

    #[cfg(any(target_arch = "aarch64", not(target_os = "none")))]
    pub fn bytes(&self) -> &[u8] {
        &self.storage[self.start..]
    }
}

/// Space for jumbo RX frames and the fragments of one gather submission.
pub const MAX_FRAGMENTS: usize = 32;

pub struct Fragments {
    entries: [Option<Fragment>; MAX_FRAGMENTS],
    count: usize,
    len: usize,
}

impl Fragments {
    pub fn new() -> Self {
        Self {
            entries: [const { None }; MAX_FRAGMENTS],
            count: 0,
            len: 0,
        }
    }

    pub fn from_fragment(fragment: Fragment) -> Self {
        let mut fragments = Self::new();
        fragments.len = fragment.len();
        fragments.entries[0] = Some(fragment);
        fragments.count = 1;
        fragments
    }

    pub fn try_push(&mut self, fragment: Fragment) -> Result<(), ()> {
        let slot = self.entries.get_mut(self.count).ok_or(())?;
        self.len += fragment.len();
        self.count += 1;
        *slot = Some(fragment);
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn count(&self) -> usize {
        self.count
    }

    pub fn iter(&self) -> impl ExactSizeIterator<Item = &Fragment> {
        self.entries[..self.count]
            .iter()
            .map(|entry| entry.as_ref().unwrap())
    }

    /// Borrow only the parts of fragments intersecting this byte range.
    pub fn ranges(
        &self,
        mut offset: usize,
        mut len: usize,
    ) -> impl Iterator<Item = (&Fragment, Range<usize>)> {
        debug_assert!(offset <= self.len && len <= self.len - offset);
        let mut pieces = self.iter();
        core::iter::from_fn(move || {
            if len == 0 {
                return None;
            }
            for piece in pieces.by_ref() {
                if offset >= piece.len() {
                    offset -= piece.len();
                    continue;
                }
                let take = (piece.len() - offset).min(len);
                let range = offset..offset + take;
                len -= take;
                offset = 0;
                return Some((piece, range));
            }
            None
        })
    }

    pub fn try_slice(&self, offset: usize, len: usize) -> Result<Self, ()> {
        let mut selected = Self::new();
        for (piece, range) in self.ranges(offset, len) {
            selected.try_push(piece.slice(range))?;
        }
        Ok(selected)
    }

    #[cfg(any(target_arch = "aarch64", not(target_os = "none")))]
    pub fn copy_to(&self, out: &mut [u8]) {
        self.copy_range_to(0, out);
    }

    #[cfg(any(target_arch = "aarch64", not(target_os = "none")))]
    pub fn copy_range_to(&self, offset: usize, out: &mut [u8]) {
        let mut at = 0;
        for (piece, range) in self.ranges(offset, out.len()) {
            let bytes = &piece.bytes()[range];
            out[at..at + bytes.len()].copy_from_slice(bytes);
            at += bytes.len();
        }
    }
}

/// Stage a contiguous packet for an interface that cannot use fragments.
pub fn try_packet_buffer(len: usize) -> Result<Vec<u8>, ()> {
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len).map_err(|_| ())?;
    bytes.resize(len, 0);
    Ok(bytes)
}
