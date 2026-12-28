//! Drive the hosted libc's logging calls at the file and formatting boundaries.
#![feature(c_variadic)]

#[path = "../libs/libbreenix-libc/src/syslog.rs"]
mod syslog;

use core::ffi::{CStr, VaList};
use std::cell::{Cell, RefCell};
use std::sync::Mutex;

static SERIAL: Mutex<()> = Mutex::new(());

#[derive(Debug, PartialEq)]
enum Event {
    Connect(i32),
    Send(i32, Vec<u8>),
    /// Without a wait for room.
    SendNow(i32, Vec<u8>),
    Open(&'static str),
    Write(i32, Vec<u8>),
    Close(i32),
}

thread_local! {
    static EVENTS: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
    static ERRNO: Cell<i32> = const { Cell::new(0) };
    static REJECT_LOG: Cell<bool> = const { Cell::new(false) };
    /// The system log's socket, a new one each time that syslogd starts, or none.
    static SYSLOGD: Cell<Option<i32>> = const { Cell::new(Some(20)) };
    /// syslogd does not read.
    static FULL: Cell<bool> = const { Cell::new(false) };
    /// The descriptor that is another file now.
    static REUSED: Cell<Option<i32>> = const { Cell::new(None) };
}

fn file_identity(fd: i32) -> Option<(u64, u64)> {
    (fd >= 0).then(|| (if REUSED.get() == Some(fd) { 1 } else { 5 }, fd as u64))
}

fn connect_datagram(path: &[u8]) -> i32 {
    assert_eq!(path, b"/dev/log");
    let fd = SYSLOGD.get().unwrap_or(-1);
    EVENTS.with_borrow_mut(|events| events.push(Event::Connect(fd)));
    fd
}

fn send_datagram(fd: i32, data: &[u8], wait: bool) -> Result<(), i32> {
    assert_ne!(REUSED.get(), Some(fd), "a message went into another file");
    let event = if wait { Event::Send } else { Event::SendNow };
    EVENTS.with_borrow_mut(|events| events.push(event(fd, data.to_vec())));
    match SYSLOGD.get() {
        Some(own) if own == fd => if FULL.get() { Err(11) } else { Ok(()) },
        _ => Err(111),
    }
}

mod locale {
    pub mod calendar {
        #[derive(Default)]
        pub struct Tm {
            pub mon: i32,
            pub mday: i32,
            pub hour: i32,
            pub min: i32,
            pub sec: i32,
        }
        pub unsafe fn time(_: *mut i64) -> i64 {
            1_000
        }
        pub unsafe fn localtime_r(t: *const i64, out: *mut Tm) -> *mut Tm {
            assert_eq!(unsafe { *t }, 1_000);
            unsafe { out.write(Tm { mon: 11, mday: 8, hour: 4, min: 5, sec: 59 }) };
            out
        }
    }
}

fn events() -> Vec<Event> {
    EVENTS.take()
}

fn getpid() -> i32 {
    77
}

unsafe fn open(path: *const u8, flags: i32, mode: u32) -> i32 {
    assert_eq!(flags, 0o2004401); // O_CLOEXEC | O_NONBLOCK | O_NOCTTY | O_WRONLY
    assert_eq!(mode, 0);
    let path = unsafe { CStr::from_ptr(path.cast()) };
    match path.to_bytes() {
        b"/dev/kmsg" => {
            EVENTS.with_borrow_mut(|events| events.push(Event::Open("/dev/kmsg")));
            if REJECT_LOG.get() {
                ERRNO.set(13);
                -1
            } else {
                11
            }
        }
        b"/dev/console" => {
            EVENTS.with_borrow_mut(|events| events.push(Event::Open("/dev/console")));
            12
        }
        _ => panic!("unexpected log path {path:?}"),
    }
}

unsafe fn write(fd: i32, data: *const u8, len: usize) -> isize {
    let record = unsafe { core::slice::from_raw_parts(data, len) };
    EVENTS.with_borrow_mut(|events| events.push(Event::Write(fd, record.to_vec())));
    len as isize
}

fn close(fd: i32) -> i32 {
    assert_ne!(REUSED.get(), Some(fd), "another file was closed");
    EVENTS.with_borrow_mut(|events| events.push(Event::Close(fd)));
    0
}

mod pthread {
    pub fn errno() -> i32 {
        super::ERRNO.get()
    }
    pub fn set_errno(error: i32) {
        super::ERRNO.set(error);
    }
    pub struct RecursiveLock;
    impl RecursiveLock {
        pub const fn new() -> Self {
            Self
        }
        pub fn lock(&self) {}
        pub fn unlock(&self) {}
    }
}

mod string {
    pub unsafe fn strerror_r(errno: i32, out: *mut u8, room: usize) -> i32 {
        assert_eq!(errno, 2);
        let bytes = b"missing 100%\0";
        assert!(room >= bytes.len());
        unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), out, bytes.len()) };
        0
    }
}

mod stdio {
    pub mod format {
        pub unsafe fn vsnprintf(out: *mut u8, room: usize, fmt: *const u8,
                                mut args: super::super::VaList<'_, '_>) -> i32 {
            let format = unsafe { super::super::CStr::from_ptr(fmt.cast()) };
            let body: &[u8] = match format.to_bytes() {
                b"value=%d, missing 100%%, %%m" => {
                    assert_eq!(unsafe { args.arg::<i32>() }, 17);
                    b"value=17, missing 100%, %m"
                }
                b"fallback" => b"fallback",
                b"long" => &[b'x'; 1000],
                _ => panic!("unexpected expanded log format {format:?}"),
            };
            assert!(room > body.len());
            unsafe {
                core::ptr::copy_nonoverlapping(body.as_ptr(), out, body.len());
                out.add(body.len()).write(0);
            }
            body.len() as i32
        }
    }
}

