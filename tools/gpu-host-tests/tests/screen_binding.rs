extern crate self as libbreenix;
extern crate self as std;
extern crate std as host_std;

pub use host_std::*;

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::OnceLock;

// Include the full suite module. Its other suite-facing entry points are
// exercised by their own callers and have no callers in this fixture.
#[allow(dead_code)]
#[path = "../../../libs/libbreenix/src/suite_screen.rs"]
mod screen;

static RECORD_NAMES: OnceLock<(String, String)> = OnceLock::new();
static JUDGED_PATH: OnceLock<String> = OnceLock::new();
static BOUND: AtomicU64 = AtomicU64::new(10);
static READBACKS: AtomicU64 = AtomicU64::new(0);

pub mod gpu {
    pub use gpu_abi as abi;
    use gpu_abi::{record, Caps, Mode, Modes, Plain};

    pub fn caps() -> (i64, Caps) {
        (
            0,
            Caps {
                backend: abi::backend::GK208,
                ..Caps::ZERO
            },
        )
    }

    pub fn modes() -> (i64, Modes) {
        (
            0,
            Modes {
                binding_known: 1,
                console_resource: 10,
                scanout_resource: crate::BOUND.load(crate::Relaxed),
                ..Modes::ZERO
            },
        )
    }

    pub fn current_mode() -> Result<Mode, i64> {
        Ok(Mode {
            width: 2,
            height: 1,
            scale: 1,
            reserved: 0,
        })
    }

    pub fn readback(
        _: u64,
        rect: [u32; 4],
        _: &mut [u8],
        _: u32,
        row: &mut [u8; record::SIZE],
    ) -> i64 {
        assert_eq!(rect, [0, 0, 1, 1]);
        let call = crate::READBACKS.fetch_add(1, crate::Relaxed);
        // The first sample identifies the runner. A later one identifies the
        // saved, case-owned frame if the reuse path is reached.
        let resource = if call == 0 { 20 } else { 30 };
        *row = crate::observation(resource);
        0
    }
}

pub mod memory {
    use std::alloc::{alloc_zeroed, dealloc, Layout};
    pub const PROT_READ: i32 = 1;
    pub const PROT_WRITE: i32 = 2;
    pub const MAP_SHARED: i32 = 1;
    pub const MAP_ANONYMOUS: i32 = 32;

    pub fn mmap(_: *mut u8, bytes: usize, _: i32, _: i32, _: i32, _: u64) -> Result<*mut u8, ()> {
        let layout = Layout::from_size_align(bytes, 4096).unwrap();
        // The matching munmap receives the same length and alignment.
        let ptr = unsafe { alloc_zeroed(layout) };
        if ptr.is_null() {
            Err(())
        } else {
            Ok(ptr)
        }
    }

    pub fn munmap(ptr: *mut u8, bytes: usize) -> Result<(), ()> {
        // Called on a live pointer from mmap above before the mapping is discarded.
        unsafe {
            dealloc(ptr, Layout::from_size_align(bytes, 4096).unwrap());
        }
        Ok(())
    }
}

pub mod process {
    pub struct Pid;
    impl Pid {
        pub fn raw(self) -> i32 {
            7
        }
    }
    pub fn getpid() -> Result<Pid, ()> {
        Ok(Pid)
    }
}

pub mod suite_stage {
    pub fn case_takes_display(_: &str) -> bool {
        true
    }
}

pub mod window {
    pub use breengel_abi as abi;
}

pub mod fs {
    pub use host_std::fs::{create_dir, read, remove_dir_all, remove_file, write, File};
    use host_std::{fs, io, path::Path};

    fn allowed(path: &Path) -> io::Result<()> {
        if path.parent() == Path::new(crate::judged_path()).parent() {
            Ok(())
        } else {
            Err(io::ErrorKind::NotFound.into())
        }
    }

    pub fn metadata(path: impl AsRef<Path>) -> io::Result<fs::Metadata> {
        allowed(path.as_ref())?;
        fs::metadata(path)
    }

    pub fn read_to_string(path: impl AsRef<Path>) -> io::Result<String> {
        allowed(path.as_ref())?;
        fs::read_to_string(path)
    }

    pub struct OpenOptions(fs::OpenOptions);
    impl OpenOptions {
        pub fn new() -> Self {
            Self(fs::OpenOptions::new())
        }
        pub fn write(&mut self, enabled: bool) -> &mut Self {
            self.0.write(enabled);
            self
        }
        pub fn create(&mut self, enabled: bool) -> &mut Self {
            self.0.create(enabled);
            self
        }
        pub fn append(&mut self, enabled: bool) -> &mut Self {
            self.0.append(enabled);
            self
        }
        pub fn open(&self, path: impl AsRef<Path>) -> io::Result<File> {
            allowed(path.as_ref())?;
            self.0.open(path)
        }
    }
}

pub mod test_control {
    pub fn fired(_: u32) -> Result<u64, i32> {
        panic!("screen proof is disabled")
    }
    pub fn arm(_: u32, _: u64, _: u64) -> Result<(), i32> {
        panic!("screen proof is disabled")
    }
    pub fn disarm_all() -> Result<(), i32> {
        panic!("screen proof is disabled")
    }
}

#[path = "../../../libs/libbreenix/src/suite_perturb.rs"]
mod perturb;

