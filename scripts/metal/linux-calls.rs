//! A static program for ARM64 and x86-64 that makes system calls which Linux's programs
//! make, each by its number, and prints what it sees. It prints the same text on Linux:
//! `linux-calls.txt` beside it is the text of Linux 7.0, for its first five parts together,
//! on ext4: a volume of a container without Docker's filter of system calls
//! (`--security-opt seccomp=unconfined`). `linux-calls-more.txt` is that of the parts after
//! them (`errors`, `locks`, `tcp`, and `taskstats`) in a privileged container, on any file system.
//!
//!     rustc --edition=2021 -O -C panic=abort --target aarch64-unknown-none \
//!         -C relocation-model=static -C relro-level=off -C link-arg=-no-pie \
//!         scripts/metal/linux-calls.rs -o linux-calls
//!
//! or `--target x86_64-unknown-none`. Run it in a directory on the disk, as root, with the
//! parts to run as arguments: `copy` (copy_file_range, splice, tee, and vmsplice), `files`
//! (preadv2, pwritev2, sync_file_range, epoll_pwait2, close_range, openat2, pidfd_getfd,
//! kcmp, and mlock2), `clock` (settimeofday, clock_settime, and clock_adjtime, after it
//! has given up root and every capability, without which it stops, so it sets no clock), `sync` (the attribute S), and `aio` (io_setup,
//! io_submit, io_getevents, io_pgetevents, io_cancel, and io_destroy), `errors` (of
//! symlinkat and umount2), `locks` (mlock and its kin), `tcp` (TCP_MAXSEG and TCP_INFO), and
//! `taskstats` (TASKSTATS of generic netlink). `flush`, for
//! Breenix alone, checks that the attribute S and the mount option sync flush the disk.
//! It works in a new directory, linux-calls.d, and removes it. Where there is something of
//! that name already, it stops and touches nothing.
#![no_std]
#![no_main]
use core::arch::{asm, global_asm};
use core::ptr::{addr_of, addr_of_mut};

#[cfg(target_arch = "x86_64")]
global_asm!(
    ".global _start", "_start:", "mov rdi, rsp", "and rsp, -16", "call run",
    ".global restorer", "restorer:", "mov eax, 15", "syscall",
);
#[cfg(target_arch = "aarch64")]
global_asm!(
    ".global _start", "_start:", "mov x0, sp", "bl run",
    ".global restorer", "restorer:", "mov x8, #139", "svc #0",
);

extern "C" {
    fn restorer();
}

/// The numbers of the calls, as (ARM64, x86-64).
macro_rules! numbers {
    ($($name:ident = $arm:literal, $x86:literal;)*) => {
        $(const $name: u64 = if cfg!(target_arch = "aarch64") { $arm } else { $x86 };)*
    };
}
numbers! {
    OPENAT = 56, 257; CLOSE = 57, 3; READ = 63, 0; WRITE = 64, 1; LSEEK = 62, 8; PREAD = 67, 17;
    PIPE2 = 59, 293; FCNTL = 25, 72; IOCTL = 29, 16; MKDIRAT = 34, 258; UNLINKAT = 35, 263; SYMLINKAT = 36, 266;
    TRUNCATE = 45, 76; FTRUNCATE = 46, 77; CHDIR = 49, 80; SOCKETPAIR = 199, 53; EXIT = 94, 231; GETPID = 172, 39;
    SIGACTION = 134, 13; SETITIMER = 103, 38; MMAP = 222, 9; EPOLL_CREATE1 = 20, 291; EPOLL_CTL = 21, 233;
    MEMFD = 279, 319; PIDFD_OPEN = 434, 434; SETRESUID = 147, 117; CLOCK_GETTIME = 113, 228;
    COPY_FILE_RANGE = 285, 326; SPLICE = 76, 275; TEE = 77, 276; VMSPLICE = 75, 278;
    PREADV2 = 286, 327; PWRITEV2 = 287, 328; SYNC_FILE_RANGE = 84, 277; EPOLL_PWAIT2 = 441, 441;
    CLOSE_RANGE = 436, 436; OPENAT2 = 437, 437; PIDFD_GETFD = 438, 438; KCMP = 272, 312; MLOCK2 = 284, 325;
    SETTIMEOFDAY = 170, 164; CLOCK_SETTIME = 112, 227; CLOCK_ADJTIME = 266, 305; ADJTIMEX = 171, 159;
    IO_SETUP = 0, 206; IO_DESTROY = 1, 207; IO_SUBMIT = 2, 209; IO_CANCEL = 3, 210; IO_GETEVENTS = 4, 208;
    IO_PGETEVENTS = 292, 333; EVENTFD2 = 19, 290; SENDFILE = 71, 40; CLONE = 220, 56; WAIT4 = 260, 61;
    DUP3 = 24, 292; MUNMAP = 215, 11; CAPSET = 91, 126; MREMAP = 216, 25; RENAMEAT2 = 276, 316; PREADV = 69, 295;
    PWRITEV = 70, 296;
}

#[path = "linux-calls-proc.rs"]
mod about_itself;
#[path = "linux-calls-net.rs"]
mod net;

const AT_FDCWD: u64 = -100i64 as u64;
const O_WRONLY: u64 = 1;
const O_RDWR: u64 = 2;
const O_CREAT: u64 = 0o100;
const O_TRUNC: u64 = 0o1000;
const O_APPEND: u64 = 0o2000;
const O_NONBLOCK: u64 = 0o4000;
const O_DSYNC: u64 = 0o10000;
const O_SYNC: u64 = 0o4010000;
const O_CLOEXEC: u64 = 0o2000000;
const O_DIRECTORY: u64 = if cfg!(target_arch = "aarch64") { 0o40000 } else { 0o200000 };
const O_NOFOLLOW: u64 = if cfg!(target_arch = "aarch64") { 0o100000 } else { 0o400000 };
const NONE: u64 = 0;
const NONBLOCK: u64 = 2;

/// A system call by its number.
fn call<const N: usize>(number: u64, given: [u64; N]) -> i64 {
    let mut a = [0u64; 6];
    a[..N].copy_from_slice(&given);
    let result: i64;
    // SAFETY: the kernel writes only to buffers that the callers below own for the
    // length of the call, and it changes only the registers named here.
    #[cfg(target_arch = "x86_64")]
    unsafe {
        asm!("syscall", inlateout("rax") number as i64 => result, in("rdi") a[0], in("rsi") a[1], in("rdx") a[2],
            in("r10") a[3], in("r8") a[4], in("r9") a[5], out("rcx") _, out("r11") _, options(nostack));
    }
    // SAFETY: as above.
    #[cfg(target_arch = "aarch64")]
    unsafe {
        asm!("svc #0", in("x8") number, inlateout("x0") a[0] as i64 => result, in("x1") a[1], in("x2") a[2],
            in("x3") a[3], in("x4") a[4], in("x5") a[5], options(nostack));
    }
    result
}

fn at<T: ?Sized>(value: &T) -> u64 {
    value as *const T as *const u8 as u64
}

fn at_mut<T: ?Sized>(value: &mut T) -> u64 {
    value as *mut T as *mut u8 as u64
}

fn say(text: &str) {
    call(WRITE, [1, at(text), text.len() as u64]);
}

fn say_number(value: i64) {
    let mut digits = [0u8; 21];
    let mut from = digits.len();
    let mut rest = value.unsigned_abs();
    loop {
        from -= 1;
        digits[from] = b'0' + (rest % 10) as u8;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    if value < 0 {
        from -= 1;
        digits[from] = b'-';
    }
    call(WRITE, [1, at(&digits[from..]), (digits.len() - from) as u64]);
}

const ERRORS: &[(i64, &str)] = &[
    (1, "EPERM"), (2, "ENOENT"), (3, "ESRCH"), (4, "EINTR"), (5, "EIO"), (7, "E2BIG"), (9, "EBADF"), (11, "EAGAIN"),
    (12, "ENOMEM"), (13, "EACCES"), (14, "EFAULT"), (17, "EEXIST"), (18, "EXDEV"), (19, "ENODEV"), (20, "ENOTDIR"),
    (21, "EISDIR"), (22, "EINVAL"), (24, "EMFILE"), (25, "ENOTTY"), (27, "EFBIG"), (28, "ENOSPC"), (29, "ESPIPE"),
    (30, "EROFS"), (32, "EPIPE"), (38, "ENOSYS"), (40, "ELOOP"), (75, "EOVERFLOW"), (92, "ENOPROTOOPT"), (95, "EOPNOTSUPP"),
    (98, "EADDRINUSE"), (104, "ECONNRESET"), (107, "ENOTCONN"), (110, "ETIMEDOUT"), (111, "ECONNREFUSED"),
];

/// One line: what was done, and the number or the error that came of it.
fn show(what: &str, got: i64) {
    say(what);
    say(": ");
    match ERRORS.iter().find(|(number, _)| -*number == got) {
        Some((_, name)) => say(name),
        None => say_number(got),
    }
    say("\n");
}

/// `show` for a descriptor, which is closed: that there is one, or the error.
fn show_fd(what: &str, fd: i64) {
    show(what, fd.min(0));
    if fd >= 0 {
        close(fd as u64);
    }
}

fn close(fd: u64) {
    call(CLOSE, [fd]);
}

fn open(path: &str, flags: u64) -> u64 {
    call(OPENAT, [AT_FDCWD, at(path), flags, 0o600]) as u64
}

fn position(fd: u64) -> i64 {
    call(LSEEK, [fd, 0, 1])
}

fn size(fd: u64) -> i64 {
    let here = position(fd);
    let size = call(LSEEK, [fd, 0, 2]);
    call(LSEEK, [fd, here as u64, 0]);
    size
}

/// The byte at `place` of the file `a`.
fn pattern(place: usize) -> u8 {
    (place * 7 + place / 256) as u8
}

const LENGTH: usize = 200_000;

fn buffer() -> &'static mut [u8] {
    static mut BUFFER: [u8; LENGTH] = [0; LENGTH];
    // SAFETY: this program has one thread, and each caller is done with the buffer before
    // the next one asks for it.
    unsafe { &mut *addr_of_mut!(BUFFER) }
}

