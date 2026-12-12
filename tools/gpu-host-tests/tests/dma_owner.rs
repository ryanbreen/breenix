//! R240 boot 20261211T223450Z-metal: the gpu suite read 438 pages short, and
//! the kernel heap's live bytes stayed 1,732,216 lower from the
//! coverage-spans-corpus case on (GT710_CASE_HEAP), with one more vmap block of
//! 1,310,720 bytes. The DMA ownership registry grows a slot per live allocation
//! and kept its room at the most ever live; op 6 now gives the room past the
//! live records back (`dma_owner::release_spare`).
#![allow(dead_code)] // The census half of dma_owner.rs is not called here.
extern crate alloc;

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicIsize, Ordering};

#[path = "../../../kernel/src/gpu/dma_owner.rs"]
mod dma_owner;

/// The heap bytes this test binary holds.
struct Counting;
static HELD: AtomicIsize = AtomicIsize::new(0);
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        HELD.fetch_add(layout.size() as isize, Ordering::SeqCst);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        HELD.fetch_sub(layout.size() as isize, Ordering::SeqCst);
        unsafe { System.dealloc(ptr, layout) }
    }
}
#[global_allocator]
static ALLOCATOR: Counting = Counting;

mod irq_safe_mutex {
    pub struct IrqSafeMutex<T>(std::sync::Mutex<T>);
    impl<T> IrqSafeMutex<T> {
        pub const fn new(value: T) -> Self {
            Self(std::sync::Mutex::new(value))
        }
        pub fn lock(&self) -> std::sync::MutexGuard<'_, T> {
            self.0.lock().unwrap()
        }
    }
}

mod fs {
    pub mod procfs {
        pub mod report {
            pub struct Scratch<'a>(core::marker::PhantomData<&'a ()>);
            pub struct Rows<T>(Vec<T>);
            impl Scratch<'_> {
                pub fn rows<T: Copy>(&mut self, _: usize) -> Rows<T> {
                    Rows(Vec::new())
                }
            }
            impl<T> Rows<T> {
                pub fn push(&mut self, row: T) -> bool {
                    self.0.push(row);
                    true
                }
                pub fn as_mut_slice(&mut self) -> &mut [T] {
                    &mut self.0
                }
            }
        }
    }
}

#[test]
fn op_6_gives_back_the_registry_room_past_its_live_records() {
    // The case's allocations, more than 16,384 live at once, as many spans draws hold.
    const CASE: usize = 16_385;
    let lasting = dma_owner::Allocation::new(1, "bring-up").unwrap();
    assert!(dma_owner::release_spare());
    let before = HELD.load(Ordering::SeqCst);
    let case: Vec<_> = (0..CASE).map(|_| dma_owner::Allocation::new(1, "Pages").unwrap()).collect();
    drop(case);
    let kept = HELD.load(Ordering::SeqCst) - before;
    // 40-byte slots doubled to 32,768: the boot's 1,310,720-byte vmap block.
    assert!(kept >= 32_768 * 40, "the registry kept {kept} bytes after its records were freed");
    assert!(dma_owner::release_spare());
    let left = HELD.load(Ordering::SeqCst) - before;
    assert!(left <= 0, "the registry holds {left} bytes past its live records after op 6");
    // The record still live keeps its slot, and a drop after the release takes no heap block.
    let mut again = Vec::with_capacity(4);
    again.extend((0..4).map(|_| dma_owner::Allocation::new(1, "Pages").unwrap()));
    let grown = HELD.load(Ordering::SeqCst);
    while let Some(allocation) = again.pop() {
        drop(allocation);
    }
    drop(lasting);
    assert_eq!(HELD.load(Ordering::SeqCst), grown, "a drop allocated or freed registry storage");
    assert!(dma_owner::release_spare());
}
