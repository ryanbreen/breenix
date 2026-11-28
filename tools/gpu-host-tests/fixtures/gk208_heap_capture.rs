extern crate self as libbreenix;
extern crate self as std;
extern crate std as host_std;

pub use host_std::{fmt, io, str, sync};

pub mod gpu {
    pub use gpu_abi as abi;
}

pub mod time {
    pub use host_std::time::Duration;
    #[derive(Clone, Copy)]
    pub struct Instant;

    impl Instant {
        pub fn now() -> Self {
            Self
        }
        pub fn duration_since(&self, _: Self) -> Duration {
            Duration::ZERO
        }
    }
}

pub mod fs {
    use gpu_abi::heap_trace as wire;
    use host_std::io::Cursor;

    pub struct File;

    impl File {
        pub fn open(path: &str) -> host_std::io::Result<Cursor<Vec<u8>>> {
            assert_eq!(path, "/proc/gt710-case-heap");
            let values = (0..wire::WORDS).map(|i| if i == 0 { 1 } else { i as u64 * 123_456_789 });
            let scanout = (0..wire::scanout::WORDS).map(|i| u64::from(i == 0));
            Ok(Cursor::new(
                values.chain(scanout).flat_map(u64::to_le_bytes).collect(),
            ))
        }
    }
}

#[path = "../../../userspace/programs/src/gt710_heap.rs"]
mod heap;

fn main() {
    use io::Write;

    heap::prepare(1).unwrap();
    heap::boundary(0, 1, "");
    heap::boundary(1, 1, "performance/coverage-throughput");
    io::stdout().write_all(&heap::encode().unwrap()).unwrap();
}
