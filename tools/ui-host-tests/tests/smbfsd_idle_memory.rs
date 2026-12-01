//! Check the real daemon loop's allocator boundary using one UFS request.
#[path = "../../../userspace/programs/src/smbfsd/request_loop.rs"]
mod request_loop;

use std::io::{self, Read, Write};
use ufs_abi::{Op, Reply, Request};
use ui_host_tests::alloc_cache;
use ui_host_tests::host_arenas::{live_mappings, map, unmap};

fn release_cache() -> usize {
    unsafe {
        alloc_cache::drain(
            |ptr, len| unmap(ptr, len),
            |ptr, len| {
                ptr.write_bytes(0, len);
                true
            },
        )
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
                live_mappings(),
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
        unsafe { alloc_cache::take_cached(alloc_cache::class(256).unwrap(), map, 0).unwrap() };
    unsafe { live.write_bytes(0xa5, 256) };
    request_loop::serve_requests(
        &mut Device::default(),
        |request, _| {
            for size in [16, 32, 64] {
                let class = alloc_cache::class(size).unwrap();
                let blocks: Vec<_> = (0..16)
                    .map(|_| unsafe { alloc_cache::take_cached(class, map, 0).unwrap() })
                    .collect();
                for (block, tag) in blocks {
                    unsafe {
                        alloc_cache::put_cached(tag, block, size, |ptr, len| unmap(ptr, len))
                    };
                }
            }
            assert!(live_mappings() > 1, "request did not seed the cache");
            (Ok(request.payload.to_vec()), 0)
        },
        || {
            release_cache();
        },
    )
    .unwrap();
    assert!(unsafe { std::slice::from_raw_parts(live, 256) }
        .iter()
        .all(|&byte| byte == 0xa5));
    unsafe { alloc_cache::put_cached(live_tag, live, 256, |ptr, len| unmap(ptr, len)) };
    assert_eq!(release_cache(), 1);
    assert_eq!(live_mappings(), 0);
}
