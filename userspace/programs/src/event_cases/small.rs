//! Smaller calls that Debian's programs make next to these: eventfd(2)'s fdinfo, setfsuid(2) and setfsgid(2), the
//! size of a new pseudo-terminal, and what a server reads below /proc/sys.
use super::*;

pub const CASES: &[Case] = &[("small-eventfd", eventfd), ("small-file-ids", file_ids), ("small-terminal", terminal), ("small-signals-of-a-socket", signals_of_a_socket), ("small-settings", settings), ("small-reads-of-nothing", reads_of_nothing), ("small-one-file", one_file)];

#[cfg(target_arch = "aarch64")]
mod nr {
    pub const EVENTFD2: u64 = 19;
    pub const SETFSUID: u64 = 151;
    pub const SETFSGID: u64 = 152;
    pub const GETTID: u64 = 178;
    pub const SOCKETPAIR: u64 = 199;
    pub const PIDFD_OPEN: u64 = 434;
}
#[cfg(target_arch = "x86_64")]
mod nr {
    pub const EVENTFD2: u64 = 290;
    pub const SETFSUID: u64 = 122;
    pub const SETFSGID: u64 = 123;
    pub const GETTID: u64 = 186;
    pub const SOCKETPAIR: u64 = 53;
    pub const PIDFD_OPEN: u64 = 434;
}

/// A call works on the file that its number stood for when it began, though the number is given to another while the
/// call waits.
fn one_file() -> String {
    use super::nr;
    let mut log = String::new();
    let memory = |bytes: &[u8]| {
        let fd = sc(nr::MEMFD_CREATE, &[c"case".as_ptr() as u64, 0]);
        write(fd, bytes);
        fd
    };
    let pipe = || {
        let mut ends = [0i32; 2];
        sc(nr::PIPE2, &[ends.as_mut_ptr() as u64, 0]);
        ends.map(i64::from)
    };
    let pair = || {
        let mut ends = [0i32; 2];
        sc(self::nr::SOCKETPAIR, &[1, 1, 0, ends.as_mut_ptr() as u64]);
        ends.map(i64::from)
    };
    let sized = |fd: i64| sc(nr::LSEEK, &[fd as u64, 0, 2]);
    // Until `end` gives nothing for a while.
    let drain = |end: i64| {
        let mut room = vec![0u8; 1 << 16];
        let mut all = 0;
        while poll(end, POLLIN, 300) & POLLIN != 0 {
            let got = read(end, &mut room);
            if got <= 0 { break; }
            all += got;
        }
        all
    };
    // Another number for it, so that what is replaced stays open.
    let twin = |fd: i64| sc(nr::DUP, &[fd as u64]);
    const BIG: usize = 200_000;
    for (name, call) in [("writev", nr::WRITEV), ("write", nr::WRITE)] {
        let [from, to] = pipe();
        let kept = twin(to);
        let writer = std::thread::spawn(move || {
            let bytes = vec![b'x'; BIG];
            let vector = [bytes.as_ptr() as u64, BIG as u64, bytes.as_ptr() as u64, BIG as u64];
            if call == nr::WRITEV { sc(call, &[to as u64, vector.as_ptr() as u64, 2]) } else { write(to, &bytes) }
        });
        sleep_ms(50);
        let other = memory(b"");
        sc(nr::DUP3, &[other as u64, to as u64, 0]);
        let through = drain(from);
        say!(log, "{name} on a pipe: {}, {through} came through, the other file has {}", number(writer.join().unwrap_or(-1)), sized(other));
        for fd in [from, to, other, kept] { close(fd); }
    }
    for (name, bytes) in [("readv, one part's worth", &b"abcd"[..]), ("readv, more", b"abcdef"), ("readv, less", b"ab")] {
        let [from, to] = pipe();
        let kept = twin(from);
        let reader = std::thread::spawn(move || {
            let mut room = [b'-'; 8];
            let start = room.as_mut_ptr() as u64;
            let vector = [start, 4, start + 4, 4];
            let got = sc(nr::READV, &[from as u64, vector.as_ptr() as u64, 2]);
            (got, String::from_utf8_lossy(&room).into_owned())
        });
        sleep_ms(50);
        let other = memory(b"zzzzzzzz");
        sc(nr::LSEEK, &[other as u64, 0, 0]);
        sc(nr::DUP3, &[other as u64, from as u64, 0]);
        write(to, bytes);
        let end = within(|| reader.is_finished());
        write(to, b"later");
        let (got, room) = reader.join().unwrap_or_default();
        say!(log, "{name}: {}, {room}, without more to read {end}, the other file at {}", number(got), sc(nr::LSEEK, &[other as u64, 0, 1]));
        for fd in [from, to, other, kept] { close(fd); }
    }
    // struct mmsghdr: a msghdr of 56 bytes, and the length that went.
    let messages = |vectors: &[[u64; 2]; 2]| {
        let mut words = [0u64; 16];
        for (at, vector) in vectors.iter().enumerate() {
            (words[at * 8 + 2], words[at * 8 + 3]) = (vector.as_ptr() as u64, 1);
        }
        words
    };
    let [one, end] = pair();
    let kept = twin(one);
    let sender = std::thread::spawn(move || {
        let bytes = vec![b'x'; 1 << 20];
        let vectors = [[bytes.as_ptr() as u64, 1 << 20], [bytes.as_ptr() as u64, 4]];
        let words = messages(&vectors);
        (sc(nr::SENDMMSG, &[one as u64, words.as_ptr() as u64, 2, 0]), words[7] as u32, words[15] as u32)
    });
    sleep_ms(50);
    let [other, other_end] = pair();
    sc(nr::DUP3, &[other as u64, one as u64, 0]);
    let through = drain(end);
    let sent = sender.join().unwrap_or_default();
    say!(log, "sendmmsg: {} of {} and {}, {through} came through, the other socket has {}", number(sent.0), sent.1, sent.2, poll(other_end, POLLIN, 0));
    for fd in [one, end, other, other_end, kept] { close(fd); }
    let [one, end] = pair();
    let kept = twin(one);
    let receiver = std::thread::spawn(move || {
        let mut room = [b'-'; 8];
        let start = room.as_mut_ptr() as u64;
        let vectors = [[start, 4], [start + 4, 4]];
        let words = messages(&vectors);
        let got = sc(nr::RECVMMSG, &[one as u64, words.as_ptr() as u64, 2, 0, 0]);
        (got, String::from_utf8_lossy(&room).into_owned())
    });
    sleep_ms(50);
    let [other, other_end] = pair();
    write(other_end, b"zzzz");
    sc(nr::DUP3, &[other as u64, one as u64, 0]);
    write(end, b"abcd");
    sleep_ms(50);
    write(end, b"efgh");
    let (got, room) = receiver.join().unwrap_or_default();
    say!(log, "recvmmsg: {}, {room}, the other socket has {}", number(got), poll(other, POLLIN, 0));
    for fd in [one, end, other, other_end, kept] { close(fd); }
    log
}

