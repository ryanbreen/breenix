//! memfd_create(2): file seals (fcntl(2), "File Sealing"), opening one by its name below /proc, and running one
//! (execveat(2), fexecve(3)).
use super::*;

pub const CASES: &[Case] = &[
    ("memory-refusals", refusals),
    ("memory-seals", seals),
    ("memory-sealed-calls", sealed_calls),
    ("memory-sealed-maps", sealed_maps),
    ("memory-large", large),
    ("memory-reopened", reopened),
    ("memory-run", run),
    ("memory-run-paths", run_paths),
    ("memory-run-writers", run_writers),
    ("memory-threads", threads),
    ("memory-hole", hole),
    ("memory-limits", limits),
];

const MFD_CLOEXEC: u64 = 1;
const SEALING: u64 = 2;
const NOEXEC: u64 = 8;
const EXEC: u64 = 0x10;

const SEAL: u64 = 1;
const SHRINK: u64 = 2;
const GROW: u64 = 4;
const WRITE: u64 = 8;
const FUTURE_WRITE: u64 = 0x10;
const SEAL_EXEC: u64 = 0x20;

const AT_EMPTY_PATH: u64 = 0x1000;
const NOFOLLOW: u64 = 0x100;

const PROT_READ: u64 = 1;
const PROT_BOTH: u64 = 3;
const SHARED: u64 = 1;
const PRIVATE: u64 = 2;

fn memfd(flags: u64) -> i64 { sc(nr::MEMFD_CREATE, &[c"case".as_ptr() as u64, flags]) }
/// A sealable file of 4096 bytes.
fn sealable() -> i64 {
    let fd = memfd(SEALING);
    write(fd, &[b'a'; 4096]);
    fd
}
fn seal(fd: i64, seals: u64) -> i64 { fcntl(fd, 1033, seals) }
fn sealed(fd: i64) -> i64 { fcntl(fd, 1034, 0) }
fn map(fd: i64, protection: u64, flags: u64) -> i64 { sc(nr::MMAP, &[0, 4096, protection, flags, fd as u64, 0]) }
fn unmap(at: i64) { sc(nr::MUNMAP, &[at as u64, 4096]); }
fn mapped(result: i64) -> String { if result < 0 { errno(result) } else { "ok".into() } }
fn facts(fd: i64) -> String {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(format!("/proc/self/fd/{fd}"))
        .map_or_else(|error| error.to_string(), |data| format!("{:o} {} {}", data.mode(), data.nlink(), data.size()))
}

/// Transfers of more than any piece that a kernel may cut them into.
fn large() -> String {
    const SIZE: usize = 300_000;
    let mut log = String::new();
    let bytes: Vec<u8> = (0..SIZE).map(|at| (at / 7) as u8).collect();
    let mut back = vec![0; SIZE + 10];
    let fd = memfd(0);
    say!(log, "write {}, at the end read {}", write(fd, &bytes), read(fd, &mut back));
    let from = |at: u64| sc(nr::LSEEK, &[fd as u64, at, 0]);
    say!(log, "seek {}, read {}, same {}", from(0), read(fd, &mut back), back[..SIZE] == bytes);
    back.fill(0);
    let got = sc(nr::PREAD64, &[fd as u64, back.as_mut_ptr() as u64, SIZE as u64, 10]);
    say!(log, "pread {got}, same {}", back[..SIZE - 10] == bytes[10..]);
    let put = sc(nr::PWRITE64, &[fd as u64, bytes.as_ptr() as u64, SIZE as u64, 100_000]);
    say!(log, "pwrite {put}, to {}", sc(nr::LSEEK, &[fd as u64, 0, 2]));
    let copy = memfd(0);
    from(100_000);
    let sent = sc(nr::SENDFILE, &[copy as u64, fd as u64, 0, 1 << 20]);
    say!(log, "sendfile {sent}, then at {} and {}", sc(nr::LSEEK, &[fd as u64, 0, 1]), sc(nr::LSEEK, &[copy as u64, 0, 1]));
    back.fill(0);
    let got = sc(nr::PREAD64, &[copy as u64, back.as_mut_ptr() as u64, SIZE as u64, 0]);
    say!(log, "read {got}, same {}", back[..SIZE] == bytes);
    close(copy);
    close(fd);
    log
}

