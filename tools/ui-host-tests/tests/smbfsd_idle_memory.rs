//! Check the real daemon loop's allocator boundary using one UFS request.
#[path = "../../../userspace/programs/src/smbfsd/request_loop.rs"]
mod request_loop;

use std::{
    alloc::{alloc_zeroed, dealloc, Layout},
    cell::Cell,
    io::{self, Read, Write},
};
use ufs_abi::{Op, Reply, Request};
use ui_host_tests::alloc_cache;

thread_local! {
    static MAPPINGS: Cell<usize> = const { Cell::new(0) };
}

fn layout(len: usize) -> Layout {
    Layout::from_size_align(len.next_multiple_of(4096), 4096).unwrap()
}
fn map(len: usize) -> *mut u8 {
    let ptr = unsafe { alloc_zeroed(layout(len)) };
    assert!(!ptr.is_null());
    MAPPINGS.set(MAPPINGS.get() + 1);
    ptr
}
fn unmap(ptr: *mut u8, len: usize) -> bool {
    unsafe { dealloc(ptr, layout(len)) };
    MAPPINGS.set(MAPPINGS.get() - 1);
    true
}
fn release_cache() -> usize {
    unsafe {
        alloc_cache::drain(unmap, |ptr, len| {
            ptr.write_bytes(0, len);
            true
        })
    }
}

#[derive(Default)]
struct Device {
    read: bool,
    replied: bool,
}

impl Read for Device {
    fn read(&mut self, input: &mut [u8]) -> io::Result<usize> {
        if self.read {
            assert!(self.replied);
            // This is the next blocking read in the real daemon.
            assert_eq!(
                MAPPINGS.get(),
                1,
                "idle daemon retained freed request arenas"
            );
            assert_eq!(release_cache(), 0);
            return Ok(0);
        }
        self.read = true;
        Ok(Request {
            id: 1,
            op: Op::Read,
            node: 2,
            payload: &[42],
        }
        .encode(input)
        .unwrap())
    }
}

impl Write for Device {
    fn write(&mut self, output: &[u8]) -> io::Result<usize> {
        assert!(!self.replied);
        let reply = Reply::decode(output).unwrap();
        assert_eq!((reply.id, reply.errno, reply.payload), (1, 0, &[42][..]));
        self.replied = true;
        Ok(output.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn idle_returns_freed_pages_and_keeps_live_data() {
    let (live, live_tag) =
        unsafe { alloc_cache::take(alloc_cache::class(256).unwrap(), map).unwrap() };
    unsafe { live.write_bytes(0xa5, 256) };
    request_loop::serve_requests(
        &mut Device::default(),
        |request, _| {
            for size in [16, 32, 64] {
                let class = alloc_cache::class(size).unwrap();
                let blocks: Vec<_> = (0..16)
                    .map(|_| unsafe { alloc_cache::take(class, map).unwrap() })
                    .collect();
                for (block, tag) in blocks {
                    unsafe { alloc_cache::put_run(tag, block, size, unmap) };
                }
            }
            assert!(MAPPINGS.get() > 1, "request did not seed the cache");
            (Ok(request.payload.to_vec()), 0)
        },
        || {
            release_cache();
        },
        |_, _| {},
    )
    .unwrap();
    assert!(unsafe { std::slice::from_raw_parts(live, 256) }
        .iter()
        .all(|&byte| byte == 0xa5));
    unsafe { alloc_cache::put_run(live_tag, live, 256, unmap) };
    assert_eq!(release_cache(), 1);
    assert_eq!(MAPPINGS.get(), 0);
}
