//! What the calls that give events as descriptors answer, as text: timerfd_create(2), signalfd(2), inotify(7), and
//! memfd_create(2) with its seals, its names below /proc, and its execution.
//!
//! Each case makes the calls with the kernel's own arguments and writes down what they gave. `event_cases.txt` holds
//! what Linux answered to the same code, so a case passes when Breenix gives the same text (`suite_events`). Nothing
//! here names a process ID, a descriptor, a time, or an address: they are compared here, and the text says whether
//! they were right.
//!
//! The flags and the structures are those of the manual pages; the numbers are those of the rust-lang libc crate.
use std::fmt::Write as _;

pub mod memory;
pub mod signals;
pub mod small;
pub mod timers;
pub mod watches;

pub type Case = (&'static str, fn() -> String);

pub const CASES: &[&[Case]] = &[timers::CASES, signals::CASES, memory::CASES, watches::CASES, small::CASES];

#[cfg(target_arch = "aarch64")]
pub mod nr {
    pub const FSETXATTR: u64 = 7;
    pub const EPOLL_CREATE1: u64 = 20;
    pub const EPOLL_CTL: u64 = 21;
    pub const EPOLL_PWAIT: u64 = 22;
    pub const DUP: u64 = 23;
    pub const DUP3: u64 = 24;
    pub const FCNTL: u64 = 25;
    pub const INOTIFY_INIT1: u64 = 26;
    pub const INOTIFY_ADD_WATCH: u64 = 27;
    pub const INOTIFY_RM_WATCH: u64 = 28;
    pub const IOCTL: u64 = 29;
    pub const MKNODAT: u64 = 33;
    pub const MKDIRAT: u64 = 34;
    pub const UNLINKAT: u64 = 35;
    pub const SYMLINKAT: u64 = 36;
    pub const LINKAT: u64 = 37;
    pub const UMOUNT2: u64 = 39;
    pub const MOUNT: u64 = 40;
    pub const TRUNCATE: u64 = 45;
    pub const FTRUNCATE: u64 = 46;
    pub const FALLOCATE: u64 = 47;
    pub const FCHMOD: u64 = 52;
    pub const FCHMODAT: u64 = 53;
    pub const FCHOWNAT: u64 = 54;
    pub const OPENAT: u64 = 56;
    pub const CLOSE: u64 = 57;
    pub const PIPE2: u64 = 59;
    pub const GETDENTS64: u64 = 61;
    pub const LSEEK: u64 = 62;
    pub const READ: u64 = 63;
    pub const WRITE: u64 = 64;
    pub const READV: u64 = 65;
    pub const WRITEV: u64 = 66;
    pub const PREAD64: u64 = 67;
    pub const PWRITE64: u64 = 68;
    pub const SENDFILE: u64 = 71;
    pub const PPOLL: u64 = 73;
    pub const SIGNALFD4: u64 = 74;

    pub const READLINKAT: u64 = 78;
    pub const TIMERFD_CREATE: u64 = 85;
    pub const TIMERFD_SETTIME: u64 = 86;
    pub const TIMERFD_GETTIME: u64 = 87;
    pub const UTIMENSAT: u64 = 88;
    pub const EXIT_GROUP: u64 = 94;
    pub const NANOSLEEP: u64 = 101;
    pub const SETITIMER: u64 = 103;
    pub const TIMER_CREATE: u64 = 107;
    pub const TIMER_SETTIME: u64 = 110;
    pub const CLOCK_GETTIME: u64 = 113;
    pub const KILL: u64 = 129;
    pub const TGKILL: u64 = 131;
    pub const SIGACTION: u64 = 134;
    pub const SIGPROCMASK: u64 = 135;
    pub const SIGPENDING: u64 = 136;
    pub const SIGTIMEDWAIT: u64 = 137;
    pub const SIGQUEUEINFO: u64 = 138;
    pub const SETRESUID: u64 = 147;
    pub const GETPID: u64 = 172;
    pub const GETUID: u64 = 174;
    pub const GETTID: u64 = 178;
    pub const MUNMAP: u64 = 215;
    pub const CLONE: u64 = 220;
    pub const EXECVE: u64 = 221;
    pub const MMAP: u64 = 222;
    pub const MPROTECT: u64 = 226;
    pub const RECVMMSG: u64 = 243;
    pub const WAIT4: u64 = 260;
    pub const PRLIMIT64: u64 = 261;
    pub const SENDMMSG: u64 = 269;
    pub const RENAMEAT2: u64 = 276;
    pub const MEMFD_CREATE: u64 = 279;
    pub const EXECVEAT: u64 = 281;

}
#[cfg(target_arch = "x86_64")]
pub mod nr {
    pub const READ: u64 = 0;
    pub const WRITE: u64 = 1;
    pub const CLOSE: u64 = 3;
    pub const LSEEK: u64 = 8;
    pub const MMAP: u64 = 9;
    pub const MPROTECT: u64 = 10;
    pub const MUNMAP: u64 = 11;
    pub const SIGACTION: u64 = 13;
    pub const SIGPROCMASK: u64 = 14;
    pub const IOCTL: u64 = 16;
    pub const PREAD64: u64 = 17;
    pub const PWRITE64: u64 = 18;
    pub const READV: u64 = 19;
    pub const WRITEV: u64 = 20;
    pub const DUP: u64 = 32;
    pub const NANOSLEEP: u64 = 35;
    pub const SETITIMER: u64 = 38;
    pub const GETPID: u64 = 39;
    pub const SENDFILE: u64 = 40;
    pub const CLONE: u64 = 56;
    pub const EXECVE: u64 = 59;
    pub const WAIT4: u64 = 61;
    pub const KILL: u64 = 62;
    pub const FCNTL: u64 = 72;
    pub const TRUNCATE: u64 = 76;
    pub const FTRUNCATE: u64 = 77;
    pub const FCHMOD: u64 = 91;
    pub const GETUID: u64 = 102;
    pub const SETRESUID: u64 = 117;
    pub const SIGPENDING: u64 = 127;
    pub const SIGTIMEDWAIT: u64 = 128;
    pub const SIGQUEUEINFO: u64 = 129;
    pub const MOUNT: u64 = 165;
    pub const UMOUNT2: u64 = 166;
    pub const GETTID: u64 = 186;
    pub const FSETXATTR: u64 = 190;
    pub const GETDENTS64: u64 = 217;
    pub const TIMER_CREATE: u64 = 222;
    pub const TIMER_SETTIME: u64 = 223;
    pub const CLOCK_GETTIME: u64 = 228;
    pub const EXIT_GROUP: u64 = 231;
    pub const EPOLL_CTL: u64 = 233;
    pub const TGKILL: u64 = 234;
    pub const INOTIFY_ADD_WATCH: u64 = 254;
    pub const INOTIFY_RM_WATCH: u64 = 255;
    pub const OPENAT: u64 = 257;
    pub const MKDIRAT: u64 = 258;
    pub const MKNODAT: u64 = 259;
    pub const FCHOWNAT: u64 = 260;
    pub const UNLINKAT: u64 = 263;
    pub const LINKAT: u64 = 265;
    pub const SYMLINKAT: u64 = 266;
    pub const READLINKAT: u64 = 267;
    pub const FCHMODAT: u64 = 268;
    pub const PPOLL: u64 = 271;

    pub const UTIMENSAT: u64 = 280;
    pub const EPOLL_PWAIT: u64 = 281;
    pub const TIMERFD_CREATE: u64 = 283;
    pub const FALLOCATE: u64 = 285;
    pub const TIMERFD_SETTIME: u64 = 286;
    pub const TIMERFD_GETTIME: u64 = 287;
    pub const SIGNALFD4: u64 = 289;
    pub const EPOLL_CREATE1: u64 = 291;
    pub const DUP3: u64 = 292;
    pub const PIPE2: u64 = 293;
    pub const INOTIFY_INIT1: u64 = 294;
    pub const RECVMMSG: u64 = 299;
    pub const PRLIMIT64: u64 = 302;
    pub const SENDMMSG: u64 = 307;
    pub const RENAMEAT2: u64 = 316;
    pub const MEMFD_CREATE: u64 = 319;
    pub const EXECVEAT: u64 = 322;

}

#[cfg(target_arch = "aarch64")]
pub fn sc(number: u64, a: &[u64]) -> i64 {
    let at = |i: usize| a.get(i).copied().unwrap_or(0);
    let result;
    // SAFETY: each caller gives the call valid addresses, or wants its error.
    unsafe {
        core::arch::asm!("svc #0", in("x8") number, inlateout("x0") at(0) => result, in("x1") at(1), in("x2") at(2),
            in("x3") at(3), in("x4") at(4), in("x5") at(5), options(nostack));
    }
    result
}
#[cfg(target_arch = "x86_64")]
pub fn sc(number: u64, a: &[u64]) -> i64 {
    let at = |i: usize| a.get(i).copied().unwrap_or(0);
    let result;
    // SAFETY: each caller gives the call valid addresses, or wants its error.
    unsafe {
        core::arch::asm!("syscall", inlateout("rax") number as i64 => result, in("rdi") at(0), in("rsi") at(1),
            in("rdx") at(2), in("r10") at(3), in("r8") at(4), in("r9") at(5), lateout("rcx") _, lateout("r11") _,
            options(nostack));
    }
    result
}

pub const AT_FDCWD: u64 = -100i64 as u64;
pub const NONE: u64 = u64::MAX;
pub const CLOEXEC: u64 = 0x8_0000;
pub const NONBLOCK: u64 = 0x800;
pub const WRONLY: u64 = 1;
pub const RDWR: u64 = 2;
pub const CREAT: u64 = 0x40;
pub const TRUNC: u64 = 0x200;
pub const APPEND: u64 = 0x400;
pub const F_GETFL: u64 = 3;
pub const F_SETFL: u64 = 4;

pub const POLLIN: i16 = 1;
pub const EPOLLIN: u32 = 1;
pub const EPOLLET: u32 = 1 << 31;

pub const SIGKILL: i32 = 9;
pub const SIGUSR1: i32 = 10;
pub const SIGUSR2: i32 = 12;
pub const SIGALRM: i32 = 14;
pub const SIGCHLD: i32 = 17;
pub const SIGRT: i32 = 40;

pub fn errno(result: i64) -> String {
    let name = match -result {
        1 => "EPERM", 2 => "ENOENT", 3 => "ESRCH", 4 => "EINTR", 7 => "E2BIG", 8 => "ENOEXEC", 9 => "EBADF",
        10 => "ECHILD", 11 => "EAGAIN", 12 => "ENOMEM", 13 => "EACCES", 14 => "EFAULT", 16 => "EBUSY", 17 => "EEXIST",
        20 => "ENOTDIR", 21 => "EISDIR", 22 => "EINVAL", 24 => "EMFILE", 25 => "ENOTTY", 26 => "ETXTBSY", 28 => "ENOSPC",
        29 => "ESPIPE", 36 => "ENAMETOOLONG", 38 => "ENOSYS", 40 => "ELOOP", 95 => "EOPNOTSUPP", 125 => "ECANCELED",
        0 => "0",
        1..=i64::MAX => return format!("error {}", -result),
        _ => "ok",
    };
    name.into()
}
/// The number itself where it is no error.
pub fn number(result: i64) -> String {
    if result < 0 { errno(result) } else { result.to_string() }
}
pub fn exit(code: u64) -> ! {
    sc(nr::EXIT_GROUP, &[code]);
    unreachable!()
}
pub fn sleep_ms(ms: u64) {
    let time = [ms / 1000, ms % 1000 * 1_000_000];
    sc(nr::NANOSLEEP, &[time.as_ptr() as u64, 0]);
}
/// Whether `done` holds within about two seconds.
pub fn within(done: impl Fn() -> bool) -> bool {
    for _ in 0..2000 {
        if done() { return true; }
        sleep_ms(1);
    }
    done()
}
pub fn clock(id: u64) -> u64 {
    let mut time = [0u64; 2];
    sc(nr::CLOCK_GETTIME, &[id, time.as_mut_ptr() as u64]);
    time[0] * 1_000_000_000 + time[1]
}
pub fn getpid() -> i32 { sc(nr::GETPID, &[]) as i32 }
pub fn gettid() -> i32 { sc(nr::GETTID, &[]) as i32 }
pub fn status_text(status: i32) -> String {
    if status & 0x7f == 0 { format!("exited {}", status >> 8) } else { format!("killed {}", status & 0x7f) }
}
pub fn wait(pid: i32) -> String {
    let mut status = 0i32;
    let got = sc(nr::WAIT4, &[pid as u64, &raw mut status as u64, 0, 0]);
    if got == i64::from(pid) { status_text(status) } else { format!("wait {}", errno(got)) }
}
/// A child that runs `body` and exits with what it gives.
pub fn child(body: impl FnOnce() -> u64) -> i32 {
    match sc(nr::CLONE, &[SIGCHLD as u64, 0, 0, 0, 0]) {
        0 => exit(body()),
        pid => {
            assert!(pid > 0, "clone: {pid}");
            pid as i32
        }
    }
}
/// A case in a process of its own, so that what it leaves behind goes with it. Its text comes back through memory.
pub fn apart(body: impl FnOnce(&mut String)) -> String {
    const ROOM: usize = 65536;
    let shared = sc(nr::MMAP, &[0, ROOM as u64, 3, 0x21, NONE, 0]);
    assert!(shared > 0, "mmap");
    // SAFETY: the mapping is of this size, and shared with the one child that writes it.
    let bytes = unsafe { core::slice::from_raw_parts_mut(shared as *mut u8, ROOM) };
    let pid = child(|| {
        let mut log = String::new();
        body(&mut log);
        bytes[..log.len()].copy_from_slice(log.as_bytes());
        0
    });
    let end = wait(pid);
    let length = bytes.iter().position(|&byte| byte == 0).unwrap_or(ROOM);
    let mut text = String::from_utf8_lossy(&bytes[..length]).into_owned();
    if end != "exited 0" { let _ = writeln!(text, "the case {end}"); }
    sc(nr::MUNMAP, &[shared as u64, ROOM as u64]);
    text
}

/// A path as the calls take it.
pub fn path(text: &str) -> Vec<u8> {
    let mut bytes = text.as_bytes().to_vec();
    bytes.push(0);
    bytes
}
pub fn open(name: &str, flags: u64, mode: u64) -> i64 {
    sc(nr::OPENAT, &[AT_FDCWD, path(name).as_ptr() as u64, flags, mode])
}
pub fn close(fd: i64) -> i64 { sc(nr::CLOSE, &[fd as u64]) }
pub fn write(fd: i64, bytes: &[u8]) -> i64 { sc(nr::WRITE, &[fd as u64, bytes.as_ptr() as u64, bytes.len() as u64]) }
pub fn read(fd: i64, bytes: &mut [u8]) -> i64 {
    sc(nr::READ, &[fd as u64, bytes.as_mut_ptr() as u64, bytes.len() as u64])
}
pub fn fcntl(fd: i64, command: u64, argument: u64) -> i64 { sc(nr::FCNTL, &[fd as u64, command, argument]) }
pub fn link_of(fd: i64) -> String {
    let mut text = [0u8; 256];
    let name = path(&format!("/proc/self/fd/{fd}"));
    let got = sc(nr::READLINKAT, &[AT_FDCWD, name.as_ptr() as u64, text.as_mut_ptr() as u64, 256]);
    if got < 0 { errno(got) } else { String::from_utf8_lossy(&text[..got as usize]).into_owned() }
}
/// The lines of fdinfo after those that each descriptor has.
pub fn fdinfo(fd: i64) -> Vec<String> {
    let text = std::fs::read_to_string(format!("/proc/self/fdinfo/{fd}")).unwrap_or_default();
    let common = ["pos:", "flags:", "mnt_id:", "ino:"];
    text.lines().filter(|line| !common.iter().any(|start| line.starts_with(start))).map(String::from).collect()
}

/// What poll(2) reports for `fd` within `ms`: the bits, or 0.
pub fn poll(fd: i64, events: i16, ms: u64) -> i16 {
    let mut entry = [fd as u32 as u64 | (events as u16 as u64) << 32];
    let time = [ms / 1000, ms % 1000 * 1_000_000];
    let got = sc(nr::PPOLL, &[entry.as_mut_ptr() as u64, 1, time.as_ptr() as u64, 0, 8]);
    if got < 0 { got as i16 } else { (entry[0] >> 48) as i16 }
}

/// An epoll instance with one descriptor in it.
pub struct Epoll(pub i64);

impl Epoll {
    pub fn of(fd: i64, events: u32) -> Epoll {
        let epoll = Epoll(sc(nr::EPOLL_CREATE1, &[0]));
        epoll.add(fd, events);
        epoll
    }
    pub fn add(&self, fd: i64, events: u32) -> i64 {
        let record = record(events, 7);
        sc(nr::EPOLL_CTL, &[self.0 as u64, 1, fd as u64, record.as_ptr() as u64])
    }
    /// How many events come within `ms`.
    pub fn wait(&self, ms: u64) -> i64 {
        let mut records = [0u8; 64];
        sc(nr::EPOLL_PWAIT, &[self.0 as u64, records.as_mut_ptr() as u64, 4, ms, 0, 8])
    }
}
/// struct epoll_event, which is packed on x86-64.
fn record(events: u32, data: u64) -> [u8; 16] {
    let at = if cfg!(target_arch = "x86_64") { 4 } else { 8 };
    let mut bytes = [0u8; 16];
    bytes[..4].copy_from_slice(&events.to_ne_bytes());
    bytes[at..at + 8].copy_from_slice(&data.to_ne_bytes());
    bytes
}

pub const SIG_BLOCK: u64 = 0;
pub const SIG_UNBLOCK: u64 = 1;
pub fn bit(signal: i32) -> u64 { 1 << (signal - 1) }
pub fn procmask(how: u64, mask: u64) { sc(nr::SIGPROCMASK, &[how, &raw const mask as u64, 0, 8]); }

/// How often `count` ran.
pub static HANDLED: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

#[cfg(target_arch = "x86_64")]
core::arch::global_asm!(".global event_cases_restorer", "event_cases_restorer:", "mov eax, 15", "syscall");
#[cfg(target_arch = "x86_64")]
unsafe extern "C" {
    fn event_cases_restorer();
}
extern "C" fn count(_signal: i32) { HANDLED.fetch_add(1, core::sync::atomic::Ordering::SeqCst); }

pub const SA_RESTART: u64 = 0x1000_0000;
pub const SIG_DFL: u64 = 0;
pub const SIG_IGN: u64 = 1;
/// rt_sigaction(2) with one of the constants above.
pub fn action(signal: i32, handler: u64, flags: u64) {
    #[cfg(target_arch = "aarch64")]
    let record = [handler, flags, 0u64, 0];
    #[cfg(target_arch = "x86_64")]
    let record = [handler, flags | 0x400_0000, event_cases_restorer as *const () as u64, 0];
    let got = sc(nr::SIGACTION, &[signal as u64, record.as_ptr() as u64, 0, 8]);
    assert_eq!(got, 0, "sigaction");
}
/// A handler that counts.
pub fn handle(signal: i32, flags: u64) { action(signal, count as *const () as u64, flags); }

/// A line of the text.
#[macro_export]
macro_rules! say {
    ($log:expr, $($text:tt)*) => {{ let _ = writeln!($log, $($text)*); }};
}
pub use crate::say;
