//! VirtIO network device driver for ARM64, on the MMIO transport (virtio 1.2
//! sections 2.7, 4.2 and 5.1), legacy (version 1) and modern (version 2).
//!
//! Each queue pair is a receive queue and a transmit queue of up to 1024
//! entries, sized from the device's QueueNumMax and the driver's DMA budget,
//! each behind its own lock (`Pair`). Their rings and copy buffers are
//! frames allocated at `init`, held for the device's lifetime. With
//! VIRTIO_NET_F_CTRL_VQ and VIRTIO_NET_F_MQ the driver asks for one pair per
//! CPU through the control queue, and transmits on one pair if the device
//! refuses or does not answer in time. A transmitted frame goes to the queue
//! its IPv4 flow hashes to, so a flow keeps its order; receive drains, in
//! turn, the receive queues of the pairs set up, since a late answer may still
//! take effect.
//!
//! Negotiated when offered: MRG_RXBUF (a frame over several receive buffers),
//! EVENT_IDX (notification suppression by index), CSUM and HOST_TSO4
//! (`transmit_offload`), MTU, and on the legacy interface ANY_LAYOUT. Without
//! ANY_LAYOUT a legacy device gets the header in a descriptor of its own
//! (section 5.1.6.6). GUEST_CSUM and the guest segmentation features are not
//! negotiated: the stack checks received checksums itself.
//!
//! Transmit completions are taken back on the transmit path, and from the
//! network softirq after an interrupt. While a transmit queue has room the
//! device is asked not to interrupt for completions; when it fills, the queue
//! asks for one (`net_tx_queue`), so a full queue becomes available again
//! without receive traffic.
//!
//! Each network device is a unit, and an interface of its own (`net::ports`). Its
//! queues, its addresses, and what was negotiated are written once, at the end
//! of `init`, into `DEVICES`.

use super::barrier;
use super::mmio::{
    device_id, VirtioMmioDevice, VIRTIO_MMIO_BASE, VIRTIO_MMIO_COUNT, VIRTIO_MMIO_SIZE,
};
use super::net_offload::{offload_header, ETHERNET_HEADER, MAX_TSO_FRAME};
pub use super::net_offload::{OffloadError, TxOffload};
use super::net_tx_queue::{
    need_event, split_queue_size, TxError, TxQueue, TxRing, MAX_CHAIN, USED_F_NO_NOTIFY,
};
use crate::irq_safe_mutex::IrqSafeMutex;
use crate::net::packet::{Fragments, Frame, FramePool, FramePoolBuilder};
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicUsize, Ordering};

/// Feature bits (virtio 1.2 sections 5.1.3 and 6).
pub mod features {
    pub use super::super::net_offload::{CSUM, HOST_TSO4};
    pub const MTU: u64 = 1 << 3;
    pub const MAC: u64 = 1 << 5;
    pub const MRG_RXBUF: u64 = 1 << 15;
    pub const STATUS: u64 = 1 << 16;
    pub const CTRL_VQ: u64 = 1 << 17;
    pub const MQ: u64 = 1 << 22;
    pub const ANY_LAYOUT: u64 = 1 << 27;
    pub const EVENT_IDX: u64 = 1 << 29;
    pub const VERSION_1: u64 = 1 << 32;
}

/// The largest Ethernet frame without a negotiated MTU (section 5.1.6.3).
pub const MAX_PACKET_SIZE: usize = 1514;

/// Descriptor flags (section 2.7.5).
const DESC_F_NEXT: u16 = 1;
const DESC_F_WRITE: u16 = 2;

/// Queue pairs at most, one per CPU the kernel supports.
const MAX_PAIRS: usize = 8;
/// Largest queue the driver sets up.
const MAX_DEPTH: u16 = 1024;
/// Smallest queue the driver shrinks to when memory is short.
const MIN_DEPTH: u16 = 16;
/// Pages of rings and packet backing the driver may hold.
const DMA_BUDGET_PAGES: usize = 2048;
/// One copy buffer per descriptor: half a page.
const BUF: usize = 2048;
const PAGE: usize = 4096;
/// Spare RX frames keep the ring posted as the application drains TCP.
const RX_RESERVE: usize = 192;
/// Copy buffers come in runs of this many contiguous pages.
const CHUNK_PAGES: usize = 16;
const BUFS_PER_CHUNK: usize = CHUNK_PAGES * PAGE / BUF;
const MAX_CHUNKS: usize = MAX_DEPTH as usize / BUFS_PER_CHUNK;
const POSTED_WORDS: usize = MAX_DEPTH as usize / 64;
/// The control queue's depth: one command is outstanding at a time.
const CTRL_DEPTH: u16 = 8;
/// How long `init` waits for a control command, in polls of the used ring.
const CTRL_POLLS: u32 = 10_000_000;

/// Base IRQ for VirtIO MMIO devices on the QEMU virt machine:
/// IRQ = VIRTIO_IRQ_BASE + slot number.
const VIRTIO_IRQ_BASE: u32 = 48;

/// VirtIO MMIO register offsets used without a probe.
const REG_QUEUE_NOTIFY: u64 = 0x050;
const REG_INTERRUPT_STATUS: u64 = 0x060;
const REG_INTERRUPT_ACK: u64 = 0x064;
/// Of the interrupt status: the device's configuration changed (section 4.2.2).
const INTERRUPT_CONFIG: u32 = 1 << 1;
/// The device configuration's `status` field, there with the STATUS feature,
/// and its bit VIRTIO_NET_S_LINK_UP (section 5.1.4).
const REG_CONFIG_STATUS: u64 = 0x100 + 6;
const S_LINK_UP: u16 = 1;

/// A split virtqueue's memory (section 2.7): the descriptor table, the
/// available ring with `used_event`, padding to the next page, then the used
/// ring with `avail_event`, as the legacy layout of section 2.7.2 places them.
/// The modern interface takes the same parts by address. Addresses are
/// direct-map virtual addresses.
#[derive(Clone, Copy)]
struct Ring {
    desc: u64,
    avail: u64,
    used: u64,
    size: u16,
}

impl Ring {
    const EMPTY: Ring = Ring { desc: 0, avail: 0, used: 0, size: 0 };

    /// (offset of the available ring, offset of the used ring, total bytes)
    /// for `size` entries, with the used ring aligned to `align`.
    const fn layout(size: u16, align: usize) -> (usize, usize, usize) {
        let n = size as usize;
        let avail = 16 * n;
        let used = (avail + 2 * (3 + n)).next_multiple_of(align);
        let total = (used + 2 * 3 + 8 * n).next_multiple_of(PAGE);
        (avail, used, total)
    }

    fn pages(size: u16) -> usize {
        Self::layout(size, PAGE).2 / PAGE
    }

    fn at(base: u64, size: u16) -> Ring {
        let (avail, used, _) = Self::layout(size, PAGE);
        Ring { desc: base, avail: base + avail as u64, used: base + used as u64, size }
    }

