//! timerfd_create(2), timerfd_settime(2), and timerfd_gettime(2).
use super::*;

pub const CASES: &[Case] = &[
    ("timer-refusals", refusals),
    ("timer-times", times),
    ("timer-reads", reads),
    ("timer-absolute", absolute),
    ("timer-waits", waits),
    ("timer-interrupted", interrupted),
    ("timer-epoll", epoll),
    ("timer-shared", shared),
    ("timer-names", names),
];

const REALTIME: u64 = 0;
const MONOTONIC: u64 = 1;
const ABSTIME: u64 = 1;
const CANCEL_ON_SET: u64 = 2;
const MS: u64 = 1_000_000;
const SECOND: u64 = 1_000_000_000;

/// struct itimerspec: the interval, then the value.
type Spec = [u64; 4];
fn spec(value: u64, interval: u64) -> Spec {
    [interval / SECOND, interval % SECOND, value / SECOND, value % SECOND]
}
fn create(clock: u64, flags: u64) -> i64 { sc(nr::TIMERFD_CREATE, &[clock, flags]) }
fn set(fd: i64, flags: u64, value: u64, interval: u64) -> i64 {
    sc(nr::TIMERFD_SETTIME, &[fd as u64, flags, spec(value, interval).as_ptr() as u64, 0])
}
/// The value and the interval, in nanoseconds.
fn get(fd: i64) -> (u64, u64) {
    let mut now: Spec = [9; 4];
    sc(nr::TIMERFD_GETTIME, &[fd as u64, now.as_mut_ptr() as u64]);
    (now[2] * SECOND + now[3], now[0] * SECOND + now[1])
}
/// The count that a read gives, or its error.
fn expirations(fd: i64) -> i64 {
    let mut count = 0u64;
    let got = sc(nr::READ, &[fd as u64, &raw mut count as u64, 8]);
    if got == 8 { count as i64 } else { got }
}
/// A count that depends on when it was read: whether it is at least `least` and not absurd.
fn about(count: i64, least: i64) -> String {
    if count < 0 { errno(count) } else { format!("{} or more {}", least, count >= least && count < least + 200) }
}

fn refusals() -> String {
    apart(|log| {
        for clock in 0..13 { say!(log, "clock {clock}: {}", errno(create(clock, 0).min(1))); }
        for flags in [CLOEXEC, NONBLOCK, CLOEXEC | NONBLOCK, 1, 2, 0x1000] {
            say!(log, "flags {flags:#x}: {}", errno(create(MONOTONIC, flags).min(1)));
        }
        let fd = create(MONOTONIC, CLOEXEC | NONBLOCK);
        say!(log, "F_GETFD {}, F_GETFL {:#x}", fcntl(fd, 1, 0), fcntl(fd, F_GETFL, 0) & 0xfff);
        let one = spec(SECOND, 0);
        let settime = |fd: i64, flags: u64, new: u64, old: u64| errno(sc(nr::TIMERFD_SETTIME, &[fd as u64, flags, new, old]));
        let at = one.as_ptr() as u64;
        say!(log, "settime of -1 {}", settime(-1, 0, at, 0));
        let (event, file) = (sc(nr::EPOLL_CREATE1, &[0]), open("/dev/null", 0, 0));
        say!(log, "settime of an epoll {}, of a file {}", settime(event, 0, at, 0), settime(file, 0, at, 0));
        for flags in 0..9 { say!(log, "settime flags {flags}: {}", settime(fd, flags, at, 0)); }
        say!(log, "settime from 0 {}, from 1 {}, old at 1 {}", settime(fd, 0, 0, 0), settime(fd, 0, 1, 0), settime(fd, 0, at, 1));
        for (name, bad) in [
            ("nanoseconds of a second", [0, 0, 1, SECOND]),
            ("an interval's nanoseconds of a second", [1, SECOND, 1, 0]),
            ("a negative second", [0, 0, -1i64 as u64, 0]),
            ("a negative nanosecond", [0, 0, 1, -1i64 as u64]),
            ("a negative interval", [-1i64 as u64, 0, 1, 0]),
            ("a negative interval with no value", [-1i64 as u64, 0, 0, 0]),
            ("the largest second", [0, 0, i64::MAX as u64, 0]),
        ] {
            say!(log, "{name}: {}", settime(fd, 0, bad.as_ptr() as u64, 0));
        }
        let gettime = |fd: i64, at: u64| errno(sc(nr::TIMERFD_GETTIME, &[fd as u64, at]));
        let mut now: Spec = [0; 4];
        say!(log, "gettime of -1 {}, of an epoll {}, at 0 {}", gettime(-1, now.as_mut_ptr() as u64),
            gettime(event, now.as_mut_ptr() as u64), gettime(fd, 0));
        say!(log, "without a right to wake the machine:");
        sc(nr::SETRESUID, &[1000, 1000, 1000]);
        for clock in [7, 8, 9] { say!(log, "clock {clock}: {}", errno(create(clock, 0).min(1))); }
    })
}