fn refusals() -> String {
    apart(|log| {
        for flags in [0, MFD_CLOEXEC, SEALING, NOEXEC, EXEC, NOEXEC | EXEC, SEALING | NOEXEC, 0x20, 0x40, 1 << 26] {
            let fd = memfd(flags);
            if fd < 0 {
                say!(log, "flags {flags:#x}: {}", errno(fd));
            } else {
                say!(log, "flags {flags:#x}: seals {}, {}, F_GETFD {}", sealed(fd), facts(fd), fcntl(fd, 1, 0));
            }
        }
        let long = |length: usize| path(&"n".repeat(length));
        for length in [0, 249, 250] {
            say!(log, "a name of {length}: {}", errno(sc(nr::MEMFD_CREATE, &[long(length).as_ptr() as u64, 0]).min(1)));
        }
        say!(log, "a name at 0: {}", errno(sc(nr::MEMFD_CREATE, &[0, 0])));
        say!(log, "link {}", link_of(memfd(0)));
        let mut ends = [0u32; 2];
        sc(nr::PIPE2, &[ends.as_mut_ptr() as u64, 0]);
        for (name, fd) in [("a pipe", i64::from(ends[1])), ("/dev/null", open("/dev/null", 2, 0)), ("no descriptor", -1),
            ("a file", open("/etc/passwd", 0, 0))] {
            say!(log, "{name}: get {}, add {}", number(sealed(fd)), errno(seal(fd, SHRINK)));
        }
    })
}

fn seals() -> String {
    apart(|log| {
        let plain = memfd(0);
        say!(log, "without the flag: {}, add {}", sealed(plain), errno(seal(plain, SHRINK)));
        let fd = sealable();
        say!(log, "new: {}", sealed(fd));
        for seals in [0, 0x40, 0x80, 1 << 32, SHRINK, SHRINK, GROW, WRITE, SEAL, SHRINK, 0] {
            let got = seal(fd, seals);
            say!(log, "add {seals:#x}: {}, now {}", errno(got), number(sealed(fd)));
        }
        let fd = sealable();
        say!(log, "FUTURE_WRITE {}, {}, WRITE {}, {}", errno(seal(fd, FUTURE_WRITE)), sealed(fd), errno(seal(fd, WRITE)), sealed(fd));
        let fd = sealable();
        say!(log, "SEAL_EXEC {}, {}, chmod to 0666 {}, to 0744 {}, to 0755 {}, to 0444 {}, {}", errno(seal(fd, SEAL_EXEC)), sealed(fd),
            errno(sc(nr::FCHMOD, &[fd as u64, 0o666])), errno(sc(nr::FCHMOD, &[fd as u64, 0o744])),
            errno(sc(nr::FCHMOD, &[fd as u64, 0o755])), errno(sc(nr::FCHMOD, &[fd as u64, 0o444])), facts(fd));
        let fd = memfd(NOEXEC);
        say!(log, "NOEXEC_SEAL: {}, {}, chmod to 0700 {}, to 0600 {}", sealed(fd), facts(fd),
            errno(sc(nr::FCHMOD, &[fd as u64, 0o700])), errno(sc(nr::FCHMOD, &[fd as u64, 0o600])));
        let fd = sealable();
        let copy = sc(nr::DUP, &[fd as u64]);
        seal(copy, GROW);
        let pid = child(|| seal(fd, SHRINK) as u64);
        say!(log, "by a copy and by a child {}: {}", wait(pid), sealed(fd));
    })
}

