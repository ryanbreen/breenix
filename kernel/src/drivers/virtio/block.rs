//! VirtIO Block Device Driver
//!
//! Implements a block device driver using the VirtIO block device protocol.
//!
//! # VirtIO Block Request Format
//!
//! Each request consists of three parts chained together:
//! 1. Request header (VirtioBlkReq) - read by device
//! 2. Data buffer - read/write depending on request type
//! 3. Status byte - written by device
//!
//! # Device Configuration
//!
//! The device-specific configuration space contains:
//! - capacity (u64 at offset 0): Disk size in 512-byte sectors
//! - size_max (u32 at offset 8): Max segment size
//! - seg_max (u32 at offset 12): Max number of segments
//! - geometry (at offset 16): Disk geometry
//!
//! # SCSI disks
//!
//! A disk of a virtio SCSI host (`scsi`) is a `VirtioBlockDevice` too: it has the
//! same admission, sector cache, and chains, and differs in what a chain says
//! and how its answer is read (`scsi_command`). The disks of one host share its
//! request queue, a `Channel`; a virtio-blk disk has one to itself.

use super::{blk_config, blk_wait};
use crate::block::topology::{About, Bus, Topology};
use super::blk_queue::{
    self, request_type, BlkQueue, ChainStorage, Desc, DmaMemory, Drain, RangeTable, Request,
    RequestError, RingMemory, SubmitError, MAX_ADMITTED, MAX_CHAINS, MAX_SEGMENTS,
    NAME_BYTES,
};
use super::pci_x86::{Interrupt, Transport};
use super::queue::{avail_entry, used_entry, VirtqAvail, VirtqDesc, VirtqUsed, Virtqueue};
use super::scsi_command::{self, Verdict, ANSWER_BYTES};
use crate::block::read_failure::KILLED_ERROR;
use crate::drivers::block_wait::AdmissionWait;
use crate::drivers::pci::Device as PciDevice;
use crate::sync::IrqSpinLock;
use crate::task::completion::Completion;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ops::Range;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use spin::Mutex;

/// A request waits for its completion in sleeps of this length, checking
/// between them that the device has not failed.
const BLOCK_WAIT_SLICE_NS: u64 = 1_000_000_000;
/// A request outstanding this long is reported, at most once per interval.
const BLOCK_SLOW_REPORT_INTERVAL_NS: u64 = 10_000_000_000;
/// A wait that cannot sleep (before the scheduler, or on the boot thread
/// before its timer runs) busy-polls the CPU, so it is bounded: past this the
/// request is abandoned, the queue is stopped so its DMA buffers are not
/// reused, and the boot carries on without the disk.
const BLOCK_BOOTSTRAP_WAIT_LIMIT_NS: u64 = 30_000_000_000;
/// When a slow request was last reported, so reports stay rate-limited.
static LAST_SLOW_REPORT_NS: AtomicU64 = AtomicU64::new(0);
const WEDGED_ERROR: &str = "Block device wedged after an abandoned request";
/// Data frames each chain slot owns: 64 KiB, the block cache's RUN_BYTES.
const CHAIN_FRAMES: usize = MAX_SEGMENTS;
/// Data frames one device may hold for its chains.
const DATA_BUDGET_BYTES: usize = 512 * 1024;
/// In the control page, each chain slot's header and the device's answer.
const HEADER_STRIDE: u64 = 64;
const ANSWERS_AT: u64 = 2048;
const ANSWER_STRIDE: u64 = 128;
const _: () = assert!(scsi_command::REQUEST_BYTES as u64 <= HEADER_STRIDE && ANSWER_BYTES as u64 <= ANSWER_STRIDE);
const _: () = assert!(MAX_CHAINS as u64 * HEADER_STRIDE <= ANSWERS_AT && ANSWERS_AT + MAX_CHAINS as u64 * ANSWER_STRIDE <= 4096);
/// A SCSI disk that is busy is asked again after this long, for as long as this.
const BUSY_PAUSE_NS: u64 = 10_000_000;
const BUSY_LIMIT_NS: u64 = 30_000_000_000;
/// How often in a row a SCSI disk may give commands back that it did not begin.
const MAX_AGAIN: u32 = 16;

/// Admission to a device: a caller holds its sector range from before its
/// first chain is built until its last result is taken. Overlapping ranges
/// wait for each other when either writes; a flush waits for earlier writes.
struct BlockRequestGate {
    wedged: AtomicBool,
    ranges: Mutex<RangeTable<MAX_ADMITTED>>,
    /// Callers waiting for a range.
    waiters: crate::task::waitqueue::WaitQueue,
    write_ranges: AdmissionWait,
}

struct BlockRequestGuard<'a> {
    gate: &'a BlockRequestGate,
    entry: usize,
    /// Its place among the requests to the disks.
    place: Pin<&'a Place<Request>>,
    release_on_drop: bool,
    /// The admitted caller's context: it waits for its commands by
    /// sleeping, or polls them in early boot.
    io: IoContext,
}

use crate::sync::line::Place;
use crate::task::park::IoContext;
use core::pin::{pin, Pin};

/// A request from a context that may neither park nor poll (design §6).
const NOT_SLEEPABLE_ERROR: &str = "Block request from a context that may not sleep";

impl BlockRequestGate {
    const fn new() -> Self {
        Self {
            wedged: AtomicBool::new(false),
            ranges: Mutex::new(RangeTable::new()),
            waiters: crate::task::waitqueue::WaitQueue::new(),
            write_ranges: AdmissionWait::new(),
        }
    }

    fn with_table<R>(&self, f: impl FnOnce(&mut RangeTable<MAX_ADMITTED>) -> R) -> R {
        x86_64::instructions::interrupts::without_interrupts(|| f(&mut self.ranges.lock()))
    }

    /// Admit the request with this place, waiting for those it conflicts with.
    fn admit<'a>(&'a self, place: Pin<&'a Place<Request>>) -> Result<BlockRequestGuard<'a>, &'static str> {
        if self.wedged.load(Ordering::Acquire) {
            return Err(WEDGED_ERROR);
        }
        let admitted = self.wait_for_admission(place);
        if admitted.is_err() && place.waits() {
            self.with_table(|table| table.leave_line(&place));
            // The next may have waited for this one alone.
            self.wake();
        }
        admitted.map(|(entry, io)| BlockRequestGuard { gate: self, entry, place, release_on_drop: true, io })
    }

    /// The block I/O caller rule (design §6): a context that may park waits
    /// its turn; early boot, the only thread, tries once; any other context
    /// is refused with a receipt. Returns the entry and the caller's context,
    /// which picks how its commands are waited for.
    fn wait_for_admission(&self, place: Pin<&Place<Request>>) -> Result<(usize, IoContext), &'static str> {
        use crate::task::park::{self, WaitEnd, WaitMode};
        let io = park::io_context().map_err(|_| NOT_SLEEPABLE_ERROR)?;
        let sleeps = io == IoContext::Sleepable;
        loop {
            if self.wedged.load(Ordering::Acquire) {
                return Err(WEDGED_ERROR);
            }
            if let Some(entry) = self.with_table(|table| table.try_admit(place)) {
                return Ok((entry, io));
            }
            if !sleeps {
                return Err("Block request already in progress during early boot");
            }
            let mut admitted = None;
            let ready = || {
                if self.wedged.load(Ordering::Acquire) {
                    return true;
                }
                admitted = self.with_table(|table| table.try_admit(place));
                admitted.is_some()
            };
            let ended = if place.asks.kind != request_type::IN {
                if !self.write_ranges.wait(None, ready) {
                    return Err(KILLED_ERROR);
                }
                Ok(WaitEnd::Woken)
            } else {
                park::wait(&self.waiters, ready, None, WaitMode::Uninterruptible)
            };
            if let Some(entry) = admitted {
                return Ok((entry, io));
            }
            match ended {
                Ok(WaitEnd::NoMemory) => return Err(crate::block::read_failure::NO_WAITER_ERROR),
                Ok(WaitEnd::Killed) => return Err(KILLED_ERROR),
                Ok(_) => {}
                Err(_) => return Err(NOT_SLEEPABLE_ERROR),
            }
        }
    }

    fn release(&self, entry: usize) {
        self.with_table(|table| table.release(entry));
        self.wake();
    }

    /// One range can unblock several disjoint requests or a flush.
    fn wake(&self) {
        self.write_ranges.wake_all();
        self.waiters.notify_all();
    }
}

