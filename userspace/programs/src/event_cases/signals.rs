//! signalfd(2).
use super::*;
use std::sync::atomic::Ordering::SeqCst;

pub const CASES: &[Case] = &[
    ("signal-refusals", refusals),
    ("signal-senders", senders),
    ("signal-order", order),
    ("signal-masks", masks),
    ("signal-dispositions", dispositions),
    ("signal-waits", waits),
    ("signal-threads", threads),
    ("signal-forks", forks),
    ("signal-epoll", epoll),
    ("signal-both", both),
    ("signal-takers", takers),
    ("signal-told", told),
    ("signal-many", many),
    ("signal-names", names),
];

const ALL: u64 = u64::MAX;
const USUAL: u64 = 1 << (SIGUSR1 - 1) | 1 << (SIGUSR2 - 1) | 1 << (SIGRT - 1);

fn signalfd(fd: i64, mask: u64, flags: u64) -> i64 {
    sc(nr::SIGNALFD4, &[fd as u64, &raw const mask as u64, 8, flags])
}
/// A signalfd that does not wait, with its signals blocked.
fn blocked(mask: u64) -> i64 {
    procmask(SIG_BLOCK, mask);
    signalfd(-1, mask, NONBLOCK)
}
fn kill(pid: i32, signal: i32) -> i64 { sc(nr::KILL, &[pid as u64, signal as u64]) }
fn tgkill(tid: i32, signal: i32) -> i64 { sc(nr::TGKILL, &[getpid() as u64, tid as u64, signal as u64]) }
/// sigqueue(3) to this process.
fn queue(signal: i32, value: u64) -> i64 {
    let mut info = [0u32; 32];
    info[0] = signal as u32;
    info[2] = -1i32 as u32;
    info[4] = getpid() as u32;
    info[5] = sc(nr::GETUID, &[]) as u32;
    info[6] = value as u32;
    info[7] = (value >> 32) as u32;
    sc(nr::SIGQUEUEINFO, &[getpid() as u64, signal as u64, info.as_ptr() as u64])
}
fn pending() -> u64 {
    let mut mask = 0u64;
    sc(nr::SIGPENDING, &[&raw mut mask as u64, 8]);
    mask
}

/// struct signalfd_siginfo.
#[derive(Clone, Copy)]
struct Info([u8; 128]);

impl Info {
    fn word(&self, at: usize) -> i32 { i32::from_ne_bytes(self.0[at..at + 4].try_into().unwrap()) }
    fn long(&self, at: usize) -> u64 { u64::from_ne_bytes(self.0[at..at + 8].try_into().unwrap()) }
    fn text(&self) -> String {
        let pid = self.word(12);
        let sender = if pid == getpid() { "this process" } else if pid == 0 { "0" } else { "another process" };
        let tail = self.0[86..].iter().all(|&byte| byte == 0) && self.long(72) == 0 && self.word(80) == 0;
        format!(
            "signal {} errno {} code {} pid {sender} uid {} fd {} band {} overrun {} trap {} status {} int {} ptr {:#x} rest 0 {tail}",
            self.word(0), self.word(4), self.word(8), self.word(16), self.word(20), self.word(28), self.word(32),
            self.word(36), self.word(40), self.word(44), self.long(48),
        )
    }
}
fn take(fd: i64) -> Result<Info, i64> {
    let mut info = Info([0xee; 128]);
    match read(fd, &mut info.0) {
        128 => Ok(info),
        other => Err(other),
    }
}
/// The signal that a read gives, or its error.
fn next(fd: i64) -> String {
    match take(fd) {
        Ok(info) => info.word(0).to_string(),
        Err(error) => errno(error),
    }
}