/// What each call that changes a file gives under `seals`.
fn sealed_calls() -> String {
    apart(|log| {
        for seals in [SEAL, SHRINK, GROW, WRITE, FUTURE_WRITE, SHRINK | GROW, SEAL | SHRINK | GROW | WRITE] {
            let fd = sealable();
            let source = sealable();
            say!(log, "seals {seals:#x}: {}", errno(seal(fd, seals)));
            let mut text = String::new();
            let mut put = |name: &str, result: i64| {
                let _ = write!(text, " {name} {}", number(result));
            };
            let at = |bytes: u64, offset: u64| sc(nr::PWRITE64, &[fd as u64, [b'b'; 8192].as_ptr() as u64, bytes, offset]);
            put("within", at(100, 0));
            put("across", at(200, 4000));
            put("beyond", at(100, 9000));
            put("nothing", at(0, 0));
            put("nothing-beyond", at(0, 90000));
            put("same", sc(nr::FTRUNCATE, &[fd as u64, sc(nr::LSEEK, &[fd as u64, 0, 2]) as u64]));
            put("shorter", sc(nr::FTRUNCATE, &[fd as u64, 2000]));
            put("longer", sc(nr::FTRUNCATE, &[fd as u64, 20000]));
            let size = sc(nr::LSEEK, &[fd as u64, 0, 2]) as u64;
            put("size", size as i64);
            put("fallocate-within", sc(nr::FALLOCATE, &[fd as u64, 0, 0, 100]));
            put("fallocate-beyond", sc(nr::FALLOCATE, &[fd as u64, 0, size, 100]));
            put("fallocate-keep", sc(nr::FALLOCATE, &[fd as u64, 1, size, 100]));
            put("punch", sc(nr::FALLOCATE, &[fd as u64, 3, 0, 4096]));
            sc(nr::LSEEK, &[fd as u64, 0, 0]);
            let zero = 0u64;
            put("sendfile", sc(nr::SENDFILE, &[fd as u64, source as u64, &raw const zero as u64, 100]));
            sc(nr::LSEEK, &[fd as u64, 0, 0]);
            let vector = [[b'c'; 100].as_ptr() as u64, 100];
            put("writev", sc(nr::WRITEV, &[fd as u64, vector.as_ptr() as u64, 1]));
            let name = format!("/proc/self/fd/{fd}");
            put("open-trunc", open(&name, TRUNC | RDWR, 0).min(1));
            put("read", sc(nr::PREAD64, &[fd as u64, [0u8; 64].as_mut_ptr() as u64, 10, 0]));
            say!(log, "{}", text.trim());
        }
    })
}

fn sealed_maps() -> String {
    apart(|log| {
        let fd = sealable();
        let at = map(fd, PROT_BOTH, SHARED);
        say!(log, "with a shared map that writes: WRITE {}, FUTURE_WRITE {}, GROW {}", errno(seal(fd, WRITE)), errno(seal(fd, FUTURE_WRITE)), errno(seal(fd, GROW)));
        // SAFETY: the mapping is there, shared, and writable.
        unsafe { (at as *mut u8).write_volatile(b'z') };
        let mut byte = [0u8];
        sc(nr::PREAD64, &[fd as u64, byte.as_mut_ptr() as u64, 1, 0]);
        say!(log, "the old map still writes: {}", byte[0] == b'z');
        unmap(at);
        say!(log, "after it is gone: WRITE {}", errno(seal(fd, WRITE)));
        let fd = sealable();
        let at = map(fd, PROT_READ, SHARED);
        say!(log, "with a shared map that reads: WRITE {}", errno(seal(fd, WRITE)));
        say!(log, "mprotect of it to write {}", errno(sc(nr::MPROTECT, &[at as u64, 4096, PROT_BOTH])));
        unmap(at);
        let fd = sealable();
        let at = map(fd, PROT_BOTH, PRIVATE);
        say!(log, "with a private map that writes: WRITE {}", errno(seal(fd, WRITE)));
        unmap(at);
        let fd = sealable();
        let at = map(fd, PROT_BOTH, SHARED);
        let pid = child(|| (-seal(fd, WRITE)) as u64);
        unmap(at);
        say!(log, "in a child that has the map: {}", wait(pid));
        for seals in [WRITE, FUTURE_WRITE, SHRINK | GROW] {
            let fd = sealable();
            seal(fd, seals);
            say!(log, "seals {seals:#x}: shared both {}, shared write {}, shared read {}, private both {}", mapped(map(fd, PROT_BOTH, SHARED)),
                mapped(map(fd, 2, SHARED)), mapped(map(fd, PROT_READ, SHARED)), mapped(map(fd, PROT_BOTH, PRIVATE)));
            let at = map(fd, PROT_READ, SHARED);
            say!(log, "a shared map that reads, to write: {}", errno(sc(nr::MPROTECT, &[at as u64, 4096, PROT_BOTH])));
            let at = map(fd, PROT_BOTH, PRIVATE);
            // SAFETY: the mapping is there, private, and writable.
            unsafe { (at as *mut u8).write_volatile(b'q') };
            sc(nr::PREAD64, &[fd as u64, byte.as_mut_ptr() as u64, 1, 0]);
            say!(log, "a private map writes for itself: {}", byte[0] == b'a');
        }
    })
}