impl BlockRequestGuard<'_> {
    /// The device keeps a request it may still complete: its range stays
    /// held and later callers are refused.
    fn wedge(mut self) {
        self.release_on_drop = false;
        self.gate.wedged.store(true, Ordering::Release);
        self.gate.wake();
    }
}

impl Drop for BlockRequestGuard<'_> {
    fn drop(&mut self) {
        if self.release_on_drop {
            self.gate.release(self.entry);
        }
    }
}

/// VirtIO block feature bits
mod features {
    pub const RO: u32 = 1 << 5;
    pub const FLUSH: u32 = 1 << 9;
}

/// Sector size in bytes
pub const SECTOR_SIZE: usize = blk_queue::SECTOR_BYTES;

/// Sectors the sector cache holds: 512 KiB.
const CACHE_SECTORS: usize = 1024;
const CACHE_EMPTY: u64 = u64::MAX;

struct CachedSector {
    sector: u64,
    data: [u8; SECTOR_SIZE],
}

/// A write-through copy of recently transferred sectors. The filesystem reads
/// the same metadata sectors (inodes, directory blocks, bitmaps, the
/// superblock) for every operation, and each device request waits for the
/// device, so without it a file creation is dozens of requests. Direct-mapped:
/// sector `s` can only be in slot `s % CACHE_SECTORS`. Every store and
/// invalidation is made with the request gate held, right after the transfer
/// it reflects, so the cache changes in device order; a lookup takes only the
/// slot lock and sees the disk as of the last completed request. Allocated
/// once at device initialization; a device that cannot have one runs without.
struct SectorCache {
    slots: Mutex<Vec<CachedSector>>,
}

impl SectorCache {
    fn new() -> Option<Self> {
        let mut slots = Vec::new();
        slots.try_reserve_exact(CACHE_SECTORS).ok()?;
        slots.resize_with(CACHE_SECTORS, || CachedSector { sector: CACHE_EMPTY, data: [0; SECTOR_SIZE] });
        Some(Self { slots: Mutex::new(slots) })
    }

    /// The slot lock is never taken by the interrupt handler, but a holder
    /// must not be preempted by a thread that then spins on it.
    fn with_slots<R>(&self, f: impl FnOnce(&mut [CachedSector]) -> R) -> R {
        x86_64::instructions::interrupts::without_interrupts(|| f(&mut self.slots.lock()))
    }

    /// Copy `buffer.len() / SECTOR_SIZE` sectors from `sector` on into
    /// `buffer` if every one of them is cached.
    fn lookup(&self, sector: u64, buffer: &mut [u8]) -> bool {
        self.with_slots(|slots| {
            let all = buffer.chunks(SECTOR_SIZE).zip(sector..).all(|(_, s)| slots[(s % CACHE_SECTORS as u64) as usize].sector == s);
            if all {
                for (chunk, s) in buffer.chunks_mut(SECTOR_SIZE).zip(sector..) {
                    chunk.copy_from_slice(&slots[(s % CACHE_SECTORS as u64) as usize].data);
                }
            }
            all
        })
    }

    /// Record sectors as the device now holds them. The request gate is held.
    fn store(&self, sector: u64, buffer: &[u8]) {
        self.with_slots(|slots| {
            for (chunk, s) in buffer.chunks(SECTOR_SIZE).zip(sector..) {
                let slot = &mut slots[(s % CACHE_SECTORS as u64) as usize];
                slot.sector = s;
                slot.data.copy_from_slice(chunk);
            }
        })
    }

    /// Forget sectors whose contents on the device are unknown, after a
    /// write that did not complete. The request gate is held.
    fn invalidate(&self, sector: u64, len: usize) {
        self.with_slots(|slots| {
            for s in sector..sector + (len / SECTOR_SIZE) as u64 {
                let slot = &mut slots[(s % CACHE_SECTORS as u64) as usize];
                if slot.sector == s {
                    slot.sector = CACHE_EMPTY;
                }
            }
        })
    }

    /// Forget every sector, after the device lost writes. The gate is held.
    fn clear(&self) {
        self.with_slots(|slots| slots.iter_mut().for_each(|slot| slot.sector = CACHE_EMPTY));
    }
}

pub(super) fn monotonic_now_ns() -> u64 {
    let (seconds, nanos) = crate::time::get_monotonic_time_ns();
    seconds.saturating_mul(1_000_000_000).saturating_add(nanos)
}


/// Report a request the device has not completed yet. One line at most per
/// interval across all devices; it changes nothing about the request.
fn report_slow_request(channel: &Channel, request: u32, waited_ns: u64) {
    use crate::arch_impl::x86_64::{apic, ioapic};
    if waited_ns < BLOCK_SLOW_REPORT_INTERVAL_NS {
        return;
    }
    let now = monotonic_now_ns();
    let last = LAST_SLOW_REPORT_NS.load(Ordering::Relaxed);
    if last != 0 && now.saturating_sub(last) < BLOCK_SLOW_REPORT_INTERVAL_NS {
        return;
    }
    if LAST_SLOW_REPORT_NS
        .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    // Read used memory and controller state only. Reading the VirtIO ISR
    // here would clear the device's interrupt and steal its completion.
    let (used, seen, outstanding, route, pending) = x86_64::instructions::interrupts::without_interrupts(|| {
        let (used, seen, outstanding) =
            channel.with_engine(|engine| (engine.device_used_idx(), engine.last_used(), engine.outstanding()));
        let route = match channel.interrupt {
            Interrupt::Line(line) if apic::active() => ioapic::route_state(line),
            _ => None,
        };
        let vector = match channel.interrupt {
            Interrupt::Message(vector) => Some(vector),
            Interrupt::Line(_) => route.map(|(low, _)| low as u8),
        };
        (used, seen, outstanding, route, vector.map(|vector| (vector, apic::vector_pending_state(vector))))
    });
    log::warn!("VirtIO block: request type {} still waiting after {} ms; {:?} used={} last_seen={} outstanding={}",
        request, waited_ns / 1_000_000, channel.interrupt, used, seen, outstanding);
    if let Some((vector, (irr, isr))) = pending {
        log::warn!("VirtIO block: vector {} LAPIC_IRR={} LAPIC_ISR={}", vector, irr, isr);
    }
    if let Some((low, high)) = route {
        log::warn!("VirtIO block: route low={:#010x} high={:#010x} remote_irr={} delivery_pending={} masked={}",
            low, high, low & (1 << 14) != 0, low & (1 << 12) != 0, low & (1 << 16) != 0);
    }
}