fn refusals() -> String {
    apart(|log| {
        let mask = USUAL;
        let at = &raw const mask as u64;
        for size in [0, 4, 7, 9, 16, 128] {
            say!(log, "a mask of {size}: {}", errno(sc(nr::SIGNALFD4, &[NONE, at, size, 0]).min(1)));
        }
        for flags in [0, CLOEXEC, NONBLOCK, 1, 2, 0x1000] {
            say!(log, "flags {flags:#x}: {}", errno(signalfd(-1, mask, flags).min(1)));
        }
        say!(log, "a mask at 0 {}, at 1 {}", errno(sc(nr::SIGNALFD4, &[NONE, 0, 8, 0])), errno(sc(nr::SIGNALFD4, &[NONE, 1, 8, 0])));
        say!(log, "no signal: {}, all signals: {}", errno(signalfd(-1, 0, 0).min(1)), errno(signalfd(-1, ALL, 0).min(1)));
        let null = open("/dev/null", 0, 0);
        say!(log, "of 1000 {}, of -2 {}, of a file {}", errno(signalfd(1000, mask, 0)), errno(signalfd(-2, mask, 0)), errno(signalfd(null, mask, 0)));
        let fd = signalfd(-1, mask, CLOEXEC | NONBLOCK);
        say!(log, "F_GETFD {}, F_GETFL {:#x}", fcntl(fd, 1, 0), fcntl(fd, F_GETFL, 0) & 0xfff);
        say!(log, "changed: the same one {}", signalfd(fd, mask, 0) == fd);
        say!(log, "its flags stay: {:#x}", fcntl(fd, F_GETFL, 0) & 0xfff);
        let mut room = [0u8; 300];
        say!(log, "read of 0 {}, of 127 {}, of 128 {}", errno(read(fd, &mut room[..0])), errno(read(fd, &mut room[..127])), errno(read(fd, &mut room[..128])));
        say!(log, "write {}, pread {}, lseek {}", errno(write(fd, &room[..128])),
            errno(sc(nr::PREAD64, &[fd as u64, room.as_mut_ptr() as u64, 128, 0])), errno(sc(nr::LSEEK, &[fd as u64, 0, 0])));
    })
}

fn senders() -> String {
    apart(|log| {
        let fd = blocked(ALL);
        let mut told = |name: &str| {
            poll(fd, POLLIN, 2000);
            say!(log, "{name}: {}", take(fd).map_or_else(errno, |info| info.text()));
        };
        kill(getpid(), SIGUSR1);
        told("kill");
        tgkill(gettid(), SIGUSR1);
        told("tgkill");
        queue(SIGUSR2, 0x1234_5678_9abc);
        told("sigqueue");
        let pid = child(|| 5);
        told("a child's exit");
        wait(pid);
        let pid = child(|| { kill(getpid(), SIGKILL); 0 });
        told("a child killed");
        wait(pid);
        let parent = getpid();
        let pid = child(|| { sc(nr::SETRESUID, &[0, 1000, 0]); kill(parent, SIGUSR1); 0 });
        wait(pid);
        told("another process");
        told("its exit");
        let mut ends = [0u32; 2];
        sc(nr::PIPE2, &[ends.as_mut_ptr() as u64, 0]);
        close(i64::from(ends[0]));
        write(i64::from(ends[1]), b"x");
        told("a broken pipe");
        let alarm = [0u64, 0, 0, 5_000];
        sc(nr::SETITIMER, &[0, alarm.as_ptr() as u64, 0]);
        told("an interval timer");
        let mut event = [0u32; 16];
        (event[0], event[2]) = (77, SIGRT as u32);
        let mut timer = 0i32;
        sc(nr::TIMER_CREATE, &[1, event.as_ptr() as u64, &raw mut timer as u64]);
        let time = [0u64, 2_000_000, 0, 2_000_000];
        sc(nr::TIMER_SETTIME, &[timer as u64, 0, time.as_ptr() as u64, 0]);
        sleep_ms(30);
        let info = take(fd).unwrap_or(Info([0; 128]));
        say!(log, "a timer: signal {} code {} timer {} overrun {} int {} ptr {}", info.word(0), info.word(8),
            info.word(24) == timer, info.word(32) >= 10, info.word(44), info.long(48));
    })
}

