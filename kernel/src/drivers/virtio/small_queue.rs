//! A split virtqueue of 16 buffers on the MMIO transport, for the sound and the
//! serial drivers. It is laid out as the legacy interface wants it (Virtio 1.2,
//! section 2.7.2), which the newer one takes too.

use super::barrier;
use super::mmio::VirtioMmioDevice;
use crate::memory::dma::{bus_of, queue_page_number};
use core::ptr::{read_volatile, write_volatile};

pub const QUEUE_SIZE: usize = 16;

pub const NEXT: u16 = 1;
pub const WRITE: u16 = 2;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Descriptor {
    pub addr: u64,
    pub len: u32,
    pub flags: u16,
    pub next: u16,
}

#[repr(C)]
struct Available {
    flags: u16,
    idx: u16,
    ring: [u16; QUEUE_SIZE],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct UsedElement {
    id: u32,
    len: u32,
}

#[repr(C, align(4096))]
struct Used {
    flags: u16,
    idx: u16,
    ring: [UsedElement; QUEUE_SIZE],
}

#[repr(C, align(4096))]
pub struct Queue {
    pub desc: [Descriptor; QUEUE_SIZE],
    avail: Available,
    used: Used,
}

pub const EMPTY: Queue = Queue {
    desc: [Descriptor { addr: 0, len: 0, flags: 0, next: 0 }; QUEUE_SIZE],
    avail: Available { flags: 0, idx: 0, ring: [0; QUEUE_SIZE] },
    used: Used { flags: 0, idx: 0, ring: [UsedElement { id: 0, len: 0 }; QUEUE_SIZE] },
};

/// Make `queue` the device's queue `index`, between `init` and `driver_ok`. Its
/// memory is the kernel image's or from `dma::alloc`.
pub fn attach(mmio: &VirtioMmioDevice, index: u32, queue: *const Queue) -> Result<(), &'static str> {
    let legacy = mmio.version() == 1;
    if legacy {
        mmio.set_guest_page_size(4096);
    }
    mmio.select_queue(index);
    if (mmio.get_queue_num_max() as usize) < QUEUE_SIZE {
        return Err("its queues are too short");
    }
    mmio.set_queue_num(QUEUE_SIZE as u32);
    // SAFETY: only the addresses of the parts are taken.
    let [desc, avail, used] = unsafe {
        [&raw const (*queue).desc as u64, &raw const (*queue).avail as u64, &raw const (*queue).used as u64]
    }
    .map(bus_of);
    if legacy {
        mmio.set_queue_align(4096);
        mmio.set_queue_pfn(queue_page_number(desc)?);
    } else {
        mmio.set_queue_desc(desc);
        mmio.set_queue_avail(avail);
        mmio.set_queue_used(used);
        mmio.set_queue_ready(true);
    }
    Ok(())
}

/// Hand the device the chain that begins at descriptor `head`. The caller owns
/// the driver's side of the queue.
pub fn offer(queue: *mut Queue, head: usize) {
    // SAFETY: the driver's side of a queue that the caller owns.
    unsafe {
        let idx = (*queue).avail.idx;
        write_volatile(&raw mut (*queue).avail.ring[usize::from(idx) % QUEUE_SIZE], head as u16);
        barrier::write();
        write_volatile(&raw mut (*queue).avail.idx, idx.wrapping_add(1));
    }
    barrier::full();
}

/// Whether the device is done with more than `seen` chains.
pub fn has_used(queue: *const Queue, seen: u16) -> bool {
    // SAFETY: the device's side of a live queue, read only.
    unsafe { read_volatile(&raw const (*queue).used.idx) != seen }
}

/// The head of the next chain the device is done with, after `seen` of them,
/// and how many bytes it wrote there.
pub fn take_used(queue: *const Queue, seen: &mut u16) -> Option<(usize, u32)> {
    // SAFETY: the device's side of a live queue, read only.
    unsafe {
        if read_volatile(&raw const (*queue).used.idx) == *seen {
            return None;
        }
        // The entry below the index is read after it (2.7.14).
        barrier::read();
        let entry = read_volatile(&raw const (*queue).used.ring[usize::from(*seen) % QUEUE_SIZE]);
        *seen = seen.wrapping_add(1);
        Some((entry.id as usize, entry.len))
    }
}
