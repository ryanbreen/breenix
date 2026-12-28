//! Virtqueue Implementation
//!
//! Implements the split virtqueue used by VirtIO legacy devices.
//!
//! # Memory Layout
//!
//! A virtqueue consists of three parts, all contiguous in physical memory:
//! 1. Descriptor table - array of VirtqDesc
//! 2. Available ring - guest writes, device reads
//! 3. Used ring - device writes, guest reads
//!
//! The queue address written to the device is the physical page number
//! of the start of this region.

use super::blk_queue::split_layout;
use crate::memory::dma::DmaBuffer;
use core::sync::atomic::{fence, Ordering};

/// Descriptor flags
pub mod desc_flags {
    /// Buffer continues via the next field
    pub const NEXT: u16 = 1;
    /// Buffer is write-only (for device)
    pub const WRITE: u16 = 2;
}

#[path = "queue_layout.rs"]
mod layout;
pub use layout::{avail_entry, used_entry, VirtqAvail, VirtqDesc, VirtqUsed, VirtqUsedElem};

/// The most descriptors used of a queue. A legacy device fixes the size of its
/// queues, which can be thousands of entries (virtio 1.0, 4.1.5.1.3): the rings
/// then have the device's size, and the descriptors past these stay unused.
pub const MAX_DESCRIPTORS: u16 = super::blk_queue::MAX_DESCRIPTORS;
/// The largest split queue (virtio 1.0, 2.4).
const MAX_QUEUE_SIZE: u16 = 32768;
/// The used ring of a legacy queue starts on a page boundary (2.4.2).
const USED_ALIGN: usize = 4096;

/// The free descriptors are a list through their own `next` fields, which the
/// device does not read until a chain is offered. A chain is taken from the front
/// with its links in place, and goes back to the front whole.
pub struct Virtqueue {
    desc: *mut VirtqDesc,
    avail: *mut VirtqAvail,
    used: *mut VirtqUsed,
    memory: DmaBuffer,
    queue_size: u16,
    /// The first free descriptor, if `free_count` is not 0.
    free_head: u16,
    free_count: u16,
    /// The available index: how many chains were offered, modulo 2^16.
    offered: u16,
    /// How many used entries were taken, modulo 2^16.
    taken: u16,
}