fn order() -> String {
    apart(|log| {
        let fd = blocked(ALL);
        for signal in [SIGRT + 2, SIGUSR2, SIGRT, SIGUSR1, SIGUSR1, SIGUSR2] { kill(getpid(), signal); }
        for value in [3, 1, 2] { queue(SIGRT + 1, value); }
        let mut room = [0u8; 128 * 4 + 60];
        let got = read(fd, &mut room);
        let text: Vec<String> = room.chunks_exact(128).map(|one| i32::from_ne_bytes(one[..4].try_into().unwrap()).to_string()).collect();
        say!(log, "a buffer for four: {got} bytes, {}", text.join(" "));
        for _ in 0..5 {
            say!(log, "{}", take(fd).map_or_else(errno, |info| format!("{} with {}", info.word(0), info.word(44))));
        }
        tgkill(gettid(), SIGUSR2);
        kill(getpid(), SIGUSR1);
        tgkill(gettid(), SIGUSR1);
        kill(getpid(), SIGUSR2);
        let codes: Vec<String> = (0..5).map(|_| take(fd).map_or_else(errno, |info| format!("{}:{}", info.word(0), info.word(8)))).collect();
        say!(log, "of the thread and of the process: {}", codes.join(" "));
    })
}

fn masks() -> String {
    apart(|log| {
        procmask(SIG_BLOCK, USUAL);
        let one = signalfd(-1, bit(SIGUSR1), NONBLOCK);
        let two = signalfd(-1, bit(SIGUSR2), NONBLOCK);
        kill(getpid(), SIGUSR2);
        say!(log, "the other's signal: {} {}, poll {} {}", next(one), next(one), poll(one, POLLIN, 0), poll(two, POLLIN, 0));
        signalfd(one, bit(SIGUSR2) | bit(SIGUSR1), 0);
        say!(log, "a wider mask: poll {}", poll(one, POLLIN, 0));
        say!(log, "both see one: {}, then {}", next(one), next(two));
        kill(getpid(), SIGUSR1);
        signalfd(one, 0, 0);
        say!(log, "an empty mask: {}, poll {}, pending {}", next(one), poll(one, POLLIN, 0), pending() == bit(SIGUSR1));
        signalfd(one, bit(SIGUSR1), 0);
        say!(log, "again: {}, pending {:#x}", next(one), pending());
        kill(getpid(), SIGUSR1);
        let (set, time) = (bit(SIGUSR1), [0u64; 2]);
        say!(log, "sigtimedwait takes it: {}", sc(nr::SIGTIMEDWAIT, &[&raw const set as u64, 0, time.as_ptr() as u64, 8]));
        say!(log, "then: {}, poll {}", next(one), poll(one, POLLIN, 0));
        let thread = std::thread::spawn(move || {
            sleep_ms(30);
            signalfd(one, bit(SIGUSR2), 0)
        });
        kill(getpid(), SIGUSR2);
        say!(log, "a mask that changes while one polls: {}", poll(one, POLLIN, 500));
        let _ = thread.join();
        say!(log, "after it: {}", next(one));
    })
}

fn dispositions() -> String {
    apart(|log| {
        let fd = blocked(USUAL);
        action(SIGUSR1, SIG_IGN, 0);
        kill(getpid(), SIGUSR1);
        say!(log, "ignored and blocked: {}", next(fd));
        action(SIGUSR1, SIG_DFL, 0);
        procmask(SIG_BLOCK, bit(SIGCHLD));
        let children = signalfd(-1, bit(SIGCHLD), NONBLOCK);
        kill(getpid(), SIGCHLD);
        say!(log, "ignored by default and blocked: {}", next(children));
        handle(SIGUSR1, 0);
        kill(getpid(), SIGUSR1);
        say!(log, "with a handler, blocked: {}, handled {}", next(fd), HANDLED.load(SeqCst));
        procmask(SIG_UNBLOCK, bit(SIGUSR1));
        kill(getpid(), SIGUSR1);
        say!(log, "with a handler, not blocked: {}, handled {}", next(fd), HANDLED.load(SeqCst));
        let waiting = signalfd(-1, bit(SIGUSR1), 0);
        let me = getpid();
        let pid = child(|| { sleep_ms(30); kill(me, SIGUSR1); 0 });
        say!(log, "not blocked, while a read waits: {}, handled {}", next(waiting), HANDLED.load(SeqCst));
        wait(pid);
        let pid = child(|| { sleep_ms(30); kill(me, SIGUSR1); 0 });
        say!(log, "not blocked, while one polls: {}, handled {}", poll(waiting, POLLIN, 1000), HANDLED.load(SeqCst));
        wait(pid);
    })
}

