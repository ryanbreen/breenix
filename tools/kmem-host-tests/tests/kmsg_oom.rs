//! Exercise the kernel ring with a deterministic allocator refusal.
extern crate alloc;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::process::Command;

// The refusal reaches the snapshot paths; the screens' `copy_tail` and the
// debug capture entry points are exercised in tests/kernel_log_snapshot.rs.
#[allow(dead_code)]
#[path = "../../../kernel/src/log_buffer.rs"]
mod log_buffer;

#[cfg(target_arch = "x86_64")]
mod boot_ribbon {
    pub fn byte(_: u8) {}
}

#[cfg(target_arch = "x86_64")]
mod serial_writer {
    pub enum Writer {
        Kernel,
        Tty,
        Console,
        Evidence,
    }
}

struct RefuseOnce;
thread_local! { static REFUSE: Cell<bool> = const { Cell::new(false) }; }

unsafe impl GlobalAlloc for RefuseOnce {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if REFUSE.with(|flag| flag.replace(false)) {
            std::ptr::null_mut()
        } else {
            System.alloc(layout)
        }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        System.dealloc(pointer, layout);
    }
}

#[global_allocator]
static ALLOCATOR: RefuseOnce = RefuseOnce;

// The red check also builds with the original String-returning reader.
trait Snapshot {
    fn outcome(self) -> Option<String>;
}

impl Snapshot for String {
    fn outcome(self) -> Option<String> {
        Some(self)
    }
}

impl<E> Snapshot for Result<String, E> {
    fn outcome(self) -> Option<String> {
        self.ok()
    }
}

#[test]
fn refused_read_preserves_the_log() {
    if std::env::var_os("BREENIX_KMSG_OOM_CHILD").is_none() {
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "refused_read_preserves_the_log", "--nocapture"])
            .env("BREENIX_KMSG_OOM_CHILD", "1")
            .output()
            .unwrap();
        assert!(
            child.status.success(),
            "child failed: {}",
            String::from_utf8_lossy(&child.stderr)
        );
        return;
    }

    log_buffer::init();
    #[cfg(target_arch = "x86_64")]
    {
        use serial_writer::Writer;
        for writer in [
            Writer::Kernel,
            Writer::Tty,
            Writer::Console,
            Writer::Evidence,
        ] {
            log_buffer::capture_serial_output(writer, &[]);
        }
    }
    log_buffer::capture_fmt(format_args!("before "));
    log_buffer::capture_bytes(b"\xff after\n");
    let sequence = log_buffer::sequenced_snapshot().outcome().unwrap();

    REFUSE.with(|flag| flag.set(true));
    assert!(log_buffer::read_all().outcome().is_none());
    assert_eq!(
        log_buffer::sequenced_snapshot().outcome().unwrap(),
        sequence
    );
    assert_eq!(
        log_buffer::read_all().outcome().unwrap(),
        "before \u{fffd} after\n"
    );

    REFUSE.with(|flag| flag.set(true));
    assert!(log_buffer::sequenced_snapshot().outcome().is_none());
    assert_eq!(
        log_buffer::sequenced_snapshot().outcome().unwrap(),
        sequence
    );
}