/// The device's split ring, in the queue memory `Virtqueue` allocated.
struct PciRing {
    desc: *mut VirtqDesc,
    avail: *mut VirtqAvail,
    used: *mut VirtqUsed,
}

// Reached only through the device's engine lock.
unsafe impl Send for PciRing {}

impl RingMemory for PciRing {
    fn write_desc(&mut self, index: u16, desc: Desc) {
        let desc = VirtqDesc { addr: desc.addr, len: desc.len, flags: desc.flags, next: desc.next };
        unsafe { core::ptr::write_volatile(self.desc.add(index as usize), desc) }
    }

    fn write_avail_entry(&mut self, pos: u16, head: u16) {
        unsafe { core::ptr::write_volatile(avail_entry(self.avail, pos), head) }
    }

    fn barrier_before_avail_idx(&mut self) {
        core::sync::atomic::fence(Ordering::SeqCst);
    }

    fn write_avail_idx(&mut self, idx: u16) {
        unsafe { core::ptr::write_volatile(&raw mut (*self.avail).idx, idx) }
    }

    fn barrier_before_notify(&mut self) {
        core::sync::atomic::fence(Ordering::SeqCst);
    }

    fn read_used_idx(&mut self) -> u16 {
        let idx = unsafe { core::ptr::read_volatile(&raw const (*self.used).idx) };
        core::sync::atomic::fence(Ordering::SeqCst);
        idx
    }

    fn read_used_elem(&mut self, pos: u16) -> (u32, u32) {
        unsafe {
            let elem = used_entry(self.used, pos);
            (core::ptr::read_volatile(&raw const (*elem).id), core::ptr::read_volatile(&raw const (*elem).len))
        }
    }
}

/// The chains' buffers through the direct map.
struct DirectMap;

impl DmaMemory for DirectMap {
    fn write_bytes(&mut self, addr: u64, bytes: &[u8]) {
        let virt = addr + crate::memory::physical_memory_offset().as_u64();
        unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), virt as *mut u8, bytes.len()) }
    }

    fn read_bytes(&mut self, addr: u64, out: &mut [u8]) {
        let virt = addr + crate::memory::physical_memory_offset().as_u64();
        unsafe { core::ptr::copy_nonoverlapping(virt as *const u8, out.as_mut_ptr(), out.len()) }
    }
}

/// One chain slot's completion. Its token is the slot's engine tag: reset
/// and tagged under the queue lock when the slot is reserved, so the token a
/// drain completes is the current owner's (the host check
/// a_slot_reports_the_tag_of_the_owner_whose_chain_completed).
struct SlotCompletion {
    completion: Completion,
}

impl SlotCompletion {
    const fn new() -> Self {
        Self { completion: Completion::new() }
    }
}