fn reopened() -> String {
    apart(|log| {
        let fd = memfd(SEALING | MFD_CLOEXEC);
        write(fd, b"0123456789");
        let name = format!("/proc/self/fd/{fd}");
        let mut room = [0u8; 20];
        let reader = open(&name, 0, 0);
        say!(log, "to read: {}, its own place: {}", mapped(reader), String::from_utf8_lossy(&{ let got = read(reader, &mut room); room[..got.max(0) as usize].to_vec() }));
        say!(log, "it writes: {}, F_GETFL {:#x}, link {}", errno(write(reader, b"x")), fcntl(reader, F_GETFL, 0) & 3, link_of(reader));
        say!(log, "it seals: {}, it sees {}", errno(seal(reader, SHRINK)), sealed(reader));
        say!(log, "it maps shared to write {}, to read {}", mapped(map(reader, PROT_BOTH, SHARED)), mapped(map(reader, PROT_READ, SHARED)));
        let writer = open(&name, RDWR, 0);
        say!(log, "to write: {}, {}", mapped(writer), number(write(writer, b"AB")));
        let append = open(&name, WRONLY | APPEND, 0);
        say!(log, "to append: {}, read {}", number(write(append, b"CD")), errno(read(append, &mut room)));
        let got = sc(nr::PREAD64, &[fd as u64, room.as_mut_ptr() as u64, 20, 0]);
        say!(log, "all: {}", String::from_utf8_lossy(&room[..got.max(0) as usize]));
        say!(log, "the same file: {}", {
            use std::os::unix::fs::MetadataExt;
            let ino = |fd: i64| std::fs::metadata(format!("/proc/self/fd/{fd}")).map(|data| (data.ino(), data.dev())).ok();
            ino(fd) == ino(reader) && ino(fd).is_some()
        });
        close(fd);
        say!(log, "through another after the first is closed: {}", mapped(open(&format!("/proc/self/fd/{reader}"), RDWR, 0)));
        say!(log, "O_CREAT {}, O_EXCL too {}, O_DIRECTORY {}, O_NOFOLLOW {}", mapped(open(&format!("/proc/self/fd/{reader}"), CREAT | RDWR, 0o600)),
            mapped(open(&format!("/proc/self/fd/{reader}"), CREAT | 0x80 | RDWR, 0o600)),
            mapped(open(&format!("/proc/self/fd/{reader}"), if cfg!(target_arch = "aarch64") { 0x4000 } else { 0x10000 }, 0)),
            mapped(open(&format!("/proc/self/fd/{reader}"), if cfg!(target_arch = "aarch64") { 0x8000 } else { 0x20000 }, 0)));
        let writer = open(&format!("/proc/self/fd/{reader}"), RDWR | TRUNC, 0);
        say!(log, "O_TRUNC {}, {}", mapped(writer), facts(writer));
        write(writer, b"from the parent");
        let parent = getpid();
        let pid = child(|| {
            let fd = open(&format!("/proc/{parent}/fd/{writer}"), 0, 0);
            let mut room = [0u8; 15];
            u64::from(read(fd, &mut room) == 15 && &room == b"from the parent")
        });
        say!(log, "by a child, below /proc/PID: {}", wait(pid));
        sc(nr::FCHMOD, &[writer as u64, 0o400]);
        let pid = child(|| {
            sc(nr::SETRESUID, &[1000, 1000, 1000]);
            let writes = open(&format!("/proc/self/fd/{writer}"), RDWR, 0) == -13;
            let reads = open(&format!("/proc/self/fd/{writer}"), 0, 0) == -13;
            u64::from(writes) + 2 * u64::from(reads)
        });
        say!(log, "another user of a file of 0400: {}", wait(pid));
        let path = path(&format!("/proc/self/fd/{writer}"));
        say!(log, "truncate by name {}, chmod by name {}, {}", errno(sc(nr::TRUNCATE, &[path.as_ptr() as u64, 4])),
            errno(sc(nr::FCHMODAT, &[AT_FDCWD, path.as_ptr() as u64, 0o640])), facts(writer));
    })
}

