//! The driver's side of a virtio-blk request queue (virtio 1.2 sections 2.7
//! and 5.2): several request chains in flight on one split virtqueue, each
//! chain a readable header, its data segments and a writable status byte.
//!
//! The engine owns the descriptor free list, the map from a chain's head
//! descriptor to the chain slot that issued it, and the used-ring cursor. The
//! free list and each chain's links live in driver memory, so a device that
//! writes the descriptor table cannot redirect them. Each chain slot owns its
//! header, its status byte and its pool frames from reservation until its
//! waiter takes the result, or for good once the queue stops. Adjacent
//! frames can share a descriptor.
//!
//! Submission writes the chain's descriptors and its available-ring entry
//! and leaves the chain staged; `publish` then orders them before the one
//! `avail.idx` store that makes a window of chains visible (section 2.7.13),
//! and only then are they issued. `drain` reads the used ring entry by entry,
//! in whatever order the device returned the chains, and accepts only the
//! head of a chain it issued (section 2.7.8). An unknown head, the head of a
//! chain still staged, or an index that runs past the chains published stops
//! the queue: no chain is completed, published or reused after that, and the
//! slots keep their memory until the device is reset and the queue rebuilt.
//!
//! The same-range table orders requests from different callers: overlapping
//! ranges are serialized when either writes, and a flush covers the whole
//! device, so it waits for the writes in flight (section 5.2.6.2: a flush
//! commits the writes completed before it was sent). Reads and later writes go
//! on beside it. It has its place among them all the same: once those writes
//! have ended, the next chain slot that gets free is the flush's, however many
//! requests came after it (`reserve_in_turn`).
//!
//! Virtio-scsi's request queue has the same chains with other ends (section
//! 5.6.6.1): a longer header, and an answer that comes before the data of a
//! read. `submit_command`, `answer`, and `finish_command` are its three steps,
//! and what the answer means is its driver's to say.
//!
//! Pure computation over the `RingMemory` and `DmaMemory` traits, so the host
//! tests compile this file as is.

use core::sync::atomic::{AtomicU64, Ordering};

/// The most descriptors the engine uses of a queue. A legacy device fixes its
/// queue's size, which can be larger: the rings then wrap at that size, and the
/// descriptors past these stay unused.
pub const MAX_DESCRIPTORS: u16 = 256;
/// The largest split queue (section 2.7).
pub const MAX_QUEUE_SIZE: u16 = 32768;
/// Chain slots per device.
pub const MAX_CHAINS: usize = 16;
/// Places in the row for a chain slot: a table's reads and its flush, and room
/// for the flushes of other disks on the queue.
const ROW: usize = 64;
/// Data frames per chain.
pub const MAX_SEGMENTS: usize = 16;
/// Bytes in one data frame.
pub const FRAME_BYTES: usize = 4096;
/// Virtio-blk's wire sector (section 5.2.6: sector numbers and data lengths
/// count 512-byte units whatever blk_size the device suggests).
pub const SECTOR_BYTES: usize = 512;
/// Bytes of the request header the device reads (type, reserved, sector).
pub const HEADER_BYTES: u32 = 16;

const DESC_F_NEXT: u16 = 1;
const DESC_F_WRITE: u16 = 2;
const NO_SLOT: u8 = u8::MAX;
const STATUS_UNWRITTEN: u8 = 0xff;

/// Request types (section 5.2.6).
pub mod request_type {
    pub const IN: u32 = 0;
    pub const OUT: u32 = 1;
    pub const FLUSH: u32 = 4;
}

/// Status values (section 5.2.6).
pub mod status {
    pub const OK: u8 = 0;
    pub const IOERR: u8 = 1;
    pub const UNSUPP: u8 = 2;
}

/// One descriptor as the device reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Desc {
    pub addr: u64,
    pub len: u32,
    pub flags: u16,
    pub next: u16,
}

/// The queue memory the device reads and writes.
pub trait RingMemory {
    /// Store descriptor `index`.
    fn write_desc(&mut self, index: u16, desc: Desc);
    /// The available ring's entry `pos` (already reduced modulo the size) is `head`.
    fn write_avail_entry(&mut self, pos: u16, head: u16);
    /// Descriptors, buffers and ring entries are visible before the index
    /// that covers them.
    fn barrier_before_avail_idx(&mut self);
    /// Store `avail.idx`.
    fn write_avail_idx(&mut self, idx: u16);
    /// The index store is visible before the driver notifies the device.
    fn barrier_before_notify(&mut self);
    /// `used.idx` as the device last stored it, ordered before the used-ring
    /// entries and device-written buffers read after it.
    fn read_used_idx(&mut self) -> u16;
    /// Used-ring entry `pos` (already reduced modulo the size): (id, len).
    fn read_used_elem(&mut self, pos: u16) -> (u32, u32);
}

/// The chains' own buffers, by bus address.
pub trait DmaMemory {
    fn write_bytes(&mut self, addr: u64, bytes: &[u8]);
    fn read_bytes(&mut self, addr: u64, out: &mut [u8]);
}

