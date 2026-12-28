//! Drive the hosted libc's logging calls at the file and formatting boundaries.
#![feature(c_variadic)]

#[path = "../libs/libbreenix-libc/src/syslog.rs"]
mod syslog;

use core::ffi::{CStr, VaList};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq)]
enum File {
    /// One of the program's own.
    Program,
    Socket,
    /// Connected to the syslogd that was started as the nth.
    Log(u32),
    Kernel,
    Console,
}

#[derive(Debug, PartialEq)]
enum Event {
    Socket(i32),
    Connect(i32),
    /// No syslogd runs.
    Refused(i32),
    Send(i32, Vec<u8>),
    /// Without a wait for room.
    SendNow(i32, Vec<u8>),
    Identify(i32),
    Move(i32, i32),
    Open(&'static str, i32),
    Write(i32, Vec<u8>),
    Close(i32),
}

const STANDARD: [(i32, (File, u64)); 3] =
    [(0, (File::Program, 0)), (1, (File::Program, 1)), (2, (File::Program, 2))];

thread_local! {
    static EVENTS: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
    static ERRNO: Cell<i32> = const { Cell::new(0) };
    static REJECT_LOG: Cell<bool> = const { Cell::new(false) };
    /// The open descriptors, each with its file and that one's inode.
    static FILES: RefCell<BTreeMap<i32, (File, u64)>> = RefCell::new(BTreeMap::from(STANDARD));
    static INODES: Cell<u64> = const { Cell::new(100) };
    /// The syslogd that runs, or none.
    static SYSLOGD: Cell<Option<u32>> = const { Cell::new(Some(1)) };
    /// The program has no /dev/log since it called chroot(2).
    static CHROOTED: Cell<bool> = const { Cell::new(false) };
    /// syslogd does not read.
    static FULL: Cell<bool> = const { Cell::new(false) };
}

fn event(event: Event) {
    EVENTS.with_borrow_mut(|events| events.push(event));
}

fn events() -> Vec<Event> {
    EVENTS.take()
}

/// `file` at the lowest free number from `lowest` on.
fn place(file: (File, u64), lowest: i32) -> i32 {
    FILES.with_borrow_mut(|files| {
        let fd = (lowest..).find(|fd| !files.contains_key(fd)).unwrap();
        files.insert(fd, file);
        fd
    })
}

fn open_file(file: File) -> i32 {
    INODES.set(INODES.get() + 1);
    place((file, INODES.get()), 0)
}

fn file(fd: i32) -> File {
    FILES.with_borrow(|files| files[&fd].0)
}

fn open_files() -> Vec<(i32, File)> {
    FILES.with_borrow(|files| files.iter().map(|(&fd, &(file, _))| (fd, file)).collect())
}

/// The program closes `fd`.
fn program_closes(fd: i32) {
    FILES.with_borrow_mut(|files| files.remove(&fd)).unwrap();
}

/// Only the program's own files are open, each at its number.
fn assert_nothing_kept() {
    assert_eq!(open_files(), STANDARD.map(|(fd, (file, _))| (fd, file)));
}

fn file_identity(fd: i32) -> Option<(u64, u64)> {
    event(Event::Identify(fd));
    FILES.with_borrow(|files| files.get(&fd).map(|&(_, inode)| (5, inode)))
}

fn duplicate_from(fd: i32, lowest: i32) -> i32 {
    let moved = place(FILES.with_borrow(|files| files[&fd]), lowest);
    event(Event::Move(fd, moved));
    moved
}

fn datagram_socket() -> i32 {
    let fd = open_file(File::Socket);
    event(Event::Socket(fd));
    fd
}

fn connect_datagram(fd: i32, path: &[u8]) -> bool {
    assert_eq!(path, b"/dev/log");
    assert_eq!(file(fd), File::Socket);
    let Some(syslogd) = SYSLOGD.get().filter(|_| !CHROOTED.get()) else {
        event(Event::Refused(fd));
        return false;
    };
    event(Event::Connect(fd));
    FILES.with_borrow_mut(|files| files.get_mut(&fd).unwrap().0 = File::Log(syslogd));
    true
}

fn send_datagram(fd: i32, data: &[u8], wait: bool) -> Result<(), i32> {
    let File::Log(syslogd) = file(fd) else { panic!("a message went into another file") };
    event(if wait { Event::Send } else { Event::SendNow }(fd, data.to_vec()));
    match SYSLOGD.get() {
        Some(running) if running == syslogd => if FULL.get() { Err(11) } else { Ok(()) },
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

fn getpid() -> i32 {
    77
}

unsafe fn open(path: *const u8, flags: i32, mode: u32) -> i32 {
    assert_eq!(flags, 0o2004401); // O_CLOEXEC | O_NONBLOCK | O_NOCTTY | O_WRONLY
    assert_eq!(mode, 0);
    let path = unsafe { CStr::from_ptr(path.cast()) };
    let (name, file) = match path.to_bytes() {
        b"/dev/kmsg" if REJECT_LOG.get() => {
            ERRNO.set(13);
            return -1;
        }
        b"/dev/kmsg" => ("/dev/kmsg", File::Kernel),
        b"/dev/console" => ("/dev/console", File::Console),
        _ => panic!("unexpected log path {path:?}"),
    };
    let fd = open_file(file);
    event(Event::Open(name, fd));
    fd
}

unsafe fn write(fd: i32, data: *const u8, len: usize) -> isize {
    assert!(matches!(file(fd), File::Kernel | File::Console));
    let record = unsafe { core::slice::from_raw_parts(data, len) };
    event(Event::Write(fd, record.to_vec()));
    len as isize
}

fn close(fd: i32) -> i32 {
    let closed = FILES.with_borrow_mut(|files| files.remove(&fd));
    assert_ne!(closed.expect("a closed descriptor was closed").0, File::Program);
    event(Event::Close(fd));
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

/// The library's state is the process's, and a test has a thread: each starts as a new program does.
fn start(ident: &'static CStr, options: i32, facility: i32) -> std::sync::MutexGuard<'static, ()> {
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    syslog::closelog();
    unsafe { syslog::openlog(ident.as_ptr(), options, facility) };
    serial
}

fn say() {
    unsafe { syslog::syslog(6, c"fallback".as_ptr()) };
}

const NDELAY: i32 = 8;

#[test]
fn a_message_has_its_tag_and_a_socket_of_its_own_or_else_goes_to_the_devices() {
    let _serial = start(c"cargo", 1 | 2, 16 << 3);
    let say = || unsafe { syslog::syslog(3, c"value=%d, %m, %%m".as_ptr(), 17i32) };
    assert!(events().is_empty());
    ERRNO.set(2);
    say();
    assert_eq!(events(), [
        Event::Socket(3),
        Event::Connect(3),
        Event::Send(3, b"<131>Dec  8 04:05:59 cargo[77]: value=17, missing 100%, %m".to_vec()),
        Event::Close(3),
    ]);

    // While no syslogd runs, the kernel log has the message, with a time of its own.
    SYSLOGD.set(None);
    say();
    assert_eq!(events(), [
        Event::Socket(3),
        Event::Refused(3),
        Event::Close(3),
        Event::Open("/dev/kmsg", 3),
        Event::Write(3, b"<131>cargo[77]: value=17, missing 100%, %m\n".to_vec()),
        Event::Close(3),
    ]);

    REJECT_LOG.set(true);
    unsafe { syslog::syslog((17 << 3) | 4, c"fallback".as_ptr()) };
    assert_eq!(events()[3..], [
        Event::Open("/dev/console", 3),
        Event::Write(3, b"<140>cargo[77]: fallback\n".to_vec()),
        Event::Close(3),
    ]);
    assert_eq!(ERRNO.get(), 2);
    assert_nothing_kept();
}

#[test]
fn a_syslogd_that_does_not_read_holds_up_one_message() {
    let _serial = start(c"stuck", 0, 8);
    let sent = || b"<14>Dec  8 04:05:59 stuck: fallback".to_vec();
    let kernel = Event::Write(3, b"<14>stuck: fallback\n".to_vec());
    FULL.set(true);
    say();
    let first = events();
    assert_eq!((&first[2], &first[5]), (&Event::Send(3, sent()), &kernel));
    say();
    let next = events();
    assert_eq!((&next[2], &next[5]), (&Event::SendNow(3, sent()), &kernel));
    // It reads again.
    FULL.set(false);
    say();
    assert_eq!(events()[2..], [Event::SendNow(3, sent()), Event::Close(3)]);
    say();
    assert_eq!(events()[2..], [Event::Send(3, sent()), Event::Close(3)]);
    assert_nothing_kept();
}

#[test]
fn a_kept_descriptor_that_the_program_closed_and_used_again_is_left_alone() {
    let _serial = start(c"daemon", NDELAY, 8);
    assert_eq!(open_files()[3..], [(3, File::Log(1))]);
    program_closes(3);
    assert_eq!(open_file(File::Program), 3);
    say();
    assert_eq!(open_files()[3..], [(3, File::Program), (4, File::Log(1))]);
    program_closes(4);
    assert_eq!(open_file(File::Program), 4);
    syslog::closelog();
    assert_eq!(open_files()[3..], [(3, File::Program), (4, File::Program)]);
}

/// 0, 1, and 2 stay free for what the program opens there.
#[test]
fn a_program_without_stderr_gets_no_descriptor_of_the_library_there() {
    let _serial = start(c"daemon", 2, 8);
    let without = |path, says: &[u8]| {
        for fd in 0..3 {
            program_closes(fd);
        }
        say();
        let events = events();
        let used = events.iter().find_map(|event| match event {
            Event::Send(fd, _) if path == "/dev/log" => Some(*fd),
            Event::Write(fd, data) if data == says => Some(*fd),
            _ => None,
        });
        assert_eq!(used, Some(3), "{path}: {events:?}");
        assert!(open_files().is_empty());
        for _ in 0..3 {
            open_file(File::Program);
        }
    };
    without("/dev/log", b"");
    SYSLOGD.set(None);
    without("/dev/kmsg", b"<14>daemon: fallback\n");
    REJECT_LOG.set(true);
    without("/dev/console", b"<14>daemon: fallback\n");

    SYSLOGD.set(Some(1));
    program_closes(2);
    unsafe { syslog::openlog(core::ptr::null(), NDELAY, 8) };
    assert_eq!(open_files()[2..], [(3, File::Log(1))]);
    syslog::closelog();
    assert_eq!(open_files().len(), 2);
}

#[test]
fn a_kept_connection_is_made_again_after_syslogd_restarts() {
    let _serial = start(c"daemon", NDELAY, 8);
    let sent = || Event::Send(3, b"<14>Dec  8 04:05:59 daemon: fallback".to_vec());
    events();
    SYSLOGD.set(Some(2));
    say();
    assert_eq!(events(), [
        Event::Identify(3),
        sent(),
        Event::Close(3),
        Event::Socket(3),
        Event::Connect(3),
        sent(),
        Event::Identify(3),
    ]);
    say();
    assert_eq!(events(), [Event::Identify(3), sent()]);
    syslog::closelog();
    assert_nothing_kept();
    // After closelog a message keeps nothing.
    say();
    assert_nothing_kept();
}

#[test]
fn a_program_that_calls_chroot_still_logs_with_ndelay() {
    let _serial = start(c"daemon", NDELAY, 8);
    CHROOTED.set(true);
    unsafe { syslog::openlog(c"jailed".as_ptr(), 0, 8) };
    events();
    say();
    assert_eq!(events()[1..], [Event::Send(3, b"<14>Dec  8 04:05:59 jailed: fallback".to_vec())]);
    syslog::closelog();
    assert_nothing_kept();
}

#[test]
fn the_kernel_log_has_all_of_a_message_that_fits_its_record() {
    let _serial = start(c"syslog", 0, 8);
    SYSLOGD.set(None);
    unsafe { syslog::syslog(6, c"long".as_ptr()) };
    let record = [&b"<14>syslog: "[..], &[b'x'; 1000], b"\n"].concat();
    assert_eq!(events()[4], Event::Write(3, record));
}