fn times() -> String {
    apart(|log| {
        for clock in [REALTIME, MONOTONIC, 7] {
            let fd = create(clock, NONBLOCK);
            say!(log, "new: {:?}", get(fd));
            say!(log, "set {}", errno(set(fd, 0, 100 * SECOND, 3 * SECOND)));
            let (value, interval) = get(fd);
            say!(log, "left {}, interval {interval}", value <= 100 * SECOND && value > 90 * SECOND);
            let mut old: Spec = [9; 4];
            let new = spec(0, 5 * SECOND);
            say!(log, "stopped {}", errno(sc(nr::TIMERFD_SETTIME, &[fd as u64, 0, new.as_ptr() as u64, old.as_mut_ptr() as u64])));
            say!(log, "the old one: left {}, interval {}", old[2] > 90 && old[2] <= 100, old[0]);
            say!(log, "stopped: {:?}", get(fd));
            set(fd, 0, 20 * MS, 0);
            sleep_ms(40);
            say!(log, "once, over: {:?}", get(fd));
            set(fd, 0, MS, 50 * MS);
            sleep_ms(20);
            let (value, interval) = get(fd);
            say!(log, "between two: left {}, interval {interval}", value > 0 && value <= 50 * MS);
        }
    })
}

fn reads() -> String {
    apart(|log| {
        let fd = create(MONOTONIC, NONBLOCK);
        say!(log, "never set: read {}, poll {}", number(expirations(fd)), poll(fd, POLLIN, 0));
        set(fd, 0, 30 * MS, 0);
        say!(log, "early: read {}, poll {}", number(expirations(fd)), poll(fd, POLLIN, 0));
        say!(log, "in time: poll {}", poll(fd, POLLIN | 4, 2000));
        let mut room = [0u8; 16];
        say!(log, "a buffer of 7: {}, of 0: {}", errno(read(fd, &mut room[..7])), errno(read(fd, &mut room[..0])));
        say!(log, "still there: poll {}", poll(fd, POLLIN, 0));
        say!(log, "a buffer of 16: {} {}", number(read(fd, &mut room)), room[0]);
        say!(log, "after it: {}, poll {}", number(expirations(fd)), poll(fd, POLLIN, 0));
        set(fd, 0, 5 * MS, 5 * MS);
        sleep_ms(60);
        say!(log, "an interval: {}", about(expirations(fd), 10));
        sleep_ms(20);
        set(fd, 0, 10 * SECOND, 0);
        say!(log, "set again with one unread: {}", number(expirations(fd)));
        set(fd, 0, MS, 0);
        sleep_ms(10);
        set(fd, 0, 0, 0);
        say!(log, "stopped with one unread: {}, poll {}", number(expirations(fd)), poll(fd, POLLIN, 0));
        set(fd, 0, MS, 0);
        sleep_ms(10);
        get(fd);
        say!(log, "gettime leaves it unread: {}", number(expirations(fd)));
        say!(log, "write {}, at an offset {}, lseek {}", errno(write(fd, &room[..8])),
            errno(sc(nr::PREAD64, &[fd as u64, room.as_mut_ptr() as u64, 8, 0])), errno(sc(nr::LSEEK, &[fd as u64, 0, 0])));
        set(fd, 0, MS, 0);
        sleep_ms(10);
        let vectors = [room.as_mut_ptr() as u64, 4, room.as_mut_ptr() as u64 + 8, 8];
        say!(log, "readv of 4 and 8: {}", number(sc(nr::READV, &[fd as u64, vectors.as_ptr() as u64, 2])));
        set(fd, 0, MS, 0);
        sleep_ms(10);
        say!(log, "read at 1: {}", errno(sc(nr::READ, &[fd as u64, 1, 8])));
        say!(log, "after it: {}", number(expirations(fd)));
    })
}

