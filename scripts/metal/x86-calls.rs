//! A static x86-64 program that needs no library and no argument. It checks the
//! system calls that only x86-64 has (each against its manual page), and that
//! every promise to have data on the disk flushes the disk. Build it with
//!
//!     rustc --edition=2021 -O -C panic=abort --target x86_64-unknown-none \
//!         -C relocation-model=static -C link-arg=-no-pie scripts/metal/x86-calls.rs -o x86-calls
//!
//! and run it in a directory on the disk to check. It works in a new directory
//! there, x86-calls.d, and removes it. It writes a line for each check, `ok` or
//! `FAIL` with what it got, and ends with status 0 when none failed.
#![no_std]
#![no_main]
use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicUsize, Ordering};

global_asm!(".global _start", "_start:", "and rsp, -16", "call run");

const EBADF: i64 = -9;
const EFAULT: i64 = -14;
const EINVAL: i64 = -22;
const ENOENT: i64 = -2;
const O_DIRECTORY: u64 = 0o200000;
const O_DSYNC: u64 = 0o10000;
const O_SYNC: u64 = 0o4010000;
const AT_FDCWD: u64 = -100i64 as u64;

static FAILED: AtomicUsize = AtomicUsize::new(0);

/// A system call by its number.
fn call<const N: usize>(number: u64, given: [u64; N]) -> i64 {
    let mut a = [0u64; 6];
    a[..N].copy_from_slice(&given);
    let result: i64;
    // SAFETY: the kernel writes only to buffers that the callers below own for the
    // length of the call, and it changes rax, rcx, and r11 alone.
    unsafe {
        asm!("syscall", inlateout("rax") number as i64 => result, in("rdi") a[0], in("rsi") a[1], in("rdx") a[2],
            in("r10") a[3], in("r8") a[4], in("r9") a[5], out("rcx") _, out("r11") _, options(nostack));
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
    call(1, [1, at(text), text.len() as u64]);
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
    call(1, [1, at(&digits[from..]), (digits.len() - from) as u64]);
}

/// One line for one check.
fn is(what: &str, got: i64, wanted: i64) {
    say(if got == wanted { "ok   " } else { "FAIL " });
    say(what);
    if got != wanted {
        FAILED.fetch_add(1, Ordering::Relaxed);
        say(": got ");
        say_number(got);
        say(", not ");
        say_number(wanted);
    }
    say("\n");
}

fn holds(what: &str, true_now: bool) {
    is(what, true_now as i64, 1);
}

/// x86-64's `struct stat`: st_dev, st_ino, st_nlink, the mode, and the times.
fn stat(path: &str) -> [u64; 18] {
    let mut stat = [0u64; 18];
    if call(4, [at(path), at_mut(&mut stat)]) != 0 {
        stat = [u64::MAX; 18];
    }
    stat
}

fn mode(path: &str) -> i64 {
    (stat(path)[3] & 0o7777) as i64
}

/// st_atime and st_mtime, seconds and nanoseconds.
fn times(path: &str) -> [u64; 4] {
    let stat = stat(path);
    [stat[9], stat[10], stat[11], stat[12]]
}

fn directory_entries() {
    is("mkdir", call(83, [at("list\0"), 0o755]), 0);
    let long = "list/a-name-that-is-longer-than-one-word\0";
    for name in ["list/a\0", long] {
        call(3, [call(85, [at(name), 0o644]) as u64]);
    }
    let dir = call(2, [at("list\0"), O_DIRECTORY, 0]) as u64;
    is("getdents with room for no record", call(78, [dir, at(&[0u8; 8]), 8]), EINVAL);
    let mut records = [0u8; 1024];
    let length = call(78, [dir, at_mut(&mut records), 1024]);
    holds("getdents gives records", length > 0);
    let (mut from, mut names, mut right) = (0usize, 0, true);
    while from < length.max(0) as usize {
        let word = |at: usize| u64::from_ne_bytes(records[at..at + 8].try_into().unwrap_or([0; 8]));
        let size = u16::from_ne_bytes([records[from + 16], records[from + 17]]) as usize;
        if size < 20 || from + size > length as usize {
            right = false;
            break;
        }
        let name = &records[from + 18..from + size - 1];
        let kind = records[from + size - 1];
        let end = name.iter().position(|byte| *byte == 0).unwrap_or(name.len());
        names += 1;
        right &= match &name[..end] {
            b"." | b".." => kind == 4 && (end != 1 || word(from) == stat("list\0")[1]),
            b"a" => kind == 8 && word(from) == stat("list/a\0")[1],
            other => other == &long.as_bytes()[5..long.len() - 1] && kind == 8 && word(from) == stat(long)[1],
        };
        from += size;
    }
    is("getdents names", names, 4);
    holds("getdents inodes, names, and types", right);
    is("getdents at the end", call(78, [dir, at_mut(&mut records), 1024]), 0);
    is("getdents of no descriptor", call(78, [99, at_mut(&mut records), 1024]), EBADF);
    call(3, [dir]);
    for name in ["list/a\0", long] {
        call(87, [at(name)]);
    }
    is("rmdir", call(84, [at("list\0")]), 0);
}

/// The bytes of the entries from here to the end, or an error. A listing that
/// says 0 is asked again, since only the end says it twice.
fn rest_of(number: u64, dir: u64) -> i64 {
    let mut records = [0u8; 4096];
    let mut bytes = 0;
    loop {
        match call(number, [dir, at_mut(&mut records), 4096]) {
            0 => return bytes,
            error if error < 0 => return error,
            length => bytes += length,
        }
    }
}

/// getdents(2): a buffer too small for the next entry is EINVAL, and 0 is the end
/// alone, for the old call and the newer one on every kind of folder.
fn small_buffers() {
    call(83, [at("few\0"), 0o755]);
    call(3, [call(85, [at("few/a-name-that-is-longer-than-one-word\0"), 0o644]) as u64]);
    for (number, name) in [(78, "getdents"), (217, "getdents64")] {
        for folder in ["few\0", "/proc\0", "/proc/net\0", "/proc/self/fd\0", "/sys\0", "/dev\0", "/dev/pts\0"] {
            say(name);
            say(" of ");
            say(&folder[..folder.len() - 1]);
            say(":\n");
            let dir = call(2, [at(folder), O_DIRECTORY, 0]);
            if dir < 0 {
                is("  open", dir, 0);
                continue;
            }
            let dir = dir as u64;
            let mut records = [0u8; 24];
            is("  no room for the first entry", call(number, [dir, at_mut(&mut records), 8]), EINVAL);
            // Room for the short names alone.
            let mut last = 1;
            while last > 0 {
                last = call(number, [dir, at_mut(&mut records), 24]);
            }
            let rest = rest_of(number, dir);
            is("  0 at the end, and EINVAL before it", last, if rest == 0 { 0 } else { EINVAL });
            holds("  a larger buffer reads on", rest >= 0);
            call(3, [dir]);
        }
    }
    call(87, [at("few/a-name-that-is-longer-than-one-word\0")]);
    call(84, [at("few\0")]);
}

/// ustat(2) of every filesystem that /proc/self/mounts names, by the st_dev that
/// stat(2) gives, against what statfs(2) says of it.
fn every_mount() {
    let mut text = [0u8; 8192];
    let fd = call(2, [at("/proc/self/mounts\0"), 0, 0]) as u64;
    let mut length = 0;
    while length < text.len() {
        let count = call(0, [fd, at_mut(&mut text[length..]), (text.len() - length) as u64]);
        if count <= 0 {
            break;
        }
        length += count as usize;
    }
    call(3, [fd]);
    let mut mounts = 0;
    for line in text[..length].split(|byte| *byte == b'\n') {
        let Some(place) = line.split(|byte| *byte == b' ').nth(1) else { continue };
        let mut path = [0u8; 256];
        if place.len() >= path.len() || place.contains(&b'\\') {
            continue;
        }
        path[..place.len()].copy_from_slice(place);
        let mut stat = [0u64; 18];
        if call(4, [at(&path), at_mut(&mut stat)]) != 0 {
            continue;
        }
        mounts += 1;
        // Another program can change the figures between the two calls.
        let mut same = false;
        for _ in 0..8 {
            let (mut statfs, mut ustat) = ([0u64; 15], [0u64; 4]);
            same |= call(137, [at(&path), at_mut(&mut statfs)]) == 0 && call(136, [stat[0], at_mut(&mut ustat)]) == 0
                && ustat[0] as u32 as u64 == statfs[3].min(i32::MAX as u64) && ustat[1] == statfs[6];
        }
        call(1, [1, at(&path), place.len() as u64]);
        holds(": ustat has statfs's free blocks and inodes", same);
    }
    holds("mounts to ask about", mounts >= 3);
}

fn files() {
    call(95, [0o022]);
    let fd = call(85, [at("made\0"), 0o666]);
    holds("creat", fd >= 0);
    is("creat's mode and mask", mode("made\0"), 0o644);
    is("creat opens for writing", call(1, [fd as u64, at("12345"), 5]), 5);
    is("and not for reading", call(0, [fd as u64, at(&[0u8; 4]), 4]), EBADF);
    call(3, [fd as u64]);
    call(3, [call(85, [at("made\0"), 0o600]) as u64]);
    is("creat empties a file that is there", stat("made\0")[6] as i64, 0);
    is("and keeps its mode", mode("made\0"), 0o644);
    is("creat below no directory", call(85, [at("none/made\0"), 0o600]), ENOENT);

    is("utime", call(132, [at("made\0"), at(&[1_000u64, 2_000])]), 0);
    holds("utime's times", times("made\0") == [1_000, 0, 2_000, 0]);
    is("utimes", call(235, [at("made\0"), at(&[3_000u64, 999_999, 4_000, 1])]), 0);
    holds("utimes' times", times("made\0") == [3_000, 999_999_000, 4_000, 1_000]);
    is("utimes with a million microseconds", call(235, [at("made\0"), at(&[1u64, 1_000_000, 1, 0])]), EINVAL);
    is("utimes of no file", call(235, [at("none\0"), 0]), ENOENT);
    is("utime of no pathname", call(132, [0, 0]), EFAULT);
    let here = call(2, [at(".\0"), O_DIRECTORY, 0]) as u64;
    is("futimesat", call(261, [here, at("made\0"), at(&[5_000u64, 5, 6_000, 6])]), 0);
    holds("futimesat's times", times("made\0") == [5_000, 5_000, 6_000, 6_000]);
    let file = call(2, [at("made\0"), 0, 0]) as u64;
    is("futimesat of a descriptor", call(261, [file, 0, at(&[7_000u64, 0, 8_000, 0])]), 0);
    holds("its times", times("made\0") == [7_000, 0, 8_000, 0]);
    is("utime to the time of now", call(132, [at("made\0"), 0]), 0);
    let mut now = [0u64; 2];
    call(228, [0, at_mut(&mut now)]);
    holds("which it is", now[0].abs_diff(times("made\0")[2]) < 5);
    call(3, [file]);
    call(3, [here]);

    let mut room = [0xffu8; 32];
    is("ustat", call(136, [stat(".\0")[0], at_mut(&mut room)]), 0);
    let blocks = i32::from_ne_bytes([room[0], room[1], room[2], room[3]]);
    holds("ustat's free blocks, and empty names", blocks > 0 && room[16..28] == [0; 12]);
    is("ustat of no device", call(136, [0xfff_ffff, at_mut(&mut room)]), EINVAL);

    let kinds = call(139, [3, 0, 0]);
    holds("sysfs counts the filesystems", kinds > 0);
    let mut name = [0u8; 64];
    let mut same = true;
    for kind in 0..kinds.max(0) {
        same &= call(139, [2, kind as u64, at_mut(&mut name)]) == 0 && call(139, [1, at(&name)]) == kind;
    }
    holds("sysfs names each, and finds it by its name", same);
    is("sysfs past the last", call(139, [2, kinds as u64, at_mut(&mut name)]), EINVAL);
    is("sysfs of an unknown name", call(139, [1, at("nosuch\0")]), EINVAL);
    is("sysfs of no such option", call(139, [4]), EINVAL);
}

fn descriptors() {
    is("getpgrp", call(111, []), call(121, [0]));

    is("epoll_create of nothing", call(213, [0]), EINVAL);
    let poll = call(213, [1]);
    holds("epoll_create", poll >= 0);
    let mut pipe = [0i32; 2];
    call(22, [at_mut(&mut pipe)]);
    let [from, to] = pipe.map(|fd| fd as u64);
    // struct epoll_event has no padding on x86-64: 4 bytes of events, 8 of data.
    let mut event = [1u32, 77, 0];
    is("epoll_ctl on it", call(233, [poll as u64, 1, from, at(&event)]), 0);
    is("epoll_wait with nothing to read", call(232, [poll as u64, at_mut(&mut event), 1, 0]), 0);
    call(1, [to, at("x"), 1]);
    event = [0; 3];
    is("epoll_wait with a byte to read", call(232, [poll as u64, at_mut(&mut event), 1, 1000]), 1);
    holds("its event", event == [1, 77, 0]);
    for fd in [poll as u64, from, to] {
        call(3, [fd]);
    }

    let watch = call(253, []);
    holds("inotify_init", watch >= 0);
    holds("inotify_add_watch on it", call(254, [watch as u64, at(".\0"), 0x100]) > 0);
    call(3, [call(85, [at("watched\0"), 0o600]) as u64]);
    let mut event = [0u8; 256];
    holds("its event, which names the file", call(0, [watch as u64, at_mut(&mut event), 256]) >= 24
        && event[4..8] == 0x100u32.to_ne_bytes() && &event[16..24] == b"watched\0");
    call(3, [watch as u64]);
    call(87, [at("watched\0")]);

    // SIGUSR1 is 10, and a signal set has it in bit 9.
    let set = 1u64 << 9;
    is("rt_sigprocmask", call(14, [0, at(&set), 0, 8]), 0);
    let signals = call(282, [u64::MAX, at(&set), 8]);
    holds("signalfd", signals >= 0);
    call(62, [call(39, []) as u64, 10]);
    let mut info = [0u32; 32];
    is("a read of it", call(0, [signals as u64, at_mut(&mut info), 128]), 128);
    is("the signal", info[0] as i64, 10);
    is("signalfd with a set of another size", call(282, [u64::MAX, at(&set), 4]), EINVAL);
    call(3, [signals as u64]);
}

/// The flushes of every BreenFS mount since it was mounted.
fn flushes() -> i64 {
    static mut TEXT: [u8; 1 << 17] = [0; 1 << 17];
    // SAFETY: this program has one thread, and no reference outlives this call.
    let text = unsafe { &mut *core::ptr::addr_of_mut!(TEXT) };
    let fd = call(2, [at("/proc/breenix/fs-mutation-costs\0"), 0, 0]);
    let mut length = 0;
    while fd >= 0 && length < text.len() {
        let count = call(0, [fd as u64, at_mut(&mut text[length..]), (text.len() - length) as u64]);
        if count <= 0 {
            break;
        }
        length += count as usize;
    }
    call(3, [fd as u64]);
    let field = b" breenfs device_flushes=";
    let (mut sum, mut rows) = (0, 0);
    for line in text[..length].split(|byte| *byte == b'\n') {
        if let Some(at) = line.windows(field.len()).position(|part| part == field) {
            rows += 1;
            sum += line[at + field.len()..].iter().fold(0, |value, digit| value * 10 + i64::from(digit - b'0'));
        }
    }
    if rows == 0 { -1 } else { sum }
}

/// Whether `run` flushes the disk each time. Another program's flush can hide
/// one that is missing, but not in every one of several turns.
fn flushing(what: &str, mut run: impl FnMut() -> bool) {
    let mut kept = 0;
    for _ in 0..8 {
        let before = flushes();
        let done = run();
        kept += (done && before >= 0 && flushes() > before) as i64;
    }
    is(what, kept, 8);
}

fn promises() {
    let bytes = [0x5au8; 4096];
    let write = |fd: u64| call(18, [fd, at(&bytes), 4096, 0]) == 4096;
    let idle = flushes();
    holds("the kernel counts the flushes of its disks", idle >= 0);
    let fd = call(2, [at("kept\0"), 0o102, 0o600]) as u64;
    flushing("fsync flushes", || write(fd) && call(74, [fd]) == 0);
    flushing("fdatasync flushes", || write(fd) && call(75, [fd]) == 0);
    flushing("syncfs flushes", || write(fd) && call(306, [fd]) == 0);
    flushing("sync flushes", || write(fd) && call(162, []) == 0);
    let map = call(9, [0, 4096, 3, 1, fd, 0]);
    holds("mmap", map > 0);
    if map > 0 {
        let mut turn = 0u8;
        flushing("msync with MS_SYNC flushes", || {
            turn += 1;
            // SAFETY: the page was just mapped for reading and writing, and stays.
            unsafe { core::ptr::write_volatile(map as *mut u8, turn) };
            call(26, [map as u64, 4096, 4]) == 0
        });
        call(11, [map as u64, 4096]);
    }
    call(3, [fd]);
    for (flag, one, vector) in [
        (O_SYNC, "a write with O_SYNC flushes", "a writev with O_SYNC flushes"),
        (O_DSYNC, "a write with O_DSYNC flushes", "a writev with O_DSYNC flushes"),
    ] {
        let fd = call(2, [at("kept\0"), 2 | flag, 0]) as u64;
        flushing(one, || write(fd));
        let vectors = [at(&bytes), 100, at(&bytes), 200];
        flushing(vector, || call(20, [fd, at(&vectors), 2]) == 300);
        call(3, [fd]);
    }
    call(87, [at("kept\0")]);
}

#[no_mangle]
pub extern "C" fn run() -> ! {
    is("a directory to work in", call(83, [at("x86-calls.d\0"), 0o755]), 0);
    if call(80, [at("x86-calls.d\0")]) == 0 {
        directory_entries();
        small_buffers();
        files();
        every_mount();
        descriptors();
        promises();
        call(87, [at("made\0")]);
        call(80, [at("..\0")]);
        is("which is empty again", call(263, [AT_FDCWD, at("x86-calls.d\0"), 0x200]), 0);
    }
    let failed = FAILED.load(Ordering::Relaxed);
    say_number(failed as i64);
    say(" failed\n");
    call(231, [(failed != 0) as u64]);
    loop {}
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    say("FAIL the program itself\n");
    call(231, [101]);
    loop {}
}