/// Whether `fd` has the bytes of `a` from `from`, `length` of them, at `place`.
fn has(fd: u64, place: u64, from: usize, length: usize) -> i64 {
    let mut bytes = [0u8; 512];
    let mut done = 0;
    while done < length {
        let want = (length - done).min(bytes.len());
        if call(PREAD, [fd, at_mut(&mut bytes), want as u64, place + done as u64]) != want as i64 {
            return 0;
        }
        if bytes[..want].iter().enumerate().any(|(index, byte)| *byte != pattern(from + done + index)) {
            return 0;
        }
        done += want;
    }
    1
}

/// Read a pipe or a socket, and whether the bytes are those of `a` from `from`.
fn reads(fd: u64, length: usize, from: usize) -> i64 {
    let bytes = &mut buffer()[..length];
    let count = call(READ, [fd, at_mut(bytes), length as u64]);
    if count >= 0 && bytes[..count as usize].iter().enumerate().any(|(index, byte)| *byte != pattern(from + index)) {
        return -1000;
    }
    count
}

fn pipe(flags: u64) -> [u64; 2] {
    let mut ends = [0i32; 2];
    call(PIPE2, [at_mut(&mut ends), flags]);
    ends.map(|fd| fd as u64)
}

fn queued(fd: u64) -> i64 {
    let mut count = 0i32;
    call(IOCTL, [fd, 0x541b, at_mut(&mut count)]);
    count.into()
}

/// A connected pair of UNIX stream sockets.
fn sockets() -> [u64; 2] {
    let mut ends = [0i32; 2];
    call(SOCKETPAIR, [1, 1, 0, at_mut(&mut ends)]);
    ends.map(|fd| fd as u64)
}

static mut WAKE: u64 = 0;
static mut RUNG: i64 = 0;

extern "C" fn ring(_: i32) {
    // SAFETY: the program has one thread, which waits in a call while this runs.
    unsafe {
        *addr_of_mut!(RUNG) += 1;
        if *addr_of!(WAKE) != 0 {
            call(WRITE, [*addr_of!(WAKE), at("\0"), 1]);
        }
    }
}

/// `run` with a SIGALRM after 50 ms. The handler writes a byte to `wake`, if that is a
/// descriptor. With `restart` the call is made again after the handler (SA_RESTART).
fn alarmed(restart: bool, wake: u64, run: impl FnOnce() -> i64) -> i64 {
    const SA_RESTORER: u64 = 0x0400_0000;
    const SA_RESTART: u64 = 0x1000_0000;
    let action = [ring as usize as u64, SA_RESTORER | if restart { SA_RESTART } else { 0 }, restorer as usize as u64, 0];
    // SAFETY: as in `ring`.
    unsafe { *addr_of_mut!(WAKE) = wake };
    call(SIGACTION, [14, at(&action), 0, 8]);
    call(SETITIMER, [0, at(&[0u64, 0, 0, 50_000]), 0]);
    let result = run();
    call(SETITIMER, [0, at(&[0u64; 4]), 0]);
    result
}

/// `child` in a process of its own, which shares what `flags` say (clone(2)): its number.
fn beside(flags: u64, child: impl FnOnce()) -> u64 {
    const SIGCHLD: u64 = 17;
    let number = call(CLONE, [flags | SIGCHLD, 0, 0, 0, 0]);
    if number == 0 {
        child();
        call(EXIT, [0]);
    }
    number as u64
}

/// Wait for a process of `beside`: how it ended.
fn ended(number: u64) -> i64 {
    let mut status = -1i32;
    call(WAIT4, [number, at_mut(&mut status), 0, 0]);
    status.into()
}

fn copy_file_range(from: u64, from_at: u64, to: u64, to_at: u64, length: u64, flags: u64) -> i64 {
    call(COPY_FILE_RANGE, [from, from_at, to, to_at, length, flags])
}

fn splice(from: u64, from_at: u64, to: u64, to_at: u64, length: u64, flags: u64) -> i64 {
    call(SPLICE, [from, from_at, to, to_at, length, flags])
}

fn make_a() -> u64 {
    let bytes = buffer();
    for (place, byte) in bytes.iter_mut().enumerate() {
        *byte = pattern(place);
    }
    let fd = open("a\0", O_RDWR | O_CREAT | O_TRUNC);
    call(WRITE, [fd, at(bytes), LENGTH as u64]);
    call(LSEEK, [fd, 0, 0]);
    fd
}

fn copy_files() {
    say("-- copy_file_range\n");
    let a = make_a();
    let b = open("b\0", O_RDWR | O_CREAT | O_TRUNC);
    show("more than the file has", copy_file_range(a, NONE, b, NONE, 1 << 40, 0));
    show("the input's position", position(a));
    show("the output's position", position(b));
    show("the same bytes", has(b, 0, 0, LENGTH));
    show("at the end", copy_file_range(a, NONE, b, NONE, 100, 0));
    let (mut from, mut to) = (1000u64, 5000u64);
    show("with offsets", copy_file_range(a, at_mut(&mut from), b, at_mut(&mut to), 3000, 0));
    show("the input's offset", from as i64);
    show("the output's offset", to as i64);
    show("the input's position stays", position(a));
    show("the output's position stays", position(b));
    show("the bytes there", has(b, 5000, 1000, 3000));
    from = LENGTH as u64 - 10;
    show("up to the end", copy_file_range(a, at_mut(&mut from), b, NONE, 3000, 0));
    show("the input's offset", from as i64);
    from = LENGTH as u64 + 10;
    show("from past the end", copy_file_range(a, at_mut(&mut from), b, NONE, 3000, 0));
    show("the input's offset", from as i64);
    from = 0;
    to = LENGTH as u64 * 2;
    show("to past the end", copy_file_range(a, at_mut(&mut from), b, at_mut(&mut to), 100, 0));
    show("the size then", size(b));
    show("nothing", copy_file_range(a, NONE, b, NONE, 0, 0));
    from = 0;
    show("a flag", copy_file_range(a, at_mut(&mut from), b, NONE, 10, 1));
    from = -1i64 as u64;
    show("an offset of -1", copy_file_range(a, at_mut(&mut from), b, NONE, 10, 0));
    from = 0;
    to = -5i64 as u64;
    show("an output offset of -5", copy_file_range(a, at_mut(&mut from), b, at_mut(&mut to), 10, 0));
    to = i64::MAX as u64 - 5;
    show("an output offset near the most", copy_file_range(a, at_mut(&mut from), b, at_mut(&mut to), 100, 0));
    from = -100i64 as u64;
    show("an offset of -100", copy_file_range(a, at_mut(&mut from), b, NONE, 10, 0));
    from = 1000;
    show("a length of -1", copy_file_range(a, at_mut(&mut from), b, NONE, u64::MAX, 0));
    from = LENGTH as u64;
    show("a length of -1 at the end", copy_file_range(a, at_mut(&mut from), b, NONE, u64::MAX, 0));
    show("an address that is none", copy_file_range(a, 8, b, NONE, 10, 0));
    from = 0;
    to = 50;
    show("onto itself", copy_file_range(a, at_mut(&mut from), a, at_mut(&mut to), 100, 0));
    to = 100;
    show("in one file, beside it", copy_file_range(a, at_mut(&mut from), a, at_mut(&mut to), 100, 0));
    show("the bytes there", has(a, 100, 0, 100));
    from = LENGTH as u64 - 100;
    to = LENGTH as u64;
    show("in one file, on from its end", copy_file_range(a, at_mut(&mut from), a, at_mut(&mut to), 1000, 0));
    from = 0;
    to = LENGTH as u64 + 100;
    show("in one file, all of it", copy_file_range(a, at_mut(&mut from), a, at_mut(&mut to), 1 << 40, 0));
    call(LSEEK, [a, 0, 0]);
    show("at one position", copy_file_range(a, NONE, a, NONE, 10, 0));
    call(CLOSE, [a]);
    let a = make_a();
    let reader = open("b\0", 0);
    let writer = open("b\0", O_WRONLY);
    let end = open("b\0", O_WRONLY | O_APPEND);
    let folder = open(".\0", O_DIRECTORY);
    let null = open("/dev/null\0", O_RDWR);
    show("from a file for writing", copy_file_range(writer, NONE, b, NONE, 10, 0));
    show("to a file for reading", copy_file_range(a, NONE, reader, NONE, 10, 0));
    show("to a file that appends", copy_file_range(a, NONE, end, NONE, 10, 0));
    show("from a folder", copy_file_range(folder, NONE, b, NONE, 10, 0));
    show("from no descriptor", copy_file_range(99, NONE, b, NONE, 10, 0));
    show("to no descriptor", copy_file_range(a, NONE, 99, NONE, 10, 0));
    show("nothing from no descriptor", copy_file_range(99, NONE, b, NONE, 0, 0));
    show("from a device", copy_file_range(null, NONE, b, NONE, 10, 0));
    show("to a device", copy_file_range(a, NONE, null, NONE, 10, 0));
    let [from_pipe, to_pipe] = pipe(0);
    show("from a pipe", copy_file_range(from_pipe, NONE, b, NONE, 10, 0));
    show("to a pipe", copy_file_range(a, NONE, to_pipe, NONE, 10, 0));
    let memory = call(MEMFD, [at("m\0"), 0]) as u64;
    show("to a file of another kind of filesystem", copy_file_range(a, NONE, memory, NONE, 10, 0));
    call(WRITE, [memory, at("0123456789"), 10]);
    let other = call(MEMFD, [at("n\0"), 0]) as u64;
    call(LSEEK, [memory, 0, 0]);
    show("between files in memory", copy_file_range(memory, NONE, other, NONE, 100, 0));
    show("from memory to the disk", copy_file_range(memory, NONE, b, NONE, 10, 0));
    let proc = open("/proc/version\0", 0);
    show("from /proc to the disk", copy_file_range(proc, NONE, b, NONE, 10, 0));
    for (what, flag) in [("with O_SYNC", O_SYNC), ("with O_DSYNC", O_DSYNC)] {
        let kept = open("b\0", O_WRONLY | flag);
        call(LSEEK, [a, 0, 0]);
        show(what, copy_file_range(a, NONE, kept, NONE, LENGTH as u64, 0));
        show("the bytes", has(b, 0, 0, LENGTH));
        close(kept);
    }
    for fd in [a, b, reader, writer, end, folder, null, from_pipe, to_pipe, memory, other, proc] {
        close(fd);
    }
}