fn absolute() -> String {
    apart(|log| {
        for clock_id in [REALTIME, MONOTONIC] {
            let fd = create(clock_id, NONBLOCK);
            let now = clock(clock_id);
            set(fd, ABSTIME, now + 30 * SECOND, 7 * SECOND);
            let (left, interval) = get(fd);
            say!(log, "left {}, interval {interval}", left <= 30 * SECOND && left > 25 * SECOND);
            set(fd, ABSTIME, now - SECOND, 0);
            say!(log, "past: poll {}, read {}, {:?}", poll(fd, POLLIN, 1000), number(expirations(fd)), get(fd));
            set(fd, ABSTIME, clock(clock_id) - SECOND, 100 * MS);
            poll(fd, POLLIN, 1000);
            let count = expirations(fd);
            say!(log, "past, with an interval: {}", (11..14).contains(&count));
            set(fd, ABSTIME, clock(clock_id) + 20 * MS, 0);
            say!(log, "soon: {}, {}", number(expirations(fd)), poll(fd, POLLIN, 1000));
            for flags in [CANCEL_ON_SET, ABSTIME | CANCEL_ON_SET] {
                let base = if flags & ABSTIME != 0 { clock(clock_id) } else { 0 };
                say!(log, "flags {flags}: {}", errno(set(fd, flags, base + 10 * MS, 0)));
                say!(log, "poll {}, read {}", poll(fd, POLLIN, 1000), number(expirations(fd)));
            }
        }
    })
}

fn waits() -> String {
    apart(|log| {
        let fd = create(MONOTONIC, 0);
        let start = clock(MONOTONIC);
        set(fd, 0, 30 * MS, 0);
        let count = expirations(fd);
        say!(log, "a read that waits: {}, in time {}", number(count), clock(MONOTONIC) - start >= 30 * MS);
        // A busy host may leave the reader out for 20 ms.
        set(fd, 0, 20 * MS, 300 * MS);
        say!(log, "the first of many: {}", number(expirations(fd)));
        say!(log, "the next: {}", number(expirations(fd)));
        set(fd, 0, 0, 0);
        let thread = std::thread::spawn(move || {
            sleep_ms(30);
            set(fd, 0, 10 * MS, 0)
        });
        say!(log, "set while another waits: {}", number(expirations(fd)));
        let _ = thread.join();
        set(fd, 0, 100 * SECOND, 0);
        let thread = std::thread::spawn(move || {
            sleep_ms(30);
            set(fd, 0, 10 * MS, 0)
        });
        say!(log, "brought forward while another polls: {}", poll(fd, POLLIN, 5000));
        let _ = thread.join();
        fcntl(fd, F_SETFL, NONBLOCK);
        expirations(fd);
        say!(log, "O_NONBLOCK set later: {}", number(expirations(fd)));
        let count = poll(fd, POLLIN, 20);
        say!(log, "nothing set, with a limit: {count}");
        set(fd, 0, 200 * MS, 0);
        say!(log, "a shorter limit: {}", poll(fd, POLLIN, 20));
    })
}

fn interrupted() -> String {
    apart(|log| {
        let fd = create(MONOTONIC, 0);
        for (name, flags) in [("a handler", 0), ("a handler that restarts", SA_RESTART)] {
            handle(SIGALRM, flags);
            set(fd, 0, 60 * MS, 0);
            let alarm = [0u64, 0, 0, 20_000];
            sc(nr::SETITIMER, &[0, alarm.as_ptr() as u64, 0]);
            say!(log, "{name}: {}", number(expirations(fd)));
        }
    })
}