    fn write_desc(&self, slot: u16, addr: u64, len: u32, flags: u16, next: u16) {
        let d = self.desc + 16 * u64::from(slot);
        // SAFETY: `slot` is below `size`; the table is this ring's memory.
        unsafe {
            write_volatile(d as *mut u64, addr);
            write_volatile((d + 8) as *mut u32, len);
            write_volatile((d + 12) as *mut u16, flags);
            write_volatile((d + 14) as *mut u16, next);
        }
    }

    fn write_avail_entry(&self, pos: u16, head: u16) {
        unsafe { write_volatile((self.avail + 4 + 2 * u64::from(pos)) as *mut u16, head) }
    }

    fn write_avail_idx(&self, idx: u16) {
        unsafe { write_volatile((self.avail + 2) as *mut u16, idx) }
    }

    fn write_avail_flags(&self, flags: u16) {
        unsafe { write_volatile(self.avail as *mut u16, flags) }
    }

    fn write_used_event(&self, idx: u16) {
        unsafe { write_volatile((self.avail + 4 + 2 * u64::from(self.size)) as *mut u16, idx) }
    }

    /// `used.idx`, ordered before the reads of the entries and buffers it covers.
    fn read_used_idx(&self) -> u16 {
        let idx = unsafe { read_volatile((self.used + 2) as *const u16) };
        barrier::read();
        idx
    }

    fn read_used_elem(&self, pos: u16) -> (u32, u32) {
        let e = self.used + 4 + 8 * u64::from(pos);
        unsafe { (read_volatile(e as *const u32), read_volatile((e + 4) as *const u32)) }
    }

    fn read_used_flags(&self) -> u16 {
        unsafe { read_volatile(self.used as *const u16) }
    }

    fn read_avail_event(&self) -> u16 {
        unsafe { read_volatile((self.used + 4 + 8 * u64::from(self.size)) as *const u16) }
    }
}

/// Copy buffers, `BUF` bytes each, in runs of `CHUNK_PAGES` contiguous pages.
#[derive(Clone, Copy)]
struct Pool {
    chunks: [u64; MAX_CHUNKS],
}

impl Pool {
    const EMPTY: Pool = Pool { chunks: [0; MAX_CHUNKS] };

    fn pages(buffers: u16) -> usize {
        usize::from(buffers).div_ceil(BUFS_PER_CHUNK) * CHUNK_PAGES
    }

    fn alloc(buffers: u16) -> Option<Pool> {
        let mut pool = Pool::EMPTY;
        for chunk in pool.chunks.iter_mut().take(usize::from(buffers).div_ceil(BUFS_PER_CHUNK)) {
            *chunk = alloc_pages(CHUNK_PAGES)?;
        }
        Some(pool)
    }

    /// The direct-map address of buffer `i`.
    fn addr(&self, i: u16) -> u64 {
        let i = usize::from(i);
        self.chunks[i / BUFS_PER_CHUNK] + ((i % BUFS_PER_CHUNK) * BUF) as u64
    }
}

/// `pages` contiguous, zeroed frames as a direct-map address (`dma::alloc`
/// zeroes them), kept for the device's lifetime. The buffers' descriptor
/// addresses are 64 bits (virtio 1.0,
/// 2.4.5), so the run may be anywhere.
fn alloc_pages(pages: usize) -> Option<u64> {
    if pages > CHUNK_PAGES * 2 {
        return None;
    }
    let run = crate::memory::dma::alloc(pages * PAGE, crate::memory::dma::Limit::Any)?;
    Some(run.leak().0 as u64)
}

/// What the driver and device agreed (section 5.1.6).
#[derive(Clone, Copy)]
struct Negotiated {
    features: u64,
    /// virtio_net_hdr bytes before each frame: 12 with VERSION_1 or
    /// MRG_RXBUF, else the legacy 10 (section 5.1.6.1).
    hdr_len: usize,
    /// A legacy device without ANY_LAYOUT: the header has its own descriptor.
    separate_header: bool,
    /// The largest frame received or sent: 1514, or the MTU plus the header.
    max_frame: usize,
}

impl Negotiated {
    fn has(&self, bit: u64) -> bool {
        self.features & bit != 0
    }
}

/// Choose the features to accept from those `offered` by a device of MMIO
/// `version`, whose `mtu` field (read only when MTU is offered) is given.
/// A modern device must offer VERSION_1 (section 6.1).
fn negotiate(offered: u64, version: u32, mtu: u16) -> Result<Negotiated, &'static str> {
    use features::*;
    let modern = version != 1;
    if modern && offered & VERSION_1 == 0 {
        return Err("modern virtio-net device without VERSION_1");
    }
    let mut want = MAC | STATUS | EVENT_IDX | CSUM;
    if offered & CSUM != 0 {
        want |= HOST_TSO4;
    }
    if offered & (CTRL_VQ | MQ) == CTRL_VQ | MQ {
        want |= CTRL_VQ | MQ;
    }
    let any_layout = modern || offered & ANY_LAYOUT != 0;
    if modern {
        want |= VERSION_1;
    } else {
        want |= ANY_LAYOUT;
    }
    // Merged buffers carry the header in the first buffer of a frame, which a
    // legacy device without ANY_LAYOUT cannot be given.
    let merge = any_layout && offered & MRG_RXBUF != 0;
    if merge {
        want |= MRG_RXBUF;
    }
    let hdr_len = if modern || merge { 12 } else { 10 };
    let mut max_frame = MAX_PACKET_SIZE;
    // The stack sends 1500-byte packets, so a smaller MTU is not taken; a
    // larger one must fit one receive buffer or, merged, the posted buffers
    // (section 5.1.6.3.1). Features are fixed before the queues are sized
    // (section 3.1.1), and no receive queue is set up with fewer than
    // MIN_DEPTH buffers (one descriptor each when merging), so a merged frame
    // must fit that many.
    let mtu_frame = usize::from(mtu) + ETHERNET_HEADER;
    let room = if merge { usize::from(MIN_DEPTH) * BUF } else { BUF };
    if offered & MTU != 0 && mtu >= 1500 && hdr_len + mtu_frame <= room {
        want |= MTU;
        max_frame = mtu_frame;
    }
    Ok(Negotiated {
        features: offered & want,
        hdr_len,
        separate_header: !any_layout,
        max_frame,
    })
}

/// A device, written once when it is set up.
struct DeviceInfo {
    /// Physical base of the MMIO window.
    base: u64,
    /// Its HHDM address, for register access without a probe.
    base_virt: u64,
    /// The MMIO slot, which fixes the interrupt.
    slot: usize,
    mac: [u8; 6],
    neg: Negotiated,
    /// Queue pair `k` is queue `2k`, which receives, and `2k + 1`, which
    /// transmits. The receive queues of the pairs set up are drained: a
    /// VQ_PAIRS_SET whose answer `init` stopped waiting for may still take
    /// effect, and the device then steers frames to them.
    rx_pairs: usize,
    /// The pairs transmitted on: those the device confirmed, or the first.
    tx_pairs: usize,
    pairs: Vec<Pair>,
    /// The receive queue `receive` looks at first.
    rx_next: AtomicUsize,
    rx_frames: FramePool,
}