/// The data a transfer moves: a read's destination or a write's source.
enum Data<'a> {
    Read(&'a mut [u8]),
    Write(&'a [u8]),
    Flush,
    /// What the device calls itself.
    Name(&'a mut [u8; NAME_BYTES]),
}

/// What became of one chain.
enum Step {
    Done,
    /// Give the same chain again, at once or after a pause.
    Again,
    Later,
    /// The queue was stopped, and the chain stays the device's.
    Stopped,
    Failed(&'static str),
}

/// One request queue of a device and the chains in flight on it.
pub struct Channel {
    device: Transport,
    interrupt: Interrupt,
    queue_index: u16,
    /// The queue memory; the engine below builds and drains its ring.
    _queue: Virtqueue,
    /// Request chains in flight on the queue. The interrupt handler drains it,
    /// so it is an IrqSpinLock, whose holders mask interrupts (`with_engine`).
    engine: IrqSpinLock<BlkQueue<PciRing>>,
    /// ISR-to-submitter completion, one per chain slot.
    completions: [SlotCompletion; MAX_CHAINS],
    /// Monotonic nonzero token source for the completions.
    next_token: AtomicU32,
    /// Data bytes one chain carries.
    chain_bytes: usize,
    /// Callers waiting for a chain slot.
    waiters: crate::task::waitqueue::WaitQueue,
    /// The writes and the flushes that wait for a chain slot.
    write_chains: AdmissionWait,
}

impl Channel {
    /// Queue `queue_index` of `device`, which `queue` is the memory of, with at
    /// most `chains` chains of `frames` data frames. The device may use it once
    /// the caller sets DRIVER_OK.
    #[cfg(not(test))]
    pub(super) fn new(
        device: Transport,
        interrupt: Interrupt,
        queue_index: u16,
        queue: Virtqueue,
        limits: blk_queue::Limits,
        chains: usize,
        frames: usize,
    ) -> Result<Arc<Self>, &'static str> {
        // Headers and status bytes share one page; data frames are taken one
        // by one, within the budget and the ring.
        let control = Self::alloc_dma_page()?;
        let queue_size = queue.queue_size();
        // A small ring gets a shorter chain rather than no device.
        let (planned, frames) = limits
            .chain_plan(queue_size, frames.min(CHAIN_FRAMES), DATA_BUDGET_BYTES / 4096)
            .ok_or("VirtIO block queue too small for one request")?;
        let mut storage = [ChainStorage::EMPTY; MAX_CHAINS];
        let mut made = 0;
        'chains: for (index, chain) in storage.iter_mut().enumerate().take(planned.min(chains)) {
            let mut taken: [Option<crate::memory::dma::DmaBuffer>; CHAIN_FRAMES] = [const { None }; CHAIN_FRAMES];
            chain.header = control + HEADER_STRIDE * index as u64;
            chain.status = control + ANSWERS_AT + ANSWER_STRIDE * index as u64;
            for count in 0..frames {
                // Descriptor addresses are 64 bits (virtio 1.0, 2.4.5), so a
                // data page may be anywhere.
                match crate::memory::dma::alloc(4096, crate::memory::dma::Limit::Any) {
                    Some(page) => {
                        chain.frames[count] = page.bus();
                        taken[count] = Some(page);
                    }
                    None => {
                        taken.into_iter().flatten().for_each(crate::memory::dma::DmaBuffer::free);
                        break 'chains;
                    }
                }
            }
            taken.into_iter().flatten().for_each(|page| { page.leak(); });
            chain.frame_count = frames;
            made += 1;
        }
        if made == 0 {
            // One chain over one page, as before.
            let page = Self::alloc_dma_page()?;
            storage[0].header = control;
            storage[0].status = control + ANSWERS_AT;
            storage[0].frames[0] = page;
            storage[0].frame_count = 1;
            made = 1;
        }
        let (desc, avail, used) = queue.raw_rings();
        let engine = BlkQueue::new(PciRing { desc, avail, used }, queue_size, limits, &storage[..made])
            .map_err(|_| "VirtIO block chain storage does not fit the queue")?;
        let chain_bytes = engine.chain_bytes();

        log::info!(
            "VirtIO block: {} interface, {:?}, queue of {}, {} chains of {} bytes",
            if device.is_modern() { "modern" } else { "legacy" },
            interrupt,
            queue_size,
            made,
            chain_bytes
        );
        Arc::try_new(Self {
            device,
            interrupt,
            queue_index,
            _queue: queue,
            engine: IrqSpinLock::new(engine),
            completions: [const { SlotCompletion::new() }; MAX_CHAINS],
            next_token: AtomicU32::new(0),
            chain_bytes,
            waiters: crate::task::waitqueue::WaitQueue::new(),
            write_chains: AdmissionWait::new(),
        })
        .map_err(|_| "no memory for a VirtIO block queue")
    }

    /// Allocate one zeroed DMA page, by device address: the request
    /// headers and status bytes, which descriptors address with 64 bits
    /// (virtio 1.0, 2.4.5), so the page may be anywhere.
    #[cfg(not(test))]
    fn alloc_dma_page() -> Result<u64, &'static str> {
        let page = crate::memory::dma::alloc(4096, crate::memory::dma::Limit::Any)
            .ok_or("Failed to allocate DMA buffer")?;
        Ok(page.leak().1)
    }

    fn next_completion_token(&self) -> u32 {
        loop {
            let token = self.next_token.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
            if token != 0 {
                return token;
            }
        }
    }

    /// Wait for the device to complete the published request.
    ///
    /// The device owns the descriptors and DMA buffers until it completes the
    /// request, and a slow device is not a failed one, so there is no
    /// timeout: the wait ends when the device completes the request. It
    /// sleeps in slices only to notice a device that has failed, the one case
    /// where the request is abandoned. Early boot polls instead, and is
    /// abandoned past the bootstrap limit rather than spinning the boot CPU
    /// forever.
    fn wait_for_completion(&self, slot: usize, token: u32, request: u32, io: IoContext) -> Result<(), &'static str> {
        blk_wait::wait_for_request(
            io == IoContext::Sleepable,
            BLOCK_BOOTSTRAP_WAIT_LIMIT_NS,
            monotonic_now_ns,
            || self.completions[slot].completion.wait_timeout_uninterruptible(token, BLOCK_WAIT_SLICE_NS),
            || self.device.has_failed(),
            |waited_ns| report_slow_request(self, request, waited_ns),
        ).map_err(|error| match error {
            blk_wait::WaitError::Refused => NOT_SLEEPABLE_ERROR,
            blk_wait::WaitError::DeviceFailed => "Block device failed with a request outstanding",
            blk_wait::WaitError::BootstrapDeadline => "Block request not completed during early boot",
        })
    }

    /// Whether something will complete the admitted caller's commands
    /// (design §6): early boot polls them, and a sleeping caller needs the
    /// device's messages, or its interrupt line unmasked (`arm_completion_source`).
    /// A device that is not ready refuses the request rather than polling.
    fn completion_ready(&self, io: IoContext) -> Result<(), &'static str> {
        use crate::task::park::{completion_source_ready, BlockSource};
        if io == IoContext::EarlyBoot
            || matches!(self.interrupt, Interrupt::Message(_))
            || completion_source_ready(BlockSource::VirtioBlkPci, 0)
        {
            Ok(())
        } else {
            Err("Block IRQ completion not armed")
        }
    }

    /// Run `f` with the engine locked, which masks interrupts. The interrupt
    /// handler takes the same lock to drain completions, so it must not
    /// find the lock held by the thread it interrupted.
    fn with_engine<R>(&self, f: impl FnOnce(&mut BlkQueue<PciRing>) -> R) -> R {
        f(&mut self.engine.lock())
    }

    /// The owner tags of the slots that have owners, for waking them after a stop.
    fn owner_tags(engine: &BlkQueue<PciRing>, out: &mut [(usize, u32); MAX_CHAINS]) -> usize {
        let mut count = 0;
        for slot in 0..engine.chains() {
            let tag = engine.tag(slot);
            if tag != 0 {
                out[count] = (slot, tag);
                count += 1;
            }
        }
        count
    }

    /// Stop the queue: no chain it holds is completed or reused, and each
    /// waiter is woken.
    fn stop(&self) {
        let mut owners = [(0usize, 0u32); MAX_CHAINS];
        let count = self.with_engine(|engine| {
            engine.stop();
            Self::owner_tags(engine, &mut owners)
        });
        for &(slot, tag) in &owners[..count] {
            self.completions[slot].completion.complete(tag);
        }
        self.write_chains.wake_all();
        self.waiters.notify_all();
    }

    /// Give the staged chains to the device.
    fn publish(&self) {
        if self.with_engine(|engine| engine.publish()) {
            self.device.notify_queue(self.queue_index);
        }
    }

    /// A chain slot is free, or a request that waited for one gave up.
    fn slot_freed(&self) {
        // Each looks at the line, for it is the one whose turn it is that goes on.
        self.write_chains.wake_all();
        self.waiters.notify_all();
    }

    /// Wait until a chain slot is free for the request with this place, as
    /// admission waits for a range. One that gives up leaves its place.
    fn wait_in_line(&self, io: IoContext, place: &Place<Request>, submitted: bool) -> Result<(), &'static str> {
        let waited = self.wait_for_slot(io, place, submitted);
        if waited.is_err() {
            self.with_engine(|engine| engine.leave_line(place));
            self.slot_freed();
        }
        waited
    }

    /// `wait_in_line`'s sleep. Early boot, with one request on the device at a
    /// time, never waits.
    fn wait_for_slot(&self, io: IoContext, place: &Place<Request>, submitted: bool) -> Result<(), &'static str> {
        use crate::task::park::{self, WaitEnd, WaitMode};
        let free = || self.with_engine(|engine| engine.may_reserve(place) || engine.is_stopped());
        if free() {
            return Ok(());
        }
        if io != IoContext::Sleepable {
            return Err("Block request already in progress during early boot");
        }
        if place.asks.kind != request_type::IN {
            if !self.write_chains.wait(None, free) {
                return Err(KILLED_ERROR);
            }
            return Ok(());
        }
        loop {
            match park::wait(&self.waiters, free, None, WaitMode::Uninterruptible) {
                // Once a prefix completed, retry the remaining reads if
                // their waiter could not be allocated.
                Ok(WaitEnd::NoMemory) if submitted => park::retry_pause(),
                Ok(WaitEnd::NoMemory) => return Err(crate::block::read_failure::NO_WAITER_ERROR),
                Ok(WaitEnd::Killed) => return Err(KILLED_ERROR),
                Ok(_) => return Ok(()),
                Err(_) => return Err(NOT_SLEEPABLE_ERROR),
            }
        }
    }

    /// Take the chains the device returned, from its interrupt handler, and
    /// wake their owners. Returns whether the queue has stopped: a broken used
    /// ring stops it here, and each owner of a chain is woken to be told.
    ///
    /// The engine is an IrqSpinLock, whose thread-side holders mask interrupts,
    /// so on this CPU the lock is free, and a holder on another CPU releases it
    /// within a few descriptor updates. Skipping the drain would lose the
    /// completion: the interrupt that reported it is over.
    fn take_returned(&self) -> bool {
        let mut woken = [(0usize, 0u32); MAX_CHAINS];
        let mut count = 0;
        let outcome = {
            let mut engine = self.engine.lock();
            let outcome = engine.drain(&mut DirectMap, |slot, tag| {
                woken[count] = (slot, tag);
                count += 1;
            });
            if outcome == Drain::Broken {
                // The chains the device held are lost: wake their owners.
                count = Self::owner_tags(&engine, &mut woken);
            }
            outcome
        };
        for &(slot, tag) in &woken[..count] {
            if tag != 0 {
                self.completions[slot].completion.complete(tag);
            }
        }
        if outcome == Drain::Broken {
            self.write_chains.wake_all_from_irq();
            self.waiters.notify_all();
        }
        matches!(outcome, Drain::Broken | Drain::Stopped)
    }

    /// Give the device one SCSI request that reads `data.len()` bytes, a frame
    /// at most, and poll for its answer: at start, before anything else uses the
    /// channel. Data comes when the command was carried out, which one with a
    /// recovered error was too.
    pub(super) fn poll_command(&self, request: &[u8], data: &mut [u8]) -> Result<Verdict, &'static str> {
        let kind = if data.is_empty() { request_type::FLUSH } else { request_type::IN };
        let slot = self.with_engine(|engine| {
            let slot = BlkQueue::reserve(engine, self.next_completion_token()).ok_or(WEDGED_ERROR)?;
            engine
                .submit_command(&mut DirectMap, slot, kind, request, ANSWER_BYTES as u32, None, data.len())
                .map_err(|_| "a SCSI request does not fit its chain")?;
            Ok::<_, &'static str>(slot)
        })?;
        self.publish();
        let started = monotonic_now_ns();
        loop {
            let returned = self.with_engine(|engine| {
                engine.drain(&mut DirectMap, |_, _| {});
                engine.is_returned(slot)
            });
            if returned {
                break;
            }
            if self.device.has_failed() || monotonic_now_ns().saturating_sub(started) > BLOCK_BOOTSTRAP_WAIT_LIMIT_NS {
                self.stop();
                return Err("the SCSI host does not answer");
            }
            core::hint::spin_loop();
        }
        self.with_engine(|engine| {
            let mut answer = [0; ANSWER_BYTES];
            engine.answer(&mut DirectMap, slot, &mut answer)?;
            // Such an answer may be shorter than there is room for.
            let verdict = scsi_command::judge(&answer, false).verdict;
            engine.finish_command(&mut DirectMap, slot, (verdict == Verdict::Good).then_some(data))?;
            Ok::<_, RequestError>(verdict)
        })
        .map_err(|_| "a SCSI request was not returned")
    }

    /// The device may use its queues.
    #[cfg(not(test))]
    pub(super) fn start(&self) {
        self.device.driver_ok();
    }

    /// Stop the device's use of its queues, when no disk of it is used.
    #[cfg(not(test))]
    pub(super) fn abandon(&self) {
        self.stop();
        self.device.reset();
    }
}

