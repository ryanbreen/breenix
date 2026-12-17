//! Drive the production reset state machine with host-backed DMA and MMIO.
#![feature(allocator_api)]
extern crate alloc;

use gpu::{dma::PAGE, POISON};
pub use gpu::arch;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

#[global_allocator]
static ALLOCATOR: RefusingAllocator = RefusingAllocator;
struct RefusingAllocator;

thread_local! {
    static REFUSE_HEAP: Cell<bool> = const { Cell::new(false) };
}

unsafe impl GlobalAlloc for RefusingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if REFUSE_HEAP.try_with(Cell::get).unwrap_or(false) {
            std::ptr::null_mut()
        } else {
            unsafe { System.alloc(layout) }
        }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[allow(dead_code)]
#[path = "../../../kernel/src/gpu/svga/mod.rs"]
pub mod svga;

#[path = "../virgl.rs"]
mod translator;

pub mod drivers {
    pub mod pci {
        #[derive(Clone, Copy)]
        pub struct Bar {
            pub is_io: bool,
            pub address: u64,
            pub size: u64,
        }
        pub struct Device {
            pub bars: [Bar; 6],
        }
        impl Device {
            pub(crate) fn claim(&self, driver: &'static str) {
                unreachable!("the reset fixture cannot claim a PCI device for {driver}")
            }
            pub fn enable_memory_space(&self) {}
            pub fn enable_bus_master(&self) {}
        }
        pub fn find_device(_: u16, _: u16) -> Option<Device> {
            None
        }
    }
}

pub mod memory {
    pub struct Address;
    impl Address {
        pub fn as_u64(&self) -> u64 {
            0
        }
    }
    pub fn physical_memory_offset() -> Address {
        Address
    }
}

pub mod signal {
    pub fn monotonic_nanos() -> u64 {
        unreachable!("the fixture never waits on real hardware")
    }
}

#[allow(dead_code)]
#[path = "../../../kernel/src/gpu/rows.rs"]
pub mod rows;

pub mod gpu {
    pub use crate::rows;
    pub const POISON: u32 = 0x3c5a_a5c3;
    pub mod arch {
        pub fn is_vmware() -> bool {
            false
        }
    }
    pub mod virgl {
        pub(crate) use crate::translator::{encode, wire};
        #[derive(Clone, Copy)]
        pub enum Tag {
            Background,
        }
    }
    pub mod dma {
        use std::{cell::Cell, sync::Mutex};

        pub const PAGE: usize = 4096;

        thread_local! {
            pub static REFUSE_DMA: Cell<bool> = const { Cell::new(false) };
        }

        #[repr(align(64))]
        struct Block([u8; 64]);

        pub struct DmaBox {
            blocks: Vec<Block>,
            len: usize,
        }
        impl DmaBox {
            pub fn try_new(bytes: usize) -> Option<Self> {
                if REFUSE_DMA.get() {
                    return None;
                }
                Some(Self {
                    blocks: (0..bytes.div_ceil(64)).map(|_| Block([0; 64])).collect(),
                    len: bytes,
                })
            }
            pub fn addr(&self) -> u64 {
                self.blocks[0].0.as_ptr() as u64
            }
            fn check_range(&self, offset: usize, bytes: usize) {
                // The blocks supply alignment. Only the requested bytes belong to the buffer.
                assert!(
                    offset + bytes <= self.len,
                    "DMA access at {offset} for {bytes} bytes exceeds buffer length {}",
                    self.len
                );
            }
            pub fn put_u32(&mut self, offset: usize, value: u32) {
                self.check_range(offset, 4);
                let at = offset % 64;
                self.blocks[offset / 64].0[at..at + 4].copy_from_slice(&value.to_le_bytes());
            }
            pub fn put_u64(&mut self, offset: usize, value: u64) {
                self.check_range(offset, 8);
                let at = offset % 64;
                self.blocks[offset / 64].0[at..at + 8].copy_from_slice(&value.to_le_bytes());
            }
            pub fn u32_at(&self, offset: usize) -> u32 {
                self.check_range(offset, 4);
                let at = offset % 64;
                u32::from_le_bytes(self.blocks[offset / 64].0[at..at + 4].try_into().unwrap())
            }
            pub fn u64_at(&self, offset: usize) -> u64 {
                self.check_range(offset, 8);
                let at = offset % 64;
                u64::from_le_bytes(self.blocks[offset / 64].0[at..at + 8].try_into().unwrap())
            }
            pub fn publish(&self) {}
            pub fn observe(&self) {}
        }

        pub struct Pages(Mutex<Vec<u8>>, usize);
        impl Pages {
            pub fn new(count: usize) -> Option<Self> {
                Some(Self(Mutex::new(vec![0; count * PAGE]), count))
            }
            pub fn count(&self) -> usize {
                self.1
            }
            pub fn bytes(&self) -> usize {
                self.1 * PAGE
            }
            pub fn page_addr(&self, index: usize) -> u64 {
                ((index + 1) * PAGE) as u64
            }
            pub fn read(&self, at: usize, output: &mut [u8]) {
                output.copy_from_slice(&self.0.lock().unwrap()[at..at + output.len()]);
            }
            pub fn write(&self, at: usize, input: &[u8]) {
                self.0.lock().unwrap()[at..at + input.len()].copy_from_slice(input);
            }
            pub fn maintain(&self, _: usize, _: usize, _: bool) {}
        }

        #[derive(Default)]
        pub struct WordBuf(Vec<u32>);
        impl WordBuf {
            pub fn new() -> Self {
                Self::default()
            }
            pub fn len(&self) -> usize {
                self.0.len()
            }
            pub fn word(&self, index: usize) -> u32 {
                self.0[index]
            }
            pub fn push(&mut self, word: u32) -> bool {
                self.0.push(word);
                true
            }
        }
    }

    pub use crate::svga;
}