impl Virtqueue {
    /// A queue of `queue_size` entries, a power of two, whose first
    /// `MAX_DESCRIPTORS` descriptors at most are used.
    pub fn new(queue_size: u16) -> Result<Self, &'static str> {
        if queue_size > MAX_QUEUE_SIZE || !queue_size.is_power_of_two() {
            return Err("Invalid queue size");
        }
        // The legacy queue address is a 32-bit page number (virtio 1.0,
        // 4.1.4.8), which reaches 16 TiB. The ring may be anywhere: a legacy
        // transport refuses a ring at or above 16 TiB when it writes the page
        // (`dma::queue_page_number`), and a modern one takes 64-bit addresses.
        let layout = split_layout(queue_size, USED_ALIGN);
        let num_pages = layout.bytes.div_ceil(4096);
        let memory = crate::memory::dma::alloc(num_pages * 4096, crate::memory::dma::Limit::Any)
            .ok_or("Failed to allocate contiguous frames for virtqueue")?;
        let descriptors = queue_size.min(MAX_DESCRIPTORS);
        let desc = memory.virt().cast::<VirtqDesc>();
        // SAFETY: the parts lie in the zeroed run just allocated, and the device
        // does not have the queue yet.
        let (avail, used) = unsafe {
            for index in 1..descriptors {
                (*desc.add(index as usize - 1)).next = index;
            }
            (memory.virt().add(layout.avail).cast(), memory.virt().add(layout.used).cast())
        };
        Ok(Virtqueue {
            desc,
            avail,
            used,
            memory,
            queue_size,
            free_head: 0,
            free_count: descriptors,
            offered: 0,
            taken: 0,
        })
    }

    /// Free the queue's memory. The device must no longer use the queue: reset
    /// it, or write 0 as the queue's address, first.
    pub fn release(self) {
        self.memory.free();
    }

    /// Get the physical address of the queue (for device configuration)
    pub fn phys_addr(&self) -> u64 {
        self.memory.bus()
    }

    /// Ask the device not to interrupt when it returns buffers: a driver that
    /// looks for them itself (virtio 1.0, 2.4.7). The device may still do so.
    pub fn suppress_interrupts(&mut self) {
        // SAFETY: only the driver writes the available ring.
        unsafe { core::ptr::write_volatile(&raw mut (*self.avail).flags, 1) }
    }

    /// Ask the device to interrupt again. A buffer that it returned before it saw
    /// this raises none, so the caller looks for one afterwards (2.4.7.1).
    pub fn allow_interrupts(&mut self) {
        // SAFETY: only the driver writes the available ring.
        unsafe { core::ptr::write_volatile(&raw mut (*self.avail).flags, 0) }
        fence(Ordering::SeqCst);
    }

    /// Whether the device wants to be told of the buffers just offered (2.4.9).
    /// The index they were offered with is visible to it before this looks.
    pub fn wants_notification(&self) -> bool {
        fence(Ordering::SeqCst);
        // SAFETY: the used ring stays mapped.
        unsafe { core::ptr::read_volatile(&raw const (*self.used).flags) & 1 == 0 }
    }

    /// Physical addresses of the available and used rings for modern PCI.
    pub fn avail_phys_addr(&self) -> u64 {
        self.phys_addr() + (self.avail as u64 - self.desc as u64)
    }

    pub fn used_phys_addr(&self) -> u64 {
        self.phys_addr() + (self.used as u64 - self.desc as u64)
    }

    /// The ring parts, for a driver that keeps its own chain bookkeeping
    /// (virtio-blk's request queue).
    pub fn raw_rings(&self) -> (*mut VirtqDesc, *mut VirtqAvail, *mut VirtqUsed) {
        (self.desc, self.avail, self.used)
    }

    /// Get the queue size
    pub fn queue_size(&self) -> u16 {
        self.queue_size
    }

    /// Make the descriptors of a chain that `take_completed` returned free again.
    pub fn release_chain(&mut self, head: u16) {
        if head >= self.queue_size.min(MAX_DESCRIPTORS) {
            return;
        }
        // SAFETY: `head` and each link name a descriptor of this queue, and the
        // device is done with the chain, so only this driver uses them.
        unsafe {
            let mut last = self.desc.add(head as usize);
            let mut length = 1;
            while (*last).flags & desc_flags::NEXT != 0 {
                last = self.desc.add((*last).next as usize);
                length += 1;
            }
            (*last).next = self.free_head;
            self.free_count += length;
        }
        self.free_head = head;
    }

    /// Offer one buffer to the device: `post_chain` of one. The caller notifies
    /// the device.
    pub fn post_buffer(&mut self, phys_addr: u64, len: u32, device_writable: bool) -> Option<u16> {
        self.post_chain(&[(phys_addr, len, device_writable)])
    }

    /// Offer a chain of buffers, each an address, a length, and whether the device
    /// writes it. Returns the index of its first descriptor, or no index, with
    /// nothing taken, when `buffers` is empty or does not fit. The caller notifies
    /// the device.
    ///
    /// Virtio 1.0, 2.4.13: fill the descriptors, put the head in the ring, and then
    /// publish the new index.
    pub fn post_chain(&mut self, buffers: &[(u64, u32, bool)]) -> Option<u16> {
        if buffers.is_empty() || buffers.len() > self.free_count as usize {
            return None;
        }
        let head = self.free_head;
        let mut index = head;
        for (position, &(addr, len, device_writable)) in buffers.iter().enumerate() {
            let more = if position + 1 < buffers.len() { desc_flags::NEXT } else { 0 };
            let write = if device_writable { desc_flags::WRITE } else { 0 };
            // SAFETY: the free list has `free_count` descriptors of this queue, and
            // the device does not use a free one.
            unsafe {
                let desc = &mut *self.desc.add(index as usize);
                desc.addr = addr;
                desc.len = len;
                desc.flags = more | write;
                index = desc.next;
            }
        }
        self.free_head = index;
        self.free_count -= buffers.len() as u16;

        let slot = self.offered % self.queue_size;
        self.offered = self.offered.wrapping_add(1);
        // SAFETY: `slot` is below the queue size, and only the driver writes the
        // available ring.
        unsafe {
            core::ptr::write_volatile(avail_entry(self.avail, slot), head);
            // The device can use the entry as soon as it sees the index.
            fence(Ordering::Release);
            core::ptr::write_volatile(&raw mut (*self.avail).idx, self.offered);
        }
        Some(head)
    }

    /// The next chain the device finished, as its first descriptor and the bytes
    /// the device wrote. An entry that names no descriptor of this queue is dropped.
    pub fn take_completed(&mut self) -> Option<(u16, u32)> {
        // SAFETY: the used ring stays mapped, and `slot` is below the queue size.
        unsafe {
            while self.taken != core::ptr::read_volatile(&raw const (*self.used).idx) {
                // The entries below the index are read after it (virtio 1.0, 2.4.14).
                fence(Ordering::Acquire);
                let entry = core::ptr::read_volatile(used_entry(self.used, self.taken % self.queue_size));
                self.taken = self.taken.wrapping_add(1);
                if entry.id < u32::from(self.queue_size.min(MAX_DESCRIPTORS)) {
                    return Some((entry.id as u16, entry.len));
                }
            }
        }
        None
    }
}

// Safety: The queue is accessed with proper synchronization
unsafe impl Send for Virtqueue {}
unsafe impl Sync for Virtqueue {}