fn splices() {
    say("-- splice, a file and a pipe\n");
    let a = make_a();
    let b = open("b\0", O_RDWR | O_CREAT | O_TRUNC);
    let [from, to] = pipe(0);
    show("a file to a pipe", splice(a, NONE, to, NONE, 5000, 0));
    show("the file's position", position(a));
    show("the pipe has", queued(from));
    show("the pipe to a file", splice(from, NONE, b, NONE, 5000, 0));
    show("the file's position", position(b));
    show("the bytes", has(b, 0, 0, 5000));
    let mut offset = 7000u64;
    show("with an offset", splice(a, at_mut(&mut offset), to, NONE, 3000, 1));
    show("the offset", offset as i64);
    show("the file's position stays", position(a));
    offset = 100;
    show("less than the pipe has", splice(from, NONE, b, at_mut(&mut offset), 1000, 4));
    show("the offset", offset as i64);
    show("the file's position stays", position(b));
    show("the bytes", has(b, 100, 7000, 1000));
    show("the pipe still has", queued(from));
    show("more than the pipe has", splice(from, NONE, b, NONE, 1 << 20, 0));
    show("the bytes", has(b, 5000, 8000, 2000));
    call(LSEEK, [a, 0, 0]);
    show("more than the pipe takes", splice(a, NONE, to, NONE, LENGTH as u64, 0));
    show("the file's position", position(a));
    show("to a full pipe, NONBLOCK", splice(a, NONE, to, NONE, 10, NONBLOCK));
    show("to a full pipe, which waits", alarmed(false, 0, || splice(a, NONE, to, NONE, 10, 0)));
    show("the file's position", position(a));
    show("all of it to a file", splice(from, NONE, b, NONE, 1 << 20, 0));
    show("the bytes", has(b, 7000, 0, 65536));
    show("from an empty pipe, NONBLOCK", splice(from, NONE, b, NONE, 10, NONBLOCK));
    show("from an empty pipe, which waits", alarmed(false, 0, || splice(from, NONE, b, NONE, 10, 0)));
    show("and goes on after a signal", alarmed(true, to, || splice(from, NONE, b, NONE, 10, 0)));
    call(FCNTL, [from, 4, O_NONBLOCK]);
    show("from an empty pipe, O_NONBLOCK", splice(from, NONE, b, NONE, 10, 0));
    call(FCNTL, [from, 4, 0]);
    call(LSEEK, [a, 0, 2]);
    show("from the end of a file", splice(a, NONE, to, NONE, 10, 0));
    show("nothing", splice(a, NONE, to, NONE, 0, 0));
    call(LSEEK, [a, 0, 0]);
    let end = open("b\0", O_WRONLY | O_APPEND);
    let reader = open("b\0", 0);
    let writer = open("b\0", O_WRONLY);
    let folder = open(".\0", O_DIRECTORY);
    call(WRITE, [to, at("0123456789"), 10]);
    offset = 0;
    show("an unknown flag", splice(a, NONE, to, NONE, 10, 0x10));
    show("an unknown flag, and nothing", splice(a, NONE, to, NONE, 0, 0x10));
    show("no descriptors, and nothing", splice(98, NONE, 99, NONE, 0, 0));
    show("from no descriptor", splice(99, NONE, to, NONE, 10, 0));
    show("to no descriptor", splice(from, NONE, 99, NONE, 10, 0));
    show("an offset for the pipe read", splice(from, at_mut(&mut offset), b, NONE, 10, 0));
    show("an offset for the pipe written", splice(a, NONE, to, at_mut(&mut offset), 10, 0));
    show("a file to a file", splice(a, NONE, b, NONE, 10, 0));
    show("a pipe to itself", splice(from, NONE, to, NONE, 10, 0));
    show("to a file that appends", splice(from, NONE, end, NONE, 10, 0));
    show("to a file for reading", splice(from, NONE, reader, NONE, 10, 0));
    show("from a file for writing", splice(writer, NONE, to, NONE, 10, 0));
    show("to the end of a pipe that reads", splice(a, NONE, from, NONE, 10, 0));
    show("from the end of a pipe that writes", splice(to, NONE, b, NONE, 10, 0));
    show("from a folder", splice(folder, NONE, to, NONE, 10, 0));
    offset = -1i64 as u64;
    show("an offset of -1", splice(a, at_mut(&mut offset), to, NONE, 10, 0));
    show("an output offset of -1", splice(from, NONE, b, at_mut(&mut offset), 10, 0));
    show("an address that is none", splice(a, 8, to, NONE, 10, 0));
    show("the pipe still has", queued(from));

    say("-- splice, other files\n");
    let null = open("/dev/null\0", O_RDWR);
    show("to /dev/null", splice(from, NONE, null, NONE, 4, 0));
    show("from /dev/null", splice(null, NONE, to, NONE, 10, 0));
    show("the pipe still has", queued(from));
    let zero = open("/dev/zero\0", O_RDWR);
    show("from /dev/zero", splice(zero, NONE, to, NONE, 1000, 0));
    let mut byte = [0u8; 1006];
    show("which reads", call(READ, [from, at_mut(&mut byte), 1006]));
    let memory = call(MEMFD, [at("m\0"), 0]) as u64;
    show("a file to a pipe", splice(a, NONE, to, NONE, 6000, 0));
    show("the pipe to a file in memory", splice(from, NONE, memory, NONE, 6000, 0));
    show("the bytes", has(memory, 0, 0, 6000));
    offset = 1000;
    show("a file in memory to a pipe", splice(memory, at_mut(&mut offset), to, NONE, 5000, 0));
    show("the bytes", reads(from, 5000, 1000));

    say("-- splice, two pipes\n");
    let [from2, to2] = pipe(0);
    offset = 0;
    splice(a, at_mut(&mut offset), to, NONE, 9000, 0);
    show("part", splice(from, NONE, to2, NONE, 4000, 0));
    show("the rest", splice(from, NONE, to2, NONE, 1 << 20, 0));
    show("the bytes", reads(from2, 9000, 0));
    show("empty, NONBLOCK", splice(from, NONE, to2, NONE, 10, NONBLOCK));
    show("empty, which waits", alarmed(false, 0, || splice(from, NONE, to2, NONE, 10, 0)));
    let [quick_from, quick_to] = pipe(O_NONBLOCK);
    show("empty, and O_NONBLOCK of the input", splice(quick_from, NONE, to2, NONE, 10, 0));
    show("empty, and O_NONBLOCK of the output", splice(from, NONE, quick_to, NONE, 10, 0));
    offset = 0;
    show("a file to a pipe with O_NONBLOCK", splice(a, at_mut(&mut offset), quick_to, NONE, LENGTH as u64, 0));
    show("again", splice(a, at_mut(&mut offset), quick_to, NONE, LENGTH as u64, 0));
    call(WRITE, [to, at("0123456789"), 10]);
    show("to a full pipe, NONBLOCK", splice(from, NONE, quick_to, NONE, 10, NONBLOCK));
    show("the input still has", queued(from));

    say("-- splice, a socket\n");
    let [near, far] = sockets();
    offset = 0;
    call(READ, [from, at_mut(&mut byte), 10]);
    splice(a, at_mut(&mut offset), to, NONE, 20000, 0);
    show("a pipe to a socket", splice(from, NONE, near, NONE, 1 << 20, 0));
    show("a socket to a pipe", splice(far, NONE, to, NONE, 5000, 0));
    show("the bytes", reads(from, 5000, 0));
    let mut moved = 0;
    while moved < 15000 {
        match splice(far, NONE, to, NONE, 1 << 20, 0) {
            count if count > 0 => moved += count,
            _ => break,
        }
    }
    show("the rest", moved);
    show("the bytes", reads(from, 15000, 5000));
    show("from an empty socket, which waits", alarmed(false, 0, || splice(far, NONE, to, NONE, 10, 0)));
    show("from an empty socket, NONBLOCK", alarmed(false, 0, || splice(far, NONE, to, NONE, 10, NONBLOCK)));
    call(FCNTL, [far, 4, O_NONBLOCK]);
    show("from an empty socket, O_NONBLOCK", splice(far, NONE, to, NONE, 10, 0));
    show("an offset for the socket", splice(far, at_mut(&mut offset), to, NONE, 10, 0));
    close(near);
    show("from a closed socket", splice(far, NONE, to, NONE, 10, 0));
    call(WRITE, [to, at("0123456789"), 10]);
    show("to a closed socket", alarmed_pipe(|| splice(from, NONE, far, NONE, 10, 0)));

    say("-- splice, closed pipes\n");
    show("the pipe still has", queued(from));
    call(READ, [from, at_mut(&mut byte), 10]);
    close(to);
    show("an empty pipe without a writer", splice(from, NONE, b, NONE, 10, 0));
    show("tee of it", call(TEE, [from, to2, 10, 0]));
    close(from2);
    offset = 0;
    show("to a pipe without a reader", alarmed_pipe(|| splice(a, at_mut(&mut offset), to2, NONE, 10, 0)));
    show("the offset stays", offset as i64);
    for fd in [a, b, from, to2, end, reader, writer, folder, null, zero, memory, quick_from, quick_to, far] {
        close(fd);
    }
}

/// `run` with SIGPIPE ignored.
fn alarmed_pipe(run: impl FnOnce() -> i64) -> i64 {
    call(SIGACTION, [13, at(&[1u64, 0, 0, 0]), 0, 8]);
    run()
}