/// VirtIO block device driver
pub struct VirtioBlockDevice {
    channel: Arc<Channel>,
    /// For a disk of a SCSI host.
    scsi: Option<scsi_command::Disk>,
    /// Admission by sector range, and the waiters for ranges.
    request_gate: BlockRequestGate,
    /// Disk capacity in sectors
    capacity: u64,
    /// The bytes of a logical block, which transfers are made of, and those of
    /// a chain in whole blocks.
    block_bytes: usize,
    chain_bytes: usize,
    topology: Topology,
    /// Set for a disk of a SCSI host, and for another once it has been asked.
    about: spin::Once<About>,
    flush_supported: bool,
    read_only: bool,
    writes_pending: AtomicBool,
    /// Number of completed operations (for stats)
    ops_completed: AtomicU64,
    /// Recently transferred sectors, when the allocation succeeded.
    cache: Option<SectorCache>,
}

impl VirtioBlockDevice {
    /// Initialize a VirtIO block device from a PCI device
    #[cfg(not(test))]
    pub fn new(pci_dev: &PciDevice) -> Result<Self, &'static str> {
        let requested = blk_config::SIZE_MAX | blk_config::SEG_MAX | blk_config::BLK_SIZE
            | blk_config::TOPOLOGY | u64::from(features::RO | features::FLUSH);
        let (mut device, offered, interrupt) =
            Transport::open(pci_dev, requested, message_interrupt, "virtio-blk")?;
        if device.config_bytes() < blk_config::required_config_bytes(offered) {
            return Err("Incomplete VirtIO block configuration");
        }
        let config = blk_config::read_config(
            offered,
            || device.config_generation(),
            |offset| device.read_config_u8(offset as u16),
            |offset| device.read_config_u16(offset as u16),
            |offset| device.read_config_u32(offset as u16),
        )?;
        log::info!("VirtIO block configuration: {:?}", config);
        let block_bytes = blk_config::block_bytes(config.block_hint)?;
        let queue = device.setup_queue(0, interrupt, true)?;
        let channel = Channel::new(device, interrupt, 0, queue, config.limits, MAX_CHAINS, CHAIN_FRAMES)?;
        channel.start();
        let flushes = offered & u64::from(features::FLUSH) != 0;
        let read_only = offered & u64::from(features::RO) != 0;
        let mut disk = Self::over(channel, None, config.capacity, block_bytes, flushes, read_only)?;
        disk.topology = Topology::in_blocks(
            config.block_hint, config.physical_exp, config.alignment_offset, config.min_io_blocks, config.opt_io_blocks,
        );
        Ok(disk)
    }

    /// A disk of `capacity` sectors, in blocks of `block_bytes`, on `channel`.
    #[cfg(not(test))]
    pub(super) fn over(
        channel: Arc<Channel>,
        scsi: Option<scsi_command::Disk>,
        capacity: u64,
        block_bytes: usize,
        flush_supported: bool,
        read_only: bool,
    ) -> Result<Self, &'static str> {
        let chain_bytes = blk_config::chain_blocks(channel.chain_bytes, block_bytes)?;
        Ok(Self {
            channel,
            scsi,
            request_gate: BlockRequestGate::new(),
            capacity,
            block_bytes,
            chain_bytes,
            topology: Topology::plain(block_bytes as u32),
            about: spin::Once::new(),
            flush_supported,
            read_only,
            writes_pending: AtomicBool::new(true),
            ops_completed: AtomicU64::new(0),
            cache: SectorCache::new(),
        })
    }

    /// The bytes of a logical block.
    pub fn block_bytes(&self) -> usize {
        self.block_bytes
    }

    /// What the disk says of its physical blocks.
    pub fn topology(&self) -> Topology {
        self.topology
    }

    /// What the disk says of itself. A VirtIO disk is asked for its serial number once. None
    /// of them says whether it turns.
    pub fn about(&self) -> About {
        if let Some(about) = self.about.get() {
            return *about;
        }
        let place = pin!(Place::new(Request::NAME));
        let mut name = [0; NAME_BYTES];
        let asked = self.request_gate.admit(place.as_ref()).ok().filter(|guard| self.channel.completion_ready(guard.io).is_ok());
        let answered = asked.map(|guard| self.transfer(guard, 0, Data::Name(&mut name)).is_ok());
        let about = About::new(Bus::Virtio, None, b"", b"", if answered == Some(true) { &name } else { b"" });
        // A device without a name refuses, for good.
        if answered.is_some() { *self.about.call_once(|| about) } else { about }
    }

    /// The disk says that these are its names.
    #[cfg(not(test))]
    pub(super) fn set_names(&mut self, vendor: &[u8], model: &[u8]) {
        self.about.call_once(|| About::new(Bus::Virtio, None, vendor, model, b""));
    }

    /// Get disk capacity in sectors
    #[allow(dead_code)] // Part of public block device API
    pub fn capacity(&self) -> u64 {
        self.capacity
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only || crate::block::hardware_disk_read_only(
            crate::block::HardwareDisk::Virtio(self as *const Self as usize),
        )
    }

    /// Stop the queue after an abandoned wait: no chain it holds is completed
    /// or reused, each waiter is woken, and later callers are refused.
    fn stop(&self, guard: BlockRequestGuard<'_>) {
        self.channel.stop();
        guard.wedge();
    }

    /// Read consecutive sectors in a window of chains.
    pub fn read_sectors(&self, start_sector: u64, buffer: &mut [u8]) -> Result<(), &'static str> {
        let end = self.validate_transfer(start_sector, buffer.len())?;
        if self.cache.as_ref().is_some_and(|cache| cache.lookup(start_sector, buffer)) {
            return Ok(());
        }
        let place = pin!(Place::new(Request { start: start_sector, end, kind: request_type::IN }));
        let guard = self.request_gate.admit(place.as_ref())?;
        self.channel.completion_ready(guard.io)?;
        self.transfer(guard, start_sector, Data::Read(buffer))
    }

    pub fn max_single_write_bytes(&self) -> usize {
        self.chain_bytes
    }

    /// Write consecutive sectors in a window of chains.
    pub fn write_sectors(&self, start_sector: u64, buffer: &[u8]) -> Result<(), &'static str> {
        let end = self.validate_transfer(start_sector, buffer.len())?;
        let disk = crate::block::HardwareDisk::Virtio(self as *const Self as usize);
        // The write grants count in blocks, as the partition tables do.
        let block = start_sector / (self.block_bytes / SECTOR_SIZE) as u64;
        if self.read_only || !crate::block::hardware_write_allowed(disk, block, buffer.len() / self.block_bytes) {
            return Err("Read-only filesystem");
        }
        let place = pin!(Place::new(Request { start: start_sector, end, kind: request_type::OUT }));
        let guard = self.request_gate.admit(place.as_ref())?;
        self.channel.completion_ready(guard.io)?;
        self.transfer(guard, start_sector, Data::Write(buffer))
    }

    fn validate_transfer(&self, sector: u64, len: usize) -> Result<u64, &'static str> {
        blk_config::transfer_end(sector, len, self.block_bytes, self.capacity)
    }

    /// One synchronous request of any length: whole chains, a bounded window
    /// of them on the device at once, one notification per window. The
    /// caller holds admission for the whole range, so the sector cache
    /// changes in device order. Each chain issued is waited for, even after
    /// another has failed; the first failure is returned. A chain that a SCSI
    /// disk gave back without beginning it is given again, and the others go
    /// on: the range is this caller's, so their order does not matter. A wait
    /// that has to be abandoned stops the device instead.
    fn transfer(&self, guard: BlockRequestGuard<'_>, start_sector: u64, mut data: Data<'_>) -> Result<(), &'static str> {
        let (kind, total) = match &data {
            Data::Read(buffer) => (request_type::IN, buffer.len()),
            Data::Write(buffer) => (request_type::OUT, buffer.len()),
            Data::Flush => (request_type::FLUSH, 0),
            Data::Name(buffer) => (request_type::GET_ID, buffer.len()),
        };
        let channel = &*self.channel;
        let chunk = self.chain_bytes;
        // The boot thread's bounded polling keeps one request on the device.
        let window = if guard.io == IoContext::Sleepable { MAX_CHAINS } else { 1 };
        let chunks = if total == 0 { 1 } else { total.div_ceil(chunk) };
        // (slot, token, chunk index), oldest first.
        let mut in_flight = [(0usize, 0u32, 0usize); MAX_CHAINS];
        let (mut head, mut count) = (0usize, 0usize);
        let mut next = 0usize;
        // The chunks to give again.
        let mut redo = [0usize; MAX_CHAINS];
        let mut redo_count = 0usize;
        // Chains given back in a row, since when the disk is busy, and whether
        // a pause is due before the next chain.
        let (mut again, mut busy_since, mut pause) = (0u32, None::<u64>, false);
        let mut failure: Option<&'static str> = None;

        loop {
            let mut published = false;
            while failure.is_none() && !pause && (redo_count > 0 || next < chunks) && count < window {
                let index = if redo_count > 0 { redo[redo_count - 1] } else { next };
                let offset = index * chunk;
                let len = (total - offset).min(chunk);
                let sector = start_sector + (offset / SECTOR_SIZE) as u64;
                let token = channel.next_completion_token();
                let submitted = channel.with_engine(|engine| {
                    if engine.is_stopped() {
                        return Err(Some(SubmitError::Stopped));
                    }
                    let slot = engine.reserve_in_turn(token, guard.place, count == 0).ok_or(None)?;
                    channel.completions[slot].completion.reset();
                    let write = match &data {
                        Data::Write(buffer) => Some(&buffer[offset..offset + len]),
                        _ => None,
                    };
                    let built = match &self.scsi {
                        None => engine.submit(&mut DirectMap, slot, kind, sector, write, len),
                        Some(disk) => {
                            let request = disk.request(token, kind, sector, len);
                            engine.submit_command(&mut DirectMap, slot, kind, &request, ANSWER_BYTES as u32, write, len)
                        }
                    };
                    match built {
                        Ok(_) => {
                            if let Some(disk) = &self.scsi {
                                disk.given(kind, sector, len);
                            }
                            Ok(slot)
                        }
                        Err(error) => {
                            engine.unreserve(slot);
                            Err(Some(error))
                        }
                    }
                });
                match submitted {
                    Ok(slot) => {
                        in_flight[(head + count) % MAX_CHAINS] = (slot, token, index);
                        count += 1;
                        if redo_count > 0 { redo_count -= 1 } else { next += 1 }
                        published = true;
                    }
                    Err(None) if count > 0 => break,
                    Err(None) => {
                        if let Err(reason) = channel.wait_in_line(guard.io, &guard.place, next != 0) {
                            failure = Some(reason);
                        }
                    }
                    Err(Some(SubmitError::Stopped)) => failure = Some(WEDGED_ERROR),
                    Err(Some(_)) => {
                        channel.slot_freed();
                        failure = Some("Block request does not fit its chain");
                    }
                }
            }
            if published {
                channel.publish();
            }
            if count == 0 {
                if pause && failure.is_none() {
                    pause = false;
                    // Nothing completes this: it is the wait that is wanted.
                    let _ = Completion::new().wait_timeout_uninterruptible(1, BUSY_PAUSE_NS);
                    continue;
                }
                break;
            }

            let (slot, token, index) = in_flight[head];
            let offset = index * chunk;
            let len = (total - offset).min(chunk);
            let sector = start_sector + (offset / SECTOR_SIZE) as u64;
            if let Err(reason) = channel.wait_for_completion(slot, token, kind, guard.io) {
                if kind == request_type::OUT {
                    self.invalidate_cached(start_sector, total);
                }
                self.stop(guard);
                return Err(reason);
            }
            head = (head + 1) % MAX_CHAINS;
            count -= 1;
            let step = channel.with_engine(|engine| {
                let out = match &mut data {
                    Data::Read(buffer) => Some(&mut buffer[offset..offset + len]),
                    Data::Name(buffer) => Some(&mut buffer[..]),
                    _ => None,
                };
                self.finish(engine, slot, kind, sector, len, out)
            });
            if let Step::Done = step {
                (again, busy_since) = (0, None);
                self.ops_completed.fetch_add(1, Ordering::Relaxed);
                if let Some(cache) = &self.cache {
                    match &data {
                        Data::Read(buffer) => cache.store(sector, &buffer[offset..offset + len]),
                        Data::Write(buffer) => cache.store(sector, &buffer[offset..offset + len]),
                        Data::Flush | Data::Name(_) => {}
                    }
                }
            } else {
                if kind == request_type::OUT {
                    self.invalidate_cached(sector, len);
                }
                match step {
                    // Another caller stopped the queue; the chain stays owned.
                    Step::Stopped => {
                        failure.get_or_insert(WEDGED_ERROR);
                        continue;
                    }
                    Step::Failed(reason) => {
                        failure.get_or_insert(reason);
                    }
                    Step::Again if again >= MAX_AGAIN => {
                        failure.get_or_insert("the SCSI disk gives the command back again and again");
                    }
                    Step::Later if busy_since.is_some_and(|since| monotonic_now_ns().saturating_sub(since) > BUSY_LIMIT_NS) => {
                        failure.get_or_insert("the SCSI disk stays busy");
                    }
                    _ => {
                        // Fewer chunks wait here than were in flight at once.
                        redo[redo_count] = index;
                        redo_count += 1;
                        if let Step::Later = step {
                            busy_since.get_or_insert_with(monotonic_now_ns);
                            pause = true;
                        } else {
                            again += 1;
                        }
                    }
                }
            }
            channel.slot_freed();
        }
        // A write says so while it still has its range: a flush that has to
        // cover it waits for that. One that does not may be on its way now.
        if kind == request_type::OUT || kind == request_type::FLUSH && failure.is_some() {
            self.writes_pending.store(true, Ordering::Release);
        }
        let lost = kind == request_type::FLUSH && self.scsi.as_ref().is_some_and(scsi_command::Disk::take_lost);
        if lost || failure.is_some() && kind == request_type::FLUSH {
            // What the disk holds of the writes before is not known.
            if let Some(cache) = &self.cache {
                cache.clear();
            }
        }
        drop(guard);
        failure.map_or(Ok(()), Err)
    }

    /// Take a returned chain's result and free its slot.
    fn finish(
        &self,
        engine: &mut BlkQueue<PciRing>,
        slot: usize,
        kind: u32,
        sector: u64,
        len: usize,
        out: Option<&mut [u8]>,
    ) -> Step {
        let Some(disk) = &self.scsi else {
            return match engine.finish(&mut DirectMap, slot, out) {
                Ok(()) => Step::Done,
                Err(RequestError::Lost) => Step::Stopped,
                Err(RequestError::UsedLength(_)) => Step::Failed("Device returned the wrong used length"),
                Err(_) if kind == request_type::FLUSH => Step::Failed("Device flush failed"),
                Err(_) => Step::Failed("Device returned error status"),
            };
        };
        let mut answer = [0; ANSWER_BYTES];
        match engine.answer(&mut DirectMap, slot, &mut answer) {
            Ok(()) => {}
            Err(RequestError::Lost) => return Step::Stopped,
            Err(_) => return Step::Failed("a SCSI command was not returned"),
        }
        let verdict = disk.settle(kind, sector, len, &answer);
        let out = out.filter(|_| verdict == Verdict::Good);
        if engine.finish_command(&mut DirectMap, slot, out).is_err() {
            return Step::Failed("a SCSI command was not returned");
        }
        match verdict {
            Verdict::Good => Step::Done,
            Verdict::Again => Step::Again,
            Verdict::Later => Step::Later,
            Verdict::Absent => Step::Failed("the SCSI disk is gone"),
            Verdict::Unsupported => Step::Failed("the SCSI disk does not have the command"),
            Verdict::Failed(reason) => Step::Failed(reason),
        }
    }

    fn invalidate_cached(&self, sector: u64, len: usize) {
        if let Some(cache) = &self.cache {
            cache.invalidate(sector, len);
        }
    }

    /// Flush the device cache using a header/status-only request. A device
    /// without FLUSH advertises writethrough operation by the VirtIO block
    /// ABI. The flush waits for the writes that came before it, and for
    /// another flush; reads and later writes go on beside it.
    ///
    /// It is for one holder of the disk, to which `hold` gave `known` for
    /// `sectors` of it, and fails if completed writes to them may be gone
    /// since, whoever's flush was the first to come after that.
    pub fn flush(&self, known: u32, sectors: Range<u64>) -> Result<(), &'static str> {
        let flushed = self.flush_cache();
        let lost = self.scsi.as_ref()
            .is_some_and(|disk| self.channel.with_engine(|_| disk.lost_since(known, sectors)));
        flushed?;
        if lost { Err("the SCSI disk may have lost completed writes") } else { Ok(()) }
    }

    /// The losses of completed writes that a new holder of `sectors` begins with.
    /// It has them until `release`.
    pub fn hold(&self, sectors: Range<u64>) -> u32 {
        self.scsi.as_ref().map_or(0, |disk| disk.hold(sectors))
    }

    pub fn release(&self, sectors: Range<u64>) {
        if let Some(disk) = &self.scsi {
            disk.release(sectors);
        }
    }

    fn flush_cache(&self) -> Result<(), &'static str> {
        if crate::block::hardware_disk_read_only(crate::block::HardwareDisk::Virtio(self as *const Self as usize)) { return Ok(()); }
        if !self.flush_supported {
            return Ok(());
        }
        let place = pin!(Place::new(Request::FLUSH));
        let guard = self.request_gate.admit(place.as_ref())?;
        self.channel.completion_ready(guard.io)?;
        // The writes before this flush set the flag as they ended. One that
        // ends from here on sets it again, for the next flush.
        let lost = self.scsi.as_ref().is_some_and(scsi_command::Disk::lost);
        if !self.writes_pending.swap(false, Ordering::AcqRel) && !lost { return Ok(()); }
        self.transfer(guard, 0, Data::Flush)
    }

    /// A shared PCI handler polls only the devices routed to its own line.
    /// Reading the ISR register acknowledges the device's interrupt.
    pub fn handle_interrupt_on_line(&self, irq: u8) -> bool {
        self.channel.interrupt == Interrupt::Line(irq) && self.channel.device.read_isr() != 0 && self.handle_interrupt()
    }

    /// Handle interrupt from device
    ///
    /// This should be called from the IRQ handler, for a message, or for a line
    /// whose ISR register was read and names this device.
    ///
    /// CRITICAL: This function must be extremely fast. No logging, no allocations.
    pub fn handle_interrupt(&self) -> bool {
        // The disks of one channel each come here, so each learns that the
        // queue has stopped, whichever of them found it.
        if self.channel.take_returned() && !self.request_gate.wedged.swap(true, Ordering::AcqRel) {
            self.request_gate.write_ranges.wake_all_from_irq();
            self.request_gate.waiters.notify_all();
        }
        true
    }

    /// Get the number of completed operations
    #[allow(dead_code)] // Part of public block device API
    pub fn ops_completed(&self) -> u64 {
        self.ops_completed.load(Ordering::Relaxed)
    }
}

