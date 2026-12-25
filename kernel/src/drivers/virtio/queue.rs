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

use crate::memory::frame_allocator;
use core::sync::atomic::{fence, Ordering};
#[cfg(target_arch = "x86_64")]
use x86_64::structures::paging::PhysFrame;
use x86_64::PhysAddr;

/// Descriptor flags
pub mod desc_flags {
    /// Buffer continues via the next field
    pub const NEXT: u16 = 1;
    /// Buffer is write-only (for device)
    pub const WRITE: u16 = 2;
}

#[path = "queue_layout.rs"]
mod layout;
pub use layout::{VirtqAvail, VirtqDesc, VirtqUsed, VirtqUsedElem};

/// The free descriptors are a list through their own `next` fields, which the
/// device does not read until a chain is offered. A chain is taken from the front
/// with its links in place, and goes back to the front whole.
pub struct Virtqueue {
    desc: *mut VirtqDesc,
    avail: *mut VirtqAvail,
    used: *mut VirtqUsed,
    phys_addr: u64,
    queue_size: u16,
    /// The first free descriptor, if `free_count` is not 0.
    free_head: u16,
    free_count: u16,
    /// The available index: how many chains were offered, modulo 2^16.
    offered: u16,
    /// How many used entries were taken, modulo 2^16.
    taken: u16,
    frames: [Option<PhysFrame>; 4],
    num_frames: usize,
}

impl Virtqueue {
    /// Calculate required pages for a queue of given size
    fn required_pages(queue_size: u16) -> usize {
        // Descriptor table size: queue_size * 16 bytes
        let desc_size = (queue_size as usize) * 16;
        // Available ring size: 4 + 2 * queue_size + 2 (for used_event)
        let avail_size = 6 + 2 * (queue_size as usize);
        // Used ring size: 4 + 8 * queue_size + 2 (for avail_event)
        let used_size = 6 + 8 * (queue_size as usize);

        // Available ring must be aligned to 2 bytes (naturally aligned)
        // Used ring must be aligned to 4 bytes
        let desc_avail_size = desc_size + avail_size;
        // Align used ring to 4KB boundary for simplicity
        let total_size = desc_avail_size + 4096 + used_size;

        // Round up to pages
        (total_size + 4095) / 4096
    }

    /// Allocate and initialize a new virtqueue
    ///
    /// # Arguments
    /// * `queue_size` - Size of the queue (must be power of 2, max 256)
    /// * `phys_offset` - Physical memory offset for virtual address calculation
    ///
    /// # Returns
    /// Tuple of (Virtqueue, physical_address) on success
    pub fn new(queue_size: u16) -> Result<Self, &'static str> {
        if queue_size == 0 || queue_size > 256 || !queue_size.is_power_of_two() {
            return Err("Invalid queue size");
        }

        let num_pages = Self::required_pages(queue_size);
        if num_pages > 4 {
            return Err("Queue requires too many pages");
        }

        // Allocate contiguous physical frames
        // IMPORTANT: VirtIO legacy requires physically contiguous memory for the queue.
        // The legacy queue address is a 32-bit page number (virtio 1.0,
        // 4.1.4.8), which reaches 16 TiB. The ring may be anywhere: a legacy
        // transport refuses a ring at or above 16 TiB when it writes the page
        // (`dma::queue_page_number`), and a modern one takes 64-bit addresses.
        let ring = crate::memory::dma::alloc(num_pages * 4096, crate::memory::dma::Limit::Any)
            .ok_or("Failed to allocate contiguous frames for virtqueue")?;
        let mut frames: [Option<PhysFrame>; 4] = [None; 4];
        for (index, frame) in frames[..num_pages].iter_mut().enumerate() {
            *frame = Some(PhysFrame::containing_address(PhysAddr::new(ring.phys() + 4096 * index as u64)));
        }
        let (_, phys_addr) = ring.leak();

        log::debug!(
            "VirtIO queue: Allocated {} pages starting at phys={:#x}",
            num_pages,
            phys_addr
        );

        // Get virtual addresses using physical memory offset
        let phys_offset = crate::memory::physical_memory_offset();
        let virt_base = phys_addr + phys_offset.as_u64();

        // Calculate layout offsets per VirtIO legacy spec
        // QEMU calculates: avail = desc + queue_size * 16
        //                  used = ALIGN(avail + 4 + queue_size * 2, 4096)
        // Note: The 4 bytes are for flags(2) + idx(2). The used_event field
        // comes AFTER ring[queue_size], so we don't include it in alignment calc.
        let desc_size = (queue_size as usize) * 16;
        let avail_offset = desc_size;
        // avail_size for alignment: flags(2) + idx(2) + ring[queue_size](2*n)
        // NOT including used_event which comes after
        let avail_size_for_align = 4 + 2 * (queue_size as usize);
        // Used ring starts at next 4096-byte boundary after avail (per VIRTIO_PCI_VRING_ALIGN)
        let used_offset = ((avail_offset + avail_size_for_align + 4095) / 4096) * 4096;