fn tees() {
    say("-- tee\n");
    let a = make_a();
    let ([from, to], [from2, to2]) = (pipe(0), pipe(0));
    splice(a, NONE, to, NONE, 6000, 0);
    show("part", call(TEE, [from, to2, 1000, 0]));
    show("all", call(TEE, [from, to2, 1 << 20, 0]));
    show("the input still has", queued(from));
    show("the output has", queued(from2));
    show("the first bytes", reads(from2, 1000, 0));
    show("the bytes again", reads(from2, 6000, 0));
    show("the input's bytes", reads(from, 6000, 0));
    show("empty, NONBLOCK", call(TEE, [from, to2, 10, NONBLOCK]));
    show("empty, which waits", alarmed(false, 0, || call(TEE, [from, to2, 10, 0])));
    show("and goes on after a signal", alarmed(true, to, || call(TEE, [from, to2, 10, 0])));
    show("nothing", call(TEE, [from, to2, 0, 0]));
    show("an unknown flag", call(TEE, [from, to2, 10, 0x10]));
    show("to itself", call(TEE, [from, to, 10, 0]));
    show("from a file", call(TEE, [a, to2, 10, 0]));
    show("to a file", call(TEE, [from, a, 10, 0]));
    show("from no descriptor", call(TEE, [99, to2, 10, 0]));
    show("from the end that writes", call(TEE, [to, to2, 10, 0]));
    call(FCNTL, [to2, 4, O_WRONLY | O_NONBLOCK]);
    for length in [4096, 1] {
        while call(WRITE, [to2, at(&[0u8; 4096]), length]) > 0 {}
    }
    show("to a full pipe, O_NONBLOCK", call(TEE, [from, to2, 10, 0]));
    close(from2);
    show("to a pipe without a reader", alarmed_pipe(|| call(TEE, [from, to2, 10, 0])));
    for fd in [a, from, to, to2] {
        close(fd);
    }

    say("-- vmsplice\n");
    let [from, to] = pipe(0);
    make_a_bytes();
    let bytes = at(buffer());
    show("two buffers", call(VMSPLICE, [to, at(&[bytes, 1000, bytes + 1000, 500]), 2, 0]));
    show("the bytes", reads(from, 2000, 0));
    make_a_bytes();
    show("a gift", call(VMSPLICE, [to, at(&[bytes, 4096]), 1, 8]));
    let mut out = [0u8; 100];
    show("from the pipe", call(VMSPLICE, [from, at(&[at_mut(&mut out[..60]), 60, at_mut(&mut out[60..]), 40]), 2, 0]));
    show("the bytes", out.iter().enumerate().all(|(place, byte)| *byte == pattern(place)) as i64);
    show("the pipe still has", queued(from));
    let count = call(VMSPLICE, [to, at(&[bytes, LENGTH as u64]), 1, NONBLOCK]);
    show("more than the pipe takes, NONBLOCK", (count > 0 && count <= 65536) as i64);
    show("to a full pipe, NONBLOCK", call(VMSPLICE, [to, at(&[bytes, LENGTH as u64]), 1, NONBLOCK]));
    while queued(from) > 0 {
        call(READ, [from, bytes, LENGTH as u64]);
    }
    let count = alarmed(false, 0, || call(VMSPLICE, [to, at(&[bytes, LENGTH as u64]), 1, 0]));
    show("more than the pipe takes, and a signal", (count > 0 && count <= 65536) as i64);
    show("to a full pipe, which waits", alarmed(false, 0, || call(VMSPLICE, [to, at(&[bytes, LENGTH as u64]), 1, 0])));
    show("an address that is none", call(VMSPLICE, [from, at(&[8u64, 10]), 1, 0]));
    while queued(from) > 0 {
        call(READ, [from, bytes, LENGTH as u64]);
    }
    show("an address that is none", call(VMSPLICE, [to, at(&[8u64, 10]), 1, 0]));
    show("vectors that are none", call(VMSPLICE, [to, 8, 1, 0]));
    show("no buffer", call(VMSPLICE, [to, at(&[0u64, 0]), 0, 0]));
    show("too many buffers", call(VMSPLICE, [to, at(&[0u64, 0]), 1025, 0]));
    show("an unknown flag", call(VMSPLICE, [to, at(&[bytes, 10]), 1, 0x10]));
    show("a file", call(VMSPLICE, [open("a\0", O_RDWR), at(&[bytes, 10]), 1, 0]));
    show("no descriptor", call(VMSPLICE, [99, at(&[bytes, 10]), 1, 0]));
    show("from an empty pipe, NONBLOCK", call(VMSPLICE, [from, at(&[bytes, 10]), 1, NONBLOCK]));
    close(to);
    show("from a pipe without a writer", call(VMSPLICE, [from, at(&[bytes, 10]), 1, 0]));
    close(from);
}

/// sendfile and vmsplice to a pipe that has less room than they have bytes, and which
/// nobody reads meanwhile.
fn full_pipes() {
    say("-- sendfile and vmsplice, a pipe that fills\n");
    let a = make_a();
    let [from, to] = pipe(0);
    show("sendfile of more than the pipe takes", call(SENDFILE, [to, a, 0, LENGTH as u64]));
    show("the position", position(a));
    show("the bytes", reads(from, LENGTH, 0));
    show("the rest that fits", call(SENDFILE, [to, a, 0, 100]));
    show("the bytes", reads(from, LENGTH, 65536));
    call(FCNTL, [to, 4, O_WRONLY | O_NONBLOCK]);
    show("O_NONBLOCK", (call(SENDFILE, [to, a, 0, LENGTH as u64]) > 0) as i64);
    show("to a full pipe, O_NONBLOCK", call(SENDFILE, [to, a, 0, 100]));
    call(FCNTL, [to, 4, O_WRONLY]);
    show("to a full pipe, which waits", alarmed(false, 0, || call(SENDFILE, [to, a, 0, 100])));
    // Room comes first, also for an input that has no more bytes.
    call(LSEEK, [a, 0, 2]);
    show("at the end of the file, which waits", alarmed(false, 0, || call(SENDFILE, [to, a, 0, 100])));
    show("splice there, which waits", alarmed(false, 0, || splice(a, NONE, to, NONE, 100, 0)));
    show("splice there, NONBLOCK", splice(a, NONE, to, NONE, 100, NONBLOCK));
    let ends = pipe(0);
    close(ends[1]);
    show("splice of a pipe without a writer, which waits", alarmed(false, 0, || splice(ends[0], NONE, to, NONE, 100, 0)));
    show("splice of it, NONBLOCK", splice(ends[0], NONE, to, NONE, 100, NONBLOCK));
    show("tee of it, NONBLOCK", call(TEE, [ends[0], to, 100, NONBLOCK]));
    close(ends[0]);
    call(LSEEK, [a, 0, 0]);

    // The pipe's bytes go into the file that sendfile waits to read from, by the same open
    // file, whose position both use.
    let b = open("b\0", O_RDWR | O_CREAT | O_TRUNC);
    copy_file_range(a, at(&0u64), b, NONE, LENGTH as u64, 0);
    call(LSEEK, [b, 0, 0]);
    let sender = beside(0, || {
        let sent = call(SENDFILE, [to, b, 0, 4096]);
        call(EXIT, [if sent == 4096 { 0 } else { 1 }]);
    });
    call(EPOLL_PWAIT2, [call(EPOLL_CREATE1, [0]) as u64, at(&[0u64; 2]), 1, at(&[0u64, 50_000_000]), 0, 8]);
    show("splice to the file that sendfile reads", (splice(from, NONE, b, NONE, 65536, 0) > 0) as i64);
    show("and sendfile", ended(sender));
    show("which has sent", queued(from));
    for fd in [a, b, from, to] {
        close(fd);
    }

    let [from, to] = pipe(0);
    make_a_bytes();
    let bytes = at(buffer());
    let count = call(VMSPLICE, [to, at(&[bytes, LENGTH as u64]), 1, 0]);
    show("vmsplice of more than the pipe takes", (count > 60_000 && count <= 65536) as i64);
    show("the pipe has them", (queued(from) == count) as i64);
    for fd in [from, to] {
        close(fd);
    }
}

fn make_a_bytes() {
    for (place, byte) in buffer().iter_mut().enumerate() {
        *byte = pattern(place);
    }
}