/// The interrupt of the devices that send messages. Each message goes to every
/// one of them: an idle one costs the read of its used index.
#[cfg(not(test))]
pub(super) fn message_interrupt() {
    let mut index = 0;
    while let Some(device) = get_device_by_index(index) {
        if matches!(device.channel.interrupt, Interrupt::Message(_)) {
            device.handle_interrupt();
        }
        index += 1;
    }
}

// Global block device instances
static BLOCK_DEVICE: Mutex<Option<Arc<VirtioBlockDevice>>> = Mutex::new(None);
static BLOCK_DEVICES: IrqSpinLock<alloc::vec::Vec<Arc<VirtioBlockDevice>>> =
    IrqSpinLock::new(alloc::vec::Vec::new());

/// Run `f` with the device list locked, which masks interrupts. The
/// shared-line interrupt handler looks devices up here, so it must not find
/// the lock held by the thread it interrupted.
fn with_block_devices<R>(f: impl FnOnce(&mut alloc::vec::Vec<Arc<VirtioBlockDevice>>) -> R) -> R {
    f(&mut BLOCK_DEVICES.lock())
}

/// Initialize the VirtIO block driver
///
/// Finds and initializes all VirtIO block devices.
#[cfg(not(test))]
pub fn init() -> Result<(), &'static str> {
    let devices = crate::drivers::pci::find_virtio_block_devices()?;

    if devices.is_empty() {
        log::warn!("VirtIO block: No devices found");
        return Err("No VirtIO block devices found");
    }

    log::info!("VirtIO block: Found {} device(s)", devices.len());

    let mut initialized_devices = alloc::vec::Vec::new();
    initialized_devices.try_reserve_exact(devices.len()).map_err(|_| "no memory for VirtIO block devices")?;

    for (idx, pci_dev) in devices.iter().enumerate() {
        log::info!(
            "VirtIO block: Initializing device {} at {:02x}:{:02x}.{}",
            idx,
            pci_dev.bus,
            pci_dev.device,
            pci_dev.function
        );

        let mut slot = match Arc::<VirtioBlockDevice>::try_new_uninit() {
            Ok(slot) => slot,
            // Publish the initialized devices so their IRQs can find them.
            Err(_) => {
                log::warn!("VirtIO block: no memory for another device");
                break;
            }
        };
        match VirtioBlockDevice::new(pci_dev) {
            Ok(block_dev) => {
                Arc::get_mut(&mut slot).expect("new VirtIO block device slot").write(block_dev);
                // The private slot was initialized above.
                let block_dev = unsafe { slot.assume_init() };
                initialized_devices.push(block_dev);
                pci_dev.claim("virtio-blk");
                log::info!("VirtIO block: Device {} initialized successfully", idx);
            }
            Err(e) => {
                log::error!("VirtIO block: Failed to initialize device {}: {}", idx, e);
            }
        }
    }

    if initialized_devices.is_empty() {
        return Err("Failed to initialize any VirtIO block devices");
    }

    let device_count = initialized_devices.len();
    publish(initialized_devices)?;

    log::info!(
        "VirtIO block: Driver initialized with {} device(s)",
        device_count
    );
    crate::drivers::device_class::storage_initialized("virtio-blk", device_count);

    Ok(())
}