#[test]
fn openlog_opens_immediately_only_for_ndelay() {
    let _serial = SERIAL.lock().unwrap();
    syslog::closelog();
    unsafe { syslog::openlog(c"deferred".as_ptr(), 4, 8) };
    assert!(events().is_empty());
    unsafe { syslog::openlog(c"immediate".as_ptr(), 8, 8) };
    assert_eq!(events(), [Event::Connect(20)]);
    syslog::closelog();
}

#[test]
fn closelog_releases_the_logging_descriptor_once() {
    let _serial = SERIAL.lock().unwrap();
    unsafe { syslog::openlog(c"test".as_ptr(), 8, 8) };
    assert_eq!(events(), [Event::Connect(20)]);
    syslog::closelog();
    syslog::closelog();
    assert_eq!(events(), [Event::Close(20)]);
}

#[test]
fn syslog_writes_a_tagged_message_and_uses_the_requested_console_fallback() {
    let _serial = SERIAL.lock().unwrap();
    ERRNO.set(2);
    unsafe {
        syslog::openlog(c"cargo".as_ptr(), 1 | 2, 16 << 3);
        syslog::syslog(3, c"value=%d, %m, %%m".as_ptr(), 17i32);
    }
    let sent = |fd| Event::Send(fd, b"<131>Dec  8 04:05:59 cargo[77]: value=17, missing 100%, %m".to_vec());
    assert_eq!(events(), [Event::Connect(20), sent(20)]);

    // A new syslogd has a new socket, and the message is not lost.
    SYSLOGD.set(Some(21));
    unsafe { syslog::syslog(3, c"value=%d, %m, %%m".as_ptr(), 17i32) };
    assert_eq!(events(), [sent(20), Event::Close(20), Event::Connect(21), sent(21)]);
    syslog::closelog();
    assert_eq!(events(), [Event::Close(21)]);

    // While none runs, the kernel log has the message, with a time of its own.
    SYSLOGD.set(None);
    unsafe { syslog::syslog(3, c"value=%d, %m, %%m".as_ptr(), 17i32) };
    assert_eq!(events(), [
        Event::Connect(-1),
        Event::Open("/dev/kmsg"),
        Event::Write(11, b"<131>cargo[77]: value=17, missing 100%, %m\n".to_vec()),
        Event::Close(11),
    ]);

    REJECT_LOG.set(true);
    unsafe {
        syslog::openlog(c"cargo".as_ptr(), 2, 8);
        syslog::syslog((16 << 3) | 4, c"fallback".as_ptr());
    }
    assert_eq!(events(), [
        Event::Connect(-1),
        Event::Open("/dev/kmsg"),
        Event::Open("/dev/console"),
        Event::Write(12, b"<132>cargo: fallback\n".to_vec()),
        Event::Close(12),
    ]);
    assert_eq!(ERRNO.get(), 2);
    syslog::closelog();
}

#[test]
fn a_syslogd_that_does_not_read_holds_up_one_message() {
    let _serial = SERIAL.lock().unwrap();
    unsafe { syslog::openlog(c"stuck".as_ptr(), 0, 8) };
    let say = || unsafe { syslog::syslog(6, c"fallback".as_ptr()) };
    let sent = || b"<14>Dec  8 04:05:59 stuck: fallback".to_vec();
    let kernel = || [
        Event::Open("/dev/kmsg"),
        Event::Write(11, b"<14>stuck: fallback\n".to_vec()),
        Event::Close(11),
    ];
    FULL.set(true);
    say();
    assert_eq!(events()[..2], [Event::Connect(20), Event::Send(20, sent())]);
    say();
    let mut expected = vec![Event::SendNow(20, sent())];
    expected.extend(kernel());
    assert_eq!(events(), expected);
    // It reads again.
    FULL.set(false);
    say();
    say();
    assert_eq!(events(), [Event::SendNow(20, sent()), Event::Send(20, sent())]);
    syslog::closelog();
}

#[test]
fn a_descriptor_that_the_program_closed_and_used_again_is_left_alone() {
    let _serial = SERIAL.lock().unwrap();
    unsafe { syslog::openlog(c"daemon".as_ptr(), 8, 8) };
    assert_eq!(events(), [Event::Connect(20)]);
    REUSED.set(Some(20));
    SYSLOGD.set(Some(21));
    unsafe { syslog::syslog(6, c"fallback".as_ptr()) };
    assert_eq!(events(), [Event::Connect(21), Event::Send(21, b"<14>Dec  8 04:05:59 daemon: fallback".to_vec())]);
    REUSED.set(Some(21));
    syslog::closelog();
    assert!(events().is_empty());
}

#[test]
fn the_kernel_log_has_all_of_a_message_that_fits_its_record() {
    let _serial = SERIAL.lock().unwrap();
    SYSLOGD.set(None);
    unsafe {
        syslog::openlog(c"syslog".as_ptr(), 0, 8);
        syslog::syslog(6, c"long".as_ptr());
    }
    let record = [&b"<14>syslog: "[..], &[b'x'; 1000], b"\n"].concat();
    assert_eq!(events()[2], Event::Write(11, record));
}