fn vectors() {
    say("-- preadv2 and pwritev2\n");
    let a = make_a();
    let b = open("b\0", O_RDWR | O_CREAT | O_TRUNC);
    let mut out = [0u8; 100];
    let into = [at_mut(&mut out[..60]), 60, at_mut(&mut out[60..]), 40];
    show("at an offset", call(PREADV2, [a, at(&into), 2, 500, 0, 0]));
    show("the bytes", out.iter().enumerate().all(|(place, byte)| *byte == pattern(500 + place)) as i64);
    show("the position", position(a));
    show("at the position", call(PREADV2, [a, at(&into), 2, u64::MAX, 0, 0]));
    show("the position", position(a));
    show("at -2", call(PREADV2, [a, at(&into), 2, -2i64 as u64, 0, 0]));
    // One register has the whole offset, and the next one, for its high half where
    // registers have 32 bits, says nothing.
    for (what, number) in [("preadv2 with a high half", PREADV2), ("preadv with a high half", PREADV)] {
        out.fill(0);
        show(what, call(number, [a, at(&into), 2, 500, 1, 0]));
        show("the bytes at the low half", out.iter().enumerate().all(|(place, byte)| *byte == pattern(500 + place)) as i64);
    }
    show("RWF_HIPRI", call(PREADV2, [a, at(&into), 2, 0, 0, 1]));
    // Not each filesystem of Linux knows this one.
    let quick = call(PREADV2, [a, at(&into), 2, 0, 0, 8]);
    show("RWF_NOWAIT", (quick == 100 || quick == -95) as i64);
    show("an unknown flag", call(PREADV2, [a, at(&into), 2, 0, 0, 0x4000_0000]));
    show("no buffer", call(PREADV2, [a, at(&into), 0, 0, 0, 0]));
    show("no buffer, at the position", call(PREADV2, [a, at(&into), 0, u64::MAX, 0, 0]));
    show("too many buffers", call(PREADV2, [a, at(&into), 1025, 0, 0, 0]));
    show("no descriptor", call(PREADV2, [99, at(&into), 2, 0, 0, 0]));
    let from = [at("0123456789"), 6, at("0123456789") + 6, 4];
    show("a write at an offset", call(PWRITEV2, [b, at(&from), 2, 100, 0, 0]));
    show("the position", position(b));
    show("pwritev2 with a high half", call(PWRITEV2, [b, at(&from), 2, 100, 1, 0]));
    show("pwritev with a high half", call(PWRITEV, [b, at(&from), 2, 100, 1, 0]));
    show("the size", size(b));
    show("a write at the position", call(PWRITEV2, [b, at(&from), 2, u64::MAX, 0, 0]));
    show("the position", position(b));
    show("RWF_DSYNC", call(PWRITEV2, [b, at(&from), 2, 0, 0, 2]));
    show("RWF_SYNC", call(PWRITEV2, [b, at(&from), 2, 0, 0, 4]));
    show("RWF_APPEND at an offset", call(PWRITEV2, [b, at(&from), 2, 0, 0, 0x10]));
    show("the size", size(b));
    show("the position", position(b));
    show("RWF_APPEND at the position", call(PWRITEV2, [b, at(&from), 2, u64::MAX, 0, 0x10]));
    show("the size", size(b));
    show("the position", position(b));
    show("RWF_APPEND for a read", call(PREADV2, [b, at(&into), 2, 0, 0, 0x10]));
    show("RWF_SYNC for a read", call(PREADV2, [b, at(&into), 2, 0, 0, 4]));
    show("an unknown flag for a write", call(PWRITEV2, [b, at(&from), 2, 0, 0, 0x4000_0000]));
    let end = open("b\0", O_RDWR | O_APPEND);
    show("RWF_NOAPPEND at an offset", call(PWRITEV2, [end, at(&from), 2, 0, 0, 0x20]));
    show("the size", size(b));
    show("O_APPEND at an offset", call(PWRITEV2, [end, at(&from), 2, 0, 0, 0]));
    show("the size", size(b));
    show("the position", position(end));
    let memory = call(MEMFD, [at("m\0"), 0]) as u64;
    show("a file in memory", call(PWRITEV2, [memory, at(&from), 2, 0, 0, 0]));
    show("RWF_APPEND at an offset", call(PWRITEV2, [memory, at(&from), 2, 0, 0, 0x10]));
    call(FCNTL, [memory, 4, O_APPEND]);
    show("O_APPEND at an offset", call(PWRITEV2, [memory, at(&from), 2, 0, 0, 0]));
    show("RWF_NOAPPEND at an offset", call(PWRITEV2, [memory, at(&from), 2, 0, 0, 0x20]));
    show("the position", position(memory));
    show("the size", size(memory));
    close(memory);
    show("RWF_APPEND with RWF_NOAPPEND", call(PWRITEV2, [b, at(&from), 2, 0, 0, 0x30]));
    let ends = pipe(0);
    show("a pipe at the position", call(PWRITEV2, [ends[1], at(&from), 2, u64::MAX, 0, 0]));
    show("a pipe at an offset", call(PWRITEV2, [ends[1], at(&from), 2, 0, 0, 0]));
    show("a pipe read at the position", call(PREADV2, [ends[0], at(&into), 2, u64::MAX, 0, 0]));
    show("an empty pipe, RWF_NOWAIT", call(PREADV2, [ends[0], at(&into), 2, u64::MAX, 0, 8]));

    say("-- sync_file_range\n");
    for flags in [0, 1, 2, 4, 7, 8] {
        show("flags", call(SYNC_FILE_RANGE, sync_range(b, 0, 10, flags)));
    }
    show("to the end", call(SYNC_FILE_RANGE, sync_range(b, 0, 0, 7)));
    show("an offset of -1", call(SYNC_FILE_RANGE, sync_range(b, u64::MAX, 10, 2)));
    show("a length of -1", call(SYNC_FILE_RANGE, sync_range(b, 0, u64::MAX, 2)));
    show("a pipe", call(SYNC_FILE_RANGE, sync_range(ends[0], 0, 10, 2)));
    let null = open("/dev/null\0", O_RDWR);
    show("a device", call(SYNC_FILE_RANGE, sync_range(null, 0, 10, 2)));
    show("no descriptor", call(SYNC_FILE_RANGE, sync_range(99, 0, 10, 2)));
    for fd in [a, b, end, ends[0], ends[1], null] {
        close(fd);
    }
}

/// The arguments have the same order on both machines with 64-bit registers.
fn sync_range(fd: u64, from: u64, length: u64, flags: u64) -> [u64; 4] {
    [fd, from, length, flags]
}

fn epoll() {
    say("-- epoll_pwait2\n");
    let poll = call(EPOLL_CREATE1, [0]) as u64;
    let [from, to] = pipe(0);
    // struct epoll_event has no padding on x86-64: 4 bytes of events, 8 of data.
    let event = if cfg!(target_arch = "x86_64") { [1u32, 77, 0, 0] } else { [1u32, 0, 77, 0] };
    show("epoll_ctl", call(EPOLL_CTL, [poll, 1, from, at(&event)]));
    let mut events = [0u32; 8];
    let wait = |poll: u64, events: u64, most: u64, limit: u64| call(EPOLL_PWAIT2, [poll, events, most, limit, 0, 8]);
    let place = at_mut(&mut events);
    show("no time", wait(poll, place, 1, at(&[0u64, 0])));
    let now = || {
        let mut time = [0i64; 2];
        call(CLOCK_GETTIME, [1, at_mut(&mut time)]);
        time[0] * 1_000_000_000 + time[1]
    };
    let before = now();
    show("three milliseconds", wait(poll, place, 1, at(&[0u64, 3_000_000])));
    show("which passed", (now() - before >= 3_000_000) as i64);
    show("a billion nanoseconds", wait(poll, place, 1, at(&[0u64, 1_000_000_000])));
    show("less than no time", wait(poll, place, 1, at(&[-1i64 as u64, 0])));
    show("an address that is none", wait(poll, place, 1, 8));
    show("room for no event", wait(poll, place, 0, 0));
    show("no epoll", wait(from, place, 1, 0));
    show("no descriptor", wait(99, place, 1, 0));
    show("a signal", alarmed(false, 0, || wait(poll, place, 1, 0)));
    let blocked = 1u64 << 13;
    show("a mask that keeps it", alarmed(false, 0, || {
        call(EPOLL_PWAIT2, [poll, place, 1, at(&[0u64, 80_000_000]), at(&blocked), 8])
    }));
    show("a mask of another size", call(EPOLL_PWAIT2, [poll, place, 1, 0, at(&blocked), 4]));
    call(WRITE, [to, at("x"), 1]);
    show("something to read", wait(poll, place, 1, 0));
    show("its event", events.starts_with(&event) as i64);
    for fd in [poll, from, to] {
        close(fd);
    }
}