/// Add `disks` to those the kernel has. The first of all is the primary one.
#[cfg(not(test))]
pub(super) fn publish(mut disks: Vec<Arc<VirtioBlockDevice>>) -> Result<(), &'static str> {
    use crate::task::park::{attach_completion_source, BlockSource};
    // The list is made before the lock, which the interrupt handlers take.
    let before = with_block_devices(|devices| devices.len());
    let mut all = Vec::new();
    all.try_reserve_exact(before + disks.len()).map_err(|_| "no memory for the list of disks")?;
    let by_message = with_block_devices(|devices| {
        all.append(devices);
        all.append(&mut disks);
        core::mem::swap(devices, &mut all);
        devices.iter().all(|disk| matches!(disk.channel.interrupt, Interrupt::Message(_)))
    });
    let mut primary = BLOCK_DEVICE.lock();
    if primary.is_none() {
        *primary = get_device_by_index(0);
    }
    // Messages complete requests from now on. The interrupt lines do once they
    // are unmasked (`drivers::run_post_init_self_tests`, design §6), by handlers
    // that `interrupts.rs` has installed.
    attach_completion_source(BlockSource::VirtioBlkPci, 0, by_message);
    Ok(())
}

/// Get a reference to the block device (primary/first device)
pub fn get_device() -> Option<Arc<VirtioBlockDevice>> {
    BLOCK_DEVICE.lock().clone()
}

/// Get a reference to a specific block device by index
pub fn get_device_by_index(index: usize) -> Option<Arc<VirtioBlockDevice>> {
    with_block_devices(|devices| devices.get(index).cloned())
}

/// Test the block device by reading its first page
pub fn test_read() -> Result<(), &'static str> {
    let device = get_device().ok_or("Block device not initialized")?;

    log::info!("VirtIO block test: Reading sector 0...");

    let mut buffer = [0u8; 4096];
    device.read_sectors(0, &mut buffer)?;

    log::info!("VirtIO block test: Read successful!");
    log::info!("  First 16 bytes: {:02x?}", &buffer[..16]);

    // Check for MBR signature
    if buffer[510] == 0x55 && buffer[511] == 0xAA {
        log::info!("  MBR signature found (0x55AA)");
    }

    Ok(())
}

#[cfg(test)]
#[path = "../../../../tests/fixtures/virtio_blk_pci_cases.rs"]
pub(crate) mod host_cases;