fn eventfd() -> String {
    let mut log = String::new();
    let fd = sc(nr::EVENTFD2, &[0x1f, 1]);
    for line in fdinfo(fd) {
        // The kernel's number for it is any number.
        say!(log, "{}", if line.starts_with("eventfd-id:") { "eventfd-id" } else { &line });
    }
    close(fd);
    let pidfd = sc(nr::PIDFD_OPEN, &[getpid() as u64, 0]);
    for line in fdinfo(pidfd) {
        say!(log, "{}", line.replace(&getpid().to_string(), "PID"));
    }
    close(pidfd);
    log
}

fn user(id: u32) -> i64 { sc(nr::SETFSUID, &[u64::from(id)]) }
fn group(id: u32) -> i64 { sc(nr::SETFSGID, &[u64::from(id)]) }
/// What /proc says of the calling thread.
fn status() -> String {
    std::fs::read_to_string(format!("/proc/self/task/{}/status", sc(nr::GETTID, &[]))).unwrap_or_default()
}
/// The IDs of the calling thread as /proc shows them.
fn shown() -> String {
    let text = status();
    let lines: Vec<String> = text.lines().filter(|line| line.starts_with("Uid:") || line.starts_with("Gid:"))
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" ")).collect();
    lines.join(", ")
}
/// Whether the calling thread has CAP_CHOWN, CAP_KILL, and CAP_MKNOD in its effective set.
fn capabilities() -> [bool; 3] {
    let text = status();
    let set = text.lines().find_map(|line| line.strip_prefix("CapEff:")).map(str::trim).unwrap_or("0");
    let set = u64::from_str_radix(set, 16).unwrap_or(0);
    [0, 5, 27].map(|bit| set & 1 << bit != 0)
}

