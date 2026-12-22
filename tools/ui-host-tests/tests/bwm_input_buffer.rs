//! Drive the compositor's production input drain over a deterministic device reader.
extern crate libbreenix as breenix;
extern crate self as libbreenix;

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
};

pub use breenix::{errno, error, gpu, io, types, ui_clock, window};

#[allow(dead_code)] // These modules include policy and device paths exercised by other checks.
#[path = "../../../userspace/programs/src/bwm/input.rs"]
mod bwm_input;
#[allow(dead_code)]
#[path = "../../../userspace/programs/src/bwm/input_backlog.rs"]
mod input_backlog;
#[allow(dead_code)]
#[path = "../../../userspace/programs/src/bwm/input_keys.rs"]
mod input_keys;
#[allow(dead_code)]
#[path = "../../../userspace/programs/src/bwm/pace.rs"]
mod pace;
#[allow(dead_code)]
#[path = "../../../userspace/programs/src/bwm/pointer_route.rs"]
mod pointer_route;
#[allow(dead_code)]
#[path = "../../../userspace/programs/src/bwm/render_requirements.rs"]
mod render_requirements;
#[allow(dead_code)]
#[path = "../../../userspace/programs/src/bwm/session.rs"]
mod session;
#[allow(dead_code)]
#[path = "../../../userspace/programs/src/bwm/viewer.rs"]
mod viewer;
#[allow(dead_code)]
#[path = "../../../userspace/programs/src/bwm/stack.rs"]
mod stack;
#[allow(dead_code)]
#[path = "../../../userspace/programs/src/bwm/timing.rs"]
mod timing;
use session::Input;
use stack::Stack;

#[allow(dead_code)] // The input router only inspects the published id.
struct Window {
    window_id: u64,
}

const BUFFER_BYTES: usize = input::abi::READER_EVENTS * (32 + 256);
thread_local! {
    static LARGE_ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
}

struct Observe;
unsafe impl GlobalAlloc for Observe {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        observe(layout);
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        observe(layout);
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Observe = Observe;

fn observe(layout: Layout) {
    if layout.size() >= BUFFER_BYTES {
        LARGE_ALLOCATIONS.set(LARGE_ALLOCATIONS.get() + 1);
    }
}

pub mod input {
    pub use breenix::input::{
        abi, axis, disposition, input_device_selection, key, kind, modifier, reason, syn,
        Capability, Disposition, Event,
    };
    use breenix::{error::Error, types::Fd};

    pub struct Reader;
    pub struct Record<'a> {
        pub event: Event,
        pub payload: &'a [u8],
    }
    pub const SENT: Event = Event {
        serial: 17,
        time_ns: 1_000,
        device: 3,
        kind: kind::TEXT,
        code: 0,
        value: 3,
        flags: 0,
    };
    impl Reader {
        pub fn open(nonblocking: bool) -> Result<Self, Error> {
            assert!(nonblocking);
            Ok(Self)
        }

        pub fn grab(&self, _: &[u32]) -> Result<(), Error> {
            Ok(())
        }

        pub fn read<'a>(
            &self,
            bytes: &'a mut [u8],
        ) -> Result<impl Iterator<Item = Result<Record<'a>, Error>>, Error> {
            assert_eq!(bytes.len(), super::BUFFER_BYTES);
            bytes[..3].copy_from_slice(b"abc");
            Ok(std::iter::once(Ok(Record {
                event: SENT,
                payload: &bytes[..3],
            })))
        }

        pub fn capabilities(&self, _: u32, _: &mut [Capability]) -> Result<usize, Error> {
            panic!("text input should not read device capabilities");
        }

        pub fn dispose(&self, _: &Disposition) -> Result<(), Error> {
            panic!("reading input does not dispose it");
        }

        pub fn fd(&self) -> Fd {
            panic!("reading does not need the poll descriptor");
        }
    }
}

#[test]
fn ready_batches_reuse_the_full_reader_buffer() {
    let mut stream = bwm_input::Stream::new();
    assert_eq!(
        LARGE_ALLOCATIONS.get(),
        1,
        "open reserves one reader buffer"
    );
    for _ in 0..200 {
        let batch = stream.read();
        assert_eq!(batch.len(), 1);
        let (event, payload) = &batch[0];
        assert_eq!(
            (
                event.serial,
                event.time_ns,
                event.device,
                event.kind,
                event.code,
                event.value
            ),
            (
                input::SENT.serial,
                input::SENT.time_ns,
                input::SENT.device,
                input::SENT.kind,
                input::SENT.code,
                input::SENT.value
            ),
        );
        assert_eq!(payload, b"abc");
    }
    assert_eq!(
        LARGE_ALLOCATIONS.get(),
        1,
        "ready reads must reuse the open-time allocation"
    );
}