/// The devices this drives, at most.
const MAX_UNITS: usize = crate::net::interface::CARDS;

static DEVICES: [spin::Once<DeviceInfo>; MAX_UNITS] = [const { spin::Once::new() }; MAX_UNITS];

fn device(unit: usize) -> Option<&'static DeviceInfo> {
    DEVICES.get(unit)?.get()
}

/// How many devices are set up.
pub fn count() -> usize {
    DEVICES.iter().map_while(spin::Once::get).count()
}

/// A transmit queue's memory, as `TxQueue` publishes to it.
struct MmioTxRing {
    ring: Ring,
    pins: [Option<Frame>; MAX_DEPTH as usize],
}

impl TxRing for MmioTxRing {
    fn write_desc(&mut self, slot: u16, addr: u64, len: u32) {
        self.ring.write_desc(slot, addr, len, 0, 0);
    }
    fn write_desc_next(&mut self, slot: u16, addr: u64, len: u32, next: u16) {
        self.ring.write_desc(slot, addr, len, DESC_F_NEXT, next);
    }
    fn write_avail_entry(&mut self, pos: u16, slot: u16) {
        self.ring.write_avail_entry(pos, slot);
    }
    fn barrier_before_avail_idx(&mut self) {
        barrier::write();
    }
    fn write_avail_idx(&mut self, idx: u16) {
        self.ring.write_avail_idx(idx);
    }
    fn barrier_before_notify(&mut self) {
        barrier::full();
    }
    fn read_used_idx(&mut self) -> u16 {
        self.ring.read_used_idx()
    }
    fn read_used_id(&mut self, pos: u16) -> u32 {
        self.ring.read_used_elem(pos).0
    }
    fn read_avail_event(&mut self) -> u16 {
        self.ring.read_avail_event()
    }
    fn read_used_flags(&mut self) -> u16 {
        self.ring.read_used_flags()
    }
    fn write_used_event(&mut self, idx: u16) {
        self.ring.write_used_event(idx);
    }
    fn write_avail_flags(&mut self, flags: u16) {
        self.ring.write_avail_flags(flags);
    }
    fn retire_descriptor(&mut self, slot: u16) {
        self.pins[usize::from(slot)] = None;
    }
    fn full_barrier(&mut self) {
        barrier::full();
    }
}

/// One transmit queue: its descriptors and the copy buffer behind each.
struct TxState {
    queue: TxQueue<MmioTxRing>,
    pool: Pool,
    /// The stack was told that the queue has no room.
    full: bool,
}

impl TxState {
    /// Tell the stack when unit `unit`'s queue refuses a frame for want of room, and
    /// when it has room again. Its next returned buffer interrupts meanwhile.
    fn note_room(&mut self, unit: usize, refused: bool) {
        let full = refused || self.full && !self.queue.has_room();
        if core::mem::replace(&mut self.full, full) != full {
            crate::net::ports::note_full(crate::net::ports::Card::VirtioMmio(unit as u8), full);
        }
    }

    /// The same after a submission. Room that this one found interrupts no more, and
    /// NetRx has those who wait for it go on.
    fn submitted<T>(&mut self, unit: usize, result: &Result<T, TxError>) {
        let waited = self.full;
        self.note_room(unit, matches!(result, Err(TxError::Full)));
        if waited && !self.full {
            crate::task::deferred_work::post_deferred(crate::task::deferred_work::DeferredKind::NetRx);
        }
    }
}

/// One completed packet. Under refill pressure the stack may process its
/// control information, but must release the packet before the ring can
/// repost these same frames.
pub struct RxFrame {
    pub frames: Fragments,
    pub replenished: bool,
}

/// One receive queue (section 5.1.6.3 and 5.1.6.4). Buffer `b` is one
/// frame, offered as descriptor `b`, or as descriptors `2b` (the header)
/// and `2b + 1` (the frame) when the header needs its own.
struct RxState {
    ring: Ring,
    frames: [Option<Frame>; MAX_DEPTH as usize],
    /// Descriptors per buffer: 1, or 2 with a separate header.
    descs_per_buf: u16,
    buffers: u16,
    /// The driver's copy of `avail.idx`, and the last value stored.
    avail_idx: u16,
    published: u16,
    last_used: u16,
    /// Bit `b` is set while the device holds buffer `b`.
    posted: [u64; POSTED_WORDS],
    /// Buffers returned by the device and not yet offered again: those of
    /// frames handed up, and of completions dropped.
    held: [u16; MAX_DEPTH as usize],
    held_len: usize,
    neg: Negotiated,
    /// Completions dropped as malformed or too large for packet storage.
    dropped: u64,
}

impl RxState {
    const EMPTY: RxState = RxState {
        ring: Ring::EMPTY,
        frames: [const { None }; MAX_DEPTH as usize],
        descs_per_buf: 1,
        buffers: 0,
        avail_idx: 0,
        published: 0,
        last_used: 0,
        posted: [0; POSTED_WORDS],
        held: [0; MAX_DEPTH as usize],
        held_len: 0,
        neg: Negotiated { features: 0, hdr_len: 10, separate_header: false, max_frame: MAX_PACKET_SIZE },
        dropped: 0,
    };

    fn is_posted(&self, b: u16) -> bool {
        self.posted[usize::from(b) / 64] & (1 << (b % 64)) != 0
    }

    fn set_posted(&mut self, b: u16, on: bool) {
        let w = &mut self.posted[usize::from(b) / 64];
        if on {
            *w |= 1 << (b % 64);
        } else {
            *w &= !(1 << (b % 64));
        }
    }

    /// Write buffer `b`'s descriptors.
    fn write_buffer_descs(&self, b: u16) {
        let phys = self.frames[usize::from(b)].as_ref().unwrap().bus();
        if self.descs_per_buf == 1 {
            self.ring.write_desc(b, phys, BUF as u32, DESC_F_WRITE, 0);
        } else {
            let hdr = self.neg.hdr_len as u32;
            self.ring.write_desc(2 * b, phys, hdr, DESC_F_WRITE | DESC_F_NEXT, 2 * b + 1);
            self.ring.write_desc(2 * b + 1, phys + u64::from(hdr), BUF as u32 - hdr, DESC_F_WRITE, 0);
        }
    }

    /// Put buffer `b` on the available ring; `publish` makes it visible.
    fn offer(&mut self, b: u16) {
        self.ring
            .write_avail_entry(self.avail_idx % self.ring.size, b * self.descs_per_buf);
        self.avail_idx = self.avail_idx.wrapping_add(1);
        self.set_posted(b, true);
    }

    /// Store `avail.idx` for the buffers offered since the last store, and
    /// say whether the device asked to be notified (section 2.7.10.1).
    fn publish(&mut self) -> bool {
        if self.avail_idx == self.published {
            return false;
        }
        let old = self.published;
        barrier::write();
        self.ring.write_avail_idx(self.avail_idx);
        self.published = self.avail_idx;
        barrier::full();
        if self.neg.has(features::EVENT_IDX) {
            need_event(self.ring.read_avail_event(), self.avail_idx, old)
        } else {
            self.ring.read_used_flags() & USED_F_NO_NOTIFY == 0
        }
    }

