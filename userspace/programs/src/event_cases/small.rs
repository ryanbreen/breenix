//! Smaller calls that Debian's programs make next to these: eventfd(2)'s fdinfo, setfsuid(2) and setfsgid(2), the
//! size of a new pseudo-terminal, and what a server reads below /proc/sys.
use super::*;

pub const CASES: &[Case] = &[("small-eventfd", eventfd), ("small-file-ids", file_ids), ("small-terminal", terminal), ("small-signals-of-a-socket", signals_of_a_socket), ("small-settings", settings), ("small-reads-of-nothing", reads_of_nothing)];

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