fn descriptors() {
    say("-- close_range\n");
    let first = open("a\0", 0);
    let second = open("a\0", 0);
    show("CLOSE_RANGE_CLOEXEC", call(CLOSE_RANGE, [first, second, 4]));
    show("the descriptors' flags", call(FCNTL, [first, 1]) + call(FCNTL, [second, 1]));
    show("CLOSE_RANGE_UNSHARE", call(CLOSE_RANGE, [second, second, 2]));
    show("which is closed", call(FCNTL, [second, 1]));
    show("both, to the last", call(CLOSE_RANGE, [first, u32::MAX as u64, 6]));
    show("which stays", call(FCNTL, [first, 1]));
    show("an unknown flag", call(CLOSE_RANGE, [first, first, 8]));
    show("the wrong way round", call(CLOSE_RANGE, [9, 8, 0]));
    close(first);
    // Of two processes with one table, one takes its own, and has another pipe by the
    // number that it closed there.
    let ([from, to], [from2, to2]) = (pipe(0), pipe(0));
    let other = beside(0x400, || {
        call(CLOSE_RANGE, [to, to, 2]);
        call(DUP3, [to2, to, 0]);
        call(WRITE, [to, at("x"), 1]);
    });
    show("CLOSE_RANGE_UNSHARE of a table of two", ended(other));
    show("a write there is not in the pipe of the other", queued(from));
    show("but in its own", queued(from2));
    for fd in [from, to, from2, to2] {
        close(fd);
    }

    say("-- openat2\n");
    call(MKDIRAT, [AT_FDCWD, at("d\0"), 0o755]);
    call(MKDIRAT, [AT_FDCWD, at("d/e\0"), 0o755]);
    let out = open("d/f\0", O_CREAT | O_WRONLY);
    call(WRITE, [out, at("in d"), 4]);
    close(out);
    for (text, name) in [
        ("f\0", "d/link\0"), ("../a\0", "d/up\0"), ("/f\0", "d/root\0"), ("e\0", "d/folder\0"), ("e/../f\0", "d/round\0"),
        ("loop\0", "d/loop\0"),
    ] {
        call(SYMLINKAT, [at(text), AT_FDCWD, at(name)]);
    }
    let d = open("d\0", O_DIRECTORY);
    let how = |path: &str, flags: u64, mode: u64, resolve: u64| {
        call(OPENAT2, [d, at(path), at(&[flags, mode, resolve]), 24])
    };
    show_fd("a file", how("f\0", 0, 0, 0));
    show_fd("a new file", how("new\0", O_CREAT | O_WRONLY, 0o600, 0));
    show("a structure that is too small", call(OPENAT2, [d, at("f\0"), at(&[0u64; 3]), 23]));
    show_fd("a larger one with nothing in it", call(OPENAT2, [d, at("f\0"), at(&[0u64; 4]), 32]));
    show("a larger one with something in it", call(OPENAT2, [d, at("f\0"), at(&[0u64, 0, 0, 1]), 32]));
    show("a larger one that is not a page", call(OPENAT2, [d, at("f\0"), at(&[0u64; 3]), 5000]));
    show("an address that is none", call(OPENAT2, [d, at("f\0"), 8, 24]));
    show("a mode without O_CREAT", how("f\0", 0, 0o600, 0));
    show("a mode with other bits", how("f\0", O_CREAT, 0o1_00600, 0));
    show("unknown flags", how("f\0", 1 << 40, 0, 0));
    show("an unknown flag of open", how("f\0", 1 << 30, 0, 0));
    show("O_PATH with O_RDWR", how("f\0", 0o10000000 | O_RDWR, 0, 0));
    show_fd("O_PATH with O_CLOEXEC", how("f\0", 0o10000000 | O_CLOEXEC, 0, 0));
    show("an unknown resolve", how("f\0", 0, 0, 0x40));
    show("BENEATH with IN_ROOT", how("f\0", 0, 0, 0x18));
    const NO_XDEV: u64 = 1;
    const NO_MAGICLINKS: u64 = 2;
    const NO_SYMLINKS: u64 = 4;
    const BENEATH: u64 = 8;
    const IN_ROOT: u64 = 0x10;
    const CACHED: u64 = 0x20;
    for (name, resolve) in [
        ("NO_XDEV", NO_XDEV), ("NO_MAGICLINKS", NO_MAGICLINKS), ("NO_SYMLINKS", NO_SYMLINKS), ("BENEATH", BENEATH),
        ("IN_ROOT", IN_ROOT), ("BENEATH and NO_SYMLINKS", BENEATH | NO_SYMLINKS),
    ] {
        say(name);
        say("\n");
        for path in [
            "f\0", "./f\0", "e/../f\0", "link\0", "folder/../f\0", "round\0", "up\0", "root\0", "loop\0", "../a\0", "../d/f\0", "..\0",
            "/f\0", "/proc/self/exe\0", "/proc/version\0", "none\0", "f/x\0",
        ] {
            say("  ");
            show_fd(&path[..path.len() - 1], how(path, 0, 0, resolve));
        }
    }
    show("NO_SYMLINKS and O_NOFOLLOW", how("link\0", O_NOFOLLOW, 0, NO_SYMLINKS));
    show("NO_SYMLINKS, O_PATH, and O_NOFOLLOW", how("link\0", O_NOFOLLOW | 0o10000000, 0, NO_SYMLINKS).min(0));
    show_fd("IN_ROOT makes a file", how("/made\0", O_CREAT | O_WRONLY, 0o600, IN_ROOT));
    show_fd("which is below", open("d/made\0", 0) as i64);
    show("BENEATH makes no file above", how("../made\0", O_CREAT | O_WRONLY, 0o600, BENEATH));
    let cached = how("f\0", 0, 0, CACHED);
    show("CACHED", if cached == -11 { 0 } else { cached.min(0) });
    show("CACHED with O_CREAT", how("f\0", O_CREAT | O_WRONLY, 0o600, CACHED));
    close(d);
    for name in ["f\0", "link\0", "up\0", "root\0", "folder\0", "round\0", "loop\0", "new\0", "made\0"] {
        let d = open("d\0", O_DIRECTORY);
        call(UNLINKAT, [d, at(name), 0]);
        close(d);
    }
    call(UNLINKAT, [AT_FDCWD, at("d/e\0"), 0x200]);
    call(UNLINKAT, [AT_FDCWD, at("d\0"), 0x200]);

    moved_away(BENEATH, IN_ROOT);

    say("-- pidfd_getfd\n");
    let own = call(GETPID, []) as u64;
    let me = call(PIDFD_OPEN, [own, 0]) as u64;
    let a = open("a\0", 0);
    call(LSEEK, [a, 123, 0]);
    let copy = call(PIDFD_GETFD, [me, a, 0]);
    show("a descriptor of its own", copy.min(0));
    show("has the position", position(copy as u64));
    show("and is close-on-exec", call(FCNTL, [copy as u64, 1]));
    show("a flag", call(PIDFD_GETFD, [me, a, 1]));
    show("no descriptor there", call(PIDFD_GETFD, [me, 99, 0]));
    show("no pidfd", call(PIDFD_GETFD, [a, a, 0]));
    show("no descriptor", call(PIDFD_GETFD, [99, a, 0]));

    say("-- kcmp\n");
    let other = open("a\0", 0);
    show("two of one open file", call(KCMP, [own, own, 0, a, copy as u64]));
    show("two open files", (call(KCMP, [own, own, 0, a, other]) > 0) as i64);
    show("which have an order", call(KCMP, [own, own, 0, a, other]) + call(KCMP, [own, own, 0, other, a]));
    show("no descriptor", call(KCMP, [own, own, 0, a, 99]));
    for kind in 1..=6 {
        show("the same of itself", call(KCMP, [own, own, kind, 0, 0]));
    }
    show("an unknown kind", call(KCMP, [own, own, 8, 0, 0]));
    show("no process", call(KCMP, [own, 0x3fff_fff0, 1, 0, 0]));
    for fd in [me, a, copy as u64, other] {
        close(fd);
    }

    say("-- mlock2\n");
    let page = call(MMAP, [0, 8192, 3, 0x22, u64::MAX, 0]) as u64;
    show("no flags", call(MLOCK2, [page, 4096, 0]));
    show("MLOCK_ONFAULT", call(MLOCK2, [page, 8192, 1]));
    show("an unknown flag", call(MLOCK2, [page, 4096, 2]));
    show("no memory there", call(MLOCK2, [1 << 40, 4096, 0]));
}

/// openat2 with a path that leaves a folder by its "..", which another process moves out of
/// the root and back meanwhile. A walk that would end outside is refused.
fn moved_away(beneath: u64, in_root: u64) {
    say("-- openat2 while a folder moves out of the root\n");
    let folders = ["c\0", "c/in\0", "c/in/sub\0", "c/in/sub/deep\0", "c/out\0"];
    for name in folders {
        call(MKDIRAT, [AT_FDCWD, at(name), 0o755]);
    }
    for (name, text) in [("c/in/file\0", "in"), ("c/out/file\0", "out")] {
        let fd = open(name, O_CREAT | O_WRONLY);
        call(WRITE, [fd, at(text), text.len() as u64]);
        close(fd);
    }
    let [from, to] = pipe(O_NONBLOCK);
    let mover = beside(0, || {
        close(to);
        // Until the other end is closed.
        while call(READ, [from, at_mut(&mut [0u8]), 1]) != 0 {
            for [old, new] in [["c/in/sub\0", "c/out/sub\0"], ["c/out/sub\0", "c/in/sub\0"]] {
                call(RENAMEAT2, [AT_FDCWD, at(old), AT_FDCWD, at(new), 0]);
            }
        }
    });
    let root = open("c/in\0", O_DIRECTORY);
    for (name, resolve) in [("BENEATH", beneath), ("IN_ROOT", in_root)] {
        for path in ["sub/../file\0", "sub/deep/../../file\0"] {
            let (mut outside, mut other) = (0, 0);
            for _ in 0..50_000 {
                let fd = call(OPENAT2, [root, at(path), at(&[0, 0, resolve]), 24]);
                let mut first = [0u8];
                if fd >= 0 {
                    call(READ, [fd as u64, at_mut(&mut first), 1]);
                    close(fd as u64);
                    outside += (first[0] != b'i') as i64;
                } else {
                    // ENOENT while it is away, EAGAIN, and EXDEV.
                    other += ![-2, -11, -18].contains(&fd) as i64;
                }
            }
            say(name);
            say(" ");
            say(&path[..path.len() - 1]);
            show(", opened outside", outside);
            show("  with another error", other);
        }
    }
    close(to);
    show("the other process", ended(mover));
    close(from);
    close(root);
    for name in ["c/in/file\0", "c/out/file\0"] {
        call(UNLINKAT, [AT_FDCWD, at(name), 0]);
    }
    for name in folders.iter().rev() {
        call(UNLINKAT, [AT_FDCWD, at(*name), 0x200]);
    }
}

/// Nothing here has the right to set a clock, so no clock moves.
fn clocks() {
    say("-- settimeofday\n");
    let user = call(SETRESUID, [65534, 65534, 65534]);
    show("setresuid", user);
    // The user can have the right all the same (capabilities(7)).
    let version = [0x2008_0522u32, 0];
    if user != 0 || call(CAPSET, [at(&version), at(&[0u32; 6])]) != 0 {
        say("the right to set the clock stays, so nothing here asks to set it\n");
        call(EXIT, [1]);
    }
    show("nothing to set", call(SETTIMEOFDAY, [0, 0]));
    show("the time", call(SETTIMEOFDAY, [at(&[1_700_000_000u64, 0]), 0]));
    show("the time zone", call(SETTIMEOFDAY, [0, at(&[0i32; 2])]));
    show("a million microseconds", call(SETTIMEOFDAY, [at(&[1_700_000_000u64, 1_000_000]), 0]));
    show("a time before the first", call(SETTIMEOFDAY, [at(&[-1i64, 0]), 0]));
    show("an address that is none", call(SETTIMEOFDAY, [8, 0]));
    say("-- clock_settime\n");
    let now = [1_700_000_000u64, 0];
    for clock in 0..=12 {
        show("clock", clock);
        show("  the time", call(CLOCK_SETTIME, [clock as u64, at(&now)]));
        show("  a billion nanoseconds", call(CLOCK_SETTIME, [clock as u64, at(&[1u64, 1_000_000_000])]));
        show("  an address that is none", call(CLOCK_SETTIME, [clock as u64, 8]));
        // struct timex is 26 words, with the modes in the first.
        let mut record = [0u64; 26];
        let state = call(CLOCK_ADJTIME, [clock as u64, at_mut(&mut record)]);
        show("  clock_adjtime that reads", state.min(0));
        record[0] = 2;
        show("  clock_adjtime that sets", call(CLOCK_ADJTIME, [clock as u64, at(&record)]).min(0));
        show("  clock_adjtime of an address that is none", call(CLOCK_ADJTIME, [clock as u64, 8]).min(0));
    }
    say("-- clock_adjtime\n");
    let mut record = [0u64; 26];
    show("reads", call(CLOCK_ADJTIME, [0, at_mut(&mut record)]).min(0));
    show("the tick", record[11] as i64);
    show("the tolerance", record[8] as i64);
    let mut old = [0u64; 26];
    show("adjtimex", call(ADJTIMEX, [at_mut(&mut old)]).min(0));
    show("which has the same", (old[2] == record[2] && old[11] == record[11] && old[20] == record[20]) as i64);
    record[0] = 0xa001;
    show("ADJ_OFFSET_SS_READ", call(CLOCK_ADJTIME, [0, at_mut(&mut record)]).min(0));
    record[0] = 0x100;
    show("ADJ_SETOFFSET", call(CLOCK_ADJTIME, [0, at_mut(&mut record)]).min(0));
}