        // Get pointers
        let desc = virt_base as *mut VirtqDesc;
        let avail = (virt_base + avail_offset as u64) as *mut VirtqAvail;
        let used = (virt_base + used_offset as u64) as *mut VirtqUsed;

        // Zero the memory
        // Full avail size includes used_event at the end: flags(2) + idx(2) + ring(2*n) + used_event(2)
        let avail_size_full = 6 + 2 * (queue_size as usize);
        // Full used size includes avail_event at the end: flags(2) + idx(2) + ring(8*n) + avail_event(2)
        let used_size_full = 6 + 8 * (queue_size as usize);
        unsafe {
            core::ptr::write_bytes(desc, 0, queue_size as usize);
            core::ptr::write_bytes(avail as *mut u8, 0, avail_size_full);
            core::ptr::write_bytes(used as *mut u8, 0, used_size_full);
            for index in 1..queue_size {
                (*desc.add(index as usize - 1)).next = index;
            }
        }

        log::debug!(
            "VirtIO queue: Layout - desc_offset=0, avail_offset={}, used_offset={}",
            avail_offset,
            used_offset
        );
        log::debug!(
            "VirtIO queue: Pointers - desc={:p}, avail={:p}, used={:p}",
            desc,
            avail,
            used
        );

        Ok(Virtqueue {
            desc,
            avail,
            used,
            phys_addr,
            queue_size,
            free_head: 0,
            free_count: queue_size,
            offered: 0,
            taken: 0,
            frames,
            num_frames: num_pages,
        })
    }

    /// Free the queue's memory. The device must no longer use the queue: reset
    /// it, or write 0 as the queue's address, first.
    pub fn release(self) {
        for frame in self.frames[..self.num_frames].iter().flatten() {
            frame_allocator::deallocate_frame(*frame);
        }
    }

    /// Get the physical address of the queue (for device configuration)
    pub fn phys_addr(&self) -> u64 {
        self.phys_addr
    }

    /// Physical addresses of the available and used rings for modern PCI.
    pub fn avail_phys_addr(&self) -> u64 {
        self.phys_addr + (self.avail as u64 - self.desc as u64)
    }

    pub fn used_phys_addr(&self) -> u64 {
        self.phys_addr + (self.used as u64 - self.desc as u64)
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
        if head >= self.queue_size {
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

        let slot = (self.offered % self.queue_size) as usize;
        self.offered = self.offered.wrapping_add(1);
        // SAFETY: `slot` is below the queue size, and only the driver writes the
        // available ring.
        unsafe {
            core::ptr::write_volatile(&raw mut (*self.avail).ring[slot], head);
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
                let slot = (self.taken % self.queue_size) as usize;
                let entry = core::ptr::read_volatile(&raw const (*self.used).ring[slot]);
                self.taken = self.taken.wrapping_add(1);
                if entry.id < u32::from(self.queue_size) {
                    return Some((entry.id as u16, entry.len));
                }
            }
        }
        None
    }

    /// Debug: get current used ring idx from device
    pub fn debug_used_idx(&self) -> u16 {
        fence(Ordering::SeqCst);
        unsafe { core::ptr::read_volatile(&(*self.used).idx) }
    }

    /// Debug: dump descriptor chain starting at head
    #[allow(dead_code)] // Debug utility for diagnosing virtqueue issues
    pub fn debug_dump_chain(&self, mut head: u16) {
        let mut i = 0;
        loop {
            // Use volatile reads to see what device would see
            unsafe {
                let desc = self.desc.add(head as usize);
                let addr = core::ptr::read_volatile(&(*desc).addr);
                let len = core::ptr::read_volatile(&(*desc).len);
                let flags = core::ptr::read_volatile(&(*desc).flags);
                let next = core::ptr::read_volatile(&(*desc).next);
                log::debug!(
                    "  desc[{}]: addr={:#x} len={} flags={:#x} next={}",
                    head,
                    addr,
                    len,
                    flags,
                    next
                );
                if flags & desc_flags::NEXT == 0 || i > 10 {
                    break;
                }
                head = next;
            }
            i += 1;
        }
        // Dump avail ring state using volatile reads
        unsafe {
            let flags = core::ptr::read_volatile(&(*self.avail).flags);
            let idx = core::ptr::read_volatile(&(*self.avail).idx);
            let ring0 = core::ptr::read_volatile(&(*self.avail).ring[0]);
            log::debug!(
                "  avail: flags={:#x} idx={} ring[0]={} queue_phys={:#x}",
                flags,
                idx,
                ring0,
                self.phys_addr
            );
            // Also show used ring state
            let used_flags = core::ptr::read_volatile(&(*self.used).flags);
            let used_idx = core::ptr::read_volatile(&(*self.used).idx);
            log::debug!(
                "  used: flags={:#x} idx={}",
                used_flags,
                used_idx
            );
        }
    }
}

// Safety: The queue is accessed with proper synchronization
unsafe impl Send for Virtqueue {}
unsafe impl Sync for Virtqueue {}