/// A static program: a header, one segment, and its code.
fn program(code: &[u8]) -> Vec<u8> {
    let machine: u16 = if cfg!(target_arch = "aarch64") { 183 } else { 62 };
    let mut bytes = vec![0x7f, b'E', b'L', b'F', 2, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    let mut put = |value: u64, width: usize| bytes.extend_from_slice(&value.to_le_bytes()[..width]);
    let size = 120 + code.len() as u64;
    for (value, width) in [(2, 2), (u64::from(machine), 2), (1, 4), (0x40_0078, 8), (64, 8), (0, 8), (0, 4), (64, 2), (56, 2), (1, 2),
        (0, 2), (0, 2), (0, 2), (1, 4), (5, 4), (0, 8), (0x40_0000, 8), (0x40_0000, 8), (size, 8), (size, 8), (0x1_0000, 8)] {
        put(value, width);
    }
    bytes.extend_from_slice(code);
    bytes
}
/// It exits with 7.
fn exits() -> Vec<u8> {
    #[cfg(target_arch = "aarch64")]
    let code = [0xe0, 0x00, 0x80, 0xd2, 0xc8, 0x0b, 0x80, 0xd2, 0x01, 0x00, 0x00, 0xd4];
    #[cfg(target_arch = "x86_64")]
    let code = [0xbf, 7, 0, 0, 0, 0xb8, 231, 0, 0, 0, 0x0f, 0x05];
    program(&code)
}
/// It branches to itself.
fn stays() -> Vec<u8> {
    #[cfg(target_arch = "aarch64")]
    let code = [0x00, 0x00, 0x00, 0x14];
    #[cfg(target_arch = "x86_64")]
    let code = [0xeb, 0xfe];
    program(&code)
}
/// execveat(2) in a child: how it ended. A refusal is told as the error's name.
fn execveat(dir: u64, name: &str, flags: u64) -> String {
    let pid = child(|| {
        let (name, arguments) = (path(name), [c"case-program".as_ptr() as u64, 0]);
        let got = sc(nr::EXECVEAT, &[dir, name.as_ptr() as u64, arguments.as_ptr() as u64, arguments[1..].as_ptr() as u64, flags]);
        100 + (-got) as u64
    });
    ended(&wait(pid))
}
fn execve(name: &str) -> String {
    let pid = child(|| {
        let (name, arguments) = (path(name), [c"case-program".as_ptr() as u64, 0]);
        100 + (-sc(nr::EXECVE, &[name.as_ptr() as u64, arguments.as_ptr() as u64, arguments[1..].as_ptr() as u64])) as u64
    });
    ended(&wait(pid))
}
fn ended(end: &str) -> String {
    match end.strip_prefix("exited ").and_then(|code| code.parse::<i64>().ok()) {
        Some(code) if code > 100 => errno(100 - code),
        _ => end.into(),
    }
}
fn holding(flags: u64, bytes: &[u8]) -> i64 {
    let fd = memfd(flags);
    write(fd, bytes);
    fd
}

fn run() -> String {
    apart(|log| {
        let fd = holding(SEALING, &exits());
        say!(log, "by its descriptor: {}", execveat(fd as u64, "", AT_EMPTY_PATH));
        say!(log, "by its name below /proc: {}, {}", execve(&format!("/proc/self/fd/{fd}")), execveat(AT_FDCWD, &format!("/proc/self/fd/{fd}"), 0));
        seal(fd, SHRINK | GROW | WRITE | SEAL);
        say!(log, "sealed: {}", execveat(fd as u64, "", AT_EMPTY_PATH));
        let reader = open(&format!("/proc/self/fd/{fd}"), CLOEXEC, 0);
        say!(log, "one opened to read: {}", execveat(reader as u64, "", AT_EMPTY_PATH));
        let fd = holding(MFD_CLOEXEC, &exits());
        say!(log, "closed on exec: {}", execveat(fd as u64, "", AT_EMPTY_PATH));
        say!(log, "NOEXEC_SEAL: {}", execveat(holding(NOEXEC, &exits()) as u64, "", AT_EMPTY_PATH));
        sc(nr::FCHMOD, &[fd as u64, 0o644]);
        say!(log, "mode 0644: {}", execveat(fd as u64, "", AT_EMPTY_PATH));
        say!(log, "empty: {}, no program: {}", execveat(memfd(0) as u64, "", AT_EMPTY_PATH), execveat(holding(0, b"text\n") as u64, "", AT_EMPTY_PATH));
        let script = b"#!/bin/sh\nexit 5\n";
        say!(log, "a script: {}, closed on exec: {}", execveat(holding(0, script) as u64, "", AT_EMPTY_PATH), execveat(holding(MFD_CLOEXEC, script) as u64, "", AT_EMPTY_PATH));
        let fd = holding(0, &stays());
        let pid = child(|| {
            let arguments = [c"case-program".as_ptr() as u64, 0];
            sc(nr::EXECVEAT, &[fd as u64, c"".as_ptr() as u64, arguments.as_ptr() as u64, arguments[1..].as_ptr() as u64, AT_EMPTY_PATH]) as u64
        });
        let exe = || std::fs::read_link(format!("/proc/{pid}/exe")).map(|name| name.display().to_string()).unwrap_or_default();
        within(|| exe().starts_with("/memfd"));
        let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
        say!(log, "it runs as {}, comm {}", exe(), comm.trim());
        say!(log, "a write while it runs: {}, to open it to write: {}", errno(write(fd, b"\x7f")), mapped(open(&format!("/proc/self/fd/{fd}"), RDWR, 0)));
        kill(pid);
        say!(log, "it was {}", wait(pid));
    })
}
fn kill(pid: i32) { sc(nr::KILL, &[pid as u64, SIGKILL as u64]); }

/// Who has the file open to write, and who only has a name of it.
fn run_writers() -> String {
    const O_PATH: u64 = 0x20_0000;
    apart(|log| {
        let fd = holding(0, &exits());
        let runs = |fd: i64| execveat(fd as u64, "", AT_EMPTY_PATH);
        let again = |fd: i64, flags: u64| open(&format!("/proc/self/fd/{fd}"), flags, 0);
        let writer = again(fd, RDWR);
        say!(log, "opened to write: {}", runs(fd));
        let name = again(writer, O_PATH);
        say!(log, "and by its name alone: {}, {}", runs(fd), runs(name));
        close(writer);
        say!(log, "the writer closed: {}, {}", runs(fd), runs(name));
        let writer = again(name, WRONLY);
        say!(log, "opened to write from the name: {}, {}", mapped(writer), runs(fd));
        close(writer);
        say!(log, "closed: {}", runs(name));
        close(name);
        let copy = sc(nr::DUP, &[again(fd, RDWR) as u64]);
        say!(log, "a copy of a writer: {}", runs(fd));
        close(copy);
    })
}

/// Two threads that write long records, and that read at one place. The place is that of a file opened by its name:
/// Linux keeps no order among the calls at the place of what memfd_create(2) itself gave.
fn threads() -> String {
    const RECORD: usize = 300_000;
    const EACH: usize = 6;
    let mut log = String::new();
    let write_all = |fds: [i64; 2]| {
        let writers = [(b'a', fds[0]), (b'b', fds[1])].map(|(byte, fd)| {
            std::thread::spawn(move || {
                let record = vec![byte; RECORD];
                (0..EACH).all(|_| write(fd, &record) == RECORD as i64)
            })
        });
        writers.into_iter().all(|writer| writer.join().unwrap_or(false))
    };
    let whole = |fd: i64| {
        let mut bytes = vec![0u8; 2 * EACH * RECORD + 1];
        let got = sc(nr::PREAD64, &[fd as u64, bytes.as_mut_ptr() as u64, bytes.len() as u64, 0]);
        let same = bytes[..2 * EACH * RECORD].chunks(RECORD).all(|record| record.iter().all(|&byte| byte == record[0] && byte != 0));
        format!("{got} bytes, each record whole {same}")
    };
    let fd = memfd(0);
    let again = |fd: i64, flags: u64| open(&format!("/proc/self/fd/{fd}"), flags, 0);
    let ends = [(); 2].map(|()| again(fd, WRONLY | APPEND));
    say!(log, "two that append: {}, {}", write_all(ends), whole(fd));
    let held = memfd(0);
    let one = again(held, RDWR);
    say!(log, "two at one place: {}, {}", write_all([one, one]), whole(one));
    sc(nr::LSEEK, &[one as u64, 0, 0]);
    let readers = [(); 2].map(|()| {
        std::thread::spawn(move || {
            let mut room = vec![0u8; RECORD];
            let mut taken = Vec::new();
            while read(one, &mut room) == RECORD as i64 {
                if room.iter().any(|&byte| byte != room[0]) { return Vec::new(); }
                taken.push(room[0]);
            }
            taken
        })
    });
    let mut taken = readers.map(|reader| reader.join().unwrap_or_default()).concat();
    taken.sort_unstable();
    say!(log, "two that read: {}", String::from_utf8_lossy(&taken));
    for fd in [ends[0], ends[1], one, held, fd] { close(fd); }
    log
}

/// fallocate(2), FALLOC_FL_PUNCH_HOLE over a file whose length is far more than it holds.
fn hole() -> String {
    apart(|log| {
        let fd = memfd(0);
        say!(log, "2^62 bytes: {}", errno(sc(nr::FTRUNCATE, &[fd as u64, 1 << 62])));
        let places = [0u64, 4096, 1 << 21, (1 << 30) + 4096, 1 << 45, (1 << 61) + 8192, (1 << 62) - 4096];
        for place in places { sc(nr::PWRITE64, &[fd as u64, [b'a'; 4096].as_ptr() as u64, 4096, place]); }
        let start = clock(1);
        let got = sc(nr::FALLOCATE, &[fd as u64, 3, 5000, (1 << 61) + 8192 + 100 - 5000]);
        say!(log, "a hole of nearly all of it: {}, within two seconds {}", errno(got), clock(1) - start < 2_000_000_000);
        let left = places.map(|place| {
            let mut page = [0u8; 4096];
            sc(nr::PREAD64, &[fd as u64, page.as_mut_ptr() as u64, 4096, place]);
            page.iter().filter(|&&byte| byte == b'a').count()
        });
        say!(log, "what is left: {left:?}");
        say!(log, "its length: {}", sc(nr::LSEEK, &[fd as u64, 0, 2]));
    })
}

/// RLIMIT_FSIZE over calls of many pages: what fits is written, and SIGXFSZ comes when nothing does.
fn limits() -> String {
    const LIMIT: u64 = 96 << 10;
    const SIGXFSZ: i32 = 25;
    apart(|log| {
        let bytes = vec![b'a'; 300_000];
        let from = bytes.as_ptr() as u64;
        let big = memfd(SEALING);
        write(big, &bytes[..200_000]);
        let source = memfd(0);
        write(source, &bytes);
        let limit = [LIMIT, NONE];
        sc(nr::PRLIMIT64, &[0, 1, limit.as_ptr() as u64, 0]);
        handle(SIGXFSZ, 0);
        let mut told = |name: &str, result: i64| {
            say!(log, "{name}: {}, signals {}", number(result), HANDLED.swap(0, core::sync::atomic::Ordering::SeqCst));
        };
        let size = |fd: i64| sc(nr::LSEEK, &[fd as u64, 0, 2]);
        let zero = || 0u64;
        let fd = memfd(0);
        told("write of 128 KiB", write(fd, &bytes[..128 << 10]));
        told("its size", size(fd));
        told("write at the limit", write(fd, &bytes[..10]));
        told("write of nothing there", write(fd, b""));
        let at = |fd: i64, count: u64, offset: u64| sc(nr::PWRITE64, &[fd as u64, from, count, offset]);
        told("pwrite beyond", at(fd, 10, LIMIT + 10));
        told("pwrite across", at(fd, 200_000, LIMIT - 70_000));
        told("pwrite of the last byte", at(fd, 1, LIMIT - 1));
        told("pwrite to the last place", at(fd, 100, i64::MAX as u64 - 50));
        told("within a longer file, across", at(big, 100_000, LIMIT - 1000));
        told("within a longer file, beyond", at(big, 100, LIMIT + 1000));
        let fd = memfd(0);
        let vector = [from, 40_000, from, 40_000, from, 40_000, from, 40_000];
        told("writev", sc(nr::WRITEV, &[fd as u64, vector.as_ptr() as u64, 4]));
        told("writev again", sc(nr::WRITEV, &[fd as u64, vector.as_ptr() as u64, 4]));
        let send = |fd: i64| {
            let place = zero();
            sc(nr::SENDFILE, &[fd as u64, source as u64, &raw const place as u64, 300_000])
        };
        let fd = memfd(0);
        told("sendfile", send(fd));
        told("sendfile again", send(fd));
        told("ftruncate beyond", sc(nr::FTRUNCATE, &[fd as u64, LIMIT + 1]));
        told("fallocate beyond", sc(nr::FALLOCATE, &[fd as u64, 0, 0, LIMIT + 1]));
        let append = open(&format!("/proc/self/fd/{fd}"), WRONLY | APPEND, 0);
        sc(nr::FTRUNCATE, &[fd as u64, 10_000]);
        told("append", write(append, &bytes));
        let fd = memfd(SEALING);
        write(fd, &bytes[..50_000]);
        seal(fd, GROW);
        told("sealed, across its end", at(fd, 100_000, 0));
        told("sealed, across both", at(fd, 200_000, 0));
        told("sealed, at its end", at(fd, 100_000, 50_000));
        told("sealed, beyond the limit", at(fd, 10, LIMIT + 10));
        seal(big, WRITE);
        told("sealed against writes, beyond the limit", at(big, 10, LIMIT + 10));
        told("sealed against writes, within", at(big, 10, 0));
        let reader = open(&format!("/proc/self/fd/{fd}"), 0, 0);
        told("not open to write, beyond the limit", at(reader, 10, LIMIT + 10));
        let none = [NONE, NONE];
        sc(nr::PRLIMIT64, &[0, 1, none.as_ptr() as u64, 0]);
        let fd = memfd(0);
        told("without a limit, to the last place", at(fd, 100, i64::MAX as u64 - 50));
        told("beyond the last place", at(fd, 100, i64::MAX as u64));
        told("its size", size(fd));
    })
}

fn run_paths() -> String {
    apart(|log| {
        let folder = format!("/tmp/event-cases-{}", getpid());
        std::fs::create_dir(&folder).unwrap();
        let file = format!("{folder}/program");
        std::fs::write(&file, exits()).unwrap();
        sc(nr::FCHMODAT, &[AT_FDCWD, path(&file).as_ptr() as u64, 0o755]);
        std::os::unix::fs::symlink("program", format!("{folder}/link")).unwrap();
        let dir = open(&folder, 0, 0) as u64;
        say!(log, "below a folder: {}, a link: {}, a link not followed: {}", execveat(dir, "program", 0), execveat(dir, "link", 0), execveat(dir, "link", NOFOLLOW));
        say!(log, "a file not followed: {}, a whole path: {}, below the current one: {}", execveat(dir, "program", NOFOLLOW), execveat(NONE, &file, 0), execveat(AT_FDCWD, &file, 0));
        say!(log, "nothing there: {}, no descriptor: {}, a flag that is none: {}", execveat(dir, "none", 0), execveat(NONE, "program", 0), execveat(dir, "program", 0x200));
        let fd = open(&file, 0, 0) as u64;
        say!(log, "an empty path: {}, without the flag: {}, of a folder: {}", execveat(fd, "", AT_EMPTY_PATH), execveat(fd, "", 0), execveat(dir, "", AT_EMPTY_PATH));
        say!(log, "below a file: {}, O_PATH: {}", execveat(fd, "program", 0), execveat(open(&file, 0x20_0000, 0) as u64, "", AT_EMPTY_PATH));
        let writer = open(&file, RDWR, 0);
        say!(log, "one open to write: {}", execveat(fd, "", AT_EMPTY_PATH));
        close(writer);
        std::fs::remove_file(&file).unwrap();
        say!(log, "one without a name: {}", execveat(fd, "", AT_EMPTY_PATH));
        std::fs::remove_dir_all(&folder).unwrap();
    })
}