    /// Give back the returned buffers. Returns whether to notify the device.
    fn recycle(&mut self) -> bool {
        let mut still_held = 0;
        for i in 0..self.held_len {
            let b = self.held[i];
            if self.frames[usize::from(b)].as_ref().unwrap().is_unique() {
                self.offer(b);
            } else {
                self.held[still_held] = b;
                still_held += 1;
            }
        }
        self.held_len = still_held;
        self.publish()
    }

    fn hold(&mut self, b: u16) {
        self.set_posted(b, false);
        self.held[self.held_len] = b;
        self.held_len += 1;
    }

    /// The buffer a used entry names, if the device holds it.
    fn buffer_of(&self, id: u32) -> Option<u16> {
        let dpb = u32::from(self.descs_per_buf);
        let b = id / dpb;
        (id % dpb == 0 && b < u32::from(self.buffers) && self.is_posted(b as u16)).then_some(b as u16)
    }

    /// Take the device-owned references back and replace the buffers before
    /// offering their descriptors again. When refill cannot replace a packet's
    /// buffers, they stay off the ring only during synchronous processing.
    fn next_frame(&mut self, rx_frames: &FramePool) -> Option<RxFrame> {
        if self.buffers == 0 {
            return None;
        }
        let size = self.ring.size;
        let hdr = self.neg.hdr_len;
        'receive: loop {
            let mut used = self.ring.read_used_idx();
            if used == self.last_used {
                if !self.neg.has(features::EVENT_IDX) {
                    return None;
                }
                self.ring.write_used_event(self.last_used);
                barrier::full();
                used = self.ring.read_used_idx();
                if used == self.last_used {
                    return None;
                }
            }
            let (id, len) = self.ring.read_used_elem(self.last_used % size);
            let Some(b) = self.buffer_of(id) else {
                self.last_used = self.last_used.wrapping_add(1);
                self.dropped += 1;
                continue;
            };
            let first = self.frames[usize::from(b)].as_ref().unwrap().bytes();
            let count = if self.neg.has(features::MRG_RXBUF) && len as usize >= hdr {
                usize::from(u16::from_le_bytes([first[10], first[11]]))
            } else {
                1
            };
            let mut pieces = [(0u16, 0usize); 16];
            let max_buffers = (hdr + self.neg.max_frame).div_ceil(BUF).min(pieces.len());
            if count == 0 || count > max_buffers || len as usize <= hdr || len as usize > BUF {
                self.last_used = self.last_used.wrapping_add(1);
                self.hold(b);
                self.dropped += 1;
                continue;
            }
            if usize::from(used.wrapping_sub(self.last_used)) < count {
                return None;
            }

            let mut total = 0;
            let mut valid = true;
            for (i, part) in pieces[..count].iter_mut().enumerate() {
                let (id, len) = self.ring.read_used_elem(self.last_used % size);
                self.last_used = self.last_used.wrapping_add(1);
                let Some(b) = self.buffer_of(id) else {
                    valid = false;
                    continue;
                };
                self.hold(b);
                let len = len as usize;
                let skip = if i == 0 { hdr } else { 0 };
                if len <= skip || len > BUF || (i + 1 < count && len != BUF) {
                    valid = false;
                    continue;
                }
                *part = (b, len);
                total += len - skip;
            }
            if !valid || total > self.neg.max_frame {
                self.dropped += 1;
                continue;
            }

            let mut replacement = [const { None }; 16];
            for slot in &mut replacement[..count] {
                *slot = rx_frames.take();
            }
            let replenished = replacement[..count].iter().all(Option::is_some);
            let mut frames = Fragments::new();
            for (i, ((b, len), replacement)) in
                pieces[..count].iter().zip(&mut replacement).enumerate()
            {
                let slot = &mut self.frames[usize::from(*b)];
                let frame = if replenished {
                    let old = core::mem::replace(slot, replacement.take()).unwrap();
                    self.write_buffer_descs(*b);
                    old
                } else {
                    slot.as_ref().unwrap().clone()
                };
                let skip = if i == 0 { hdr } else { 0 };
                if frames.try_push(frame.into_fragment(skip..*len)).is_err() {
                    // Completed buffers stay held until recycle. Their
                    // descriptors still refer to valid backing on this drop.
                    self.dropped += 1;
                    continue 'receive;
                }
            }
            return Some(RxFrame {
                frames,
                replenished,
            });
        }
    }
}

/// The control queue (section 5.1.6.5): one command at a time, from `init`.
struct CtrlState {
    ring: Ring,
    /// A page: the class and command at 0, the data at 64, the ack at 128.
    buf: u64,
    avail_idx: u16,
    last_used: u16,
}

/// A receive queue and a transmit queue, each under its own lock. The lock of
/// the transmit queue covers its descriptor ownership, its available index, and
/// its used cursor (section 2.7.13).
struct Pair {
    rx: IrqSafeMutex<RxState>,
    tx: IrqSafeMutex<TxState>,
}

impl Pair {
    fn new() -> Self {
        Pair {
            rx: IrqSafeMutex::new(RxState::EMPTY),
            tx: IrqSafeMutex::new(TxState {
                queue: TxQueue::new(MmioTxRing {
                    ring: Ring::EMPTY,
                    pins: [const { None }; MAX_DEPTH as usize],
                }),
                pool: Pool::EMPTY,
                full: false,
            }),
        }
    }
}

/// Write QueueNotify for `queue` through the HHDM mapping.
fn notify(base_virt: u64, queue: u32) {
    unsafe {
        crate::arch_impl::aarch64::mmio::write32((base_virt + REG_QUEUE_NOTIFY) as *mut u32, queue);
    }
}

/// Initialize the VirtIO network devices. An error is why the first that failed
/// did, when none is set up. QEMU's `virt` machine gives the first device of its
/// command line the highest slot, so the slots are searched from the top.
pub fn init() -> Result<(), &'static str> {
    if count() != 0 {
        return Ok(());
    }
    crate::serial_println!("[virtio-net] Searching for network devices...");

    let mut failed = None;
    let mut units = DEVICES.iter();
    for slot in (0..VIRTIO_MMIO_COUNT).rev() {
        let base = VIRTIO_MMIO_BASE + (slot as u64) * VIRTIO_MMIO_SIZE;
        let Some(mut device) = VirtioMmioDevice::probe(base) else { continue };
        if device.device_id() != device_id::NETWORK {
            continue;
        }
        crate::serial_println!("[virtio-net] Found network device at {:#x} (slot {})", base, slot);
        match init_device(&mut device, base, slot) {
            Ok(info) => {
                let Some(unit) = units.next() else { break };
                unit.call_once(|| info);
                let irq = VIRTIO_IRQ_BASE + slot as u32;
                crate::serial_println!("[virtio-net] Network device IRQ {} (will enable after net init)", irq);
                if units.as_slice().is_empty() {
                    break;
                }
            }
            Err(error) => failed = failed.or(Some(error)),
        }
    }
    if count() != 0 { Ok(()) } else { Err(failed.unwrap_or("No VirtIO network device found")) }
}