fn file_ids() -> String {
    apart(|log| {
        use std::os::unix::fs::MetadataExt as _;
        let name = format!("/tmp/event-case-ids-{}", getpid());
        let made = format!("{name}-made");
        close(open(&name, CREAT | WRONLY, 0o600));
        say!(log, "none: {}, 1000: {}, none: {}", user(u32::MAX), user(1000), user(u32::MAX));
        say!(log, "group 5: {}, none: {}", group(5), group(u32::MAX));
        say!(log, "{}", shown());
        say!(log, "CHOWN, KILL, and MKNOD: {:?}", capabilities());
        say!(log, "a file of user 0: {}", errno(open(&name, 0, 0)));
        close(open(&made, CREAT | WRONLY, 0o600));
        let owner = std::fs::metadata(&made).map(|file| (file.uid(), file.gid())).ok();
        say!(log, "a new file is of {owner:?}");
        let of_this = open(&name, 0, 0) >= 0;
        let other = std::thread::spawn(|| (user(u32::MAX), group(u32::MAX))).join().ok();
        say!(log, "opened {of_this}, a new thread has {other:?}");
        say!(log, "back: {}, CHOWN, KILL, and MKNOD: {:?}", user(0), capabilities());
        user(1000);
        say!(log, "setresuid that changes nothing: {}, then {}", errno(sc(super::nr::SETRESUID, &[NONE, NONE, NONE])), user(u32::MAX));
        say!(log, "setresuid: {}", errno(sc(super::nr::SETRESUID, &[1000, 1001, 1002])));
        say!(log, "{}", shown());
        let asked = [1003, 1000, 1002, 0, 1001].map(|id| (user(id), user(u32::MAX)));
        say!(log, "without the privilege: {asked:?}");
        let _ = (std::fs::remove_file(&made), user(0));
        sc(super::nr::SETRESUID, &[NONE, 1002, NONE]);
        for file in [&made, &name] { sc(super::nr::UNLINKAT, &[AT_FDCWD, path(file).as_ptr() as u64, 0]); }
    })
}

fn terminal() -> String {
    const SIZE: u64 = 0x5413;
    const SET_SIZE: u64 = 0x5414;
    const UNLOCK: u64 = 0x4004_5431;
    const NUMBER: u64 = 0x8004_5430;
    let mut log = String::new();
    let master = open("/dev/ptmx", RDWR, 0);
    let unlocked = 0i32;
    sc(super::nr::IOCTL, &[master as u64, UNLOCK, &raw const unlocked as u64]);
    let mut number = 0u32;
    sc(super::nr::IOCTL, &[master as u64, NUMBER, &raw mut number as u64]);
    let slave = open(&format!("/dev/pts/{number}"), RDWR | 0x100, 0);
    let size = |fd: i64| {
        let mut size = [9u16; 4];
        let got = sc(super::nr::IOCTL, &[fd as u64, SIZE, size.as_mut_ptr() as u64]);
        format!("{} {size:?}", errno(got))
    };
    say!(log, "new: {}, {}", size(master), size(slave));
    let set = [30u16, 100, 0, 0];
    sc(super::nr::IOCTL, &[master as u64, SET_SIZE, set.as_ptr() as u64]);
    say!(log, "set: {}", size(slave));
    close(slave);
    close(master);
    log
}

