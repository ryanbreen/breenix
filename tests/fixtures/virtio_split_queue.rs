// Compiled by virtio_split_queue_test.py beside the production queue.rs. Memory is
// the host's, with a physical address equal to its virtual one.
#![allow(dead_code)]

extern crate self as log;
extern crate self as x86_64;

#[macro_export]
macro_rules! debug {
    ($($arg:tt)*) => { let _ = format_args!($($arg)*); };
}

mod queue;

#[derive(Clone, Copy)]
pub struct PhysAddr(u64);
impl PhysAddr {
    pub fn new(address: u64) -> Self {
        Self(address)
    }
    pub fn as_u64(self) -> u64 {
        self.0
    }
}
pub mod structures {
    pub mod paging {
        #[derive(Clone, Copy)]
        pub struct PhysFrame(crate::PhysAddr);
        impl PhysFrame {
            pub fn containing_address(address: crate::PhysAddr) -> Self {
                Self(address)
            }
        }
    }
}
mod memory {
    pub fn physical_memory_offset() -> crate::PhysAddr {
        crate::PhysAddr::new(0)
    }
    pub mod frame_allocator {
        pub fn deallocate_frame(_: crate::structures::paging::PhysFrame) {}
    }
    pub mod dma {
        pub enum Limit {
            Any,
        }
        pub struct Run(*mut u8);
        pub fn alloc(bytes: usize, _: Limit) -> Option<Run> {
            let layout = std::alloc::Layout::from_size_align(bytes, 4096).unwrap();
            // SAFETY: the size is not 0. The tests leak the memory.
            Some(Run(unsafe { std::alloc::alloc(layout) }))
        }
        impl Run {
            pub fn phys(&self) -> u64 {
                self.0 as u64
            }
            pub fn leak(self) -> (*mut u8, u64) {
                (self.0, self.0 as u64)
            }
        }
    }
}

use queue::{desc_flags, Virtqueue};

/// The device's side: it reads the available ring and writes the used ring.
struct Device {
    seen: u16,
    used: u16,
}

type Buffer = (u64, u32, bool);

impl Device {
    /// The chains offered since the last look, each with its buffers.
    fn offered(&mut self, queue: &Virtqueue) -> Vec<(u16, Vec<Buffer>)> {
        let (desc, avail, _) = queue.raw_rings();
        let mut chains = Vec::new();
        // SAFETY: the rings are live, and each index is below the queue size.
        unsafe {
            while self.seen != (*avail).idx {
                let head = (*avail).ring[(self.seen % queue.queue_size()) as usize];
                let mut buffers = Vec::new();
                let mut index = head;
                loop {
                    assert!(index < queue.queue_size());
                    let entry = &*desc.add(index as usize);
                    buffers.push((entry.addr, entry.len, entry.flags & desc_flags::WRITE != 0));
                    if entry.flags & desc_flags::NEXT == 0 {
                        break;
                    }
                    index = entry.next;
                }
                chains.push((head, buffers));
                self.seen = self.seen.wrapping_add(1);
            }
        }
        chains
    }

    fn finish(&mut self, queue: &Virtqueue, id: u32, len: u32) {
        let (_, _, used) = queue.raw_rings();
        // SAFETY: the ring is live, and the slot is below the queue size.
        unsafe {
            let entry = &mut (*used).ring[(self.used % queue.queue_size()) as usize];
            entry.id = id;
            entry.len = len;
            self.used = self.used.wrapping_add(1);
            (*used).idx = self.used;
        }
    }
}

fn pair(size: u16) -> (Virtqueue, Device) {
    (Virtqueue::new(size).unwrap(), Device { seen: 0, used: 0 })
}

#[test]
fn the_device_sees_each_chain_in_order_past_the_index_wrap() {
    let (mut queue, mut device) = pair(8);
    for round in 0..40_000u64 {
        // Three chains of 1 to 3 buffers, finished out of order.
        let chains: Vec<Vec<Buffer>> = (1..4)
            .map(|length| (0..length).map(|n| (round * 16 + n, 100 + n as u32, n % 2 == 1)).collect())
            .collect();
        let heads: Vec<u16> = chains.iter().map(|chain| queue.post_chain(chain).unwrap()).collect();
        let offered: Vec<_> = heads.iter().copied().zip(chains).collect();
        assert_eq!(device.offered(&queue), offered);
        assert_eq!(queue.take_completed(), None);
        for (length, &head) in heads.iter().enumerate().rev() {
            device.finish(&queue, head.into(), length as u32);
        }
        for (length, &head) in heads.iter().enumerate().rev() {
            assert_eq!(queue.take_completed(), Some((head, length as u32)));
            queue.release_chain(head);
        }
        assert_eq!(queue.take_completed(), None);
    }
}

#[test]
fn a_full_queue_refuses_a_chain_and_takes_nothing() {
    let (mut queue, mut device) = pair(4);
    assert_eq!(queue.post_chain(&[]), None);
    assert_eq!(queue.post_chain(&[(1, 1, false); 5]), None);
    let first = queue.post_chain(&[(1, 1, false); 3]).unwrap();
    assert_eq!(queue.post_chain(&[(2, 2, false); 2]), None);
    let second = queue.post_buffer(3, 3, true).unwrap();
    assert_eq!(queue.post_buffer(4, 4, true), None);
    assert_eq!(device.offered(&queue).len(), 2);
    device.finish(&queue, first.into(), 0);
    assert_eq!(queue.take_completed(), Some((first, 0)));
    queue.release_chain(first);
    // The three freed descriptors, and not the one still in use.
    for address in 0..3 {
        assert_ne!(queue.post_buffer(address, 1, true), Some(second));
    }
    assert_eq!(queue.post_buffer(9, 9, true), None);
    assert_eq!(device.offered(&queue).len(), 3);
}

#[test]
fn an_entry_that_names_no_descriptor_is_dropped() {
    let (mut queue, mut device) = pair(4);
    let head = queue.post_buffer(1, 1, true).unwrap();
    device.finish(&queue, 4, 7);
    device.finish(&queue, head.into(), 1);
    assert_eq!(queue.take_completed(), Some((head, 1)));
    assert_eq!(queue.take_completed(), None);
}