/// A little-endian u16 of the device configuration (legacy: guest-endian,
/// which is little-endian on this kernel), read with one aligned 16-bit
/// access as section 4.2.2.2 requires for a 16-bit field.
fn config_u16(device: &VirtioMmioDevice, offset: usize) -> u16 {
    u16::from_le(device.read_config_u16(offset))
}

/// A queue's size: the device's maximum, at most `MAX_DEPTH`, as a power of two.
fn queue_depth(device: &VirtioMmioDevice, queue: u32) -> u16 {
    device.select_queue(queue);
    let max = device.get_queue_num_max().min(u32::from(MAX_DEPTH)) as u16;
    split_queue_size(max, MAX_DEPTH)
}

/// Pages one queue pair of `depth` entries takes.
fn pair_pages(depth: u16, separate_header: bool) -> usize {
    let rx = usize::from(depth) / if separate_header { 2 } else { 1 };
    2 * Ring::pages(depth) + rx + Pool::pages(depth)
}

/// The `QueuePFN` a v1 device takes for a ring at `base`
/// (`dma::queue_page_number`), or 0 for v2, which is given the ring's three
/// addresses instead.
fn legacy_page(version: u32, base: u64) -> Result<u32, &'static str> {
    if version == 1 {
        crate::memory::dma::queue_page_number(crate::memory::dma::bus_of(base))
    } else {
        Ok(0)
    }
}

/// Give the selected queue of `depth` entries at `ring` to the device; a v1
/// device gets `page`, from `legacy_page`.
fn place_queue(device: &VirtioMmioDevice, version: u32, queue: u32, ring: &Ring, page: u32) {
    device.select_queue(queue);
    device.set_queue_num(u32::from(ring.size));
    if version == 1 {
        device.set_queue_align(PAGE as u32);
        device.set_queue_pfn(page);
    } else {
        device.set_queue_desc(crate::memory::dma::bus_of(ring.desc));
        device.set_queue_avail(crate::memory::dma::bus_of(ring.avail));
        device.set_queue_used(crate::memory::dma::bus_of(ring.used));
        device.set_queue_ready(true);
    }
}

/// Prepare queue pair `k` at `depth`. Return its legacy ring page numbers
/// for publication after the receive pool has finished growing.
fn setup_pair(
    device: &VirtioMmioDevice,
    pair: &Pair,
    version: u32,
    k: usize,
    depth: u16,
    neg: &Negotiated,
    assigned: &mut usize,
    rx_frames: &mut FramePoolBuilder<DMA_BUDGET_PAGES>,
) -> Option<(u32, u32)> {
    let rx_index = 2 * k as u32;
    let rx_depth = depth.min(queue_depth(device, rx_index));
    let tx_depth = depth.min(queue_depth(device, rx_index + 1));
    if rx_depth < MIN_DEPTH || tx_depth < MIN_DEPTH {
        return None;
    }
    let dpb = if neg.separate_header { 2 } else { 1 };
    let (Some(rx_ring), Some(tx_ring)) = (
        alloc_pages(Ring::pages(rx_depth)),
        alloc_pages(Ring::pages(tx_depth)),
    ) else {
        return None;
    };
    let (Ok(rx_page), Ok(tx_page)) = (legacy_page(version, rx_ring), legacy_page(version, tx_ring)) else {
        return None;
    };
    let tx_pool = Pool::alloc(tx_depth)?;
    let buffers = rx_depth / dpb;
    let required = *assigned + usize::from(buffers);
    if rx_frames.provision(required) < required {
        return None;
    }

    let rx_ring = Ring::at(rx_ring, rx_depth);
    {
        let mut rx = pair.rx.lock();
        rx.ring = rx_ring;
        rx.descs_per_buf = dpb;
        rx.buffers = buffers;
        rx.neg = *neg;
    }
    *assigned = required;

    let tx_ring = Ring::at(tx_ring, tx_depth);
    {
        let mut tx = pair.tx.lock();
        tx.queue.ring_mut().ring = tx_ring;
        tx.queue.configure(tx_depth, tx_depth);
        tx.queue.start(neg.has(features::EVENT_IDX));
        tx.pool = tx_pool;
    }
    Some((rx_page, tx_page))
}

/// Offer the `buffers` receive buffers of a pair. Returns whether to notify.
fn fill_rx(pair: &Pair, frames: &FramePool) -> bool {
    let mut rx = pair.rx.lock();
    for b in 0..rx.buffers {
        rx.frames[usize::from(b)] = Some(frames.take().expect("reserved receive frame"));
        rx.write_buffer_descs(b);
        rx.offer(b);
    }
    rx.publish()
}

/// Send one control command and wait for the device's answer (section
/// 5.1.6.5): the class and command, then the data, both device-readable, then
/// the ack byte, device-writable, each in its own descriptor as the legacy
/// framing rules require. True when the device answered VIRTIO_NET_OK; false
/// on VIRTIO_NET_ERR or when no answer came in time. An unanswered command
/// stays the device's and may still take effect; its buffers are kept for the
/// device's lifetime, so a late answer writes only to them.
fn control(device: &VirtioMmioDevice, queue: u32, ctrl: &mut CtrlState, class: u8, command: u8, data: &[u8]) -> bool {
    let (cmd, payload, ack) = (ctrl.buf, ctrl.buf + 64, ctrl.buf + 128);
    unsafe {
        write_volatile(cmd as *mut u8, class);
        write_volatile((cmd + 1) as *mut u8, command);
        core::ptr::copy_nonoverlapping(data.as_ptr(), payload as *mut u8, data.len().min(64));
        write_volatile(ack as *mut u8, 0xff);
    }
    let ring = &ctrl.ring;
    ring.write_desc(0, crate::memory::dma::bus_of(cmd), 2, DESC_F_NEXT, 1);
    ring.write_desc(1, crate::memory::dma::bus_of(payload), data.len().min(64) as u32, DESC_F_NEXT, 2);
    ring.write_desc(2, crate::memory::dma::bus_of(ack), 1, DESC_F_WRITE, 0);
    ring.write_avail_entry(ctrl.avail_idx % ring.size, 0);
    barrier::write();
    ctrl.avail_idx = ctrl.avail_idx.wrapping_add(1);
    ring.write_avail_idx(ctrl.avail_idx);
    barrier::full();
    device.notify_queue(queue);
    for _ in 0..CTRL_POLLS {
        if ring.read_used_idx() != ctrl.last_used {
            ctrl.last_used = ctrl.last_used.wrapping_add(1);
            return unsafe { read_volatile(ack as *const u8) } == 0;
        }
        core::hint::spin_loop();
    }
    false
}