/// fcntl(2), "Managing signals", and ioctl(2)'s FIOASYNC, which a server's first process uses for its others.
fn signals_of_a_socket() -> String {
    const SIGIO: i32 = 29;
    const FIOASYNC: u64 = 0x5452;
    const ASYNC: i64 = 0x2000;
    apart(|log| {
        let set = 1u64 << (SIGIO - 1);
        procmask(SIG_BLOCK, set);
        let took = || {
            let time = [0u64, 0];
            errno(sc(super::nr::SIGTIMEDWAIT, &[&raw const set as u64, 0, time.as_ptr() as u64, 8]))
        };
        let mut pair = [0i32; 2];
        sc(nr::SOCKETPAIR, &[1, 1, 0, pair.as_mut_ptr() as u64]);
        let [mine, other] = pair.map(i64::from);
        let turn = |on: i32| errno(sc(super::nr::IOCTL, &[mine as u64, FIOASYNC, &raw const on as u64]));
        write(other, b"x");
        say!(log, "off: {}", took());
        say!(log, "on {}, F_GETFL {}", turn(1), fcntl(mine, 3, 0) & ASYNC != 0);
        write(other, b"x");
        say!(log, "nobody's: {}", took());
        say!(log, "F_SETOWN {}, F_GETOWN {}", fcntl(mine, 8, getpid() as u64), fcntl(mine, 9, 0) == i64::from(getpid()));
        write(other, b"x");
        say!(log, "input: {}, once {}", took(), took());
        write(mine, b"x");
        say!(log, "its own write: {}", took());
        say!(log, "off again {}, F_GETFL {}", turn(0), fcntl(mine, 3, 0) & ASYNC != 0);
        write(other, b"x");
        say!(log, "off: {}", took());
        fcntl(mine, 4, ASYNC as u64);
        say!(log, "by F_SETFL {}", fcntl(mine, 3, 0) & ASYNC != 0);
        close(other);
        say!(log, "the other end closed: {}", took());
        let file = open("/proc/self/exe", 0, 0);
        let on = 1i32;
        say!(log, "of a file: {}", errno(sc(super::nr::IOCTL, &[file as u64, FIOASYNC, &raw const on as u64])));
    })
}

/// read(2) of no bytes, which some of the objects refuse and others take.
fn reads_of_nothing() -> String {
    apart(|log| {
        use super::nr;
        let mask = 1u64 << (SIGUSR1 - 1);
        let mut ends = [0i32; 2];
        sc(nr::PIPE2, &[ends.as_mut_ptr() as u64, NONBLOCK]);
        let mut pair = [0i32; 2];
        sc(self::nr::SOCKETPAIR, &[1, 1 | NONBLOCK, 0, pair.as_mut_ptr() as u64]);
        for (name, fd) in [
            ("a pidfd", sc(self::nr::PIDFD_OPEN, &[getpid() as u64, 0])),
            ("an eventfd", sc(self::nr::EVENTFD2, &[0, NONBLOCK])),
            ("a timerfd", sc(nr::TIMERFD_CREATE, &[1, NONBLOCK])),
            ("a signalfd", sc(nr::SIGNALFD4, &[NONE, &raw const mask as u64, 8, NONBLOCK])),
            ("inotify", sc(nr::INOTIFY_INIT1, &[NONBLOCK])),
            ("epoll", sc(nr::EPOLL_CREATE1, &[0])),
            ("a memory file", sc(nr::MEMFD_CREATE, &[c"case".as_ptr() as u64, 0])),
            ("a file", open("/proc/self/exe", 0, 0)),
            ("a folder", open("/tmp", 0, 0)),
            ("a file by its name alone", open("/proc/self/exe", 0x20_0000, 0)),
            ("a file open to write", open("/dev/null", WRONLY, 0)),
            ("/dev/null", open("/dev/null", 0, 0)),
            ("/dev/zero", open("/dev/zero", 0, 0)),
            ("/proc/self/status", open("/proc/self/status", 0, 0)),
            ("a pipe", i64::from(ends[0])),
            ("the other end of a pipe", i64::from(ends[1])),
            ("a socket", i64::from(pair[0])),
            ("no descriptor", -1),
        ] {
            say!(log, "{name}: {}", errno(read(fd, &mut [0u8; 8][..0])));
        }
    })
}

fn settings() -> String {
    let mut log = String::new();
    let read = |name: &str| std::fs::read_to_string(format!("/proc/sys/{name}")).unwrap_or_else(|error| error.to_string());
    say!(log, "overcommit_memory {:?}", read("vm/overcommit_memory"));
    say!(log, "max_queued_events {:?}", read("fs/inotify/max_queued_events"));
    for name in ["max_user_instances", "max_user_watches"] {
        let number = read(&format!("fs/inotify/{name}")).trim().parse::<u32>();
        say!(log, "{name} {}", if number.is_ok_and(|number| number >= 128) { "128 or more" } else { "too few" });
    }
    log
}