pub mod sequence {
    pub fn read(_: &str) -> Option<(Vec<String>, usize)> {
        None
    }
}

pub mod evidence {
    pub const MAX_TOTAL: usize = 64 << 20;
    pub struct Route {
        pub path: String,
    }
    pub struct Upload;
    impl Upload {
        pub fn new(_: &str, _: Result<Option<Route>, String>) -> Self {
            panic!("upload outside binding test")
        }
        pub fn set_bound(&mut self, _: usize, _: fn(usize) -> Result<(), String>) {
            panic!("upload outside binding test")
        }
    }
}

pub mod screen_upload {
    use super::evidence::{Route, Upload};
    use std::path::Path;
    pub fn queue(_: &Path, _: &str, _: &screen_capture::Record<'_>) -> Result<(), String> {
        panic!("pixel capture outside binding test")
    }
    pub fn flush(
        _: &Path,
        _: &mut Upload,
        _: impl FnMut(&Route, &str, &[u8], [u8; 32]) -> Result<(), String>,
    ) -> Vec<String> {
        panic!("upload outside binding test")
    }
}

pub struct Budget;
impl Budget {
    pub fn limit(&self) -> usize {
        panic!("upload outside binding test")
    }
}
pub fn native_evidence_budget() -> Result<&'static Budget, String> {
    panic!("upload outside binding test")
}
pub fn evidence_check(_: usize) -> Result<(), String> {
    panic!("upload outside binding test")
}
pub fn evidence_route(_: &str, _: bool) -> Result<Option<evidence::Route>, String> {
    panic!("upload outside binding test")
}
pub fn evidence_transfer(
    _: &evidence::Route,
    _: &str,
    _: &[u8],
    _: [u8; 32],
) -> Result<(), String> {
    panic!("upload outside binding test")
}
pub fn upload_diagnostic(_: &str, _: &str, _: &[u8]) -> Result<String, String> {
    panic!("upload outside binding test")
}

#[derive(Debug)]
pub enum CaseError {
    Fail(String),
}
pub type CaseResult = Result<(), CaseError>;
pub fn check(ok: bool, message: &str) -> CaseResult {
    if ok {
        Ok(())
    } else {
        Err(CaseError::Fail(message.into()))
    }
}
fn running_case() -> Option<&'static str> {
    Some("draw/one")
}
fn judged_path() -> &'static str {
    JUDGED_PATH.get().unwrap()
}
fn monotonic_ns() -> Option<i128> {
    Some(1_000_000)
}

fn observation(resource: u64) -> [u8; gpu_abi::record::SIZE] {
    use gpu_abi::record as r;
    let mut row = [0; r::SIZE];
    for (at, word) in [
        (r::VERSION_OFF, r::VERSION),
        (r::SIZE_OFF, r::SIZE as u32),
        (r::FLAGS, 1),
        (r::BACKEND, gpu_abi::backend::GK208),
        (r::WIDTH, 2),
        (r::HEIGHT, 1),
        (r::TARGET_WIDTH, 2),
        (r::TARGET_HEIGHT, 1),
    ] {
        row[at..at + 4].copy_from_slice(&word.to_le_bytes());
    }
    for (at, word) in [
        (r::CONTEXT, 99),
        (r::RESOURCE, resource),
        (r::PRESENT_FENCE, 11),
    ] {
        row[at..at + 8].copy_from_slice(&word.to_le_bytes());
    }
    row
}

#[test]
fn runner_and_console_bindings_cannot_publish_a_saved_picture() {
    let directory =
        std::env::temp_dir().join(format!("breenix-screen-binding-{}", host_std::process::id()));
    std::fs::create_dir(&directory).unwrap();
    struct Cleanup<'a>(&'a Path);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            std::fs::remove_dir_all(self.0).unwrap();
        }
    }
    let _cleanup = Cleanup(&directory);
    JUDGED_PATH
        .set(directory.join("case").to_str().unwrap().into())
        .unwrap();
    RECORD_NAMES
        .set(("SUITE gpu ".into(), String::new()))
        .unwrap();
    let _clock = screen::begin("gpu", "pipelines/copy");
    screen::enter_case();
    screen::judged_readback(&[0, 1, 2, 255, 3, 4, 5, 255], &observation(30));
    for (binding, name) in [(0, "unknown"), (10, "console"), (20, "runner")] {
        BOUND.store(binding, Relaxed);
        screen::checkpoint(name).unwrap();
        assert_eq!(
            READBACKS.load(Relaxed),
            1,
            "non-case binding reached the reuse probe"
        );
    }
    // The saved picture remains available once the case-owned binding is visible.
    BOUND.store(30, Relaxed);
    screen::checkpoint("owned").unwrap();
    assert_eq!(READBACKS.load(Relaxed), 2);
    BOUND.store(20, Relaxed);
    screen::finish();
    let lines = screen::collect("gpu", "draw/one");
    assert_eq!(lines.len(), 4);
    for (line, name) in lines.iter().zip(["unknown", "console", "runner"]) {
        assert_eq!(
            *line,
            format!("SUITE gpu SCREEN draw/one {name} error=no-case-scanout")
        );
    }
    assert!(lines[3].starts_with("SUITE gpu SCREEN draw/one owned sha256="));
}
