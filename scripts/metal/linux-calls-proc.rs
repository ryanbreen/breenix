//! The parts of `linux-calls.rs` about errors, locked memory, and what the kernel says of
//! itself in files.
use super::*;

numbers! {
    MOUNT = 40, 165; UMOUNT2 = 39, 166; MLOCK = 228, 149; MUNLOCK = 229, 150; MLOCKALL = 230, 151;
    MUNLOCKALL = 231, 152; SETRLIMIT = 164, 160;
}

const NOFOLLOW: u64 = 8;

/// Errors that a program tells its user, or decides by.
pub fn errors() {
    say("-- errors\n");
    let link = |target: &str, name: &str| call(SYMLINKAT, [at(target), AT_FDCWD, at(name)]);
    show("a link to nothing", link("\0", "s\0"));
    show("a link to nothing where there is a file", link("\0", "a\0"));
    show("a link where there is a file", link("x\0", "a\0"));
    call(MKDIRAT, [AT_FDCWD, at("m\0"), 0o755]);
    show("a link to a folder", link("m\0", "s\0"));
    show("a file system on the folder", call(MOUNT, [at("none\0"), at("m\0"), at("tmpfs\0"), 0, 0]));
    let unmount = |name: &str, flags: u64| call(UMOUNT2, [at(name), flags]);
    show("unmount a flag that is none", unmount("m\0", 0x10));
    show("unmount the link, not followed", unmount("s\0", NOFOLLOW));
    show("unmount the folder, not followed", unmount("m\0", NOFOLLOW));
    show("unmount it again", unmount("m\0", NOFOLLOW));
    show("a file system on the folder", call(MOUNT, [at("none\0"), at("m\0"), at("tmpfs\0"), 0, 0]));
    show("unmount the link, followed", unmount("s\0", 0));
    show("unmount what is not there", unmount("none\0", NOFOLLOW));
    call(UNLINKAT, [AT_FDCWD, at("s\0"), 0]);
    show("the folder is empty", call(UNLINKAT, [AT_FDCWD, at("m\0"), 0x200]));
}

/// The number after `name` in `text`, or -1.
fn number_after(text: &[u8], name: &[u8]) -> i64 {
    let Some(start) = text.windows(name.len()).position(|part| part == name) else { return -1 };
    let digits = text[start + name.len()..].iter().skip_while(|byte| matches!(byte, b' ' | b'\t'));
    digits.take_while(|byte| byte.is_ascii_digit()).fold(0, |all, byte| all * 10 + i64::from(byte - b'0'))
}

fn read_file(path: &str) -> &'static [u8] {
    let fd = open(path, 0);
    let bytes = buffer();
    let mut length = 0;
    while length < bytes.len() {
        let count = call(READ, [fd, at_mut(&mut bytes[length..]), (bytes.len() - length) as u64]);
        if count <= 0 {
            break;
        }
        length += count as usize;
    }
    close(fd);
    &bytes[..length]
}

const PAGE: u64 = 4096;

fn touch(place: u64) {
    // SAFETY: the callers give a page that they mapped, for writing.
    unsafe { (place as *mut u8).write_volatile(1) };
}

fn locked_in_all() {
    show("  VmLck", number_after(read_file("/proc/self/status\0"), b"VmLck:"));
}

/// The kB that are locked: in all, and by smaps in the mapping at `place`, which says
/// `lo` or not.
fn locked(place: u64) {
    locked_in_all();
    let mut name = [0u8; 17];
    for (index, byte) in name[..16].iter_mut().enumerate() {
        *byte = b"0123456789abcdef"[(place >> (60 - 4 * index)) as usize & 15];
    }
    name[16] = b'-';
    let zeros = name.iter().take_while(|byte| **byte == b'0').count();
    let text = read_file("/proc/self/smaps\0");
    let Some(from) = text.windows(17 - zeros).position(|part| part == &name[zeros..]) else {
        return say("  no such mapping\n");
    };
    let text = &text[from..];
    let flags = text.windows(8).position(|part| part == b"VmFlags:").unwrap_or(0);
    show("  Locked", number_after(&text[..flags], b"Locked:"));
    let flags = &text[flags..];
    let end = flags.iter().position(|byte| *byte == b'\n').unwrap_or(0);
    show("  lo", flags[..end].windows(3).any(|part| part == b" lo").into());
}