/// Bring up the device of `slot`, whose registers are at `base`.
fn init_device(device: &mut VirtioMmioDevice, base: u64, slot: usize) -> Result<DeviceInfo, &'static str> {
    use super::mmio::status;
    let version = device.version();
    crate::serial_println!("[virtio-net] Device version: {}", version);

    // Section 3.1.1: reset, then ACKNOWLEDGE and DRIVER. A legacy device takes
    // the guest page size after the reset, before any queue (section 4.2.4).
    device.reset();
    for _ in 0..1000 {
        if device.read_status() == 0 {
            break;
        }
        core::hint::spin_loop();
    }
    if version == 1 {
        device.set_guest_page_size(PAGE as u32);
    }
    device.write_status(status::ACKNOWLEDGE);
    device.write_status(status::ACKNOWLEDGE | status::DRIVER);

    let offered = device.read_device_features();
    // The configuration may be read before the features are accepted
    // (section 3.1.1 step 4); mtu is at byte 10 (section 5.1.4).
    let mtu = if offered & features::MTU != 0 { config_u16(device, 10) } else { 0 };
    let neg = match negotiate(offered, version, mtu) {
        Ok(neg) => neg,
        Err(e) => {
            device.write_status(status::FAILED);
            return Err(e);
        }
    };
    device.write_driver_features(neg.features);
    if version != 1 {
        device.write_status(status::ACKNOWLEDGE | status::DRIVER | status::FEATURES_OK);
        if device.read_status() & status::FEATURES_OK == 0 {
            device.write_status(status::FAILED);
            return Err("Device did not accept features");
        }
    }
    crate::serial_println!(
        "[virtio-net] Features offered {:#x}, accepted {:#x}; header {} bytes{}, largest frame {}",
        offered,
        neg.features,
        neg.hdr_len,
        if neg.separate_header { " in its own descriptor" } else { "" },
        neg.max_frame
    );

    let mac = if neg.has(features::MAC) {
        core::array::from_fn(|i| device.read_config_u8(i))
    } else {
        // A locally administered address (section 5.1.4.2), another for each device.
        [0x02, 0x42, 0x52, 0x4e, 0x58, 1 + count() as u8]
    };
    crate::serial_println!(
        "[virtio-net] MAC address: {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
    );

    // Queue pairs: one per CPU the firmware reports, as many as the device
    // has, and as many as the DMA budget holds at the chosen depth.
    let multiqueue = neg.has(features::CTRL_VQ) && neg.has(features::MQ);
    let device_pairs = if neg.has(features::MQ) { config_u16(device, 8).max(1) } else { 1 };
    // Only a multiqueue device needs the CPU count, which on QEMU is a round of
    // PSCI queries.
    let want = if multiqueue {
        let cpus = crate::arch_impl::aarch64::smp::reported_cpus().0 as usize;
        cpus.clamp(1, crate::arch_impl::aarch64::smp::MAX_CPUS).min(usize::from(device_pairs)).min(MAX_PAIRS)
    } else {
        1
    };
    // Halve the depth until the wanted pairs fit the budget together: a pair
    // per CPU comes before deeper queues on fewer of them.
    let budget = DMA_BUDGET_PAGES - RX_RESERVE;
    let mut assigned = 0;
    let mut rx_frames = FramePoolBuilder::new();
    let mut queue_pages = [(0, 0); MAX_PAIRS];
    let mut depth = queue_depth(device, 0).max(queue_depth(device, 1));
    while depth > MIN_DEPTH && want * pair_pages(depth, neg.separate_header) > budget {
        depth /= 2;
    }
    let mut pairs = want.min((budget / pair_pages(depth, neg.separate_header).max(1)).max(1));
    let mut queues = Vec::new();
    if queues.try_reserve_exact(pairs).is_err() {
        device.write_status(status::FAILED);
        return Err("No memory for the virtio-net queues");
    }
    queues.extend((0..pairs).map(|_| Pair::new()));
    queue_pages[0] = loop {
        if let Some(pages) = setup_pair(device, &queues[0], version, 0, depth, &neg, &mut assigned, &mut rx_frames) {
            break pages;
        }
        if depth <= MIN_DEPTH {
            device.write_status(status::FAILED);
            return Err("No memory for the virtio-net queues");
        }
        depth /= 2;
    };
    for (k, pages) in queue_pages.iter_mut().enumerate().take(pairs).skip(1) {
        let Some(prepared) =
            setup_pair(device, &queues[k], version, k, depth, &neg, &mut assigned, &mut rx_frames)
        else {
            pairs = k;
            break;
        };
        *pages = prepared;
    }
    rx_frames.provision(assigned + RX_RESERVE);
    let rx_frames = rx_frames.finish();
    for (k, &(rx_page, tx_page)) in queue_pages.iter().enumerate().take(pairs) {
        let rx_ring = queues[k].rx.lock().ring;
        let tx_ring = queues[k].tx.lock().queue.ring_mut().ring;
        place_queue(device, version, 2 * k as u32, &rx_ring, rx_page);
        place_queue(device, version, 2 * k as u32 + 1, &tx_ring, tx_page);
    }
    // The control queue follows the device's queue pairs (section 5.1.2); it
    // is needed only to ask for more than one.
    let mut ctrl = None;
    if multiqueue && pairs > 1 {
        let index = 2 * u32::from(device_pairs);
        let ctrl_depth = CTRL_DEPTH.min(queue_depth(device, index));
        if ctrl_depth >= 4 {
            if let (Some(ring), Some(buf)) = (alloc_pages(Ring::pages(ctrl_depth)), alloc_pages(1)) {
                if let Ok(page) = legacy_page(version, ring) {
                    let ring = Ring::at(ring, ctrl_depth);
                    place_queue(device, version, index, &ring, page);
                    ctrl = Some((index, CtrlState { ring, buf, avail_idx: 0, last_used: 0 }));
                }
            }
        }
    }

    // Section 3.1.1 step 7: the receive queues are filled before DRIVER_OK,
    // and the device is told of them after it.
    let mut kick = [false; MAX_PAIRS];
    for (k, kick) in kick.iter_mut().enumerate().take(pairs) {
        *kick = fill_rx(&queues[k], &rx_frames);
    }
    device.driver_ok();
    for (k, &kick) in kick.iter().enumerate().take(pairs) {
        if kick {
            device.notify_queue(2 * k as u32);
        }
    }

    // Section 5.1.6.5.6: only the first pair is used until the device accepts
    // VQ_PAIRS_SET; a refusal or no control queue keeps transmission on it.
    // The pairs set up are still drained, since an answer that came too late
    // may still have taken effect.
    let mut active = 1;
    if pairs > 1 {
        if let Some((index, ctrl)) = ctrl.as_mut() {
            let count = (pairs as u16).to_le_bytes();
            if control(device, *index, ctrl, 4, 0, &count) {
                active = pairs;
            }
        }
    }
    let rx_depth = queues[0].rx.lock().ring.size;
    let tx_depth = queues[0].tx.lock().queue.size();
    crate::serial_println!(
        "[virtio-net] {} queue pair(s) active of {} set up (device {}, wanted {}); RX depth {}, TX depth {}",
        active, pairs, device_pairs, want, rx_depth, tx_depth
    );
    crate::serial_println!("[virtio-net] Network device initialized successfully");
    Ok(DeviceInfo {
        base,
        base_virt: crate::memory::physical_memory_offset().as_u64() + base,
        slot,
        mac,
        neg,
        rx_pairs: pairs,
        tx_pairs: active,
        pairs: queues,
        rx_next: AtomicUsize::new(0),
        rx_frames,
    })
}