fn waits() -> String {
    apart(|log| {
        procmask(SIG_BLOCK, USUAL);
        let fd = signalfd(-1, USUAL, 0);
        let me = getpid();
        let after = |signal: i32| child(move || { sleep_ms(30); kill(me, signal); 0 });
        let pid = after(SIGUSR1);
        say!(log, "a read that waits: {}", next(fd));
        wait(pid);
        let pid = after(SIGUSR2);
        say!(log, "a poll that waits: {}, {}", poll(fd, POLLIN, 2000), next(fd));
        wait(pid);
        let tid = gettid();
        let thread = std::thread::spawn(move || {
            sleep_ms(30);
            tgkill(tid, SIGUSR2)
        });
        say!(log, "sent to the thread: {}", next(fd));
        let _ = thread.join();
        handle(SIGALRM, 0);
        let alarm = [0u64, 0, 0, 20_000];
        sc(nr::SETITIMER, &[0, alarm.as_ptr() as u64, 0]);
        say!(log, "another signal with a handler: {}, handled {}", next(fd), HANDLED.load(SeqCst));
        handle(SIGALRM, SA_RESTART);
        sc(nr::SETITIMER, &[0, alarm.as_ptr() as u64, 0]);
        let pid = child(move || { sleep_ms(80); kill(me, SIGUSR1); 0 });
        say!(log, "one that restarts: {}, handled {}", next(fd), HANDLED.load(SeqCst));
        wait(pid);
        say!(log, "nothing, with a limit: {}", poll(fd, POLLIN, 20));
    })
}

fn threads() -> String {
    apart(|log| {
        let fd = blocked(USUAL);
        let main = gettid();
        tgkill(main, SIGUSR1);
        kill(getpid(), SIGUSR2);
        let seen = std::thread::spawn(move || (poll(fd, POLLIN, 0), next(fd), poll(fd, POLLIN, 0), next(fd))).join().unwrap_or_default();
        say!(log, "one to a thread and one to the process, seen by another: {seen:?}");
        say!(log, "by the thread: poll {}, {}, {}", poll(fd, POLLIN, 0), next(fd), next(fd));
        let level = Epoll::of(fd, EPOLLIN);
        tgkill(main, SIGUSR1);
        let own = level.wait(0);
        let of = level.0;
        let seen = std::thread::spawn(move || Epoll(of).wait(0)).join().unwrap_or(-1);
        say!(log, "one to a thread, epoll in the thread {own}, in another {seen}");
        next(fd);
        let waiting = signalfd(-1, USUAL, 0);
        let readers: Vec<_> = (0..2).map(|_| std::thread::spawn(move || next(waiting))).collect();
        sleep_ms(30);
        kill(getpid(), SIGUSR1);
        sleep_ms(30);
        kill(getpid(), SIGUSR2);
        let mut got: Vec<String> = readers.into_iter().map(|reader| reader.join().unwrap_or_default()).collect();
        got.sort();
        say!(log, "two that wait: {}", got.join(" "));
    })
}

fn forks() -> String {
    apart(|log| {
        let fd = blocked(USUAL);
        let level = Epoll::of(fd, EPOLLIN);
        kill(getpid(), SIGUSR1);
        let bits = |parts: [bool; 4]| parts.iter().enumerate().map(|(at, &part)| u64::from(part) << at).sum::<u64>();
        let pid = child(|| {
            let quiet = poll(fd, POLLIN, 0) == 0 && next(fd) == "EAGAIN";
            let of_the_parent = level.wait(0) == 1;
            kill(getpid(), SIGUSR2);
            let own = poll(fd, POLLIN, 0) == 1;
            bits([quiet, of_the_parent, own, next(fd) == "12"])
        });
        say!(log, "in a child: quiet 1, epoll of the parent's 2, its own signal 4, read 8: {}", wait(pid));
        say!(log, "the parent's stays: {}", next(fd));
        let pid = child(|| {
            kill(getpid(), SIGUSR2);
            let inherited = level.wait(0) == 1;
            let again = level.add(fd, EPOLLIN) == -17;
            let own = Epoll::of(fd, EPOLLIN);
            bits([inherited, again, own.wait(0) == 1, false])
        });
        say!(log, "a child's own signal: epoll of the parent's 1, added again EEXIST 2, an epoll of its own 4: {}", wait(pid));
        let pid = child(|| {
            signalfd(fd, bit(SIGUSR1), 0);
            0
        });
        say!(log, "a child changes the mask: {}", wait(pid));
        kill(getpid(), SIGUSR2);
        say!(log, "the parent sees that: {}", next(fd));
    })
}