/// mlock(2), RLIMIT_MEMLOCK, CAP_IPC_LOCK, and what /proc says of them.
pub fn locks() {
    say("-- locks\n");
    let map = |length: u64, flags: u64| call(MMAP, [0, length, 3, 0x22 | flags, u64::MAX, 0]);
    let limit = |soft: u64, hard: u64| call(SETRLIMIT, [8, at(&[soft, hard])]);
    let place = map(16 * PAGE, 0) as u64;
    locked(place);
    show("16 pages", call(MLOCK, [place, 16 * PAGE]));
    locked(place);
    show("again", call(MLOCK, [place, 16 * PAGE]));
    show("unlock two bytes in two pages", call(MUNLOCK, [place + 4 * PAGE - 1, 2]));
    // Linux makes three mappings of it, and Breenix leaves it one.
    locked_in_all();
    show("unlock all of it", call(MUNLOCK, [place, 16 * PAGE]));
    locked(place);
    show("no page at all", call(MLOCK, [place, 0]));
    show("beyond every address", call(MLOCK, [place, 0u64.wrapping_sub(PAGE)]));
    show("where nothing is", call(MLOCK, [PAGE, PAGE]));
    show("unlock where nothing is", call(MUNLOCK, [PAGE, PAGE]));
    show("a flag that is none", call(MLOCK2, [place, PAGE, 2]));

    let lazy = map(16 * PAGE, 0) as u64;
    show("16 pages once they are used", call(MLOCK2, [lazy, 16 * PAGE, 1]));
    locked(lazy);
    touch(lazy);
    touch(lazy + 5 * PAGE);
    locked(lazy);
    show("the same now", call(MLOCK, [lazy, 16 * PAGE]));
    locked(lazy);
    let child = beside(0, || locked(lazy));
    show("a child", ended(child));
    let shared = call(MMAP, [0, 4 * PAGE, 3, 0x21, u64::MAX, 0]) as u64;
    show("4 pages that a child has too", call(MLOCK, [shared, 4 * PAGE]));
    let ends = pipe(0);
    let child = beside(0, || {
        (0..4).for_each(|page| touch(shared + page * PAGE));
        close(ends[1]);
        call(READ, [ends[0], at_mut(&mut [0u8]), 1]);
    });
    close(ends[0]);
    let waits = call(EPOLL_CREATE1, [0]) as u64;
    let moment = || call(EPOLL_PWAIT2, [waits, at_mut(&mut [0u8; 16]), 1, at(&[0u64, 100_000_000]), 0, 0]);
    moment();
    locked(shared);
    close(ends[1]);
    show("the child", ended(child));
    // Breenix can wait for a child a moment before its share of the pages is gone.
    moment();
    show("unmap them", call(MUNMAP, [shared, 4 * PAGE]));
    show("unmap half of the others", call(MUNMAP, [lazy, 8 * PAGE]));
    locked(lazy + 8 * PAGE);

    show("all", call(MLOCKALL, [0]));
    show("all once they are used, now and later", call(MLOCKALL, [4]));
    show("all that comes", call(MLOCKALL, [2]));
    let later = call(MMAP, [0, 4 * PAGE, 1, 0x22, u64::MAX, 0]) as u64;
    // Linux has the page of zeros there, and counts none, where Breenix has pages.
    locked_in_all();
    show("unlock all", call(MUNLOCKALL, []));
    locked(later);
    let marked = map(4 * PAGE, 0x2000) as u64;
    locked(marked);
    show("the limit for root", limit(8 * PAGE + 100, 8 * PAGE + 100));
    show("root goes over it", call(MLOCK, [place, 16 * PAGE]));
    show("unlock all", call(MUNLOCKALL, []));
    let child = beside(0, || {
        show("another user", call(SETRESUID, [1000, 1000, 1000]));
        show("up to the limit", call(MLOCK, [place, 8 * PAGE]));
        show("the same again", call(MLOCK, [place + PAGE, PAGE]));
        show("one page more", call(MLOCK, [place + 8 * PAGE, 1]));
        show("a mapping that is to be locked", map(PAGE, 0x2000).min(0));
        show("all", call(MLOCKALL, [1]));
        show("no limit but 0", limit(0, 0));
        show("one page", call(MLOCK, [place, PAGE]));
        show("what is locked can go", call(MUNLOCK, [place, 8 * PAGE]));
        show("no page at all", call(MLOCK, [place, 0]));
        show("all that comes", call(MLOCKALL, [2]));
        show("a mapping that is to be locked", map(PAGE, 0x2000).min(0));
        show("a mapping that is not", map(PAGE, 0).min(0));
    });
    show("the other user", ended(child));
}