/// Where a split queue's parts sit in its memory (section 2.7: the
/// descriptor table, then the available ring with its used_event, then the
/// used ring at the next `used_align` boundary, as the legacy layout has it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SplitLayout {
    pub avail: usize,
    pub used: usize,
    pub bytes: usize,
}

pub const fn split_layout(size: u16, used_align: usize) -> SplitLayout {
    let size = size as usize;
    let avail = 16 * size;
    let avail_end = avail + 6 + 2 * size;
    let used = avail_end.div_ceil(used_align) * used_align;
    SplitLayout { avail, used, bytes: used + 6 + 8 * size }
}

/// The queue size to set: the largest power of two no larger than either the
/// device's maximum or `limit`, or 0 if either is 0.
pub fn split_queue_size(device_max: u32, limit: u16) -> u16 {
    let limit = device_max.min(u32::from(limit));
    if limit == 0 {
        0
    } else {
        1 << (31 - limit.leading_zeros())
    }
}

/// What a chain has beside its data.
struct Ends<'a> {
    /// What the device reads first.
    header: &'a [u8],
    /// Bytes that the device writes about the request.
    answer: u32,
    /// The answer comes before the data that the device writes.
    answer_first: bool,
}

/// One chain slot's buffers, fixed when the device is set up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChainStorage {
    pub header: u64,
    pub status: u64,
    pub frames: [u64; MAX_SEGMENTS],
    pub frame_count: usize,
    contiguous_bytes: usize,
}

impl ChainStorage {
    pub const EMPTY: Self = Self {
        header: 0, status: 0, frames: [0; MAX_SEGMENTS], frame_count: 0, contiguous_bytes: 0,
    };

    /// One physically contiguous DMA run for a chain slot.
    pub fn contiguous(header: u64, status: u64, base: u64, bytes: usize) -> Self {
        let mut storage = Self { header, status, frame_count: 1, contiguous_bytes: bytes, ..Self::EMPTY };
        storage.frames[0] = base;
        storage
    }

    fn regions(&self) -> impl Iterator<Item = (u64, usize)> + '_ {
        let bytes = if self.contiguous_bytes == 0 { FRAME_BYTES } else { self.contiguous_bytes };
        self.frames[..self.frame_count].iter().map(move |&base| (base, bytes))
    }

}

/// What the device negotiated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Data descriptors per request (VIRTIO_BLK_F_SEG_MAX), 0 when not offered.
    pub seg_max: u32,
    /// Bytes per descriptor (VIRTIO_BLK_F_SIZE_MAX), 0 when not offered.
    pub size_max: u32,
    /// The used length is trusted (VIRTIO_F_VERSION_1). A legacy device's
    /// used lengths are ignored (section 5.2.6.3).
    pub exact_used_len: bool,
}

impl Limits {
    /// Data descriptors one chain may carry.
    pub fn segment_cap(self) -> usize {
        if self.seg_max == 0 { usize::MAX } else { self.seg_max as usize }
    }

    /// Bytes one data descriptor may carry, in whole sectors.
    pub fn descriptor_cap(self) -> usize {
        let cap = if self.size_max == 0 { u32::MAX } else { self.size_max };
        cap as usize / SECTOR_BYTES * SECTOR_BYTES
    }

    /// Data descriptors and bytes a chain of `frames` frames carries when no
    /// two of its frames are adjacent.
    pub fn chain_shape(self, frames: usize) -> (usize, usize) {
        let cap = self.descriptor_cap();
        if cap == 0 {
            return (0, 0);
        }
        let per_frame = FRAME_BYTES.div_ceil(cap.min(FRAME_BYTES));
        let mut descriptors = 0;
        let mut bytes = 0;
        for _ in 0..frames {
            let room = self.segment_cap().min(MAX_SEGMENTS) - descriptors;
            if room == 0 {
                break;
            }
            let pieces = per_frame.min(room);
            descriptors += pieces;
            bytes += (pieces * cap.min(FRAME_BYTES)).min(FRAME_BYTES);
        }
        (descriptors, bytes)
    }

    /// Divide one device's RAM allowance and ring credits among its slots.
    /// The smallest device bounds can yield a sub-page transfer per slot.
    pub fn pool_plan(self, size: u16, budget_bytes: usize) -> Option<(usize, usize)> {
        let chains = MAX_CHAINS.min(size as usize / 3).min(budget_bytes / FRAME_BYTES);
        if chains == 0 {
            return None;
        }
        let descriptors = self.segment_cap().min(size as usize / chains - 2);
        let bytes = (budget_bytes / chains / FRAME_BYTES * FRAME_BYTES)
            .min(descriptors.saturating_mul(self.descriptor_cap()))
            .min((u32::MAX as usize - 1) / SECTOR_BYTES * SECTOR_BYTES);
        (bytes >= SECTOR_BYTES).then_some((chains, bytes))
    }

    /// Chain slots of `frames` frames each that fit together in a ring of `size`.
    pub fn chains_for(self, size: u16, frames: usize) -> usize {
        let (descriptors, _) = self.chain_shape(frames);
        if descriptors == 0 {
            return 0;
        }
        (size.min(MAX_DESCRIPTORS) as usize / (descriptors + 2)).min(MAX_CHAINS)
    }