fn epoll() -> String {
    apart(|log| {
        let fd = blocked(USUAL);
        let me = getpid();
        let level = Epoll::of(fd, EPOLLIN);
        say!(log, "level, quiet: {}", level.wait(0));
        let pid = child(|| { sleep_ms(30); kill(me, SIGUSR1); 0 });
        say!(log, "level: {}, {}", level.wait(2000), level.wait(0));
        wait(pid);
        say!(log, "read {}, then {}", next(fd), level.wait(0));
        let edge = Epoll::of(fd, EPOLLIN | EPOLLET);
        say!(log, "edge, quiet: {}", edge.wait(0));
        kill(me, SIGUSR1);
        say!(log, "edge, one: {}, {}", edge.wait(0), edge.wait(0));
        kill(me, SIGUSR2);
        say!(log, "edge, another: {}, {}", edge.wait(0), edge.wait(0));
        kill(me, SIGUSR2);
        say!(log, "edge, the same again: {}", edge.wait(0));
        next(fd);
        say!(log, "edge, one read of two: {}", edge.wait(0));
        next(fd);
        let pid = child(|| { sleep_ms(30); kill(me, SIGUSR1); 0 });
        say!(log, "edge, after all were read: {}, {}", edge.wait(2000), edge.wait(0));
        wait(pid);
        while next(fd) != "EAGAIN" {}
        signalfd(fd, bit(SIGUSR2), 0);
        kill(me, SIGUSR1);
        kill(me, SIGUSR2);
        edge.wait(0);
        signalfd(fd, bit(SIGUSR1), 0);
        say!(log, "edge, another set, of an older signal: {}, {}, {}", edge.wait(0), edge.wait(0), next(fd));
        signalfd(fd, bit(SIGUSR2), 0);
        edge.wait(0);
        let changer = std::thread::spawn(move || {
            sleep_ms(30);
            signalfd(fd, USUAL, 0);
        });
        say!(log, "edge, another set while it waits: {}, {}", edge.wait(2000), next(fd));
        let _ = changer.join();
    })
}

/// A thread and its process have each their own of one number, and each just one.
fn both() -> String {
    apart(|log| {
        let fd = blocked(USUAL);
        let lines = || {
            let text = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
            let sets: Vec<String> = text.lines().filter(|line| line.starts_with("SigPnd") || line.starts_with("ShdPnd")).map(|line| line.replace('\t', " ")).collect();
            sets.join(", ")
        };
        kill(getpid(), SIGUSR1);
        kill(getpid(), SIGUSR1);
        say!(log, "two to the process: {}", lines());
        tgkill(gettid(), SIGUSR1);
        tgkill(gettid(), SIGUSR1);
        say!(log, "and two to the thread: {}", lines());
        let other = std::thread::spawn(move || (next(fd), next(fd))).join().unwrap_or_default();
        say!(log, "another thread reads {other:?}, and leaves {}", lines());
        say!(log, "the thread reads {}, {}", next(fd), next(fd));
        tgkill(gettid(), SIGUSR1);
        kill(getpid(), SIGUSR1);
        tgkill(gettid(), SIGUSR1);
        handle(SIGUSR1, 0);
        procmask(SIG_UNBLOCK, bit(SIGUSR1));
        say!(log, "a handler runs {} times, {}", HANDLED.load(SeqCst), lines());
    })
}