fn epoll() -> String {
    apart(|log| {
        let fd = create(MONOTONIC, NONBLOCK);
        let level = Epoll::of(fd, EPOLLIN);
        say!(log, "level, not set: {}", level.wait(0));
        set(fd, 0, 20 * MS, 0);
        say!(log, "level: {}, {}, {}", level.wait(0), level.wait(2000), level.wait(0));
        expirations(fd);
        say!(log, "level, read: {}", level.wait(0));
        set(fd, 0, MS, 0);
        sleep_ms(10);
        set(fd, 0, 0, 0);
        say!(log, "level, over and stopped: {}", level.wait(0));

        let edge = Epoll::of(fd, EPOLLIN | EPOLLET);
        set(fd, 0, 20 * MS, 0);
        say!(log, "edge: {}, {}, {}", edge.wait(0), edge.wait(2000), edge.wait(30));
        set(fd, 0, 20 * MS, 0);
        say!(log, "edge, set again without a read: {}, {}", edge.wait(2000), edge.wait(30));
        expirations(fd);
        set(fd, 0, 20 * MS, 0);
        say!(log, "edge, after a read: {}, {}", edge.wait(2000), edge.wait(30));
        set(fd, 0, 20 * MS, 20 * MS);
        say!(log, "edge, an interval: {}, {}, {}", edge.wait(2000), edge.wait(60), edge.wait(60));
        say!(log, "read: {}", about(expirations(fd), 1));
        say!(log, "edge, the next: {}", edge.wait(2000));
        set(fd, 0, 20 * MS, 200 * MS);
        say!(log, "edge, a longer interval: {}", edge.wait(2000));
        let reader = std::thread::spawn(move || {
            sleep_ms(60);
            expirations(fd)
        });
        say!(log, "edge, read by another that waits not: {}", edge.wait(2000));
        say!(log, "it read {}", reader.join().map_or(-1, |count| count));
        set(fd, 0, 0, 0);
        set(fd, 0, MS, 0);
        sleep_ms(10);
        let late = Epoll::of(fd, EPOLLIN | EPOLLET);
        say!(log, "edge, added when it was over: {}, {}", late.wait(0), late.wait(0));
        let inner = Epoll::of(level.0, EPOLLIN);
        say!(log, "an epoll of an epoll: {}", inner.wait(0));
        expirations(fd);
        set(fd, 0, 20 * MS, 0);
        say!(log, "it waits: {}", inner.wait(2000));
    })
}

fn shared() -> String {
    apart(|log| {
        let fd = create(MONOTONIC, NONBLOCK);
        let twin = sc(nr::DUP, &[fd as u64]);
        set(fd, 0, MS, 0);
        sleep_ms(10);
        say!(log, "read by its copy: {}, then {}", number(expirations(twin)), number(expirations(fd)));
        set(fd, 0, 20 * MS, 0);
        let pid = child(|| {
            poll(fd, POLLIN, 2000);
            expirations(fd) as u64
        });
        say!(log, "read by a child: {}, then {}", wait(pid), number(expirations(fd)));
        let pid = child(|| set(fd, 0, 10 * MS, 0) as u64);
        say!(log, "set by a child: {}, poll {}", wait(pid), poll(fd, POLLIN, 2000));
    })
}

fn names() -> String {
    apart(|log| {
        let fd = create(MONOTONIC, NONBLOCK);
        say!(log, "link {}", link_of(fd));
        for line in fdinfo(fd) { say!(log, "new: {line}"); }
        set(fd, ABSTIME, MS, 0);
        sleep_ms(5);
        for line in fdinfo(fd) { say!(log, "over: {line}"); }
        let fd = create(REALTIME, NONBLOCK);
        set(fd, 0, 100 * SECOND, 3 * SECOND + 5);
        for line in fdinfo(fd) {
            let line = if line.starts_with("it_value: (99") { "it_value: near" } else { &line };
            say!(log, "set: {line}");
        }
        set(fd, ABSTIME | CANCEL_ON_SET, clock(REALTIME) + 100 * SECOND, 0);
        say!(log, "{}", fdinfo(fd).get(2).cloned().unwrap_or_default());
        let mut ready = 0u32;
        say!(log, "FIONREAD {}", errno(sc(nr::IOCTL, &[fd as u64, 0x541b, &raw mut ready as u64])));
        let name = path(&format!("/proc/self/fd/{fd}"));
        say!(log, "opened by its name: {}", errno(sc(nr::OPENAT, &[AT_FDCWD, name.as_ptr() as u64, 0, 0]).min(1)));
        let mode = std::fs::metadata(format!("/proc/self/fd/{fd}")).map(|data| {
            use std::os::unix::fs::MetadataExt;
            format!("{:o} {} {}", data.mode(), data.nlink(), data.size())
        });
        say!(log, "stat {}", mode.unwrap_or_else(|error| error.to_string()));
    })
}