fn attribute() {
    say("-- the attribute S\n");
    let fd = open("s\0", O_RDWR | O_CREAT);
    const GETFLAGS: u64 = 0x8008_6601;
    const SETFLAGS: u64 = 0x4008_6602;
    let set = |fd: u64, flags: u64| call(IOCTL, [fd, SETFLAGS, at(&[flags])]);
    let get = |fd: u64| {
        let mut flags = [0u64];
        call(IOCTL, [fd, GETFLAGS, at_mut(&mut flags)]);
        (flags[0] & 0x1_0008) as i64
    };
    show("set", set(fd, 8));
    show("it is there", get(fd));
    show("a write", call(WRITE, [fd, at("kept"), 4]));
    show("fcntl's flags have no O_SYNC", ((call(FCNTL, [fd, 3]) as u64) & O_SYNC) as i64);
    show("taken away", set(fd, 0));
    show("it is gone", get(fd));
    show("D of a file", set(fd, 0x1_0000));
    close(fd);
    call(MKDIRAT, [AT_FDCWD, at("sd\0"), 0o755]);
    let folder = open("sd\0", O_DIRECTORY);
    show("S and D of a folder", set(folder, 0x1_0008));
    show("they are there", get(folder));
    let below = call(OPENAT, [folder, at("new\0"), O_CREAT | O_RDWR, 0o600]) as u64;
    show("a new file in it has", get(below));
    call(MKDIRAT, [folder, at("deep\0"), 0o755]);
    let deep = call(OPENAT, [folder, at("deep\0"), O_DIRECTORY]) as u64;
    show("a new folder in it has", get(deep));
    close(deep);
    close(below);
    call(UNLINKAT, [folder, at("new\0"), 0]);
    call(UNLINKAT, [folder, at("deep\0"), 0x200]);
    close(folder);
    call(UNLINKAT, [AT_FDCWD, at("sd\0"), 0x200]);
    call(UNLINKAT, [AT_FDCWD, at("s\0"), 0]);
}

/// A struct iocb: 77 is its data, which comes back with the event.
fn block(kind: u64, fd: u64, bytes: u64, length: u64, offset: u64) -> [u64; 8] {
    [77, 0, kind | fd << 32, bytes, length, offset, 0, 0]
}

fn asynchronous() {
    say("-- io_setup\n");
    let mut context = 0u64;
    show("no events", call(IO_SETUP, [0, at_mut(&mut context)]));
    show("an address that is none", call(IO_SETUP, [8, 8]));
    context = 1;
    show("a context that is not 0", call(IO_SETUP, [8, at_mut(&mut context)]));
    context = 0;
    show("eight events", call(IO_SETUP, [8, at_mut(&mut context)]));
    show("a context", (context != 0) as i64);

    say("-- io_submit\n");
    let a = make_a();
    let b = open("b\0", O_RDWR | O_CREAT | O_TRUNC);
    let mut out = [0u8; 100];
    let mut events = [[0u64; 4]; 8];
    let submit = |blocks: &[u64]| call(IO_SUBMIT, [context, blocks.len() as u64, at(blocks)]);
    // One request, and what its event says when there is one.
    let mut one = |what: &str, request: [u64; 8]| {
        let count = submit(&[at(&request)]);
        show(what, count);
        if count == 1 {
            show("  events", call(IO_GETEVENTS, [context, 1, 8, at_mut(&mut events), 0]));
            show("  the data", events[0][0] as i64);
            show("  the request", (events[0][1] == at(&request)) as i64);
            show("  the result", events[0][2] as i64);
            show("  the second result", events[0][3] as i64);
        }
    };
    const PREAD_ONE: u64 = 0;
    const PWRITE_ONE: u64 = 1;
    let digits = at("0123456789");
    one("a read", block(PREAD_ONE, a, at_mut(&mut out), 100, 500));
    show("the bytes", out.iter().enumerate().all(|(place, byte)| *byte == pattern(500 + place)) as i64);
    show("the position stays", position(a));
    one("a read at the end", block(PREAD_ONE, a, at_mut(&mut out), 100, LENGTH as u64 - 10));
    one("a read past the end", block(PREAD_ONE, a, at_mut(&mut out), 100, LENGTH as u64 + 10));
    one("a write", block(PWRITE_ONE, b, digits, 10, 1000));
    show("the size", size(b));
    one("vectors read", block(7, a, at(&[at_mut(&mut out[..60]), 60, at_mut(&mut out[60..]), 40]), 2, 300));
    show("the bytes", out.iter().enumerate().all(|(place, byte)| *byte == pattern(300 + place)) as i64);
    one("vectors written", block(8, b, at(&[digits, 6, digits + 6, 4]), 2, 2000));
    show("the size", size(b));
    one("a flush", block(2, b, 0, 0, 0));
    one("a flush of the bytes", block(3, b, 0, 0, 0));
    one("a flush with a length", block(2, b, 0, 1, 0));
    one("no kind of request", block(99, a, at_mut(&mut out), 10, 0));
    one("nothing to do", block(6, a, 0, 0, 0));
    one("no descriptor", block(PREAD_ONE, 99, at_mut(&mut out), 10, 0));
    one("an offset of -1", block(PREAD_ONE, a, at_mut(&mut out), 10, u64::MAX));
    one("a length of -1", block(PREAD_ONE, a, at_mut(&mut out), u64::MAX, 0));
    one("a length of 0", block(PREAD_ONE, a, at_mut(&mut out), 0, 0));
    one("an address that is none", block(PREAD_ONE, a, 8, 10, 0));
    one("too many vectors", block(7, a, at(&[0u64; 2]), 1025, 0));
    let writer = open("b\0", O_WRONLY);
    one("a read of a file for writing", block(PREAD_ONE, writer, at_mut(&mut out), 10, 0));
    one("a write of a file for reading", block(PWRITE_ONE, open("a\0", 0), digits, 10, 0));
    one("a folder", block(PREAD_ONE, open(".\0", O_DIRECTORY), at_mut(&mut out), 10, 0));
    let mut odd = block(PWRITE_ONE, b, digits, 10, 0);
    odd[1] = 2 << 32;
    one("RWF_DSYNC", odd);
    odd[1] = 0x4000_0000 << 32;
    one("an unknown RWF", odd);
    odd[1] = 0;
    odd[6] = 1;
    one("something in the reserved field", odd);
    odd[6] = 0;
    odd[7] = 8;
    one("an unknown flag", odd);
    let signal = call(EVENTFD2, [0, O_NONBLOCK]) as u64;
    odd[7] = 1 | signal << 32;
    one("an eventfd", odd);
    let mut count = [0u64];
    show("which reads", call(READ, [signal, at_mut(&mut count), 8]));
    show("its count", count[0] as i64);
    odd[7] = 1 | a << 32;
    one("a file as the eventfd", odd);
    odd[7] = 1 | 99 << 32;
    one("no eventfd", odd);
    let [from, to] = pipe(0);
    one("a write to a pipe", block(PWRITE_ONE, to, digits, 10, 0));
    show("the pipe has", queued(from));
    one("a read of a pipe", block(PREAD_ONE, from, at_mut(&mut out), 10, 0));
    one("a flush of a pipe", block(2, from, 0, 0, 0));
    show("no requests", submit(&[]));
    show("less than none", call(IO_SUBMIT, [context, u64::MAX, 0]));
    show("an address that is none", call(IO_SUBMIT, [context, 1, 8]));
    show("a request that is none", submit(&[8]));
    show("a context that is none", call(IO_SUBMIT, [0, 1, 8]));
    let good = block(PREAD_ONE, a, at_mut(&mut out), 10, 0);
    let bad = block(PREAD_ONE, 99, at_mut(&mut out), 10, 0);
    show("two, and one that is refused", submit(&[at(&good), at(&good), at(&bad), at(&good)]));

    say("-- io_getevents\n");
    let get = |least: u64, most: u64, events: u64, time: u64| call(IO_GETEVENTS, [context, least, most, events, time]);
    let place = at_mut(&mut events);
    show("one of the two", get(1, 1, place, 0));
    show("the other", get(0, 8, place, 0));
    show("none, at once", get(0, 8, place, 0));
    show("one, and no time", get(1, 8, place, at(&[0u64, 0])));
    show("one, and three milliseconds", get(1, 8, place, at(&[0u64, 3_000_000])));
    show("less than no time, and a signal", alarmed(false, 0, || get(1, 8, place, at(&[-1i64 as u64, 0]))));
    show("a billion nanoseconds, and a signal", alarmed(false, 0, || get(1, 8, place, at(&[0u64, 1_000_000_000]))));
    show("a time that is none", get(1, 8, place, 8));
    show("more than there is room for", get(9, 8, place, 0));
    show("less than none", get(u64::MAX, 8, place, 0));
    show("room for none", get(0, 0, place, 0));
    show("a signal", alarmed(false, 0, || get(1, 8, place, 0)));
    submit(&[at(&good)]);
    show("one of two, and a signal", alarmed(false, 0, || get(2, 8, place, 0)));
    submit(&[at(&good)]);
    show("one of two, and three milliseconds", get(2, 8, place, at(&[0u64, 3_000_000])));
    submit(&[at(&good)]);
    show("an address that is none", get(1, 8, 8, 0));
    show("and then", get(0, 8, place, 0));
    show("a context that is none", call(IO_GETEVENTS, [0, 0, 8, place, 0]));
    let blocked = 1u64 << 13;
    show("io_pgetevents with a mask that keeps the signal", alarmed(false, 0, || {
        call(IO_PGETEVENTS, [context, 1, 8, place, at(&[0u64, 80_000_000]), at(&[at(&blocked), 8])])
    }));
    show("a mask of another size", call(IO_PGETEVENTS, [context, 0, 8, place, 0, at(&[at(&blocked), 4])]));
    show("no mask", call(IO_PGETEVENTS, [context, 0, 8, place, 0, 0]));

    say("-- the ring at a context's address\n");
    let mut other = 0u64;
    show("a context", call(IO_SETUP, [100, at_mut(&mut other)]));
    // SAFETY: a context's address is that of its ring, which io_destroy unmaps.
    let word = |place: u64| unsafe { ((other + place * 4) as *const u32).read_volatile() } as i64;
    show("room for the events", (word(1) > 100) as i64);
    for (what, place) in [("the magic number", 4), ("compatible features", 5), ("others", 6), ("the header's length", 7)] {
        show(what, word(place));
    }
    show("the head", word(2));
    show("the tail", word(3));
    let both = [at(&good), at(&good)];
    show("two requests", call(IO_SUBMIT, [other, 2, at(&both)]));
    show("the head", word(2));
    show("the tail", word(3));
    show("the first event's data", word(8));
    show("its result", word(12));
    show("one of them", call(IO_GETEVENTS, [other, 1, 1, place, 0]));
    show("the head", word(2));
    // A program can take an event out itself.
    // SAFETY: as above.
    unsafe { ((other + 8) as *mut u32).write_volatile(2) };
    show("none is left", call(IO_GETEVENTS, [other, 0, 8, place, 0]));
    let mut taken = 0;
    while call(IO_SUBMIT, [other, 2, at(&both)]) == 2 && taken < 100_000 {
        taken += 2;
    }
    show("it fills", (taken >= 100 && taken < 100_000) as i64);
    show("and then", call(IO_SUBMIT, [other, 1, at(&both)]));
    let mut got = 0;
    while let count @ 1.. = call(IO_GETEVENTS, [other, 0, 8, place, 0]) {
        got += count;
    }
    show("each comes out", (got >= taken) as i64);
    show("the head is the tail", (word(2) == word(3)) as i64);
    show("a request", call(IO_SUBMIT, [other, 1, at(&both)]));
    show("its event", call(IO_GETEVENTS, [other, 0, 8, place, 0]));
    let child = beside(0, || {
        call(EXIT, [(word(4) != 0xa10a_10a1 || call(IO_DESTROY, [other]) != -22) as u64]);
    });
    show("a child has the ring, and no context", ended(child));
    show("io_destroy", call(IO_DESTROY, [other]));
    // Other memory where a ring was is nobody's but the program's.
    other = 0;
    call(IO_SETUP, [8, at_mut(&mut other)]);
    call(MUNMAP, [other, 4096]);
    let page = call(MMAP, [other, 4096, 3, 0x32, u64::MAX, 0]) as u64;
    show("other memory at a ring's address", (page == other) as i64);
    // SAFETY: the page is this program's, from the call above.
    let page = unsafe { &mut *(page as *mut [u64; 512]) };
    page.fill(0x5a5a);
    show("io_submit", call(IO_SUBMIT, [other, 1, at(&both)]));
    show("io_destroy", call(IO_DESTROY, [other]));
    show("the memory is as it was", core::hint::black_box(&*page).iter().all(|word| *word == 0x5a5a) as i64);
    call(MUNMAP, [other, 4096]);

    // A context goes by its ring: without one it has no name, and it ends with the process.
    say("-- a ring that is unmapped or moved\n");
    let part = beside(0, || {
        let mut other = 0u64;
        show("half of all events", call(IO_SETUP, [40_000, at_mut(&mut other)]));
        show("munmap", call(MUNMAP, [other, 40_000 * 32]));
        show("io_submit", call(IO_SUBMIT, [other, 1, at(&both)]));
        show("io_getevents", call(IO_GETEVENTS, [other, 0, 8, place, 0]));
        show("io_destroy", call(IO_DESTROY, [other]));
        let mut more = 0u64;
        show("half of all events again", call(IO_SETUP, [40_000, at_mut(&mut more)]));
    });
    show("the process", ended(part));
    other = 0;
    show("half of all events after it", call(IO_SETUP, [40_000, at_mut(&mut other)]));
    show("io_destroy", call(IO_DESTROY, [other]));
    other = 0;
    call(IO_SETUP, [8, at_mut(&mut other)]);
    // SAFETY: as above.
    let places = unsafe { ((other + 4) as *const u32).read_volatile() };
    let length = (u64::from(places) + 1) * 32;
    let free = call(MMAP, [0, length, 0, 0x22, u64::MAX, 0]) as u64;
    let moved = call(MREMAP, [other, length, length, 3, free]);
    show("mremap", moved.min(0));
    show("io_submit by the old address", call(IO_SUBMIT, [other, 1, at(&both)]));
    show("io_destroy by the old address", call(IO_DESTROY, [other]));
    show("io_submit by the new one", call(IO_SUBMIT, [moved as u64, 1, at(&both)]));
    show("io_getevents", call(IO_GETEVENTS, [moved as u64, 1, 8, place, 0]));
    show("io_destroy", call(IO_DESTROY, [moved as u64]));

    say("-- io_cancel and io_destroy\n");
    show("a request that is done", call(IO_CANCEL, [context, at(&good), place]));
    show("a request that is none", call(IO_CANCEL, [context, 8, place]));
    submit(&[at(&good)]);
    show("a context with an event", call(IO_DESTROY, [context]));
    show("again", call(IO_DESTROY, [context]));
    show("none", call(IO_DESTROY, [0]));
    show("io_submit after it", submit(&[at(&good)]));
    for fd in [a, b, writer, signal, from, to] {
        close(fd);
    }
}