/// rt_sigqueueinfo(2) to the process, or pidfd_send_signal(2) to the calling thread, with `value`.
fn send(to_thread: bool, signal: i32, value: u32) {
    let mut info = [0u32; 32];
    (info[0], info[2], info[4], info[6]) = (signal as u32, -1i32 as u32, getpid() as u32, value);
    let at = info.as_ptr() as u64;
    let got = if to_thread {
        // The numbers are those of every processor; the flag is PIDFD_THREAD.
        let pidfd = sc(434, &[gettid() as u64, 0o200]);
        let got = sc(424, &[pidfd as u64, signal as u64, at, 0]);
        close(pidfd);
        got
    } else {
        sc(nr::SIGQUEUEINFO, &[getpid() as u64, signal as u64, at])
    };
    assert_eq!(got, 0, "a signal with a value");
}
fn sigtimedwait(set: u64, info: u64) -> i64 {
    let time = [0u64; 2];
    sc(nr::SIGTIMEDWAIT, &[&raw const set as u64, info, time.as_ptr() as u64, 8])
}

static NOTED: std::sync::Mutex<Vec<(i32, i32)>> = std::sync::Mutex::new(Vec::new());
/// It runs with every signal blocked, and the room in the vector is there already.
extern "C" fn note(signal: i32, info: *const i32, _context: *const u8) {
    // SAFETY: the kernel gives a siginfo_t of 128 bytes.
    let value = unsafe { info.add(6).read() };
    if let Ok(mut noted) = NOTED.try_lock() { noted.push((signal, value)); }
}
fn note_all(signals: u64) {
    if let Ok(mut noted) = NOTED.lock() { noted.reserve(64); }
    let flags = 4u64;
    #[cfg(target_arch = "aarch64")]
    let record = [note as *const () as u64, flags, ALL, ALL];
    #[cfg(target_arch = "x86_64")]
    let record = [note as *const () as u64, flags | 0x400_0000, event_cases_restorer as *const () as u64, ALL];
    for signal in 1..=64 {
        if signals & bit(signal) != 0 { sc(nr::SIGACTION, &[signal as u64, record.as_ptr() as u64, 0, 8]); }
    }
}

/// One order for all that take signals: sigtimedwait(2), signalfd(2), and delivery.
fn takers() -> String {
    const SEGV: i32 = 11;
    const INT: i32 = 2;
    const SETS: &[(&str, &[(bool, i32, u32)])] = &[
        ("the thread's first", &[(true, SIGUSR1, 1), (false, SIGUSR1, 2)]),
        ("the process's first", &[(false, SIGUSR1, 2), (true, SIGUSR1, 1)]),
        ("a higher one to the thread", &[(true, SIGUSR2, 1), (false, SIGUSR1, 2)]),
        ("a higher one to the process", &[(false, SIGUSR2, 2), (true, SIGUSR1, 1)]),
        ("two of each", &[(false, SIGUSR2, 2), (true, SIGUSR2, 1), (false, SIGUSR1, 4), (true, SIGUSR1, 3)]),
        ("queued ones", &[(false, SIGRT, 1), (true, SIGRT, 2), (false, SIGRT, 3), (true, SIGRT, 4)]),
        ("queued ones of two numbers", &[(false, SIGRT, 1), (true, SIGRT + 1, 2), (false, SIGRT + 1, 3), (true, SIGRT, 4)]),
        ("a queued one to the thread", &[(false, SIGUSR1, 1), (true, SIGRT, 2)]),
        ("a fault's number", &[(true, INT, 1), (true, SEGV, 2)]),
        ("a fault's number to the process", &[(true, INT, 1), (false, SEGV, 2)]),
        ("a fault's number, both to the process", &[(false, INT, 1), (false, SEGV, 2)]),
    ];
    const MASK: u64 = USUAL | 1 << SIGRT | 1 << (SEGV - 1) | 1 << (INT - 1);
    apart(|log| {
        let fd = blocked(MASK);
        note_all(MASK);
        for (name, sent) in SETS {
            let send_all = || sent.iter().for_each(|&(to_thread, signal, value)| send(to_thread, signal, value));
            let text = |taken: Vec<(i32, i32)>| taken.iter().map(|(signal, value)| format!("{signal}:{value}")).collect::<Vec<_>>().join(" ");
            send_all();
            let mut waited = Vec::new();
            loop {
                let mut info = [0i32; 32];
                let got = sigtimedwait(MASK, info.as_mut_ptr() as u64);
                if got <= 0 { break; }
                waited.push((got as i32, info[6]));
            }
            send_all();
            let mut read = Vec::new();
            while let Ok(info) = take(fd) { read.push((info.word(0), info.word(44))); }
            send_all();
            procmask(SIG_UNBLOCK, MASK);
            procmask(SIG_BLOCK, MASK);
            let handled = NOTED.lock().map(|mut noted| noted.drain(..).collect()).unwrap_or_default();
            say!(log, "{name}: sigtimedwait {}, signalfd {}, handlers {}", text(waited), text(read), text(handled));
        }
        kill(getpid(), SIGUSR1);
        say!(log, "sigtimedwait with a siginfo at 1: {}, pending {:#x}", errno(sigtimedwait(MASK, 1)), pending());
    })
}