/// The transmit queue for `frame`: its IPv4 flow's hash over the queue pairs,
/// so a flow keeps its order; anything else goes on the first.
fn tx_queue_for(frame: &[u8], pairs: usize) -> usize {
    if pairs <= 1 || frame.len() < ETHERNET_HEADER + 20 || frame[12..14] != [0x08, 0x00] {
        return 0;
    }
    let ip = &frame[ETHERNET_HEADER..];
    let ihl = usize::from(ip[0] & 0x0f) * 4;
    let protocol = ip[9];
    // FNV-1a over the addresses, the protocol and, for TCP and UDP, the ports.
    let mut hash: u32 = 0x811c_9dc5;
    let mut mix = |bytes: &[u8]| {
        for &b in bytes {
            hash = (hash ^ u32::from(b)).wrapping_mul(0x0100_0193);
        }
    };
    mix(&ip[12..20]);
    mix(&[protocol]);
    if (protocol == 6 || protocol == 17) && ip.len() >= ihl + 4 {
        mix(&ip[ihl..ihl + 4]);
    }
    hash as usize % pairs
}

/// The largest frame `transmit_offload` segments in one request, when the
/// device negotiated TCPv4 segmentation offload.
pub fn tso_max_frame(unit: usize) -> Option<usize> {
    let info = device(unit)?;
    let chain = (MAX_CHAIN - 1) * BUF - info.neg.hdr_len;
    info.neg.has(features::HOST_TSO4).then(|| MAX_TSO_FRAME.min(chain))
}

/// Transmit `frame` with `offload`: an IPv4 TCP frame, or batch of segments,
/// whose TCP checksum the device completes. Refused without a change to the
/// queue when the frame or the negotiated features cannot carry it; the
/// caller then sends it in software.
pub fn transmit_offload(unit: usize, frame: &[u8], offload: TxOffload) -> Result<(), OffloadError> {
    let info = device(unit).ok_or(OffloadError::Device("Network device not initialized"))?;
    let header = offload_header(info.neg.features, frame, frame.len(), offload)
        .map_err(OffloadError::Unsupported)?;
    submit(unit, info, frame, &header).map_err(|e| match e {
        TxError::TooLong => OffloadError::Unsupported("Packet too large"),
        other => OffloadError::Device(tx_error_text(other)),
    })
}

fn tx_error_text(error: TxError) -> &'static str {
    match error {
        TxError::Full => "TX queue full",
        TxError::TooLong => "Packet too large",
        TxError::NotReady => "Network device not initialized",
    }
}

/// Transmit a frame without offload.
pub fn transmit(unit: usize, data: &[u8]) -> Result<(), &'static str> {
    let info = device(unit).ok_or("Network device not initialized")?;
    if data.len() > info.neg.max_frame {
        return Err("Packet too large");
    }
    submit(unit, info, data, &[0; 12]).map_err(tx_error_text)
}

/// Submit a linear head and immutable DMA fragments. The ring holds its own
/// reference to each payload descriptor until it takes back a used chain.
pub fn transmit_fragments(
    unit: usize,
    head: &[u8],
    fragments: &Fragments,
    offload: Option<TxOffload>,
) -> Result<(), OffloadError> {
    let info = device(unit).ok_or(OffloadError::Device("Network device not initialized"))?;
    let frame_len = head.len() + fragments.len();
    let header = match offload {
        Some(offload) => offload_header(info.neg.features, head, frame_len, offload)
            .map_err(OffloadError::Unsupported)?,
        None if frame_len <= info.neg.max_frame => [0; 12],
        None => return Err(OffloadError::Unsupported("Packet too large")),
    };
    let k = tx_queue_for(head, info.tx_pairs);
    let mut guard = info.pairs[k].tx.lock();
    let state = &mut *guard;
    let hdr = &header[..info.neg.hdr_len];
    let separate = info.neg.separate_header;
    let pool = state.pool;
    let pad = &[0u8; 60][..60usize.saturating_sub(frame_len)];
    let count = 1 + usize::from(separate) + fragments.count() + usize::from(!pad.is_empty());
    let idx = if head.len() + hdr.len() <= BUF
        && count <= MAX_CHAIN
        && count <= usize::from(state.queue.size())
    {
        state.queue.submit_chain_with(count, |ring, slots, out| {
            let mut linear = 0;
            if separate {
                let addr = pool.addr(slots[0]);
                write_tx_buffer(addr, hdr);
                out[0] = (crate::memory::dma::bus_of(addr), hdr.len() as u32);
                linear = 1;
            }
            let addr = pool.addr(slots[linear]);
            let prefix = if separate { 0 } else { hdr.len() };
            if !separate {
                write_tx_buffer(addr, hdr);
            }
            write_tx_buffer(addr + prefix as u64, head);
            out[linear] = (
                crate::memory::dma::bus_of(addr),
                (prefix + head.len()) as u32,
            );
            for (i, fragment) in fragments.iter().enumerate() {
                let slot = i + linear + 1;
                ring.pins[usize::from(slots[slot])] = Some(fragment.frame.clone());
                out[slot] = (fragment.bus(), fragment.len() as u32);
            }
            if !pad.is_empty() {
                let addr = pool.addr(slots[count - 1]);
                write_tx_buffer(addr, pad);
                out[count - 1] = (crate::memory::dma::bus_of(addr), pad.len() as u32);
            }
        })
    } else {
        // The device can take a frame but its ring cannot describe this
        // many fragments. Coalesce into the preallocated copy buffers.
        let pieces = core::iter::once(head)
            .chain(fragments.iter().map(|f| f.bytes()))
            .chain(core::iter::once(pad));
        submit_copy(state, hdr, separate, frame_len + pad.len(), pieces)
    };
    state.submitted(unit, &idx);
    let idx = idx.map_err(|e| match e {
        TxError::TooLong => OffloadError::Unsupported(tx_error_text(e)),
        other => OffloadError::Device(tx_error_text(other)),
    })?;
    if state.queue.should_notify(idx) {
        notify(info.base_virt, 2 * k as u32 + 1);
    }
    Ok(())
}

fn write_tx_buffer(addr: u64, bytes: &[u8]) {
    // SAFETY: callers have reserved the descriptor and its copy storage.
    // That storage stays private to this queue until the publication barrier.
    unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), addr as *mut u8, bytes.len()) };
}

fn submit_copy<'a>(
    state: &mut TxState,
    hdr: &[u8],
    separate: bool,
    len: usize,
    mut pieces: impl Iterator<Item = &'a [u8]>,
) -> Result<u16, TxError> {
    let count = if separate {
        1 + len.div_ceil(BUF)
    } else {
        (hdr.len() + len).div_ceil(BUF)
    };
    let pool = state.pool;
    state.queue.submit_chain(count, |slots, out| {
        let mut piece = &[][..];
        for (i, (&slot, out)) in slots.iter().zip(out.iter_mut()).enumerate() {
            let buf = pool.addr(slot);
            let mut at = 0;
            if i == 0 {
                write_tx_buffer(buf, hdr);
                at = hdr.len();
            }
            if !(separate && i == 0) {
                while at < BUF {
                    if piece.is_empty() {
                        let Some(next) = pieces.next() else { break };
                        piece = next;
                        continue;
                    }
                    let n = (BUF - at).min(piece.len());
                    write_tx_buffer(buf + at as u64, &piece[..n]);
                    at += n;
                    piece = &piece[n..];
                }
            }
            *out = (crate::memory::dma::bus_of(buf), at as u32);
        }
    })
}

