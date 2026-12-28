//! Device cursor and audit tests. Seek constants follow Rust libc on Linux.
extern crate alloc;
use std::sync::{atomic::AtomicU64, Arc};

#[path = "../../../kernel/src/syscall/errno.rs"]
pub mod errno;
mod syscall {
    pub use crate::errno;
    pub mod fs {
        pub const SEEK_SET: i32 = 0;
        pub const SEEK_END: i32 = 2;
    }
}

// Exercise audit validation and publication through the real ring.
#[path = "../../../kernel/src/log_buffer/records.rs"]
pub mod records;
fn micros() -> u64 {
    123
}
fn privileged() -> bool {
    false
}
fn wake_readers() {}
fn wait_read(_: impl Fn() -> bool) -> Result<(), u64> {
    unreachable!()
}
fn copy_out(_: u64, _: &[u8]) -> Result<(), u64> {
    unreachable!()
}
static AUDITS: AtomicU64 = AtomicU64::new(0);
static SCREEN: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
pub fn console_audit(line: &str) {
    SCREEN.lock().unwrap().push(line.to_owned());
}
fn audit(line: &str) {
    assert_eq!(line, "<13>login");
    AUDITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

// Deterministic record API fixture. Sequence 4 was overwritten, 5 and 6 remain.
mod log_buffer {
    use crate::errno::*;
    pub use crate::records::write_user;
    std::thread_local! {
        pub static WAKES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }
    pub fn wake_readers() {
        WAKES.set(WAKES.get() + 1);
    }
    pub fn oldest_cursor() -> u64 {
        5
    }
    pub fn end_cursor() -> u64 {
        7
    }
    pub fn clear_cursor() -> u64 {
        6
    }
    pub fn record_ready(seq: u64) -> bool {
        seq < end_cursor()
    }
    pub fn read_record(seq: &mut u64, dst: &mut [u8]) -> Result<usize, i32> {
        if *seq < oldest_cursor() {
            *seq = oldest_cursor();
            return Err(EPIPE);
        }
        if !record_ready(*seq) {
            return Err(EAGAIN);
        }
        *dst.first_mut().ok_or(EINVAL)? = *seq as u8;
        *seq += 1;
        Ok(1)
    }
}

#[path = "../../../kernel/src/fs/devfs/kmsg.rs"]
mod kmsg;

fn open() -> Arc<AtomicU64> {
    let cursor = Arc::new(AtomicU64::new(0));
    kmsg::open(&cursor);
    cursor
}

/// A seek through one descriptor may give another's wait something to read.
#[test]
fn a_seek_wakes_the_readers() {
    let fd = open();
    let mut wakes = log_buffer::WAKES.get();
    for (offset, whence, woken) in [(0, 2, 1), (0, 0, 1), (0, 3, 1), (1, 0, 0), (0, 9, 0)] {
        assert_eq!(kmsg::seek(&fd, offset, whence).is_ok(), woken == 1);
        wakes += woken;
        assert_eq!(log_buffer::WAKES.get(), wakes);
    }
}

#[test]
fn open_dup_read_poll_seek() {
    let fd = open();
    let dup = fd.clone();
    let independent = open();
    let mut buf = [0];
    assert!(kmsg::ready(&fd));
    assert_eq!(kmsg::read(&fd, &mut []), Err(errno::EINVAL));
    assert_eq!(kmsg::read(&fd, &mut buf), Ok(1));
    assert_eq!(buf, [5]);
    assert_eq!(kmsg::read(&dup, &mut buf), Ok(1));
    assert_eq!(buf, [6]);
    assert!(!kmsg::ready(&fd));
    assert_eq!(kmsg::read(&fd, &mut buf), Err(errno::EAGAIN));
    assert_eq!(kmsg::read(&independent, &mut buf), Ok(1));
    assert_eq!(buf, [5]);
    assert_eq!(kmsg::seek(&dup, 0, 0), Ok(0));
    assert_eq!(kmsg::seek(&fd, 0, 1), Err(errno::EINVAL));
    assert_eq!(kmsg::seek(&fd, 1, 2), Err(errno::ESPIPE));
    assert_eq!(kmsg::read(&fd, &mut buf), Ok(1));
    assert_eq!(buf, [5]);
    assert_eq!(kmsg::seek(&fd, 0, 2), Ok(0));
    assert!(!kmsg::ready(&dup));
    assert_eq!(kmsg::seek(&fd, 0, 3), Ok(0));
    assert_eq!(kmsg::read(&dup, &mut buf), Ok(1));
    assert_eq!(buf, [6]);
}

#[test]
fn empty_read_waits_only_in_blocking_mode() {
    let fd = open();
    kmsg::seek(&fd, 0, 2).unwrap();
    let mut buf = [0];
    assert_eq!(
        kmsg::read_with_status(&fd, &mut buf, true, || panic!()),
        Err(errno::EAGAIN as u64)
    );
    assert_eq!(
        kmsg::read_with_status(&fd, &mut buf, false, || Err(errno::EINTR as u64)),
        Err(errno::EINTR as u64)
    );
    assert_eq!(
        kmsg::read_with_status(&fd, &mut buf, false, || {
            kmsg::open(&fd);
            Ok(())
        }),
        Ok(1)
    );
    assert_eq!(buf, [5]);
}

#[test]
fn overrun_is_reported_once() {
    let fd = AtomicU64::new(4);
    assert!(kmsg::ready(&fd));
    let mut buf = [0];
    assert_eq!(kmsg::read(&fd, &mut buf), Err(errno::EPIPE));
    assert_eq!(kmsg::read(&fd, &mut buf), Ok(1));
    assert_eq!(buf, [5]);
}

#[test]
fn audit_boundary() {
    assert_eq!(kmsg::MODE, 0o200);
    assert_eq!(kmsg::write(b"<13>login\n"), Ok(10));
    for bad in [&b"bad\ninjection"[..], b"\xff", b"\0", &[b'a'; 1025]] {
        assert_eq!(kmsg::write(bad), Err(errno::EINVAL));
    }
    assert_eq!(AUDITS.load(std::sync::atomic::Ordering::Relaxed), 1);
    assert_eq!(records::end_cursor(), 1);
    let mut buf = [0; 64];
    let mut cursor = records::oldest_cursor();
    let n = records::read_record(&mut cursor, &mut buf).unwrap();
    assert_eq!(&buf[..n], b"13,0,123,-;login\n");
    assert_eq!(*SCREEN.lock().unwrap(), ["<13>login"]);
    records::set_printk([5, 4, 1, 7]);
    assert_eq!(kmsg::write(b"<13>login\n"), Ok(10));
    assert_eq!(AUDITS.load(std::sync::atomic::Ordering::Relaxed), 2);
    assert_eq!(*SCREEN.lock().unwrap(), ["<13>login"]);
}