    /// The chains a device gets, as (chains, frames per chain): the longest
    /// chain of up to `frames` frames that fits a ring of `size` and a budget
    /// of `budget_frames` frames, stopping where one more frame would add 0
    /// bytes, and as many chains of that length as fit. The result is empty
    /// when a one-frame chain (three descriptors) does not fit.
    pub fn chain_plan(self, size: u16, frames: usize, budget_frames: usize) -> Option<(usize, usize)> {
        let mut plan = None;
        let mut carried = 0;
        for length in 1..=frames.min(MAX_SEGMENTS) {
            let chains = self.chains_for(size, length).min(budget_frames / length);
            let (_, bytes) = self.chain_shape(length);
            if chains == 0 || bytes <= carried {
                break;
            }
            plan = Some((chains, length));
            carried = bytes;
        }
        plan
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetupError {
    QueueSize,
    NoChains,
    SegmentLimit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubmitError {
    /// The queue stopped after an abandoned request or a broken used ring.
    Stopped,
    /// The slot was not reserved.
    NotReserved,
    /// The length is not whole sectors, or more than the slot carries.
    Length,
    /// Not enough free descriptors.
    Full,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestError {
    /// The device has not returned the chain.
    Pending,
    /// The chain was on the device when the queue stopped; its memory stays
    /// with the device.
    Lost,
    /// The device reported an I/O error.
    Media,
    /// The device does not support the request.
    Unsupported,
    /// The status byte held no status the device defines.
    InvalidStatus(u8),
    /// The used length is not the bytes the request makes the device write.
    UsedLength(u32),
    /// The slot holds no returned request, or the read buffer has the wrong length.
    NotIssued,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    Free,
    Reserved,
    /// Built, with its available entry written, but not yet covered by
    /// `avail.idx`: the device has not been given it.
    Staged { head: u16, kind: u32, data_len: usize },
    Issued { head: u16, kind: u32, data_len: usize },
    Done { kind: u32, data_len: usize, status: u8, used_len: u32 },
    Lost,
}

/// Outcome of one `drain`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Drain {
    /// `n` chains came back (0 when the device returned no new chain).
    Completed(usize),
    /// The used ring named a chain the driver did not issue, or ran past the
    /// chains outstanding: the queue has stopped.
    Broken,
    /// The queue had already stopped; the used ring was not read.
    Stopped,
}

pub struct BlkQueue<R> {
    ring: R,
    /// The entries of the rings.
    size: u16,
    /// The descriptors in use, from the first on.
    descriptors: u16,
    limits: Limits,
    storage: [ChainStorage; MAX_CHAINS],
    slot_bytes: [usize; MAX_CHAINS],
    slots: [Slot; MAX_CHAINS],
    /// Each slot's owner tag, from `reserve` until its result is taken.
    tags: [u32; MAX_CHAINS],
    chains: usize,
    /// The flushes and the reads that wait for a slot, in no order.
    row: [Place; ROW],
    row_len: usize,
    /// Driver-private descriptor free list and chain links.
    next_free: [u16; MAX_DESCRIPTORS as usize],
    links: [u16; MAX_DESCRIPTORS as usize],
    chain_len: [u16; MAX_DESCRIPTORS as usize],
    head_slot: [u8; MAX_DESCRIPTORS as usize],
    free_head: u16,
    free_count: u16,
    avail_idx: u16,
    published_idx: u16,
    last_used: u16,
    outstanding: u16,
    stopped: bool,
}

impl<R: RingMemory> BlkQueue<R> {
    /// A queue of `size` entries (a power of two up to MAX_QUEUE_SIZE)
    /// whose rings were cleared, with one slot per entry of `storage`. The
    /// slots, each at its largest chain, must fit in the ring together, and in
    /// MAX_DESCRIPTORS.
    pub fn new(ring: R, size: u16, limits: Limits, storage: &[ChainStorage]) -> Result<Self, SetupError> {
        if size == 0 || size > MAX_QUEUE_SIZE || !size.is_power_of_two() {
            return Err(SetupError::QueueSize);
        }
        if storage.is_empty() || storage.len() > MAX_CHAINS {
            return Err(SetupError::NoChains);
        }
        let usable = size.min(MAX_DESCRIPTORS);
        let mut queue = Self {
            ring,
            size,
            descriptors: usable,
            limits,
            storage: [ChainStorage::EMPTY; MAX_CHAINS],
            slot_bytes: [0; MAX_CHAINS],
            slots: [Slot::Free; MAX_CHAINS],
            tags: [0; MAX_CHAINS],
            chains: storage.len(),
            row: [Place { turn: 0, kind: 0 }; ROW],
            row_len: 0,
            next_free: [0; MAX_DESCRIPTORS as usize],
            links: [0; MAX_DESCRIPTORS as usize],
            chain_len: [0; MAX_DESCRIPTORS as usize],
            head_slot: [NO_SLOT; MAX_DESCRIPTORS as usize],
            free_head: 0,
            free_count: usable,
            avail_idx: 0,
            published_idx: 0,
            last_used: 0,
            outstanding: 0,
            stopped: false,
        };
        let mut descriptors = 0usize;
        for (index, chain) in storage.iter().enumerate() {
            if chain.frame_count == 0 || chain.frame_count > MAX_SEGMENTS {
                return Err(SetupError::NoChains);
            }
            let mut data_descriptors = 0;
            let mut bytes = 0;
            let storage_cap = if chain.contiguous_bytes == 0 { MAX_SEGMENTS } else { usize::MAX };
            let max_descriptors = limits.segment_cap().min(storage_cap).min(usable.saturating_sub(2) as usize);
            let descriptor_bytes = limits.descriptor_cap();
            if descriptor_bytes == 0 {
                return Err(SetupError::SegmentLimit);
            }
            let capacity = chain.regions().map(|(_, bytes)| bytes).sum();
            Self::for_each_segment(chain, capacity, descriptor_bytes, |_, len| {
                if data_descriptors < max_descriptors {
                    data_descriptors += 1;
                    bytes += len as usize;
                }
            });
            if bytes < SECTOR_BYTES {
                return Err(SetupError::SegmentLimit);
            }
            queue.storage[index] = *chain;
            queue.slot_bytes[index] = bytes;
            descriptors += data_descriptors + 2;
        }
        if descriptors > usable as usize {
            return Err(SetupError::SegmentLimit);
        }
        for index in 0..usable {
            queue.next_free[index as usize] = index.wrapping_add(1);
        }
        Ok(queue)
    }

    pub fn size(&self) -> u16 {
        self.size
    }

    pub fn chains(&self) -> usize {
        self.chains
    }

    /// Data bytes each chain slot carries (the smallest slot's).
    pub fn chain_bytes(&self) -> usize {
        self.slot_bytes[..self.chains].iter().copied().min().unwrap_or(0)
    }

    pub fn free_descriptors(&self) -> u16 {
        self.free_count
    }

    pub fn outstanding(&self) -> u16 {
        self.outstanding
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped
    }

    /// Whether the device has returned the slot's chain and its result waits
    /// to be taken. A chain lost when the queue stopped is not returned: the
    /// device may still use its buffers.
    pub fn is_returned(&self, slot: usize) -> bool {
        matches!(self.slots.get(slot), Some(Slot::Done { .. }))
    }

    pub fn last_used(&self) -> u16 {
        self.last_used
    }

    pub fn published_idx(&self) -> u16 {
        self.published_idx
    }

    /// `used.idx` as the device holds it now, for failure reports.
    pub fn device_used_idx(&mut self) -> u16 {
        self.ring.read_used_idx()
    }

    /// Head descriptor of a slot's chain, published or not.
    pub fn slot_head(&self, slot: usize) -> Option<u16> {
        match self.slots.get(slot) {
            Some(Slot::Staged { head, .. } | Slot::Issued { head, .. }) => Some(*head),
            _ => None,
        }
    }

    /// A slot's state for failure reports: `F`ree, `R`eserved, `S`taged,
    /// `I`ssued, `D`one or `L`ost.
    pub fn slot_state(&self, slot: usize) -> char {
        match self.slots.get(slot) {
            Some(Slot::Free) => 'F',
            Some(Slot::Reserved) => 'R',
            Some(Slot::Staged { .. }) => 'S',
            Some(Slot::Issued { .. }) => 'I',
            Some(Slot::Done { .. }) => 'D',
            Some(Slot::Lost) | None => 'L',
        }
    }

    /// Whether `slot` still waits for the device, published or not.
    pub fn is_issued(&self, slot: usize) -> bool {
        matches!(self.slots.get(slot), Some(Slot::Staged { .. } | Slot::Issued { .. }))
    }

    /// Take a free chain slot for the owner `tag` (nonzero). The tag stays
    /// with the slot, and `drain` reports it, until the owner takes the result
    /// with `finish` or gives the slot back with `unreserve`; the slot's
    /// ownership and its tag change together, under the caller's one lock.
    pub fn reserve(&mut self, tag: u32) -> Option<usize> {
        if self.stopped {
            return None;
        }
        let slot = (0..self.chains).find(|&i| self.slots[i] == Slot::Free)?;
        self.slots[slot] = Slot::Reserved;
        self.tags[slot] = tag;
        Some(slot)
    }

    /// `reserve` for the request with this place. A flush that `waits`, for it
    /// has no chain yet, gets the next free slot: a request that came after it
    /// takes one only if another is left for the flush, and for each read that
    /// came before the flush and waits too. (The writes before a flush have
    /// ended when it comes here.) One that gives up says so with `leave_row`.
    pub fn reserve_in_turn(&mut self, tag: u32, place: Place, waits: bool) -> Option<usize> {
        let slot = if self.may_reserve(place) { self.reserve(tag) } else { None };
        if slot.is_some() {
            self.leave_row(place.turn);
        } else if waits && place.kind != request_type::OUT {
            self.join_row(place);
        }
        slot
    }

    /// Whether a slot is free for the request with this place.
    pub fn may_reserve(&self, place: Place) -> bool {
        self.free_slots() > self.ahead(place)
    }

    /// How many free slots are for others that wait: for a flush, those that
    /// came before it; for another request, the flushes that came before it and
    /// those that came before them.
    fn ahead(&self, place: Place) -> usize {
        let row = &self.row[..self.row_len];
        let last = if place.kind == request_type::FLUSH {
            place.turn
        } else {
            let flushes = row.iter().filter(|other| other.kind == request_type::FLUSH && other.turn < place.turn);
            flushes.map(|flush| flush.turn).max().unwrap_or(0)
        };
        row.iter().filter(|other| other.turn < place.turn && other.turn <= last).count()
    }

    fn join_row(&mut self, place: Place) {
        let row = &mut self.row[..self.row_len];
        if row.iter().any(|other| other.turn == place.turn) {
            return;
        }
        if self.row_len < ROW {
            self.row[self.row_len] = place;
            self.row_len += 1;
        } else if place.kind == request_type::FLUSH {
            // A read without a place still gets a slot, but not before a flush.
            if let Some(read) = row.iter_mut().find(|other| other.kind != request_type::FLUSH) {
                *read = place;
            }
        }
    }

    /// The request of `turn` waits for no slot any longer.
    pub fn leave_row(&mut self, turn: u64) {
        if let Some(index) = self.row[..self.row_len].iter().position(|other| other.turn == turn) {
            self.row_len -= 1;
            self.row[index] = self.row[self.row_len];
        }
    }

    /// Give back a reserved slot that was not submitted.
    pub fn unreserve(&mut self, slot: usize) {
        if self.slots.get(slot) == Some(&Slot::Reserved) {
            self.slots[slot] = Slot::Free;
            self.tags[slot] = 0;
        }
    }

    /// The tag of the slot's owner, 0 for a free slot. A lost chain keeps
    /// its owner's tag, so a stop can wake that owner.
    pub fn tag(&self, slot: usize) -> u32 {
        self.tags.get(slot).copied().unwrap_or(0)
    }

    /// Slots a caller could reserve now (0 once stopped).
    pub fn free_slots(&self) -> usize {
        if self.stopped {
            0
        } else {
            self.slots[..self.chains].iter().filter(|slot| **slot == Slot::Free).count()
        }
    }

    /// Only the reservation holder may copy into this run. Stop never
    /// reassigns reservations; submit checks the stopped state after the copy.
    pub fn reserved_write_buffer(&self, slot: usize, len: usize) -> Option<u64> {
        let storage = &self.storage[slot];
        (self.slots[slot] == Slot::Reserved && len <= storage.contiguous_bytes)
            .then_some(storage.frames[0])
    }

    /// Stage a write after its reservation holder has filled the DMA run.
    pub fn submit_copied_write(
        &mut self,
        dma: &mut impl DmaMemory,
        slot: usize,
        sector: u64,
        len: usize,
    ) -> Result<u16, SubmitError> {
        if self.reserved_write_buffer(slot, len).is_none() {
            return Err(SubmitError::NotReserved);
        }
        self.submit_chain(dma, slot, request_type::OUT, sector, None, len)
    }

    /// Build a reserved slot's chain and its available-ring entry: `kind` is a
    /// `request_type`, with `len` data bytes at `sector` (no data for a flush). A
    /// write's bytes are copied into the slot's frames first. The device sees
    /// the chain only after `publish`.
    pub fn submit(
        &mut self,
        dma: &mut impl DmaMemory,
        slot: usize,
        kind: u32,
        sector: u64,
        write_data: Option<&[u8]>,
        len: usize,
    ) -> Result<u16, SubmitError> {
        if (kind == request_type::OUT) != write_data.is_some() || write_data.is_some_and(|data| data.len() != len) {
            return Err(SubmitError::Length);
        }
        self.submit_chain(dma, slot, kind, sector, write_data, len)
    }

    fn submit_chain(
        &mut self,
        dma: &mut impl DmaMemory,
        slot: usize,
        kind: u32,
        sector: u64,
        write_data: Option<&[u8]>,
        len: usize,
    ) -> Result<u16, SubmitError> {
        let flush = kind == request_type::FLUSH;
        if len % SECTOR_BYTES != 0 {
            return Err(SubmitError::Length);
        }
        let mut header = [0u8; HEADER_BYTES as usize];
        header[0..4].copy_from_slice(&kind.to_le_bytes());
        header[8..16].copy_from_slice(&if flush { 0 } else { sector }.to_le_bytes());
        let ends = Ends { header: &header, answer: 1, answer_first: false };
        self.build_chain(dma, slot, kind, ends, write_data, len)
    }

    /// Build a reserved slot's chain for a command whose header is `request`
    /// and whose answer has `answer` bytes. `kind` says which way its `len`
    /// bytes of data go: IN to the driver, OUT to the device, or FLUSH for none.
    /// The slot's header and answer buffers have room for both. The device sees
    /// the chain only after `publish`.
    #[cfg_attr(target_arch = "aarch64", allow(dead_code))] // Virtio-scsi is driven on x86-64 only.
    pub fn submit_command(
        &mut self,
        dma: &mut impl DmaMemory,
        slot: usize,
        kind: u32,
        request: &[u8],
        answer: u32,
        write_data: Option<&[u8]>,
        len: usize,
    ) -> Result<u16, SubmitError> {
        if (kind == request_type::OUT) != write_data.is_some() || write_data.is_some_and(|data| data.len() != len) {
            return Err(SubmitError::Length);
        }
        let ends = Ends { header: request, answer, answer_first: true };
        self.build_chain(dma, slot, kind, ends, write_data, len)
    }

    fn build_chain(
        &mut self,
        dma: &mut impl DmaMemory,
        slot: usize,
        kind: u32,
        ends: Ends<'_>,
        write_data: Option<&[u8]>,
        len: usize,
    ) -> Result<u16, SubmitError> {
        if self.stopped {
            return Err(SubmitError::Stopped);
        }
        if self.slots.get(slot) != Some(&Slot::Reserved) {
            return Err(SubmitError::NotReserved);
        }
        if (kind == request_type::FLUSH) != (len == 0) || len > self.slot_bytes[slot] {
            return Err(SubmitError::Length);
        }
        let storage = self.storage[slot];
        let descriptor_bytes = self.limits.descriptor_cap();
        let mut data_descriptors = 0usize;
        Self::for_each_segment(&storage, len, descriptor_bytes, |_, _| data_descriptors += 1);
        if data_descriptors > self.limits.segment_cap() {
            return Err(SubmitError::Length);
        }
        let needed = data_descriptors as u16 + 2;
        if needed > self.free_count {
            return Err(SubmitError::Full);
        }

        // The buffers are ready before any descriptor names them.
        dma.write_bytes(storage.header, ends.header);
        // A command's status is in the first bytes of its answer too.
        dma.write_bytes(storage.status, &[STATUS_UNWRITTEN; 16][..ends.answer.min(16) as usize]);
        if let Some(data) = write_data {
            let mut rest = data;
            for (addr, bytes) in storage.regions() {
                if rest.is_empty() { break; }
                let (chunk, tail) = rest.split_at(rest.len().min(bytes));
                dma.write_bytes(addr, chunk);
                rest = tail;
            }
        }

        let head = self.take_desc();
        let data_flags = if kind == request_type::IN { DESC_F_WRITE } else { 0 };
        let mut current = head;
        let mut left = needed;
        let mut emit = |queue: &mut Self, addr: u64, bytes: u32, flags: u16| {
            left -= 1;
            let last = left == 0;
            let next = if last { 0 } else { queue.take_desc() };
            queue.links[current as usize] = next;
            queue.ring.write_desc(current, Desc { addr, len: bytes, flags: flags | if last { 0 } else { DESC_F_NEXT }, next });
            current = next;
        };
        // What the device reads comes before what it writes (section 2.7.4.2).
        let answer_first = ends.answer_first && kind == request_type::IN;
        emit(self, storage.header, ends.header.len() as u32, 0);
        if answer_first {
            emit(self, storage.status, ends.answer, DESC_F_WRITE);
        }
        Self::for_each_segment(&storage, len, descriptor_bytes, |addr, bytes| {
            emit(self, addr, bytes, data_flags);
        });
        if !answer_first {
            emit(self, storage.status, ends.answer, DESC_F_WRITE);
        }

        self.chain_len[head as usize] = needed;
        self.head_slot[head as usize] = slot as u8;
        self.slots[slot] = Slot::Staged { head, kind, data_len: len };
        self.ring.write_avail_entry(self.avail_idx % self.size, head);
        self.avail_idx = self.avail_idx.wrapping_add(1);
        self.outstanding += 1;
        Ok(head)
    }

    /// Make the submitted chains visible with one index store, whichever
    /// caller staged them, and issue them. Returns whether the device needs a
    /// notification. A stopped queue stores no index: its staged chains are
    /// lost, and their callers have been told so.
    pub fn publish(&mut self) -> bool {
        if self.stopped || self.avail_idx == self.published_idx {
            return false;
        }
        self.ring.barrier_before_avail_idx();
        self.ring.write_avail_idx(self.avail_idx);
        self.published_idx = self.avail_idx;
        self.ring.barrier_before_notify();
        for slot in &mut self.slots[..self.chains] {
            if let Slot::Staged { head, kind, data_len } = *slot {
                *slot = Slot::Issued { head, kind, data_len };
            }
        }
        true
    }

    /// Read the chains the device has returned. `completed(slot, tag)` runs
    /// for each one once its status byte was captured, with the tag of the
    /// owner that reserved the slot.
    pub fn drain(&mut self, dma: &mut impl DmaMemory, mut completed: impl FnMut(usize, u32)) -> Drain {
        if self.stopped {
            return Drain::Stopped;
        }
        let used_idx = self.ring.read_used_idx();
        let published = self.published_idx.wrapping_sub(self.last_used);
        if used_idx.wrapping_sub(self.last_used) > published.min(self.outstanding) {
            self.stop();
            return Drain::Broken;
        }
        let mut count = 0;
        while self.last_used != used_idx {
            let (id, used_len) = self.ring.read_used_elem(self.last_used % self.size);
            let slot = if id < u32::from(self.descriptors) { self.head_slot[id as usize] } else { NO_SLOT };
            let issued = match self.slots.get(slot as usize) {
                Some(&Slot::Issued { head, kind, data_len }) if u32::from(head) == id => Some((kind, data_len)),
                _ => None,
            };
            let Some((kind, data_len)) = issued else {
                self.stop();
                return Drain::Broken;
            };
            self.last_used = self.last_used.wrapping_add(1);
            let mut status = [STATUS_UNWRITTEN];
            dma.read_bytes(self.storage[slot as usize].status, &mut status);
            self.release_chain(id as u16);
            self.outstanding -= 1;
            self.slots[slot as usize] = Slot::Done { kind, data_len, status: status[0], used_len };
            count += 1;
            completed(slot as usize, self.tags[slot as usize]);
        }
        Drain::Completed(count)
    }

    /// Take a returned chain's result and free its slot. A read's bytes are
    /// copied into `read_out` only when the request succeeded.
    pub fn finish(&mut self, dma: &mut impl DmaMemory, slot: usize, read_out: Option<&mut [u8]>) -> Result<(), RequestError> {
        let (kind, data_len, status, used_len) = match self.slots.get(slot) {
            Some(&Slot::Done { kind, data_len, status, used_len }) => (kind, data_len, status, used_len),
            Some(Slot::Staged { .. } | Slot::Issued { .. }) => return Err(RequestError::Pending),
            Some(Slot::Lost) => return Err(RequestError::Lost),
            _ => return Err(RequestError::NotIssued),
        };
        self.slots[slot] = Slot::Free;
        self.tags[slot] = 0;
        match status {
            status::OK => {}
            status::IOERR => return Err(RequestError::Media),
            status::UNSUPP => return Err(RequestError::Unsupported),
            other => return Err(RequestError::InvalidStatus(other)),
        }
        let expected = 1 + if kind == request_type::IN { data_len as u32 } else { 0 };
        if self.limits.exact_used_len && used_len != expected {
            return Err(RequestError::UsedLength(used_len));
        }
        if kind == request_type::IN {
            let out = read_out.filter(|out| out.len() == data_len).ok_or(RequestError::NotIssued)?;
            Self::copy_out(dma, &self.storage[slot], out);
        }
        Ok(())
    }

    /// Copy the first `out.len()` bytes of a slot's data.
    fn copy_out(dma: &mut impl DmaMemory, storage: &ChainStorage, out: &mut [u8]) {
        let mut rest = out;
        for (addr, bytes) in storage.regions() {
            if rest.is_empty() { break; }
            let (chunk, tail) = rest.split_at_mut(rest.len().min(bytes));
            dma.read_bytes(addr, chunk);
            rest = tail;
        }
    }

    /// Read the answer to a returned command. The slot stays its owner's until
    /// `finish_command`.
    #[cfg_attr(target_arch = "aarch64", allow(dead_code))] // As `submit_command`.
    pub fn answer(&self, dma: &mut impl DmaMemory, slot: usize, out: &mut [u8]) -> Result<(), RequestError> {
        match self.slots.get(slot) {
            Some(Slot::Done { .. }) => dma.read_bytes(self.storage[slot].status, out),
            Some(Slot::Staged { .. } | Slot::Issued { .. }) => return Err(RequestError::Pending),
            Some(Slot::Lost) => return Err(RequestError::Lost),
            _ => return Err(RequestError::NotIssued),
        }
        Ok(())
    }

    /// Free a returned command's slot, after its data was copied to `read_out`:
    /// only for a command that succeeded, as the caller read in its answer.
    #[cfg_attr(target_arch = "aarch64", allow(dead_code))] // As `submit_command`.
    pub fn finish_command(&mut self, dma: &mut impl DmaMemory, slot: usize, read_out: Option<&mut [u8]>) -> Result<(), RequestError> {
        let Some(&Slot::Done { data_len, .. }) = self.slots.get(slot) else {
            return Err(RequestError::NotIssued);
        };
        self.slots[slot] = Slot::Free;
        self.tags[slot] = 0;
        if let Some(out) = read_out {
            if out.len() > data_len {
                return Err(RequestError::NotIssued);
            }
            Self::copy_out(dma, &self.storage[slot], out);
        }
        Ok(())
    }

    /// Stop the queue with requests still on the device: after an abandoned
    /// wait, or a device that stopped answering. Each chain the device holds
    /// is lost with its memory, and so is each staged chain, which stays
    /// unpublished; no slot is reserved again, and later used entries are
    /// ignored until the device is reset and the queue rebuilt.
    pub fn stop(&mut self) {
        self.stopped = true;
        for slot in &mut self.slots[..self.chains] {
            if matches!(slot, Slot::Staged { .. } | Slot::Issued { .. }) {
                *slot = Slot::Lost;
            }
        }
    }

    /// The data descriptors for the first `len` bytes of a slot's frames:
    /// physically adjacent frames share a descriptor up to size_max, and a
    /// frame larger than size_max is split.
    fn for_each_segment(storage: &ChainStorage, len: usize, cap: usize, mut emit: impl FnMut(u64, u32)) {
        let mut pending: Option<(u64, usize)> = None;
        let mut left = len;
        for (base, bytes) in storage.regions() {
            let mut offset = 0;
            while left > 0 && offset < bytes {
                let addr = base + offset as u64;
                let mut take = left.min(bytes - offset);
                if let Some((start, bytes)) = pending {
                    if start + bytes as u64 == addr && bytes < cap {
                        let grow = take.min(cap - bytes);
                        pending = Some((start, bytes + grow));
                        offset += grow;
                        left -= grow;
                        continue;
                    }
                    emit(start, bytes as u32);
                }
                take = take.min(cap);
                pending = Some((addr, take));
                offset += take;
                left -= take;
            }
            if left == 0 {
                break;
            }
        }
        if let Some((start, bytes)) = pending {
            emit(start, bytes as u32);
        }
    }

    fn take_desc(&mut self) -> u16 {
        let index = self.free_head;
        self.free_head = self.next_free[index as usize];
        self.free_count -= 1;
        index
    }

    /// Return a chain's descriptors, following the links the driver wrote.
    fn release_chain(&mut self, head: u16) {
        let mut index = head;
        for _ in 0..self.chain_len[head as usize] {
            let next = self.links[index as usize];
            self.next_free[index as usize] = self.free_head;
            self.free_head = index;
            self.free_count += 1;
            index = next;
        }
        self.chain_len[head as usize] = 0;
        self.head_slot[head as usize] = NO_SLOT;
    }
}

/// Requests that a table admits to its disk at once, and flushes that wait in
/// its row.
pub const MAX_ADMITTED: usize = 32;

/// The order in which requests came to the disks: one count, for several disks
/// can share a queue.
static TURNS: AtomicU64 = AtomicU64::new(0);

fn take_turn() -> u64 {
    TURNS.fetch_add(1, Ordering::Relaxed) + 1
}

/// The place of a request among those that came to the disks: its turn (never
/// 0), and its `request_type`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    pub turn: u64,
    pub kind: u32,
}

#[derive(Clone, Copy)]
struct Admitted {
    start: u64,
    end: u64,
    write: bool,
    turn: u64,
}

/// Requests admitted to the disk. Overlapping ranges wait for each other
/// when either writes. A flush waits for the writes that came before it, for
/// the device promises only those that ended before the flush began (virtio
/// 1.2, 5.2.6.2), and for the flushes that came before it; nothing else waits
/// for a flush. It has an entry of its own, so a table full of reads and writes
/// does not hold it up either.
pub struct RangeTable<const N: usize> {
    entries: [Option<Admitted>; N],
    /// The turn of the flush that is admitted, or 0.
    flush: u64,
    /// The turns of the flushes that wait, or 0. One that finds the row full
    /// waits without a turn until there is room.
    flushes: [u64; MAX_ADMITTED],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admission {
    Admitted(usize),
    /// An admitted request conflicts, or the table is full: wait for a release.
    Wait,
}

impl<const N: usize> RangeTable<N> {
    pub const fn new() -> Self {
        Self { entries: [None; N], flush: 0, flushes: [0; MAX_ADMITTED] }
    }

    /// Admit the sectors `[start, end)`.
    pub fn try_admit(&mut self, start: u64, end: u64, write: bool) -> Admission {
        let conflict = self.entries.iter().flatten().any(|other| {
            (other.write || write) && other.start < end && start < other.end
        });
        if conflict {
            return Admission::Wait;
        }
        match self.entries.iter().position(Option::is_none) {
            Some(index) => {
                self.entries[index] = Some(Admitted { start, end, write, turn: take_turn() });
                Admission::Admitted(index)
            }
            None => Admission::Wait,
        }
    }

    /// Admit a flush once the writes and the flushes that came before it have
    /// ended. Its first attempt takes its `turn`, so none that comes later goes
    /// ahead of it. A flush that gives up says so with `leave_flush`.
    pub fn try_admit_flush(&mut self, turn: &mut Option<u64>) -> Admission {
        let mine = match *turn {
            Some(mine) => mine,
            None => {
                let Some(place) = self.flushes.iter_mut().find(|place| **place == 0) else {
                    return Admission::Wait;
                };
                *place = take_turn();
                *turn.insert(*place)
            }
        };
        let wait = self.flush != 0
            || self.flushes.iter().any(|&other| other != 0 && other < mine)
            || self.entries.iter().flatten().any(|other| other.write && other.turn < mine);
        if wait {
            return Admission::Wait;
        }
        self.leave_flush(mine);
        self.flush = mine;
        Admission::Admitted(N)
    }

    /// The flush of `turn` waits no longer.
    pub fn leave_flush(&mut self, turn: u64) {
        if let Some(place) = self.flushes.iter_mut().find(|place| **place == turn) {
            *place = 0;
        }
    }

    /// The turn of an admitted request.
    pub fn turn(&self, index: usize) -> u64 {
        match self.entries.get(index) {
            Some(entry) => entry.map_or(0, |entry| entry.turn),
            None => self.flush,
        }
    }

    pub fn release(&mut self, index: usize) {
        match self.entries.get_mut(index) {
            Some(entry) => *entry = None,
            None => self.flush = 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.iter().all(Option::is_none) && self.flush == 0 && self.flushes.iter().all(|&turn| turn == 0)
    }
}

impl<const N: usize> Default for RangeTable<N> {
    fn default() -> Self {
        Self::new()
    }
}