fn submit(unit: usize, info: &DeviceInfo, frame: &[u8], header: &[u8; 12]) -> Result<(), TxError> {
    let k = tx_queue_for(frame, info.tx_pairs);
    let mut guard = info.pairs[k].tx.lock();
    let state = &mut *guard;
    let idx = submit_copy(
        state,
        &header[..info.neg.hdr_len],
        info.neg.separate_header,
        frame.len(),
        core::iter::once(frame),
    );
    state.submitted(unit, &idx);
    let idx = idx?;
    if state.queue.should_notify(idx) {
        notify(info.base_virt, 2 * k as u32 + 1);
    }
    Ok(())
}

/// Take back completed transmissions on the active queues; returns how many.
pub fn reclaim_tx_completed(unit: usize) -> usize {
    let Some(info) = device(unit) else { return 0 };
    let reclaim = |pair: &Pair| {
        let mut tx = pair.tx.lock();
        let returned = tx.queue.reclaim();
        tx.note_room(unit, false);
        returned
    };
    info.pairs[..info.tx_pairs].iter().map(reclaim).sum()
}

/// The next completed frame, with owned references to the device's old
/// buffers. The queue publishes replacements in batches.
pub fn receive(unit: usize) -> Option<RxFrame> {
    let info = device(unit)?;
    let start = info.rx_next.load(Ordering::Relaxed);
    for i in 0..info.rx_pairs {
        let k = (start + i) % info.rx_pairs;
        let mut rx = info.pairs[k].rx.lock();
        if let Some(frame) = rx.next_frame(&info.rx_frames) {
            info.rx_next.store((k + 1) % info.rx_pairs, Ordering::Relaxed);
            return Some(frame);
        }
        if rx.recycle() {
            notify(info.base_virt, 2 * k as u32);
        }
    }
    None
}

/// Offer the receive buffers taken since the last call back to the device.
/// Call after processing a batch of received frames.
pub fn recycle_rx_buffers(unit: usize) {
    let Some(info) = device(unit) else { return };
    for (k, pair) in info.pairs[..info.rx_pairs].iter().enumerate() {
        // VirtIO 1.2 section 2.7: only a used buffer has returned to the
        // driver, so only those are offered again.
        let kick = pair.rx.lock().recycle();
        if kick {
            notify(info.base_virt, 2 * k as u32);
        }
    }
}

/// Completions dropped as malformed or too large, over the receive queues.
pub fn rx_dropped(unit: usize) -> u64 {
    let Some(info) = device(unit) else { return 0 };
    info.pairs[..info.rx_pairs].iter().map(|pair| pair.rx.lock().dropped).sum()
}

/// The accepted feature bits.
pub fn negotiated_features(unit: usize) -> Option<u64> {
    device(unit).map(|d| d.neg.features)
}

/// How many entries a receive queue and a transmit queue have.
pub fn rings(unit: usize) -> Option<(u32, u32)> {
    let pair = device(unit)?.pairs.first()?;
    let (receive, send) = (pair.rx.lock().ring.size, pair.tx.lock().queue.size());
    Some((receive.into(), send.into()))
}

/// Where the device's registers are.
pub fn base(unit: usize) -> Option<u64> {
    device(unit).map(|device| device.base)
}

/// Get the MAC address
pub fn mac_address(unit: usize) -> Option<[u8; 6]> {
    device(unit).map(|d| d.mac)
}

/// Whether the device has a link. One without the STATUS feature always has
/// (section 5.1.4.2).
pub fn link_up(unit: usize) -> bool {
    let Some(info) = device(unit) else { return false };
    if !info.neg.has(features::STATUS) {
        return true;
    }
    // SAFETY: a field of the device configuration, read at its width.
    let status = unsafe {
        crate::arch_impl::aarch64::mmio::read16((info.base_virt + REG_CONFIG_STATUS) as *const u16)
    };
    u16::from_le(status) & S_LINK_UP != 0
}

/// Enable the network devices' interrupts in the GIC.
///
/// Called after the network stack is fully initialized (ARP resolved, etc.)
/// to avoid interrupt storms during the synchronous init polling loop.
pub fn enable_net_irq() {
    use crate::arch_impl::aarch64::gic;
    use crate::arch_impl::traits::InterruptController;
    for info in DEVICES.iter().map_while(spin::Once::get) {
        let irq = VIRTIO_IRQ_BASE + info.slot as u32;
        crate::serial_println!("[virtio-net] Enabling IRQ {} for network device", irq);
        gic::Gicv2::enable_irq(irq as u8);
    }
}

/// The unit that interrupts as `irq`.
pub fn unit_of_irq(irq: u32) -> Option<usize> {
    let slot = irq.checked_sub(VIRTIO_IRQ_BASE)? as usize;
    DEVICES.iter().map_while(spin::Once::get).position(|info| info.slot == slot)
}

/// Interrupt handler for a VirtIO network device
///
/// Called from the GIC interrupt dispatcher. Acknowledges the device interrupt
/// and raises the NetRx softirq, which takes back transmit completions and
/// drains the receive queues: the MMIO device has one interrupt for its
/// queues, and for a change of its link, which the port's worker looks at.
///
/// Uses direct volatile MMIO access (no probe/lock) — safe in interrupt context.
pub fn handle_interrupt(unit: usize) {
    let Some(info) = device(unit) else {
        return;
    };

    let status = unsafe {
        let status_addr = (info.base_virt + REG_INTERRUPT_STATUS) as *const u32;
        let status = crate::arch_impl::aarch64::mmio::read32(status_addr);
        if status != 0 {
            let ack_addr = (info.base_virt + REG_INTERRUPT_ACK) as *mut u32;
            crate::arch_impl::aarch64::mmio::write32(ack_addr, status);
        }
        status
    };
    if status & INTERRUPT_CONFIG != 0 {
        crate::net::ports::link_changed(crate::net::ports::Card::VirtioMmio(unit as u8));
    }

    crate::task::deferred_work::post_deferred(crate::task::deferred_work::DeferredKind::NetRx);
}

/// Test the network devices
pub fn test_device() -> Result<(), &'static str> {
    if count() == 0 {
        return Err("Network device not initialized");
    }
    for info in DEVICES.iter().map_while(spin::Once::get) {
        let mac = info.mac;
        crate::serial_println!(
            "[virtio-net] Device test - MAC: {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} at {:#x}",
            mac[0], mac[1], mac[2], mac[3], mac[4], mac[5], info.base
        );
    }
    crate::serial_println!("[virtio-net] Test passed!");
    Ok(())
}