/// Who only waits to be told of a signal keeps it from nobody who takes it.
fn told() -> String {
    apart(|log| {
        let fd = blocked(USUAL);
        let edge = Epoll::of(fd, EPOLLIN | EPOLLET);
        for name in ["signalfd", "sigtimedwait", "a handler"] {
            kill(getpid(), SIGUSR1);
            let first = edge.wait(2000);
            let taker = std::thread::spawn(move || {
                sleep_ms(50);
                match name {
                    "signalfd" => next(fd),
                    "sigtimedwait" => sigtimedwait(bit(SIGUSR1), 0).to_string(),
                    _ => {
                        handle(SIGUSR1, 0);
                        procmask(SIG_UNBLOCK, bit(SIGUSR1));
                        format!("handled {}", HANDLED.load(SeqCst))
                    }
                }
            });
            let again = edge.wait(200);
            say!(log, "epoll {first}, then {again}, and another takes it with {name}: {}, left {:#x}", taker.join().unwrap_or_default(), pending());
        }
        // One that sleeps in a read gets what comes while others sleep in poll and in epoll.
        let waiting = signalfd(-1, bit(SIGUSR2), 0);
        let edge = Epoll::of(waiting, EPOLLIN | EPOLLET).0;
        let sleepers = [std::thread::spawn(move || { Epoll(edge).wait(300); }), std::thread::spawn(move || { poll(waiting, 0, 300); })];
        let reader = std::thread::spawn(move || next(waiting));
        sleep_ms(50);
        kill(getpid(), SIGUSR2);
        let read = reader.join().unwrap_or_default();
        for sleeper in sleepers { let _ = sleeper.join(); }
        say!(log, "a read beside poll and epoll: {read}, left {:#x}", pending());
    })
}

/// A signal that comes just as its reader goes to sleep ends the sleep.
fn many() -> String {
    const COUNT: u64 = 4000;
    apart(|log| {
        for name in ["poll", "epoll", "read"] {
            let mut ends = [0i32; 2];
            sc(nr::PIPE2, &[ends.as_mut_ptr() as u64, 0]);
            let [from, to] = ends.map(i64::from);
            procmask(SIG_BLOCK, USUAL);
            let pid = child(|| {
                let fd = signalfd(-1, USUAL, 0);
                let edge = Epoll::of(fd, EPOLLIN | EPOLLET);
                write(to, b"x");
                let mut late = 0;
                for _ in 0..COUNT {
                    let start = clock(1);
                    match name {
                        "poll" => { poll(fd, POLLIN, 3000); }
                        "epoll" => { edge.wait(3000); }
                        _ => {}
                    }
                    let got = next(fd);
                    late += u64::from(got != "10" || clock(1) - start > 2_000_000_000);
                    if late > 0 { break; }
                    write(to, b"x");
                }
                late
            });
            close(to);
            let mut sent = 0;
            while sent < COUNT && read(from, &mut [0u8]) == 1 {
                kill(pid, SIGUSR1);
                sent += 1;
            }
            say!(log, "{name}: {sent} sent, {}", wait(pid));
            close(from);
        }
    })
}

fn names() -> String {
    apart(|log| {
        let fd = signalfd(-1, ALL, NONBLOCK);
        say!(log, "link {}", link_of(fd));
        for line in fdinfo(fd) { say!(log, "all: {line}"); }
        signalfd(fd, bit(SIGUSR1) | bit(64), 0);
        for line in fdinfo(fd) { say!(log, "two: {line}"); }
        signalfd(fd, bit(SIGKILL) | bit(19), 0);
        for line in fdinfo(fd) { say!(log, "none: {line}"); }
    })
}
