//! PR #3706 review: the console-evidence upload must take room for the
//! transitions it found queued, not for the history's whole limit. A refused
//! large block would otherwise fail an empty or one-record upload, and the
//! upload's error line fails the metal console validators.
#![allow(dead_code)] // The real display_evidence.rs and present.rs carry paths this test does not call.
extern crate alloc;

#[path = "../../../kernel/src/gpu/gk208/history.rs"]
mod history;
#[path = "../../../kernel/src/gpu/gk208/present.rs"]
mod present;
#[path = "../../../kernel/src/gpu/gk208/display_evidence.rs"]
mod display_evidence;
#[path = "../../../kernel/src/gpu/text.rs"]
mod text;
#[path = "../../../libs/libbreenix/src/crypto/sha256.rs"]
mod sha256;

struct Registers;
impl Registers {
    fn read(&self, _: usize) -> u32 {
        0
    }
}
mod gpu {
    pub(crate) use crate::text;
    pub fn display_active() -> bool {
        true
    }
    pub mod console {
        pub fn active() -> bool {
            true
        }
    }
}
mod block {
    pub mod install {
        pub(crate) use crate::sha256;
    }
}
mod signal {
    pub fn monotonic_nanos() -> u64 {
        0
    }
}
mod firmware_writes {
    pub fn count() -> u64 {
        0
    }
}

mod allocation {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    thread_local! {
        /// Requests larger than this many bytes are refused.
        pub static MAX: Cell<usize> = const { Cell::new(usize::MAX) };
    }

    struct Capped;

    unsafe impl GlobalAlloc for Capped {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            if layout.size() > MAX.try_with(Cell::get).unwrap_or(usize::MAX) {
                std::ptr::null_mut()
            } else {
                unsafe { System.alloc(layout) }
            }
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            unsafe { System.dealloc(ptr, layout) }
        }
    }

    #[global_allocator]
    static ALLOCATOR: Capped = Capped;
}

fn export_capped() -> Result<usize, &'static str> {
    allocation::MAX.set(8192);
    let rows = display_evidence::export_transitions().map(|rows| rows.len());
    allocation::MAX.set(usize::MAX);
    rows
}

#[test]
fn small_uploads_need_room_only_for_the_queued_transitions() {
    // Console bring-up reserves the history before any transition.
    display_evidence::reserve();
    let empty = export_capped();

    let surface = present::Surface { resource: 1, address: 0x3000_0000, width: 1280, height: 1024,
        pitch: 5120, block_height: 0, format: 0, dma: 1 };
    let receipt = present::Receipt { notifier: 1, active: [0; 5], armed: [0; 5] };
    let bytes = [0x3000_0000, 5120 * 1024];
    display_evidence::transition(&mut Registers, 0, surface, &receipt, bytes, bytes, "flip", 0).unwrap();
    let one = export_capped();

    assert_eq!((empty, one), (Ok(0), Ok(1)));
}
