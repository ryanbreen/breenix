static WIRE: HostMutex<Vec<u8>> = HostMutex::new(Vec::new());
static CAPTURE: HostMutex<Vec<u8>> = HostMutex::new(Vec::new());
static CONSOLE: HostMutex<Vec<u8>> = HostMutex::new(Vec::new());
static QUEUED: HostMutex<Vec<u8>> = HostMutex::new(Vec::new());
static DRAINS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
use serial_writer::Writer;
mod graphics {
    pub mod boot_ribbon {
        pub fn byte(b: u8) {
            crate::CAPTURE.lock().unwrap().push(b);
        }
    }
}
extern crate self as spin;
pub struct MutexStub<T>(std::sync::Mutex<T>);
impl<T> MutexStub<T> {
    pub const fn new(value: T) -> Self {
        Self(std::sync::Mutex::new(value))
    }
    pub fn lock(&self) -> std::sync::MutexGuard<'_, T> {
        self.0.lock().unwrap()
    }
    pub fn try_lock(&self) -> Option<std::sync::MutexGuard<'_, T>> {
        self.0.try_lock().ok()
    }
}
use std::sync::Mutex as HostMutex;
pub type Mutex<T> = MutexStub<T>;

// Unused terminal operations are linked into the production writer. The fixture
// only drives its framing and the injected serial byte sink.
#[path = "../../kernel/src/serial_producer.rs"]
mod producer;
#[allow(dead_code)]
#[path = "../../kernel/src/serial_writer.rs"]
mod serial_writer;

fn arch_without_interrupts<T>(f: impl FnOnce() -> T) -> T {
    f()
}
mod per_cpu {
    pub fn preemption_hold() {}
    pub fn preemption_release() {}
}
mod task {
    pub mod scheduler {
        pub fn current_thread_id() -> Option<u64> {
            None
        }
    }
}
mod time {
    pub fn get_monotonic_time() -> u64 {
        0
    }
}

extern crate self as gpu_abi;
#[path = "../../libs/gpu-abi/src/screen.rs"]
pub mod screen;

mod screen_capture {
    pub const REQUEST_MAGIC: &[u8] = b"SCREEN01";
    pub fn write(_: &[u8]) -> Result<usize, i32> {
        panic!("unexpected screen capture request")
    }
}
static READS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static ROOT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
static SUITE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
mod gpu {
    pub fn observe_screen(_: crate::gpu_abi::screen::Request) -> Result<(), i64> {
        super::READS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }
    pub fn observe_screen_crc(_: crate::gpu_abi::screen::CrcRequest) -> Result<(), i64> {
        panic!("unexpected CRC request")
    }
}
mod test_control {
    pub fn enabled() -> bool {
        super::SUITE.load(std::sync::atomic::Ordering::Relaxed)
    }
}
mod window {
    pub struct Caller;
    impl Caller {
        pub fn current() -> Result<Self, i32> {
            Ok(Self)
        }
        pub fn is_root(&self) -> bool {
            super::ROOT.load(std::sync::atomic::Ordering::Relaxed)
        }
    }
}
mod serial {
    pub use crate::serial_writer::Writer;
    pub fn drain_output() {
        super::DRAINS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let bytes = std::mem::take(&mut *super::QUEUED.lock().unwrap());
        super::WIRE.lock().unwrap().extend_from_slice(&bytes);
    }
    pub fn write_terminal_emergency(_: &[u8]) {
        panic!("unexpected emergency output")
    }
    pub fn write_bytes_atomic(w: Writer, b: &[u8]) {
        let lead = super::serial_writer::lead(w, b);
        for &v in lead.iter().chain(b) {
            super::QUEUED.lock().unwrap().push(v);
            super::producer::wrote(w, v);
        }
    }
}
include!("../../kernel/src/fs/devfs/screen_evidence.rs");
mod suite_screen {
    mod std {
        pub use ::std::format;
        pub use ::std::io;
        pub mod fs {
            pub struct OpenOptions;
            impl OpenOptions {
                pub fn new() -> Self {
                    Self
                }
                pub fn write(&mut self, write: bool) -> &mut Self {
                    assert!(write);
                    self
                }
                pub fn open(&self, path: &str) -> ::std::io::Result<Sink> {
                    assert_eq!(path, "/dev/screen-evidence");
                    Ok(Sink)
                }
            }
            pub struct Sink;
            impl ::std::io::Write for Sink {
                fn write(&mut self, bytes: &[u8]) -> ::std::io::Result<usize> {
                    Ok(crate::screen_evidence_write(bytes).unwrap())
                }
                fn flush(&mut self) -> ::std::io::Result<()> {
                    unreachable!()
                }
            }
        }
    }
    include!("../../libs/libbreenix/src/suite_screen_emit.rs");
}
fn ordinary(w: Writer, b: &[u8]) {
    CONSOLE.lock().unwrap().extend_from_slice(b);
    serial::write_bytes_atomic(w, b);
}
fn run(on: bool) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    WIRE.lock().unwrap().clear();
    CAPTURE.lock().unwrap().clear();
    CONSOLE.lock().unwrap().clear();
    ordinary(Writer::Kernel, b"boot producer\n");
    ordinary(Writer::Tty, b"producer one\npartial");
    assert!(serial_writer::line_open());
    if on {
        suite_screen::emit("SUITE gpu SCREEN draw/one end error=readback-failed");
    }
    ordinary(Writer::Console, b"producer two\n");
    serial::drain_output();
    (
        CONSOLE.lock().unwrap().clone(),
        CAPTURE.lock().unwrap().clone(),
        WIRE.lock().unwrap().clone(),
    )
}
#[test]
fn isolation() {
    let off = run(false);
    let on = run(true);
    assert_eq!(off.0, on.0);
    assert_eq!(off.1, on.1);
    assert!(on.2.len() > off.2.len());
    WIRE.lock().unwrap().clear();
    QUEUED
        .lock()
        .unwrap()
        .extend_from_slice(b"\nSUITE gpu CASE draw/one PASS ms=1\n");
    let drains = DRAINS.load(std::sync::atomic::Ordering::Relaxed);
    suite_screen::emit("SUITE gpu SCREEN draw/one end error=readback-failed");
    assert_eq!(
        DRAINS.load(std::sync::atomic::Ordering::Relaxed),
        drains,
        "SCREEN must queue without waiting for UART or XON"
    );
    serial::drain_output();
    let wire = String::from_utf8(WIRE.lock().unwrap().clone()).unwrap();
    assert!(
        wire.find(" CASE ").unwrap() < wire.find(" SCREEN ").unwrap(),
        "SCREEN overtook queued CASE: {wire}"
    );
    let request = screen::Request {
        pixels: 0,
        len: 0,
        record: 0,
    }
    .encode();
    let wire = WIRE.lock().unwrap().len();
    assert_eq!(screen_evidence_write(&request), Ok(32));
    assert_eq!(
        WIRE.lock().unwrap().len(),
        wire,
        "binary requests cannot reach serial"
    );
    assert_eq!(screen_evidence_write(&request[..31]), Err(22));
    ROOT.store(false, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(screen_evidence_write(&request), Err(1));
    ROOT.store(true, std::sync::atomic::Ordering::Relaxed);
    SUITE.store(false, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(screen_evidence_write(&request), Err(38));
    assert_eq!(READS.load(std::sync::atomic::Ordering::Relaxed), 1);
}
