extern crate alloc;

#[path = "../kernel/src/syscall/staging.rs"]
mod staging;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! {
    static REQUESTS: Cell<Option<usize>> = const { Cell::new(None) };
}

struct Counting;
#[global_allocator]
static HEAP: Counting = Counting;

fn count() {
    let _ = REQUESTS.try_with(|requests| requests.set(requests.get().map(|count| count + 1)));
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        unsafe { System.alloc(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        count();
        unsafe { System.realloc(ptr, layout, size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[test]
fn page_sized_reply_skips_intermediate_growth() {
    let name = b"f00000000000000";
    let mut records = Vec::new();
    REQUESTS.with(|requests| requests.set(Some(0)));
    for ino in 1..=100 {
        staging::append_dirent64(&mut records, ino, ino as i64 + 1, 8, name, 8192).unwrap();
    }
    let requests = REQUESTS.with(|requests| requests.replace(None).unwrap());

    let reclen = staging::dirent64_len(name.len());
    assert_eq!(reclen, 40);
    assert_eq!(records.len(), reclen * 100);
    for (i, record) in records.chunks_exact(reclen).enumerate() {
        assert_eq!(record[..8], (i as u64 + 1).to_ne_bytes());
        assert_eq!(record[8..16], (i as i64 + 2).to_ne_bytes());
        assert_eq!(record[16..19], [40u16.to_ne_bytes()[0], 40u16.to_ne_bytes()[1], 8]);
        assert_eq!(&record[19..34], name);
        assert_eq!(record[34..], [0; 6]);
    }
    assert!(requests <= 5, "{requests} heap requests for a 4,000-byte reply");
}
