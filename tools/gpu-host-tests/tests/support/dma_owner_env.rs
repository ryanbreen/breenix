// The DMA owner registry's kernel environment for a host test binary, included at the
// crate root beside its `dma_owner` module: a heap that counts the bytes the binary holds,
// the IRQ-safe mutex, and the frames report's row scratch. Each test binary has its own
// registry and its own count.
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicIsize, Ordering};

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

fn held() -> isize {
    HELD.load(Ordering::SeqCst)
}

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