/// The flushes of every BreenFS mount since it was mounted.
fn flushes() -> i64 {
    static mut TEXT: [u8; 1 << 17] = [0; 1 << 17];
    // SAFETY: this program has one thread, and no reference outlives this call.
    let text = unsafe { &mut *addr_of_mut!(TEXT) };
    let fd = open("/proc/breenix/fs-mutation-costs\0", 0);
    let mut length = 0;
    while length < text.len() {
        match call(READ, [fd, at_mut(&mut text[length..]), (text.len() - length) as u64]) {
            count if count > 0 => length += count as usize,
            _ => break,
        }
    }
    close(fd);
    let field = b" breenfs device_flushes=";
    let mut sum = 0;
    for line in text[..length].split(|byte| *byte == b'\n') {
        if let Some(place) = line.windows(field.len()).position(|part| part == field) {
            sum += line[place + field.len()..].iter().fold(0, |value, digit| value * 10 + i64::from(digit - b'0'));
        }
    }
    sum
}

/// How many of eight turns of `run` flushed the disk.
fn flushing(what: &str, run: impl FnMut()) {
    flushing_after(what, || {}, run);
}

/// The same, with `before_it` before each turn and not counted.
fn flushing_after(what: &str, mut before_it: impl FnMut(), mut run: impl FnMut()) {
    let mut kept = 0;
    for _ in 0..8 {
        before_it();
        let before = flushes();
        run();
        kept += (flushes() > before) as i64;
    }
    show(what, kept);
}

fn flush() {
    say("-- flushes, of eight turns each\n");
    let a = make_a();
    let bytes = [0x5au8; 4096];
    let write = |fd: u64| {
        call(LSEEK, [fd, 0, 0]);
        call(WRITE, [fd, at(&bytes), 4096]);
    };
    let fd = open("s\0", O_RDWR | O_CREAT);
    flushing("a write", || write(fd));
    call(IOCTL, [fd, 0x4008_6602, at(&[8u64])]);
    flushing("a write with the attribute S", || write(fd));
    let mut length = 0;
    flushing("truncate with it", || {
        length += 5000;
        call(TRUNCATE, [at("s\0"), length]);
    });
    flushing_after("an open with O_TRUNC", || write(fd), || {
        close(open("s\0", O_WRONLY | O_TRUNC));
    });
    call(DUP3, [fd, 9, 0]);
    flushing_after("the same of its descriptor", || write(fd), || {
        close(open("/proc/self/fd/9\0", O_WRONLY | O_TRUNC));
    });
    close(9);
    let vector = [at(&bytes), 100];
    call(IOCTL, [fd, 0x4008_6602, at(&[0u64])]);
    flushing("pwritev2 with RWF_DSYNC", || { call(PWRITEV2, [fd, at(&vector), 1, 0, 0, 2]); });
    flushing("pwritev2 without", || { call(PWRITEV2, [fd, at(&vector), 1, 0, 0, 0]); });
    let kept = open("s\0", O_WRONLY | O_SYNC);
    let mut offset = 0u64;
    flushing("copy_file_range with O_SYNC", || {
        offset = 0;
        copy_file_range(a, at_mut(&mut offset), kept, NONE, 100_000, 0);
    });
    let [from, to] = pipe(0);
    flushing("splice with O_SYNC", || {
        call(WRITE, [to, at(&bytes), 4096]);
        splice(from, NONE, kept, NONE, 4096, 0);
    });
    flushing("sync_file_range", || {
        write(fd);
        call(SYNC_FILE_RANGE, sync_range(fd, 0, 0, 7));
    });
    for fd in [a, fd, kept, from, to] {
        close(fd);
    }
    call(UNLINKAT, [AT_FDCWD, at("s\0"), 0]);
}

/// The stack at the start: the count of the arguments, and their addresses.
#[no_mangle]
unsafe extern "C" fn run(stack: *const u64) -> ! {
    // SAFETY: exec put the arguments there, and each ends in a zero byte.
    let (count, given) = unsafe { (*stack as usize, stack.add(1) as *const *const u8) };
    let asked = |name: &str| {
        (1..count).any(|place| {
            // SAFETY: as above.
            let word = unsafe { *given.add(place) };
            (0..).zip(name.bytes().chain([0])).all(|(index, byte)| unsafe { *word.add(index) } == byte)
        })
    };
    let made = call(MKDIRAT, [AT_FDCWD, at("linux-calls.d\0"), 0o755]);
    show("a directory to work in", made);
    // Files in one that was there before are not this program's.
    if made != 0 || call(CHDIR, [at("linux-calls.d\0")]) != 0 {
        call(EXIT, [1]);
    }
    close(make_a());
    if asked("copy") {
        copy_files();
        splices();
        tees();
        full_pipes();
    }
    if asked("files") {
        vectors();
        epoll();
        descriptors();
    }
    if asked("sync") {
        attribute();
    }
    if asked("aio") {
        asynchronous();
    }
    if asked("flush") {
        flush();
    }
    if asked("errors") {
        about_itself::errors();
    }
    if asked("locks") {
        about_itself::locks();
    }
    if asked("tcp") {
        net::tcp();
    }
    if asked("taskstats") {
        net::delays();
    }
    for name in ["a\0", "b\0"] {
        call(UNLINKAT, [AT_FDCWD, at(name), 0]);
    }
    call(CHDIR, [at("..\0")]);
    show("which is empty again", call(UNLINKAT, [AT_FDCWD, at("linux-calls.d\0"), 0x200]));
    if asked("clock") {
        clocks();
    }
    // SAFETY: the program has one thread.
    let _ = unsafe { *addr_of!(RUNG) };
    call(FTRUNCATE, [u64::MAX, 0]);
    call(EXIT, [0]);
    loop {}
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    say("the program itself failed\n");
    call(EXIT, [101]);
    loop {}
}
