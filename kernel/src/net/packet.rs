//! Bounded, DMA-addressable packet backing. A slot returns to its pool after
//! the final stream, packet or device reference has gone away.

use core::ops::Range;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

#[cfg(not(any(target_os = "breenix", target_os = "none")))]
std::thread_local! {
    pub static FRAME_CLONES: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
}

#[cfg(test)]
std::thread_local! {
    static BEFORE_PROGRESS_CLAIM: core::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { core::cell::RefCell::new(None) };
}

pub const FRAME_SIZE: usize = 4096;
// Progress claims retried after another socket took the selected slot.
// A lost claim rescans the reserve instead of refusing.
pub static PROGRESS_TAKE_RACES: AtomicU64 = AtomicU64::new(0);
const RUN: usize = 16;
const PROGRESS_CLAIMED: usize = usize::MAX;

struct Slot {
    virt: AtomicU64,
    bus: AtomicU64,
    refs: AtomicUsize,
}

impl Slot {
    const fn new() -> Self {
        Self {
            virt: AtomicU64::new(0),
            bus: AtomicU64::new(0),
            refs: AtomicUsize::new(0),
        }
    }
}

pub struct FramePool<const N: usize, const PROGRESS: usize = 0> {
    slots: [Slot; N],
    progress_owners: [AtomicU64; PROGRESS],
    count: AtomicUsize,
    cursor: AtomicUsize,
    provision_lock: spin::Mutex<()>,
}

impl<const N: usize, const PROGRESS: usize> FramePool<N, PROGRESS> {
    pub const fn new() -> Self {
        Self {
            slots: [const { Slot::new() }; N],
            progress_owners: [const { AtomicU64::new(0) }; PROGRESS],
            count: AtomicUsize::new(0),
            cursor: AtomicUsize::new(0),
            provision_lock: spin::Mutex::new(()),
        }
    }

    /// Grow during single-threaded initialization, before enabling traffic.
    /// Previously published slots keep their backing for the lifetime of the
    /// pool. Only whole runs successfully allocated are published.
    pub fn provision(&'static self, wanted: usize) -> usize {
        let _guard = self.provision_lock.lock();
        let mut current = self.count.load(Ordering::Relaxed);
        let target = wanted.min(N);
        while current < target {
            let run = (target - current).min(RUN);
            let Some(buffer) =
                crate::memory::dma::alloc(run * FRAME_SIZE, crate::memory::dma::Limit::Any)
            else {
                break;
            };
            let (ptr, bus) = buffer.leak();
            for (i, slot) in self.slots[current..current + run].iter().enumerate() {
                let offset = (i * FRAME_SIZE) as u64;
                slot.virt.store(ptr as u64 + offset, Ordering::Relaxed);
                slot.bus.store(bus + offset, Ordering::Relaxed);
            }
            current += run;
            self.count.store(current, Ordering::Release);
        }
        current
    }

    pub fn take(&'static self) -> Option<Frame> {
        self.take_from(self.shared_slots())
    }

    #[cfg(not(any(target_os = "breenix", target_os = "none")))]
    pub fn take_any(&'static self) -> Option<Frame> {
        self.take_from(&self.slots[..self.capacity()])
    }

    fn take_from(&'static self, slots: &'static [Slot]) -> Option<Frame> {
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
        self.count.load(Ordering::Acquire)
    }

    pub fn has_free(&self) -> bool {
        self.shared_slots()
            .iter()
            .any(|slot| slot.refs.load(Ordering::Acquire) == 0)
    }

    fn shared_slots(&self) -> &[Slot] {
        &self.slots[..self.progress_start(self.capacity())]
    }

    fn progress_start(&self, capacity: usize) -> usize {
        capacity - PROGRESS.min(capacity / 2)
    }

    // A socket serializes its own progress admissions and readiness checks.
    // Other sockets can claim slots concurrently. A claim publishes its
    // owner before making the first reference visible, and the charge lasts
    // through the final stream, copy or device reference.
    fn progress_slot(&self, owner: u64, limit: usize) -> Option<(&Slot, &AtomicU64)> {
        let capacity = self.capacity();
        let slots = &self.slots[self.progress_start(capacity)..capacity];
        let mut free = None;
        let mut charged = 0;
        for (slot, slot_owner) in slots.iter().zip(&self.progress_owners) {
            let refs = slot.refs.load(Ordering::Acquire);
            if refs == 0 {
                if free.is_none() {
                    free = Some((slot, slot_owner));
                }
            } else if refs != PROGRESS_CLAIMED && slot_owner.load(Ordering::Relaxed) == owner {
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

    pub fn take_progress(&'static self, owner: u64, limit: usize) -> Option<Frame> {
        loop {
            let (slot, slot_owner) = self.progress_slot(owner, limit)?;
            #[cfg(test)]
            if let Some(interleave) = BEFORE_PROGRESS_CLAIM.with(core::cell::RefCell::take) {
                interleave();
            }
            if slot
                .refs
                .compare_exchange(0, PROGRESS_CLAIMED, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                slot_owner.store(owner, Ordering::Relaxed);
                slot.refs.store(1, Ordering::Release);
                return Some(Frame(slot));
            }
            // The selected slot changed hands. Rescan the whole reserve
            // before reporting exhaustion.
            PROGRESS_TAKE_RACES.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// The writable frame belongs to the caller until shared by cloning. Device
/// writers must complete before any CPU reference reads the backing.
pub struct Frame(&'static Slot);

impl Frame {
    #[cfg(any(target_arch = "aarch64", not(target_os = "none")))]
    pub fn bus(&self) -> u64 {
        self.0.bus.load(Ordering::Relaxed)
    }

    fn address(&self) -> *mut u8 {
        self.0.virt.load(Ordering::Relaxed) as *mut u8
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

    pub fn push(&mut self, fragment: Fragment) -> Result<(), ()> {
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

    pub fn slice(&self, offset: usize, len: usize) -> Self {
        let mut selected = Self::new();
        for (piece, range) in self.ranges(offset, len) {
            // A slice uses at most as many entries as its source.
            selected.push(piece.slice(range)).unwrap();
        }
        selected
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

#[cfg(test)]
#[test]
fn dev86_progress_claim_retries_with_another_slot_free() {
    use std::{cell::RefCell, rc::Rc};

    static POOL: FramePool<4, 2> = FramePool::new();
    assert_eq!(POOL.provision(4), 4);
    let competing_frame = Rc::new(RefCell::new(None));
    let competing_claim = competing_frame.clone();
    BEFORE_PROGRESS_CLAIM.with(|hook| {
        hook.replace(Some(Box::new(move || {
            competing_claim.replace(POOL.take_progress(2, 1));
        })));
    });
    let before = PROGRESS_TAKE_RACES.load(Ordering::Relaxed);
    let frame = POOL.take_progress(1, 1);
    assert!(competing_frame.borrow().is_some());
    assert_eq!(
        (
            frame.is_some(),
            PROGRESS_TAKE_RACES.load(Ordering::Relaxed) - before
        ),
        (true, 1),
        "a claim that lost its slot to a competing connection takes the other free slot"
    );
}
