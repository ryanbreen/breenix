//! A wait with no time limit sleeps until its file sends a wake, so every change that makes
//! a file ready has to send one. This case looks for a change that sends none.
//!
//! The rule: when a fresh look (a wait of 0) says that a file has an event that a waiter
//! asks for, a thread that was asleep in a wait for that event on that file has returned,
//! within a second. The case makes files of each kind that poll(2) can be given, puts
//! threads to sleep on one end in poll, select, and epoll, alone and nested, and then does
//! what can change the file, one step at a time, in an order drawn from a seed. Each step
//! is one call, made through a descriptor of the file or through a duplicate of it, or by
//! the end of a process that held the last one.
//!
//! The seed is fixed, printed as the VALUE `seed`, and replaced by IPC_SEED; IPC_KIND names
//! the one kind of file to test, as a report does. A step after which a waiter sleeps on is named with the kind of file, the wait, and the last steps.
//!
//! Breenix's pseudo-terminals have no packet mode, so it is not here. A kind that cannot
//! be made is a failure, but for the
//! console's terminals, which are switched only while a text screen is in front.
use super::{c, clock_ns, close, err, exit_group, fail, mono, mq_open, mq_unlink, ok, page, pid, sc, set_action, shown, tmp_path, zero};
use super::{block, CaseError, CaseResult, Kind, Made, MqAttr, Page, Ts, CLOCK_MONOTONIC, MS, SIGPIPE, SIGUSR1};
use super::events::nr as linux;
use breenix_suite::suite::{case_diagnostic, case_ms_left, value};
use libbreenix::input::{key, kind as input_kind, Batch, Capability, Injector};
use libbreenix::signal::Sigaction;
use libbreenix::syscall::nr as sys;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicPtr, AtomicU32, Ordering::SeqCst};
use std::sync::{Arc, Mutex};

const SEED: u64 = 0x1dea_1dea_2026_1228;
/// How long a waiter may take to return once its file is ready. A liveness bound.
const RETURN_MS: i64 = 1000;
/// Faults of different kinds that one run names before it stops looking.
const FAULTS: usize = 6;
const WAITERS: usize = 6;
const STEPS: usize = 14;

const IN: i16 = 1;
const PRI: i16 = 2;
const OUT: i16 = 4;
const RDHUP: i16 = 0x2000;
const EXCLUSIVE: u32 = 1 << 28;
const ONESHOT: u32 = 1 << 30;
const EDGE: u32 = 1 << 31;

const RDONLY: i32 = 0;
const WRONLY: i32 = 1;
const RDWR: i32 = 2;
const CREAT: i32 = 0o100;
const NONBLOCK: i32 = 0o4000;
const NOCTTY: i32 = 0o400;
const AT_FDCWD: i64 = -100;
const F_SETPIPE_SZ: u64 = 1031;

#[cfg(target_arch = "x86_64")]
const GETEUID: u64 = 107;
#[cfg(target_arch = "aarch64")]
const GETEUID: u64 = 175;
#[cfg(target_arch = "x86_64")]
const EVENTFD2: u64 = 290;
#[cfg(target_arch = "aarch64")]
const EVENTFD2: u64 = 19;

const EAGAIN: i64 = 11;
const EINTR: i64 = 4;

// ---------------------------------------------------------------------------
// Chance.

/// xorshift64*: the same numbers for the same seed.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    fn below(&mut self, n: usize) -> usize { ((self.next() >> 32) % n as u64) as usize }
    fn one_in(&mut self, n: usize) -> bool { self.below(n) == 0 }
    fn of<T: Copy>(&mut self, from: &[T]) -> T { from[self.below(from.len())] }
}

// ---------------------------------------------------------------------------
// Descriptors.

struct Fd(i32);

impl Fd {
    fn new(what: &str, ret: i64) -> Result<Fd, CaseError> { ok(what, ret).map(|fd| Fd(fd as i32)) }
}

impl Drop for Fd {
    fn drop(&mut self) { let _ = close(self.0); }
}

fn open(path: &str, flags: i32) -> i64 {
    let path = c(path);
    sc(sys::OPENAT, &[AT_FDCWD as u64, path.as_ptr() as u64, flags as u64, 0o600])
}
fn dup(fd: i32) -> i64 { sc(sys::DUP, &[fd as u64]) }
fn ioctl(fd: i32, request: u64, arg: u64) -> i64 { sc(sys::IOCTL, &[fd as u64, request, arg]) }

/// Write `n` bytes in one call.
fn put(fd: i32, byte: u8, n: usize) -> i64 {
    let bytes = vec![byte; n];
    sc(sys::WRITE, &[fd as u64, bytes.as_ptr() as u64, n as u64])
}
/// Read up to `n` bytes in one call.
fn take(fd: i32, n: usize) -> i64 {
    let mut bytes = vec![0u8; n];
    sc(sys::READ, &[fd as u64, bytes.as_mut_ptr() as u64, n as u64])
}
/// Repeat `call` until it moves nothing more, or, as a UDP send and a write to a terminal
/// that drops what has no room can go on for ever, 300 times.
fn all(mut call: impl FnMut() -> i64) -> i64 {
    let mut moved = 0;
    for _ in 0..300 {
        match call() {
            n if n > 0 => moved += n,
            last => return if moved > 0 { moved } else { last },
        }
    }
    moved
}

/// One end of a file: every descriptor of it that is open here, and one that a process of
/// its own may hold.
struct End {
    fds: Vec<Fd>,
    holder: Option<Holder>,
    /// The end is waited on: its first descriptor stays open.
    watched: bool,
}

impl End {
    fn new(fd: Fd) -> End { End { fds: vec![fd], holder: None, watched: false } }
    fn open(&self) -> bool { !self.fds.is_empty() }
    fn first(&self) -> i32 { self.fds.first().map_or(-1, |fd| fd.0) }
    /// Any descriptor of the end, or a new duplicate, which stays open.
    fn any(&mut self, r: &mut Rng) -> i32 {
        if self.fds.is_empty() { return -1; }
        if self.fds.len() < 3 && r.one_in(6) { self.dup(); }
        let i = r.below(self.fds.len());
        self.fds[i].0
    }
    fn dup(&mut self) {
        let fd = dup(self.first());
        if fd >= 0 { self.fds.push(Fd(fd as i32)); }
    }
    /// One of: close a descriptor, close all, give the last to a process, end that process.
    fn leave(&mut self, r: &mut Rng) -> &'static str {
        if let Some(holder) = self.holder.take() {
            holder.end(r.one_in(2));
            return "the end of the process that holds";
        }
        let keep = usize::from(self.watched);
        if self.fds.len() <= keep { return "nothing on"; }
        match r.below(4) {
            0 => {
                self.holder = Holder::start(self.first()).ok();
                self.fds.truncate(keep);
                "a process takes over"
            }
            1 => {
                self.fds.pop();
                "close of one of"
            }
            _ => {
                self.fds.truncate(keep);
                "close of all of"
            }
        }
    }
}

/// A process that holds one descriptor open and does nothing.
struct Holder { pid: i32 }

/// Start a process that keeps `keep` (and nothing else) open, then runs `body`, which may
/// make system calls only: other threads of the case may hold any lock.
fn helper(keep: &[i32], body: impl FnOnce(&Page)) -> Result<(i32, &'static Page), CaseError> {
    // One page serves every helper: each is waited for before the next.
    static PAGE: AtomicPtr<Page> = AtomicPtr::new(std::ptr::null_mut());
    if PAGE.load(SeqCst).is_null() { PAGE.store(std::ptr::from_ref(page()?).cast_mut(), SeqCst); }
    // SAFETY: a page from `page` is never unmapped.
    let shared: &'static Page = unsafe { &*PAGE.load(SeqCst) };
    shared.set(0, 0);
    let mut keep: Vec<u64> = keep.iter().map(|&fd| fd as u64).collect();
    keep.sort_unstable();
    keep.dedup();
    match libbreenix::process::fork() {
        Ok(libbreenix::process::ForkResult::Child) => {
            let mut from = 3;
            for &fd in &keep {
                if fd > from { sc(sys::CLOSE_RANGE, &[from, fd - 1, 0]); }
                from = from.max(fd + 1);
            }
            sc(sys::CLOSE_RANGE, &[from, u64::from(u32::MAX), 0]);
            shared.set(0, 1);
            body(shared);
            exit_group(0)
        }
        Ok(libbreenix::process::ForkResult::Parent(p)) => {
            let end = mono() + 2000 * MS;
            while shared.get(0) == 0 {
                if mono() > end { return err("a helper process did not start within 2 s"); }
                pause_us(50);
            }
            Ok((p.raw() as i32, shared))
        }
        Err(e) => err(format!("fork failed: {e}")),
    }
}

/// Sleep until a signal ends the process.
fn forever() {
    loop { sc(sys::PPOLL, &[0, 0, 0, 0, 0]); }
}

fn kill(pid: i32) -> i64 { sc(sys::KILL, &[pid as u64, 9]) }
fn reap(pid: i32) -> i64 { sc(sys::WAIT4, &[pid as u64, 0, 0, 0]) }

impl Holder {
    fn start(fd: i32) -> Result<Holder, CaseError> {
        helper(&[fd], |_| forever()).map(|(pid, _)| Holder { pid })
    }
    /// End the process: its exit closes the descriptor. `late` leaves reaping it to later.
    fn end(self, late: bool) {
        kill(self.pid);
        if late { LEFT.lock().map(|mut left| left.push(self.pid)).unwrap_or(()); } else { reap(self.pid); }
        std::mem::forget(self);
    }
}

/// Processes that ended and that no one has waited for.
static LEFT: Mutex<Vec<i32>> = Mutex::new(Vec::new());

impl Drop for Holder {
    fn drop(&mut self) {
        kill(self.pid);
        reap(self.pid);
    }
}

fn pause_us(us: i64) {
    let t: Ts = [0, us * 1000];
    let _ = sc(sys::NANOSLEEP, &[t.as_ptr() as u64, 0]);
}

// ---------------------------------------------------------------------------
// The waits.

#[cfg_attr(target_arch = "x86_64", repr(C, packed))]
#[cfg_attr(not(target_arch = "x86_64"), repr(C))]
#[derive(Clone, Copy)]
struct EpollEvent { events: u32, data: u64 }

const ADD: u64 = 1;
const DEL: u64 = 2;
const MOD: u64 = 3;

fn epoll_create() -> Result<Fd, CaseError> { Fd::new("epoll_create1", sc(sys::EPOLL_CREATE1, &[0])) }
fn epoll_ctl(ep: i32, op: u64, fd: i32, events: u32) -> i64 {
    let event = EpollEvent { events, data: fd as u64 };
    sc(sys::EPOLL_CTL, &[ep as u64, op, fd as u64, &event as *const EpollEvent as u64])
}
fn epoll_wait(ep: i32, ms: i64) -> i64 {
    let mut event = [EpollEvent { events: 0, data: 0 }; 2];
    sc(sys::EPOLL_PWAIT, &[ep as u64, event.as_mut_ptr() as u64, 2, ms as u64, 0, 8])
}

/// A way to wait for events of one file.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Style {
    Poll(i16),
    /// The file is in the read, the write, and the exception set.
    Select(bool, bool, bool),
    Epoll(u32),
    /// epoll_wait of an epoll that watches an epoll that watches the file.
    Nested(u32),
    /// poll of an epoll that watches the file.
    PollEpoll(u32),
}

const E_IN: u32 = IN as u32;
const E_OUT: u32 = OUT as u32;
const STYLES: &[Style] = &[
    Style::Poll(IN),
    Style::Poll(OUT),
    Style::Poll(IN | OUT),
    Style::Poll(0),
    Style::Poll(PRI | RDHUP),
    Style::Select(true, false, false),
    Style::Select(false, true, false),
    Style::Select(true, true, true),
    Style::Select(false, false, true),
    Style::Epoll(E_IN),
    Style::Epoll(E_OUT),
    Style::Epoll(E_IN | E_OUT | RDHUP as u32),
    Style::Epoll(0),
    Style::Epoll(E_IN | EXCLUSIVE),
    Style::Epoll(E_OUT | EXCLUSIVE),
    Style::Nested(E_IN),
    Style::Nested(E_OUT),
    Style::Nested(0),
    Style::PollEpoll(E_IN | E_OUT),
    Style::PollEpoll(0),
];

impl Style {
    fn exclusive(self) -> bool { matches!(self, Style::Epoll(events) if events & EXCLUSIVE != 0) }
    fn text(self) -> String {
        let events = |events: u32| {
            let names = [(E_IN, "IN"), (E_OUT, "OUT"), (PRI as u32, "PRI"), (RDHUP as u32, "RDHUP"), (EXCLUSIVE, "EXCLUSIVE"), (EDGE, "ET")];
            let names: Vec<&str> = names.iter().filter(|(bit, _)| events & bit != 0).map(|&(_, name)| name).collect();
            if names.is_empty() { "0".to_string() } else { names.join("|") }
        };
        match self {
            Style::Poll(asked) => format!("poll({})", events(asked as u16 as u32)),
            Style::Select(read, write, except) => {
                let sets = [(read, "read"), (write, "write"), (except, "except")];
                let sets: Vec<&str> = sets.iter().filter(|(on, _)| *on).map(|&(_, name)| name).collect();
                format!("select({})", sets.join(", "))
            }
            Style::Epoll(asked) => format!("epoll({})", events(asked)),
            Style::Nested(asked) => format!("nested epoll({})", events(asked)),
            Style::PollEpoll(asked) => format!("poll of epoll({})", events(asked)),
        }
    }
}

/// One wait on one file. A copy is used by the thread that sleeps, and the original by the
/// thread that looks.
#[derive(Clone, Copy)]
struct Wait { style: Style, fd: i32, epoll: i32 }

impl Wait {
    /// Make the call: with no time limit, or as a look that does not wait.
    fn call(&self, sleep: bool) -> i64 {
        let none: Ts = [0; 2];
        let time = if sleep { 0 } else { none.as_ptr() as u64 };
        match self.style {
            Style::Poll(events) => poll_one(self.fd, events, time),
            Style::PollEpoll(_) => poll_one(self.epoll, IN, time),
            Style::Select(read, write, except) => {
                let mut sets = [[0u64; 16]; 3];
                let mut args = [0u64; 3];
                for (i, on) in [read, write, except].into_iter().enumerate() {
                    if !on { continue; }
                    sets[i][self.fd as usize / 64] |= 1 << (self.fd % 64);
                    args[i] = sets[i].as_mut_ptr() as u64;
                }
                sc(sys::PSELECT6, &[self.fd as u64 + 1, args[0], args[1], args[2], time, 0])
            }
            Style::Epoll(_) | Style::Nested(_) => epoll_wait(self.epoll, if sleep { -1 } else { 0 }),
        }
    }
}

#[repr(C)]
struct PollFd { fd: i32, events: i16, revents: i16 }

fn poll_one(fd: i32, events: i16, time: u64) -> i64 {
    let mut entry = PollFd { fd, events, revents: 0 };
    sc(sys::PPOLL, &[&mut entry as *mut PollFd as u64, 1, time, 0, 0])
}

/// What poll says about `fd` now, whatever it is asked.
fn state(fd: i32) -> i16 {
    let mut entry = PollFd { fd, events: IN | PRI | OUT | RDHUP, revents: 0 };
    let none: Ts = [0; 2];
    sc(sys::PPOLL, &[&mut entry as *mut PollFd as u64, 1, none.as_ptr() as u64, 0, 0]);
    entry.revents
}

// ---------------------------------------------------------------------------
// The threads that sleep.

/// A thread that makes the waits it is given, one after another.
struct Sleeper {
    wait: Mutex<Option<Wait>>,
    /// Counts the waits given, begun, and returned from.
    given: AtomicU32,
    begun: AtomicU32,
    returned: AtomicU32,
    ret: AtomicI64,
    tid: AtomicU32,
    /// A signal is there to end the wait.
    freed: AtomicBool,
}

const FUTEX_PRIVATE: u64 = 128;
fn futex_wait(word: &AtomicU32, seen: u32, ms: i64) {
    let t: Ts = [ms / 1000, ms % 1000 * MS];
    sc(sys::FUTEX, &[word as *const AtomicU32 as u64, FUTEX_PRIVATE, u64::from(seen), t.as_ptr() as u64, 0, 0]);
}
fn futex_wake(word: &AtomicU32) { sc(sys::FUTEX, &[word as *const AtomicU32 as u64, FUTEX_PRIVATE | 1, 1, 0, 0, 0]); }

extern "C" fn on_signal(_: i32) {}

impl Sleeper {
    fn start() -> Arc<Sleeper> {
        let sleeper = Arc::new(Sleeper {
            wait: Mutex::new(None),
            given: AtomicU32::new(0),
            begun: AtomicU32::new(0),
            returned: AtomicU32::new(0),
            ret: AtomicI64::new(0),
            tid: AtomicU32::new(0),
            freed: AtomicBool::new(false),
        });
        let thread = sleeper.clone();
        std::thread::spawn(move || thread.run());
        sleeper
    }

    fn run(&self) {
        self.tid.store(sc(sys::GETTID, &[]) as u32, SeqCst);
        let mut done = 0;
        loop {
            while self.given.load(SeqCst) == done { futex_wait(&self.given, done, 10_000); }
            done += 1;
            let Some(wait) = self.wait.lock().ok().and_then(|mut wait| wait.take()) else { return };
            self.begun.store(done, SeqCst);
            let ret = loop {
                let ret = wait.call(true);
                if ret != -EINTR || self.freed.load(SeqCst) { break ret; }
            };
            self.ret.store(ret, SeqCst);
            self.returned.store(done, SeqCst);
            futex_wake(&self.returned);
        }
    }

    fn give(&self, wait: Wait) {
        if let Ok(mut slot) = self.wait.lock() { *slot = Some(wait); }
        self.freed.store(false, SeqCst);
        self.given.fetch_add(1, SeqCst);
        futex_wake(&self.given);
    }

    /// End the thread, which waits for nothing now.
    fn finish(&self) {
        self.given.fetch_add(1, SeqCst);
        futex_wake(&self.given);
    }

    fn back(&self) -> bool { self.returned.load(SeqCst) == self.given.load(SeqCst) }

    /// Wait up to `ms` for the thread to return.
    fn comes_back(&self, ms: i64) -> bool {
        let end = mono() + ms * MS;
        loop {
            let seen = self.returned.load(SeqCst);
            if self.back() { return true; }
            let left = (end - mono()) / MS;
            if left <= 0 && mono() >= end { return self.back(); }
            futex_wait(&self.returned, seen, left.clamp(1, 50));
        }
    }

    /// End the wait with a signal, whatever its file says.
    fn free(&self) -> bool {
        self.freed.store(true, SeqCst);
        for _ in 0..2000 {
            if self.back() { return true; }
            sc(sys::TGKILL, &[pid() as u64, u64::from(self.tid.load(SeqCst)), SIGUSR1 as u64]);
            if self.comes_back(1) { return true; }
        }
        false
    }
}

// ---------------------------------------------------------------------------
// The kinds of file.

/// The files of one round, one end of which is waited on.
trait Files {
    /// The descriptor that is waited on.
    fn watched(&self) -> i32;
    /// Do one thing that can change it, and say what.
    fn step(&mut self, r: &mut Rng) -> String;
    /// Do what makes a wait for this end sleep: read all there is, or fill it.
    fn calm(&mut self, r: &mut Rng) -> String;
    /// How long the change may still be on its way: a network's or a process's.
    fn settles(&self) -> i64 { 0 }
}

/// A step's text: what was done and what the call returned.
fn did(what: impl std::fmt::Display, ret: i64) -> String { format!("{what} = {}", shown(ret)) }

/// Pipes and FIFOs. The reader is `ends[0]`, the writer `ends[1]`.
struct Pipe { ends: [End; 2], role: usize, path: Option<String> }

impl Pipe {
    fn pipe(r: &mut Rng) -> Result<Box<dyn Files>, CaseError> {
        let mut fds = [0i32; 2];
        zero("pipe2", sc(sys::PIPE2, &[fds.as_mut_ptr() as u64, NONBLOCK as u64]))?;
        let role = r.below(2);
        let mut ends = fds.map(|fd| End::new(Fd(fd)));
        ends[role].watched = true;
        Ok(Box::new(Pipe { ends, role, path: None }))
    }

    fn fifo(r: &mut Rng, path: &str) -> Result<Box<dyn Files>, CaseError> {
        let nothing = || End { fds: Vec::new(), holder: None, watched: false };
        let mut ends = [nothing(), nothing()];
        // 0 and 1: the reader or the writer is waited on; 2: one descriptor for both.
        let role = r.below(3);
        let what = "open of the FIFO";
        if role == 2 {
            ends[0] = End::new(Fd::new(what, open(path, RDWR | NONBLOCK))?);
        } else {
            ends[0] = End::new(Fd::new(what, open(path, RDONLY | NONBLOCK))?);
            if role == 1 || r.one_in(2) { ends[1] = End::new(Fd::new(what, open(path, WRONLY | NONBLOCK))?); }
        }
        ends[role % 2].watched = true;
        Ok(Box::new(Pipe { ends, role, path: Some(path.to_string()) }))
    }
}

impl Files for Pipe {
    fn watched(&self) -> i32 { self.ends[self.role % 2].first() }
    fn calm(&mut self, r: &mut Rng) -> String {
        if self.role == 1 || (self.role == 2 && r.one_in(2)) {
            let fd = self.watched();
            return did("writes until it is full", all(|| put(fd, b'w', 4096)));
        }
        let fd = self.watched();
        did("reads until it is empty", all(|| take(fd, 65536)))
    }
    fn step(&mut self, r: &mut Rng) -> String {
        let both = self.role == 2;
        let writer = if both && r.one_in(2) { 0 } else { 1 };
        match r.below(12) {
            0..=2 => {
                let n = r.of(&[1, 1, 100, 4096, 5000]);
                did(format!("write of {n}"), put(self.ends[writer].any(r), b'w', n))
            }
            3 => {
                let fd = self.ends[writer].any(r);
                did("writes until it is full", all(|| put(fd, b'w', 4096)))
            }
            4 | 5 => {
                let n = r.of(&[1, 100, 4095, 4096, 8192]);
                did(format!("read of {n}"), take(self.ends[0].any(r), n))
            }
            6 => {
                let fd = self.ends[0].any(r);
                did("reads until it is empty", all(|| take(fd, 65536)))
            }
            7 | 8 => {
                let end = r.below(2);
                let size = r.of(&[4096u64, 8192, 65536, 262_144]);
                did(format!("F_SETPIPE_SZ {size}"), sc(sys::FCNTL, &[self.ends[end].any(r) as u64, F_SETPIPE_SZ, size]))
            }
            9 if self.path.is_some() => {
                let end = r.below(2);
                let path = self.path.as_deref().unwrap_or_default();
                let fd = open(path, [RDONLY, WRONLY][end] | NONBLOCK);
                if fd >= 0 { self.ends[end].fds.push(Fd(fd as i32)); }
                did(format!("open of the {}", ["reader", "writer"][end]), fd)
            }
            _ => {
                let end = if both { r.below(2) } else { 1 - self.role };
                format!("{} the {}", self.ends[end].leave(r), ["reader", "writer"][end])
            }
        }
    }
}

const TCGETS: u64 = 0x5401;
const TCSETS: u64 = 0x5402;
const TCSETSF: u64 = 0x5404;
const TCXONC: u64 = 0x540A;
const TCFLSH: u64 = 0x540B;
const TIOCSCTTY: u64 = 0x540E;
const TIOCSWINSZ: u64 = 0x5414;
const TIOCGPTN: u64 = 0x8004_5430;
const TIOCSPTLCK: u64 = 0x4004_5431;

/// Change one mode of a terminal that decides what can be read or written.
fn modes(fd: i32, r: &mut Rng) -> String {
    // struct termios: four words of flags, the line discipline, and the characters.
    let mut termios = [0u8; 64];
    let got = ioctl(fd, TCGETS, termios.as_mut_ptr() as u64);
    if got < 0 { return did("TCGETS", got); }
    let mut flip = |at: usize, bit: u16| {
        termios[at] ^= bit as u8;
        termios[at + 1] ^= (bit >> 8) as u8;
        (termios[at] & bit as u8) as u16 | (termios[at + 1] & (bit >> 8) as u8) as u16
    };
    let what = match r.below(6) {
        0..=2 => format!("ICANON {}", if flip(12, 0o2) != 0 { "on" } else { "off" }),
        3 => format!("ECHO {}", if flip(12, 0o10) != 0 { "on" } else { "off" }),
        4 => format!("IXON {}", if flip(0, 0o2000) != 0 { "on" } else { "off" }),
        _ => {
            termios[17 + 6] = r.of(&[0, 1, 1, 3]);
            format!("VMIN {}", termios[17 + 6])
        }
    };
    let (name, request) = r.of(&[("TCSETS", TCSETS), ("TCSETS", TCSETS), ("TCSETSF", TCSETSF)]);
    did(format!("{name} {what}"), ioctl(fd, request, termios.as_ptr() as u64))
}

/// A pseudo-terminal. The master is `ends[0]`, the slave `ends[1]`.
struct Pty { ends: [End; 2], role: usize, path: String }

impl Pty {
    fn new(r: &mut Rng) -> Result<Box<dyn Files>, CaseError> {
        let master = Fd::new("open of /dev/ptmx", open("/dev/ptmx", RDWR | NOCTTY | NONBLOCK))?;
        let mut number = [0i32; 2];
        zero("TIOCSPTLCK", ioctl(master.0, TIOCSPTLCK, number.as_ptr() as u64))?;
        zero("TIOCGPTN", ioctl(master.0, TIOCGPTN, number.as_mut_ptr() as u64))?;
        let path = format!("/dev/pts/{}", number[0]);
        let role = r.below(2);
        let mut ends = [End::new(master), End { fds: Vec::new(), holder: None, watched: false }];
        if role == 1 || !r.one_in(4) {
            ends[1] = End::new(Fd::new("open of the slave", open(&path, RDWR | NOCTTY | NONBLOCK))?);
        }
        ends[role].watched = true;
        Ok(Box::new(Pty { ends, role, path }))
    }
}

impl Files for Pty {
    fn watched(&self) -> i32 { self.ends[self.role].first() }
    fn calm(&mut self, r: &mut Rng) -> String {
        let (fd, side) = (self.watched(), ["master", "slave"][self.role]);
        if r.one_in(2) { did(format!("reads until the {side} is empty"), all(|| take(fd, 4096))) } else { did(format!("writes until the {side} is full"), all(|| put(fd, b'x', 1024))) }
    }
    fn step(&mut self, r: &mut Rng) -> String {
        let end = r.below(2);
        let side = ["master", "slave"][end];
        let fd = self.ends[end].any(r);
        match r.below(16) {
            0 | 1 => {
                // ^D, erase, ^S, ^Q, and a line with and without its end.
                let text = r.of(&["a", "a\n", "\n", "\x04", "\x7f", "\x13", "\x11", "abc"]);
                did(format!("write of {text:?} to the {side}"), sc(sys::WRITE, &[fd as u64, text.as_ptr() as u64, text.len() as u64]))
            }
            2 => {
                let n = r.of(&[1000, 4000]);
                did(format!("write of {n} to the {side}"), put(fd, b'x', n))
            }
            3 => did(format!("writes until the {side} is full"), all(|| put(fd, b'x', 1024))),
            4 => {
                let n = r.of(&[1, 2, 100, 2000]);
                did(format!("read of {n} from the {side}"), take(fd, n))
            }
            5 | 6 => did(format!("reads until the {side} is empty"), all(|| take(fd, 4096))),
            7 | 8 => format!("{} on the {side}", modes(fd, r)),
            9 => {
                let which = r.below(3) as u64;
                did(format!("TCFLSH {which} on the {side}"), ioctl(fd, TCFLSH, which))
            }
            10 | 11 => {
                let which = r.below(4) as u64;
                did(format!("TCXONC {which} on the {side}"), ioctl(fd, TCXONC, which))
            }
            12 => {
                let size = [r.below(60) as u16 + 1, 80, 0, 0];
                did(format!("TIOCSWINSZ on the {side}"), ioctl(fd, TIOCSWINSZ, size.as_ptr() as u64))
            }
            13 if self.ends[0].open() => {
                let fd = open(&self.path, RDWR | NOCTTY | NONBLOCK);
                if fd >= 0 { self.ends[1].fds.push(Fd(fd as i32)); }
                did("open of the slave", fd)
            }
            14 if self.ends[1].open() && r.one_in(2) => {
                // A session gets the terminal, and its leader hangs it up or just ends.
                let hang_up = r.one_in(2);
                let slave = self.ends[1].first();
                let ended = helper(&[slave], |_| {
                    sc(sys::SETSID, &[]);
                    ioctl(slave, TIOCSCTTY, 0);
                    if hang_up { sc(sys::VHANGUP, &[]); }
                });
                if let Ok((pid, _)) = ended { reap(pid); }
                format!("{} of the slave's session", if hang_up { "vhangup" } else { "end" })
            }
            _ => {
                let other = 1 - self.role;
                format!("{} the {}", self.ends[other].leave(r), ["master", "slave"][other])
            }
        }
    }
}

const AF_UNIX: u64 = 1;
const AF_INET: u64 = 2;
const AF_PACKET: u64 = 17;
const AF_NETLINK: u64 = 16;
const SOCK_STREAM: u64 = 1;
const SOCK_DGRAM: u64 = 2;
const SOCK_RAW: u64 = 3;
const SOCK_SEQPACKET: u64 = 5;
const SOCK_NONBLOCK: u64 = NONBLOCK as u64;
const MSG_OOB: u64 = 1;
const MSG_DONTWAIT: u64 = 0x40;
const MSG_NOSIGNAL: u64 = 0x4000;
const SOL_SOCKET: u64 = 1;
const IPPROTO_TCP: u64 = 6;

fn socket(domain: u64, kind: u64, protocol: u64) -> Result<Fd, CaseError> {
    Fd::new("socket", sc(sys::SOCKET, &[domain, kind | SOCK_NONBLOCK, protocol]))
}
fn setsockopt(fd: i32, level: u64, name: u64, value: i32) -> i64 {
    sc(sys::SETSOCKOPT, &[fd as u64, level, name, &value as *const i32 as u64, 4])
}
fn send(fd: i32, n: usize, flags: u64, to: Option<&[u8]>) -> i64 {
    let bytes = vec![b's'; n];
    let (to, len) = to.map_or((0, 0), |to| (to.as_ptr() as u64, to.len() as u64));
    sc(sys::SENDTO, &[fd as u64, bytes.as_ptr() as u64, n as u64, flags | MSG_DONTWAIT | MSG_NOSIGNAL, to, len])
}
fn receive(fd: i32, n: usize, flags: u64) -> i64 {
    let mut bytes = vec![0u8; n];
    sc(sys::RECVFROM, &[fd as u64, bytes.as_mut_ptr() as u64, n as u64, flags | MSG_DONTWAIT, 0, 0])
}
fn connect(fd: i32, to: &[u8]) -> i64 { sc(sys::CONNECT, &[fd as u64, to.as_ptr() as u64, to.len() as u64]) }
fn bind(fd: i32, name: &[u8]) -> i64 { sc(sys::BIND, &[fd as u64, name.as_ptr() as u64, name.len() as u64]) }
fn accept(fd: i32) -> i64 { sc(sys::ACCEPT4, &[fd as u64, 0, 0, SOCK_NONBLOCK]) }

/// An abstract Unix name that nothing else has: sun_path begins with a zero byte.
fn unix_name() -> Vec<u8> {
    static NAMES: AtomicU32 = AtomicU32::new(0);
    let mut name = vec![AF_UNIX as u8, 0, 0];
    name.extend_from_slice(format!("ipc-ready-{}-{}", pid(), NAMES.fetch_add(1, SeqCst)).as_bytes());
    name
}
/// 127.0.0.1 and `port`.
fn loopback(port: u16) -> Vec<u8> {
    let mut name = vec![AF_INET as u8, 0, (port >> 8) as u8, port as u8, 127, 0, 0, 1];
    name.resize(16, 0);
    name
}
/// The address `fd` got from bind(2) to port 0.
fn own_name(fd: i32) -> Result<Vec<u8>, CaseError> {
    let mut name = vec![0u8; 16];
    let mut len = 16u32;
    zero("getsockname", sc(sys::GETSOCKNAME, &[fd as u64, name.as_mut_ptr() as u64, &mut len as *mut u32 as u64]))?;
    Ok(name)
}
/// An address with no family, which ends a datagram socket's connection.
const NO_NAME: [u8; 16] = [0; 16];

#[derive(Clone, Copy, PartialEq)]
enum Net { Unix, Tcp, Udp }

/// Two sockets that can send to one another, and a third that can send to the first two.
/// `ends[0]` is waited on.
struct Pair {
    net: Net,
    datagram: bool,
    ends: [End; 2],
    /// Where `ends` can be reached, when each has a name.
    names: Option<[Vec<u8>; 2]>,
    other: Option<(Fd, Vec<u8>)>,
}

impl Pair {
    fn of(net: Net, datagram: bool, fds: [Fd; 2]) -> Pair {
        let mut ends = fds.map(End::new);
        ends[0].watched = true;
        Pair { net, datagram, ends, names: None, other: None }
    }

    fn unix(r: &mut Rng) -> Result<Box<dyn Files>, CaseError> {
        let kind = r.of(&[SOCK_STREAM, SOCK_DGRAM, SOCK_SEQPACKET]);
        let mut fds = [0i32; 2];
        zero("socketpair", sc(sys::SOCKETPAIR, &[AF_UNIX, kind | SOCK_NONBLOCK, 0, fds.as_mut_ptr() as u64]))?;
        if r.one_in(2) { fds.swap(0, 1); }
        Ok(Box::new(Pair::of(Net::Unix, kind == SOCK_DGRAM, fds.map(Fd))))
    }

    /// Named datagram sockets: neither connected, one, or both.
    fn named(net: Net, r: &mut Rng) -> Result<Box<dyn Files>, CaseError> {
        let domain = if net == Net::Unix { AF_UNIX } else { AF_INET };
        let make = || -> Result<(Fd, Vec<u8>), CaseError> {
            let fd = socket(domain, SOCK_DGRAM, 0)?;
            let name = if net == Net::Unix { unix_name() } else { loopback(0) };
            zero("bind", bind(fd.0, &name))?;
            let name = if net == Net::Unix { name } else { own_name(fd.0)? };
            Ok((fd, name))
        };
        let (a, b, other) = (make()?, make()?, make()?);
        if !r.one_in(4) { zero("connect", connect(a.0 .0, &b.1))?; }
        if r.one_in(3) { zero("connect", connect(b.0 .0, &a.1))?; }
        let mut pair = Pair::of(net, true, [a.0, b.0]);
        pair.names = Some([a.1, b.1]);
        pair.other = Some(other);
        Ok(Box::new(pair))
    }

    fn tcp(r: &mut Rng) -> Result<Box<dyn Files>, CaseError> {
        let listener = socket(AF_INET, SOCK_STREAM, 0)?;
        zero("bind", bind(listener.0, &loopback(0)))?;
        zero("listen", sc(sys::LISTEN, &[listener.0 as u64, 4]))?;
        let client = socket(AF_INET, SOCK_STREAM, 0)?;
        let name = own_name(listener.0)?;
        let _ = connect(client.0, &name);
        let end = mono() + RETURN_MS * MS;
        let server = loop {
            let fd = accept(listener.0);
            if fd >= 0 { break Fd(fd as i32); }
            if fd != -EAGAIN || mono() > end { return err(format!("accept over loopback returned {}", shown(fd))); }
            let _ = state(client.0);
            pause_us(50);
        };
        let fds = if r.one_in(2) { [client, server] } else { [server, client] };
        Ok(Box::new(Pair::of(Net::Tcp, false, fds)))
    }
}

impl Pair {
    /// Before much is sent over TCP, the sender reads what came to it. Two ends
    /// that both have a shut window probe each other, and the kernel's answers to
    /// a probe past a shut window then never end: over loopback, that locks up the machine.
    fn heard(&self, fd: i32) -> &'static str {
        if self.net != Net::Tcp { return ""; }
        all(|| receive(fd, 65536, 0));
        "recvs until empty and "
    }
}

impl Files for Pair {
    fn watched(&self) -> i32 { self.ends[0].first() }
    fn settles(&self) -> i64 { if self.net == Net::Unix { 0 } else { 200 } }
    fn calm(&mut self, r: &mut Rng) -> String {
        let fd = self.watched();
        if r.one_in(2) { return did("recvs until the watched end is empty", all(|| receive(fd, 65536, 0))); }
        let first = self.heard(fd);
        did(format!("{first}sends until the watched end is full"), all(|| send(fd, 1000, 0, None)))
    }
    fn step(&mut self, r: &mut Rng) -> String {
        let end = r.below(2);
        let side = ["watched", "other"][end];
        let fd = self.ends[end].any(r);
        // Buffer sizes run from the smallest there is.
        let size = r.of(&[1, 4096, 16384, 65536, 200_000]);
        match r.below(20) {
            0..=2 => {
                let n = r.of(&[1, 100, 2000, 0]);
                let first = if n > 1000 { self.heard(fd) } else { "" };
                did(format!("{first}send of {n} from the {side} end"), send(fd, n, 0, None))
            }
            3 | 4 => {
                let first = self.heard(fd);
                did(format!("{first}sends until the {side} end is full"), all(|| send(fd, 1000, 0, None)))
            }
            5 | 6 => {
                let n = r.of(&[1, 100, 65536]);
                did(format!("recv of {n} at the {side} end"), receive(fd, n, 0))
            }
            7 | 8 => did(format!("recvs until the {side} end is empty"), all(|| receive(fd, 65536, 0))),
            9 => {
                let how = r.below(3) as u64;
                did(format!("shutdown {how} of the {side} end"), sc(sys::SHUTDOWN, &[fd as u64, how]))
            }
            10 | 11 => did(format!("SO_SNDBUF {size} on the {side} end"), setsockopt(fd, SOL_SOCKET, 7, size)),
            12 => did(format!("SO_RCVBUF {size} on the {side} end"), setsockopt(fd, SOL_SOCKET, 8, size)),
            13 | 14 if self.datagram => match (&self.names, &self.other) {
                (Some(names), Some((other, other_name))) => match r.below(6) {
                    0 => did(format!("sends by a third socket until the {side} end is full"), all(|| send(other.0, 1000, 0, Some(&names[end])))),
                    1 => did(format!("connect of the {side} end to a third socket"), connect(fd, other_name)),
                    2 => did(format!("the {side} end's connection ends"), connect(fd, &NO_NAME)),
                    3 => did(format!("connect of the {side} end to the {} end", ["other", "watched"][end]), connect(fd, &names[1 - end])),
                    4 => did("recvs until the third socket is empty", all(|| receive(other.0, 65536, 0))),
                    _ if self.net == Net::Udp => did(format!("connect of the {side} end to a closed port, and a send"), {
                        connect(fd, &loopback(1));
                        send(fd, 1, 0, None)
                    }),
                    _ => did(format!("send of 1 to the {side} end by name"), send(other.0, 1, 0, Some(&names[end]))),
                },
                _ => did(format!("the {side} end's connection ends"), connect(fd, &NO_NAME)),
            },
            13 => did(format!("send of urgent data from the {side} end"), send(fd, 1, MSG_OOB, None)),
            14 => match r.below(3) {
                0 => did(format!("recv of urgent data at the {side} end"), receive(fd, 1, MSG_OOB)),
                1 => {
                    let on = r.below(2) as i32;
                    did(format!("SO_OOBINLINE {on} on the {side} end"), setsockopt(fd, SOL_SOCKET, 10, on))
                }
                _ => {
                    let (name, option) = r.of(&[("TCP_NODELAY", 1), ("TCP_CORK", 3)]);
                    let on = r.below(2) as i32;
                    did(format!("{name} {on} on the {side} end"), setsockopt(fd, IPPROTO_TCP, option, on))
                }
            },
            15 => {
                // Closed with data to send, the connection is reset.
                let linger = [1i32, 0];
                did("SO_LINGER 0 on the other end", sc(sys::SETSOCKOPT, &[self.ends[1].any(r) as u64, SOL_SOCKET, 13, linger.as_ptr() as u64, 8]))
            }
            16 => {
                let mut error = [0i32, 4];
                let (value, len) = error.split_at_mut(1);
                did("SO_ERROR of the watched end", sc(sys::GETSOCKOPT, &[self.ends[0].first() as u64, SOL_SOCKET, 4, value.as_mut_ptr() as u64, len.as_mut_ptr() as u64]))
            }
            _ => format!("{} the other end", self.ends[1].leave(r)),
        }
    }
}

/// A listening socket, or a stream socket that is not connected yet, and its clients.
struct Listener { net: Net, kind: u64, listener: End, name: Vec<u8>, clients: Vec<Fd>, client: Option<Fd> }

impl Listener {
    fn new(net: Net, r: &mut Rng) -> Result<Box<dyn Files>, CaseError> {
        let kind = if net == Net::Unix { r.of(&[SOCK_STREAM, SOCK_SEQPACKET]) } else { SOCK_STREAM };
        let listener = Listener::socket(net, kind)?;
        let name = if net == Net::Unix { unix_name() } else { loopback(0) };
        zero("bind", bind(listener.0, &name))?;
        let name = if net == Net::Unix { name } else { own_name(listener.0)? };
        zero("listen", sc(sys::LISTEN, &[listener.0 as u64, r.below(4) as u64]))?;
        let client = if r.one_in(3) { Some(Listener::socket(net, kind)?) } else { None };
        Ok(Box::new(Listener { net, kind, listener: End { watched: client.is_none(), ..End::new(listener) }, name, clients: Vec::new(), client }))
    }

    fn socket(net: Net, kind: u64) -> Result<Fd, CaseError> { socket(if net == Net::Unix { AF_UNIX } else { AF_INET }, kind, 0) }
}

impl Files for Listener {
    fn watched(&self) -> i32 { self.client.as_ref().map_or(self.listener.first(), |client| client.0) }
    fn settles(&self) -> i64 { if self.net == Net::Unix { 0 } else { 200 } }
    fn calm(&mut self, _: &mut Rng) -> String {
        let fd = self.listener.first();
        did("accepts until there is none", all(|| {
            let ret = accept(fd);
            if ret >= 0 { self.clients.push(Fd(ret as i32)); }
            ret
        }))
    }
    fn step(&mut self, r: &mut Rng) -> String {
        let fd = self.listener.any(r);
        match r.below(10) {
            0..=2 => match &self.client {
                Some(client) if r.one_in(2) => did("connect of the watched socket", connect(client.0, &self.name)),
                _ => {
                    let Ok(client) = Listener::socket(self.net, self.kind) else { return "no client".into() };
                    let ret = connect(client.0, &self.name);
                    self.clients.push(client);
                    did("connect of a client", ret)
                }
            },
            3 | 4 => {
                let ret = accept(fd);
                if ret >= 0 { self.clients.push(Fd(ret as i32)); }
                did("accept", ret)
            }
            5 => {
                self.clients.clear();
                "close of the clients and of what was accepted".into()
            }
            6 => {
                let backlog = r.below(6) as u64;
                did(format!("listen({backlog})"), sc(sys::LISTEN, &[fd as u64, backlog]))
            }
            7 => match &self.client {
                Some(client) => did("send of 1 from the watched socket", send(client.0, 1, 0, None)),
                None => {
                    let on = r.below(2) as i32;
                    did(format!("TCP_DEFER_ACCEPT {on}"), setsockopt(fd, IPPROTO_TCP, 9, on))
                }
            },
            8 => did("shutdown of the listener", sc(sys::SHUTDOWN, &[fd as u64, r.below(3) as u64])),
            _ => format!("{} the listener", self.listener.leave(r)),
        }
    }
}

/// A socket that the kernel answers: a route socket, an echo request, or a link's packets.
struct Asker { fd: End, how: usize, to: Fd, port: Vec<u8> }

/// icmp(7): by default no group may open a datagram ICMP socket, root's included.
const PING_GROUPS: &str = "/proc/sys/net/ipv4/ping_group_range";

/// Root's group may ping until this is dropped, when the range is put back.
struct MayPing(String);

impl MayPing {
    fn allow() -> Result<Self, CaseError> {
        let before = std::fs::read_to_string(PING_GROUPS).map_err(|e| format!("{PING_GROUPS}: {e}"))?;
        std::fs::write(PING_GROUPS, "0 0").map_err(|e| format!("{PING_GROUPS}: {e}"))?;
        Ok(Self(before))
    }
}

impl Drop for MayPing {
    fn drop(&mut self) {
        if let Err(e) = std::fs::write(PING_GROUPS, &self.0) { case_diagnostic(&format!("{PING_GROUPS} was not put back: {e}")); }
    }
}

impl Asker {
    fn new(r: &mut Rng) -> Result<Box<dyn Files>, CaseError> {
        let how = r.below(3);
        let fd = match how {
            0 => socket(AF_NETLINK, SOCK_RAW, 0)?,
            1 => socket(AF_INET, SOCK_DGRAM, 1)?,
            _ => socket(AF_PACKET, SOCK_RAW, 0x0300)?, // ETH_P_ALL, in network order
        };
        let to = socket(AF_INET, SOCK_DGRAM, 0)?;
        zero("bind", bind(to.0, &loopback(0)))?;
        let port = own_name(to.0)?;
        Ok(Box::new(Asker { fd: End { watched: true, ..End::new(fd) }, how, to, port }))
    }
}

impl Files for Asker {
    fn watched(&self) -> i32 { self.fd.first() }
    fn settles(&self) -> i64 { 200 }
    fn calm(&mut self, _: &mut Rng) -> String {
        let fd = self.watched();
        did("recvs until it is empty", all(|| receive(fd, 65536, 0)))
    }
    fn step(&mut self, r: &mut Rng) -> String {
        let fd = self.fd.any(r);
        match r.below(6) {
            0..=2 => match self.how {
                0 => {
                    // struct nlmsghdr of an RTM_GETLINK dump, and struct ifinfomsg.
                    let mut ask = [0u8; 32];
                    ask[0] = 32;
                    ask[4] = 18;
                    ask[6..8].copy_from_slice(&0x301u16.to_le_bytes());
                    did("RTM_GETLINK", sc(sys::SENDTO, &[fd as u64, ask.as_ptr() as u64, 32, 0, 0, 0]))
                }
                1 => {
                    let echo = [8u8, 0, 0, 0, 0, 0, 0, 1, b'e'];
                    let to = loopback(0);
                    did("echo request", sc(sys::SENDTO, &[fd as u64, echo.as_ptr() as u64, 9, 0, to.as_ptr() as u64, 16]))
                }
                _ => did("a datagram over loopback", send(self.to.0, 10, 0, Some(&self.port))),
            },
            3 => did("recv", receive(fd, 65536, 0)),
            4 => did("recvs until it is empty", all(|| receive(fd, 65536, 0))),
            _ => {
                let size = r.of(&[1, 4096, 65536]);
                let which = r.of(&[7, 8]);
                did(format!("{} {size}", if which == 7 { "SO_SNDBUF" } else { "SO_RCVBUF" }), setsockopt(fd, SOL_SOCKET, which, size))
            }
        }
    }
}

/// A POSIX message queue of two messages.
struct Queue { fd: End, name: Made, other: Fd }

impl Queue {
    fn new(r: &mut Rng) -> Result<Box<dyn Files>, CaseError> {
        let name = Made::name(Kind::Mq, &super::ipc_name("ready"));
        let attr = MqAttr { maxmsg: 2, msgsize: 16, ..MqAttr::default() };
        let fd = Fd::new("mq_open", mq_open(&name.name, r.of(&[RDONLY, WRONLY, RDWR]) | CREAT | NONBLOCK, 0o600, &attr)?)?;
        let other = Fd::new("mq_open", mq_open(&name.name, RDWR | NONBLOCK, 0, std::ptr::null())?)?;
        Ok(Box::new(Queue { fd: End { watched: true, ..End::new(fd) }, name, other }))
    }
}

impl Files for Queue {
    fn watched(&self) -> i32 { self.fd.first() }
    fn calm(&mut self, r: &mut Rng) -> String {
        let mut bytes = [0u8; 16];
        let fd = self.other.0 as u64;
        if r.one_in(2) {
            did("receives until it is empty", (0..3).map(|_| sc(sys::MQ_TIMEDRECEIVE, &[fd, bytes.as_mut_ptr() as u64, 16, 0, 0])).last().unwrap_or(0))
        } else {
            did("sends until it is full", (0..3).map(|_| sc(sys::MQ_TIMEDSEND, &[fd, c"m".as_ptr() as u64, 1, 0, 0])).last().unwrap_or(0))
        }
    }
    fn step(&mut self, r: &mut Rng) -> String {
        let fd = if r.one_in(3) { self.fd.any(r) } else { self.other.0 };
        let mut bytes = [0u8; 16];
        let mut receive = || sc(sys::MQ_TIMEDRECEIVE, &[fd as u64, bytes.as_mut_ptr() as u64, 16, 0, 0]);
        let send = || sc(sys::MQ_TIMEDSEND, &[fd as u64, c"m".as_ptr() as u64, 1, 0, 0]);
        match r.below(8) {
            0..=2 => did("mq_send", send()),
            3..=5 => did("mq_receive", receive()),
            6 => did("sends until it is full", (0..2).map(|_| send()).last().unwrap_or(0)),
            _ => did("mq_unlink", mq_unlink(&self.name.name).unwrap_or(0)),
        }
    }
}

/// An eventfd, a semaphore or not.
struct Event(End);

impl Event {
    fn new(r: &mut Rng) -> Result<Box<dyn Files>, CaseError> {
        let flags = NONBLOCK | r.of(&[0, 1]);
        let fd = Fd::new("eventfd2", sc(EVENTFD2, &[r.of(&[0, 2]), flags as u64]))?;
        Ok(Box::new(Event(End { watched: true, ..End::new(fd) })))
    }
    fn add(fd: i32, more: u64) -> i64 { sc(sys::WRITE, &[fd as u64, &raw const more as u64, 8]) }
}

impl Files for Event {
    fn watched(&self) -> i32 { self.0.first() }
    fn calm(&mut self, r: &mut Rng) -> String {
        let fd = self.watched();
        let empty = did("reads until it is empty", all(|| take(fd, 8)));
        if r.one_in(2) { empty } else { did("a write that fills it", Event::add(fd, u64::MAX - 1)) }
    }
    fn step(&mut self, r: &mut Rng) -> String {
        let fd = self.0.any(r);
        match r.below(8) {
            0..=2 => {
                let more = r.of(&[0, 1, 1, 2, u64::MAX - 1, u64::MAX]);
                did(format!("a write of {more}"), Event::add(fd, more))
            }
            3..=6 => did("a read", take(fd, 8)),
            _ => format!("{} the eventfd", self.0.leave(r)),
        }
    }
}

/// A timerfd.
struct Timer(End);

impl Timer {
    fn new(r: &mut Rng) -> Result<Box<dyn Files>, CaseError> {
        let fd = Fd::new("timerfd_create", sc(linux::TIMERFD_CREATE, &[r.of(&[0, 1, 7]), NONBLOCK as u64]))?;
        Ok(Box::new(Timer(End { watched: true, ..End::new(fd) })))
    }
    fn set(fd: i32, interval: u64, value: u64) -> i64 {
        let time = [0, interval, 0, value];
        sc(linux::TIMERFD_SETTIME, &[fd as u64, 0, time.as_ptr() as u64, 0])
    }
}

impl Files for Timer {
    fn watched(&self) -> i32 { self.0.first() }
    fn calm(&mut self, _: &mut Rng) -> String { did("a timer that is far off", Timer::set(self.watched(), 0, 999_999_999)) }
    fn step(&mut self, r: &mut Rng) -> String {
        let fd = self.0.any(r);
        match r.below(8) {
            0..=4 => {
                let (interval, value) = (r.of(&[0, 0, 300_000]), r.of(&[0, 1, 200_000, 3_000_000]));
                did(format!("a timer of {value} ns, and then each {interval} ns"), Timer::set(fd, interval, value))
            }
            5 | 6 => did("a read", take(fd, 8)),
            _ => format!("{} the timerfd", self.0.leave(r)),
        }
    }
    fn settles(&self) -> i64 { 5 }
}

/// The signals that the case's signalfd can take. Every thread has them blocked.
const SIGUSR2: i32 = 12;
const SIGRT: i32 = 41;

/// A signalfd.
struct Signals(End);

impl Signals {
    fn new(r: &mut Rng) -> Result<Box<dyn Files>, CaseError> {
        let fd = Fd::new("signalfd4", Signals::set(-1, r.of(&[SIGUSR2, SIGRT])))?;
        Ok(Box::new(Signals(End { watched: true, ..End::new(fd) })))
    }
    fn set(fd: i32, signal: i32) -> i64 {
        let set = 1u64 << (signal - 1);
        sc(linux::SIGNALFD4, &[fd as i64 as u64, &raw const set as u64, 8, NONBLOCK as u64])
    }
}

impl Files for Signals {
    fn watched(&self) -> i32 { self.0.first() }
    fn calm(&mut self, _: &mut Rng) -> String {
        let fd = self.watched();
        Signals::set(fd, SIGRT);
        let left = all(|| take(fd, 128));
        Signals::set(fd, SIGUSR2);
        did("reads until no signal waits", left.max(all(|| take(fd, 128))))
    }
    fn step(&mut self, r: &mut Rng) -> String {
        let fd = self.0.any(r);
        let signal = r.of(&[SIGUSR2, SIGUSR2, SIGRT]);
        match r.below(8) {
            0..=3 => did(format!("signal {signal}"), sc(sys::KILL, &[pid() as u64, signal as u64])),
            4 | 5 => did("a read", take(fd, 128)),
            6 => did(format!("a set of signal {signal}"), Signals::set(fd, signal)),
            _ => format!("{} the signalfd", self.0.leave(r)),
        }
    }
}

/// An inotify instance, and the file that it watches.
struct Notes { fd: End, file: Made, wd: i64 }

impl Notes {
    fn new(_: &mut Rng) -> Result<Box<dyn Files>, CaseError> {
        let file = Made::name(Kind::File, &tmp_path("watched"));
        drop(Fd::new("open", open(&file.text(), CREAT | WRONLY))?);
        let fd = Fd::new("inotify_init1", sc(linux::INOTIFY_INIT1, &[NONBLOCK as u64]))?;
        let mut watch = Notes { fd: End { watched: true, ..End::new(fd) }, file, wd: -1 };
        watch.add();
        Ok(Box::new(watch))
    }
    fn add(&mut self) -> i64 {
        const MODIFY_ATTRIB_CLOSE: u64 = 0x2 | 0x4 | 0x8;
        self.wd = sc(linux::INOTIFY_ADD_WATCH, &[self.watched() as u64, self.file.path() as u64, MODIFY_ATTRIB_CLOSE]);
        self.wd
    }
}

impl Files for Notes {
    fn watched(&self) -> i32 { self.fd.first() }
    fn calm(&mut self, _: &mut Rng) -> String {
        let fd = self.watched();
        self.add();
        did("reads until it is empty", all(|| take(fd, 512)))
    }
    fn step(&mut self, r: &mut Rng) -> String {
        let fd = self.fd.any(r);
        match r.below(8) {
            0..=2 => did("a write and a close of the file", Fd::new("open", open(&self.file.text(), WRONLY)).map_or(-1, |file| put(file.0, b'x', 1))),
            3..=5 => did("a read", take(fd, r.of(&[16, 512]))),
            6 => did("inotify_rm_watch", sc(linux::INOTIFY_RM_WATCH, &[fd as u64, self.wd as u64])),
            _ => format!("{} the inotify instance", self.fd.leave(r)),
        }
    }
}

/// A process, or one of its threads, by a pidfd.
struct Process {
    fd: End,
    /// The process that the pidfd names, and its parent when that is not the case.
    pid: i32,
    parent: Option<i32>,
    thread: Option<Fd>,
    reaped: bool,
    /// The case adopts the process, and waits for no child meanwhile.
    adopts: bool,
}

const PIDFD_THREAD: u64 = 0o200;
const SIGCHLD: i32 = 17;
/// PR_SET_CHILD_SUBREAPER(2const).
const SET_CHILD_SUBREAPER: u64 = 36;

/// Whether the case adopts what its children leave, and has each reaped as it ends.
fn adopt(on: bool) -> CaseResult {
    zero("prctl(PR_SET_CHILD_SUBREAPER)", sc(sys::PRCTL, &[SET_CHILD_SUBREAPER, u64::from(on), 0, 0, 0]))?;
    set_action(SIGCHLD, &if on { Sigaction::ignore() } else { Sigaction::default_action() })
}

impl Process {
    fn new(r: &mut Rng) -> Result<Box<dyn Files>, CaseError> {
        let how = r.below(5);
        if how == 0 {
            // A thread that ends once the other end of a pipe closes.
            let mut fds = [0i32; 2];
            zero("pipe2", sc(sys::PIPE2, &[fds.as_mut_ptr() as u64, 0]))?;
            let (read, write) = (Fd(fds[0]), Fd(fds[1]));
            let (said, tid) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = said.send(sc(sys::GETTID, &[]));
                let _ = take(read.0, 1);
            });
            let tid = tid.recv().map_err(|e| format!("a thread did not start: {e}"))? as i32;
            let fd = Fd::new("pidfd_open of a thread", sc(sys::PIDFD_OPEN, &[tid as u64, PIDFD_THREAD]))?;
            return Ok(Box::new(Process { fd: End { watched: true, ..End::new(fd) }, pid: tid, parent: None, thread: Some(write), reaped: true, adopts: false }));
        }
        let (pid, parent) = if how < 3 {
            (helper(&[], |_| forever())?.0, None)
        } else {
            // The parent never waits for the child: its own end leaves the child to init,
            // or to the case.
            let (parent, shared) = helper(&[], |shared| {
                shared.set(1, 0);
                match libbreenix::process::fork() {
                    Ok(libbreenix::process::ForkResult::Child) => forever(),
                    Ok(libbreenix::process::ForkResult::Parent(p)) => shared.set(1, p.raw() as i64),
                    Err(_) => shared.set(1, -1),
                }
                forever()
            })?;
            let end = mono() + 2000 * MS;
            while shared.get(1) == 0 && mono() < end { pause_us(50); }
            let child = shared.get(1);
            shared.set(1, 0);
            if child <= 0 {
                kill(parent);
                reap(parent);
                return err("a helper process could not fork");
            }
            (child as i32, Some(parent))
        };
        let fd = sc(sys::PIDFD_OPEN, &[pid as u64, 0]);
        let mut process = Process { fd: End { fds: Vec::new(), holder: None, watched: true }, pid, parent, thread: None, reaped: false, adopts: how == 4 };
        if process.adopts { adopt(true)?; }
        process.fd.fds.push(Fd::new("pidfd_open", fd)?);
        Ok(Box::new(process))
    }
}

impl Files for Process {
    fn watched(&self) -> i32 { self.fd.first() }
    fn settles(&self) -> i64 { 200 }
    fn calm(&mut self, r: &mut Rng) -> String { self.step(r) }
    fn step(&mut self, r: &mut Rng) -> String {
        match r.below(8) {
            0 | 1 if self.thread.take().is_some() => "the thread ends".into(),
            0 | 1 if !self.reaped => did("SIGKILL to the process", kill(self.pid)),
            2 | 3 if self.parent.is_some() => {
                let parent = self.parent.take().unwrap_or(0);
                self.reaped = true;
                let child_first = r.one_in(2);
                if child_first { kill(self.pid); }
                kill(parent);
                reap(parent);
                did(format!("the end of the parent {} its child's", if child_first { "after" } else { "before" }), kill(self.pid))
            }
            2 | 3 if !self.reaped => {
                let ret = sc(sys::WAIT4, &[self.pid as u64, 0, 1, 0]);
                self.reaped = ret == i64::from(self.pid);
                did("wait4 with WNOHANG", ret)
            }
            4 if !self.reaped => {
                // struct siginfo; WNOWAIT, WNOHANG, and WEXITED, for P_PID.
                let mut info = [0u64; 16];
                did("waitid with WNOWAIT", sc(sys::WAITID, &[1, self.pid as u64, info.as_mut_ptr() as u64, 0x0100_0005, 0]))
            }
            5 if !self.reaped => {
                let signal = r.of(&[19u64, 18]);
                did(format!("signal {signal} to the process"), sc(sys::KILL, &[self.pid as u64, signal]))
            }
            6 => {
                self.fd.any(r);
                self.fd.dup();
                "a duplicate".into()
            }
            _ => did("read of the pidfd", take(self.fd.first(), 1)),
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if let Some(parent) = self.parent.take() {
            kill(self.pid);
            kill(parent);
            reap(parent);
        } else if !self.reaped {
            kill(self.pid);
            reap(self.pid);
        }
        if self.adopts { let _ = adopt(false); }
    }
}

/// The kernel's log. A round adds a line or two to it.
struct Log { fd: End, writer: Fd, lines: usize }

impl Log {
    fn new(r: &mut Rng) -> Result<Box<dyn Files>, CaseError> {
        let fd = Fd::new("open of /dev/kmsg", open("/dev/kmsg", r.of(&[RDONLY, RDWR]) | NONBLOCK))?;
        let writer = Fd::new("open of /dev/kmsg", open("/dev/kmsg", WRONLY | NONBLOCK))?;
        if !r.one_in(4) { ok("lseek of /dev/kmsg", sc(sys::LSEEK, &[fd.0 as u64, 0, 2]))?; }
        Ok(Box::new(Log { fd: End { watched: true, ..End::new(fd) }, writer, lines: 0 }))
    }
}

impl Files for Log {
    fn watched(&self) -> i32 { self.fd.first() }
    fn calm(&mut self, _: &mut Rng) -> String { did("seek to the end", sc(sys::LSEEK, &[self.watched() as u64, 0, 2])) }
    fn step(&mut self, r: &mut Rng) -> String {
        let fd = self.fd.any(r);
        match r.below(7) {
            0 if self.lines < 2 => {
                self.lines += 1;
                let line = "suite-ipc: a line that a sleeping reader waits for\n";
                did("write of a line", sc(sys::WRITE, &[self.writer.0 as u64, line.as_ptr() as u64, line.len() as u64]))
            }
            0 | 1 => did("read of a record", take(fd, 8192)),
            2 | 3 => did("seek to the end", sc(sys::LSEEK, &[fd as u64, 0, 2])),
            4 => did("seek to the start", sc(sys::LSEEK, &[fd as u64, 0, 0])),
            5 => did("seek to the first after the last clear", sc(sys::LSEEK, &[fd as u64, 0, 3])),
            _ => did("read of a record", take(fd, 8192)),
        }
    }
}

/// An epoll with pipes and a socket in it, and perhaps another epoll.
struct Epoll { epoll: End, inner: Fd, files: Vec<[Fd; 2]> }

impl Epoll {
    fn new(r: &mut Rng) -> Result<Box<dyn Files>, CaseError> {
        let mut files = Vec::new();
        for _ in 0..2 {
            let mut fds = [0i32; 2];
            zero("pipe2", sc(sys::PIPE2, &[fds.as_mut_ptr() as u64, NONBLOCK as u64]))?;
            files.push(fds.map(Fd));
        }
        let mut fds = [0i32; 2];
        zero("socketpair", sc(sys::SOCKETPAIR, &[AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK, 0, fds.as_mut_ptr() as u64]))?;
        files.push(fds.map(Fd));
        let (epoll, inner) = (epoll_create()?, epoll_create()?);
        if r.one_in(2) { zero("epoll_ctl", epoll_ctl(epoll.0, ADD, inner.0, E_IN))?; }
        Ok(Box::new(Epoll { epoll: End { watched: true, ..End::new(epoll) }, inner, files }))
    }
}

impl Files for Epoll {
    fn watched(&self) -> i32 { self.epoll.first() }
    fn calm(&mut self, r: &mut Rng) -> String {
        for file in &self.files {
            let (reader, writer) = (file[0].0, file[1].0);
            all(|| take(reader, 65536));
            if r.one_in(2) { all(|| put(reader, b'e', 4096)); }
            if r.one_in(4) { all(|| put(writer, b'e', 4096)); }
        }
        "reads until each file is empty, and perhaps writes until it is full".into()
    }
    fn step(&mut self, r: &mut Rng) -> String {
        let (which, epoll) = if r.one_in(3) { ("inner", self.inner.0) } else { ("watched", self.epoll.any(r)) };
        let events = r.of(&[E_IN, E_IN, E_OUT, E_IN | E_OUT, 0, E_IN | ONESHOT, E_IN | 1 << 31]);
        let i = r.below(self.files.len());
        let file = &self.files[i];
        let reader = file[0].0;
        match r.below(11) {
            0 | 1 => did(format!("write to file {i}"), put(file[1].0, b'e', 1)),
            2 | 3 => did(format!("reads until file {i} is empty"), all(|| take(reader, 65536))),
            4 | 5 => did(format!("EPOLL_CTL_ADD of file {i} for {events:#x} to the {which} epoll"), epoll_ctl(epoll, ADD, reader, events)),
            6 | 7 => did(format!("EPOLL_CTL_MOD of file {i} to {events:#x} in the {which} epoll"), epoll_ctl(epoll, MOD, reader, events)),
            8 => did(format!("EPOLL_CTL_DEL of file {i} from the {which} epoll"), epoll_ctl(epoll, DEL, reader, 0)),
            9 => match r.below(3) {
                0 => did("EPOLL_CTL_ADD of the inner epoll", epoll_ctl(self.epoll.first(), ADD, self.inner.0, E_IN)),
                1 => did("EPOLL_CTL_DEL of the inner epoll", epoll_ctl(self.epoll.first(), DEL, self.inner.0, 0)),
                _ => did(format!("epoll_wait of the {which} epoll"), epoll_wait(epoll, 0)),
            },
            _ if self.files.len() > 1 => {
                // The other end closes first, or the watched one, or both at once.
                let mut file = self.files.swap_remove(i);
                if r.one_in(2) { file.swap(0, 1); }
                let [first, second] = file;
                drop(first);
                drop(second);
                format!("close of file {i}")
            }
            _ => did(format!("write to file {i}"), put(file[1].0, b'e', 1)),
        }
    }
}

/// The end of /dev/ufs that a process serves files through, and a process that uses them.
struct Server { fd: End, dir: String, mounted: bool, client: Option<i32>, asked: Vec<u64> }

impl Server {
    fn new(_: &mut Rng) -> Result<Box<dyn Files>, CaseError> {
        let fd = Fd::new("open of /dev/ufs", open("/dev/ufs", RDWR | NONBLOCK))?;
        let dir = tmp_path("served");
        std::fs::create_dir(&dir).map_err(|e| format!("mkdir {dir}: {e}"))?;
        Ok(Box::new(Server { fd: End { watched: true, ..End::new(fd) }, dir, mounted: false, client: None, asked: Vec::new() }))
    }

    fn unmount(&mut self) -> i64 {
        self.mounted = false;
        let dir = c(&self.dir);
        sc(sys::UMOUNT2, &[dir.as_ptr() as u64, 2])
    }
}

impl Files for Server {
    fn watched(&self) -> i32 { self.fd.first() }
    fn settles(&self) -> i64 { 200 }
    fn calm(&mut self, r: &mut Rng) -> String { self.step(r) }
    fn step(&mut self, r: &mut Rng) -> String {
        if !self.mounted && r.one_in(2) {
            let fd = self.fd.first() as u32;
            // SAFETY: the data of a ufs mount is a live u32, copied during the call.
            let made = unsafe { libbreenix::fs::mount("ipc-ready", &self.dir, "ufs", 0, (&fd as *const u32).cast()) };
            self.mounted = made.is_ok();
            return format!("mount: {made:?}");
        }
        match r.below(8) {
            0..=2 if self.mounted && self.client.is_none() => {
                let path = c(&format!("{}/file", self.dir));
                let client = helper(&[], |_| {
                    let mut stat = [0u64; 32];
                    sc(sys::NEWFSTATAT, &[AT_FDCWD as u64, path.as_ptr() as u64, stat.as_mut_ptr() as u64, 0]);
                });
                self.client = client.ok().map(|(pid, _)| pid);
                "a process looks for a file".into()
            }
            3 | 4 => {
                let mut bytes = vec![0u8; ufs_abi::MAX_MESSAGE];
                let n = sc(sys::READ, &[self.fd.any(r) as u64, bytes.as_mut_ptr() as u64, bytes.len() as u64]);
                if n > 0 {
                    if let Ok(request) = ufs_abi::Request::decode(&bytes[..n as usize]) { self.asked.push(request.id); }
                }
                did("read of a request", n)
            }
            5 if !self.asked.is_empty() => {
                let id = self.asked.remove(0);
                let mut bytes = [0u8; 64];
                let n = ufs_abi::Reply { id, errno: -2, payload: &[] }.encode(&mut bytes).unwrap_or(0);
                did("reply that there is none", sc(sys::WRITE, &[self.fd.any(r) as u64, bytes.as_ptr() as u64, n as u64]))
            }
            6 if self.client.is_some() => {
                let client = self.client.take().unwrap_or(0);
                kill(client);
                did("the end of the process that asks", reap(client))
            }
            7 if self.mounted && r.one_in(3) => did("umount", self.unmount()),
            _ => did("read of 0", take(self.fd.first(), 0)),
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // Its last close ends the requests, which ends the client.
        self.fd.fds.clear();
        if let Some(client) = self.client.take() {
            kill(client);
            reap(client);
        }
        if self.mounted { self.unmount(); }
        let _ = std::fs::remove_dir(&self.dir);
    }
}

const VT_OPENQRY: u64 = 0x5600;
const VT_GETSTATE: u64 = 0x5603;
const VT_ACTIVATE: u64 = 0x5606;
const VT_WAITACTIVE: u64 = 0x5607;
const VT_DISALLOCATE: u64 = 0x5608;
const KDGETMODE: u64 = 0x4B3B;

/// The console's terminals: one that no one uses, and a keyboard.
struct Console { control: Fd, keyboard: Injector, home: u64, free: u64 }

impl Console {
    /// Or why the case leaves them alone: no text screen is in front, or none is free.
    fn find() -> Result<Console, String> {
        let control = open("/dev/tty0", RDWR | NOCTTY | NONBLOCK);
        if control < 0 { return Err(did("open of /dev/tty0", control)); }
        let control = Fd(control as i32);
        let (mut state, mut mode, mut free) = ([0u16; 4], [0i32; 2], [0i32; 2]);
        let ask = |what: &str, request: u64, answer: u64| match ioctl(control.0, request, answer) {
            ret if ret < 0 => Err(did(what, ret)),
            _ => Ok(()),
        };
        ask("VT_GETSTATE", VT_GETSTATE, state.as_mut_ptr() as u64)?;
        ask("KDGETMODE", KDGETMODE, mode.as_mut_ptr() as u64)?;
        ask("VT_OPENQRY", VT_OPENQRY, free.as_mut_ptr() as u64)?;
        if mode[0] != 0 { return Err("the terminal in front draws graphics".into()); }
        if free[0] <= 0 { return Err("no terminal is free".into()); }
        let keys = [key::A, key::ENTER].map(|code| Capability { kind: input_kind::KEY, code, minimum: 0, maximum: 1 });
        let keyboard = Injector::create(&keys, false).map_err(|e| format!("uinput keyboard: {e}"))?;
        Ok(Console { control, keyboard, home: u64::from(state[0]), free: free[0] as u64 })
    }

    fn front(&self) -> u64 {
        let mut state = [0u16; 4];
        ioctl(self.control.0, VT_GETSTATE, state.as_mut_ptr() as u64);
        u64::from(state[0])
    }

    fn switch(&self, to: u64) -> i64 {
        let ret = ioctl(self.control.0, VT_ACTIVATE, to);
        if ret == 0 { ioctl(self.control.0, VT_WAITACTIVE, to) } else { ret }
    }

    /// Type keys into the free terminal, and only there.
    fn press(&self, codes: &[u16]) -> String {
        if self.front() != self.free { return "no key: another terminal is in front".into(); }
        let mut storage = [0; 1024];
        let mut batch = Batch::new(&mut storage);
        for &code in codes {
            for value in [1, 0] {
                if let Err(e) = batch.event(input_kind::KEY, code, value, 0) { return format!("no key: {e}"); }
            }
        }
        if let Err(e) = batch.finish(0) { return format!("no key: {e}"); }
        format!("{} keys: {:?}", codes.len(), self.keyboard.inject(&batch))
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        self.switch(self.home);
        ioctl(self.control.0, VT_DISALLOCATE, self.free);
    }
}

/// /dev/tty0, which is the terminal in front, or the free terminal by its own name, and
/// the modes that one had.
struct Screen<'a> { console: &'a Console, fd: End, terminal: Fd, modes: [u8; 64] }

impl<'a> Screen<'a> {
    fn new(console: &'a Console, r: &mut Rng) -> Result<Box<dyn Files + 'a>, CaseError> {
        let path = format!("/dev/tty{}", console.free);
        let terminal = Fd::new("open of a free terminal", open(&path, RDWR | NOCTTY | NONBLOCK))?;
        let fd = open(if r.one_in(3) { &path } else { "/dev/tty0" }, RDWR | NOCTTY | NONBLOCK);
        let fd = Fd::new("open of the terminal", fd)?;
        let mut modes = [0u8; 64];
        zero("TCGETS", ioctl(terminal.0, TCGETS, modes.as_mut_ptr() as u64))?;
        ioctl(terminal.0, TCFLSH, 0);
        Ok(Box::new(Screen { console, fd: End { watched: true, ..End::new(fd) }, terminal, modes }))
    }

    /// A round that ends with the output stopped leaves the terminal as it was: a write to
    /// it by the next process, a login among them, would wait until someone resumes it.
    fn gives_back(console: &'a Console, r: &mut Rng) -> CaseResult {
        let terminal = Fd::new("open of a free terminal", open(&format!("/dev/tty{}", console.free), RDWR | NOCTTY))?;
        let round = Screen::new(console, r)?;
        let stopped = ioctl(terminal.0, TCXONC, 0);
        drop(round);
        zero("TCXONC 0", stopped)?;
        let fd = terminal.0 as u64;
        let (writer, _) = helper(&[terminal.0], |_| { sc(sys::WRITE, &[fd, b"\r".as_ptr() as u64, 1]); })?;
        let end = mono() + RETURN_MS * MS;
        loop {
            const WNOHANG: u64 = 1;
            if sc(sys::WAIT4, &[writer as u64, 0, WNOHANG, 0]) == i64::from(writer) { return Ok(()); }
            if mono() > end { break; }
            pause_us(200);
        }
        ioctl(terminal.0, TCXONC, 1);
        reap(writer);
        err("a write to a terminal that a round had stopped did not return")
    }
}

impl Drop for Screen<'_> {
    fn drop(&mut self) {
        ioctl(self.terminal.0, TCXONC, 1);
        ioctl(self.terminal.0, TCSETSF, self.modes.as_ptr() as u64);
    }
}

impl Files for Screen<'_> {
    fn watched(&self) -> i32 { self.fd.first() }
    fn settles(&self) -> i64 { 200 }
    fn calm(&mut self, _: &mut Rng) -> String {
        let fd = self.terminal.0;
        did("reads until it is empty", all(|| take(fd, 1000)))
    }
    fn step(&mut self, r: &mut Rng) -> String {
        let fd = self.terminal.0;
        match r.below(10) {
            0..=2 => {
                let to = if self.console.front() == self.console.free { self.console.home } else { self.console.free };
                did(if to == self.console.free { "the free terminal comes to the front" } else { "the free terminal leaves the front" }, self.console.switch(to))
            }
            3 | 4 => self.console.press(&[key::A]),
            5 => self.console.press(&[key::A, key::ENTER]),
            6 => modes(fd, r),
            7 => did("TCFLSH", ioctl(fd, TCFLSH, r.below(3) as u64)),
            8 => did("TCXONC", ioctl(fd, TCXONC, r.below(4) as u64)),
            _ => did("reads until it is empty", all(|| take(fd, 1000))),
        }
    }
}

// ---------------------------------------------------------------------------
// The case.

/// The threads that sleep. The case's process ends once they have.
struct Sleepers(Vec<Arc<Sleeper>>);

impl Drop for Sleepers {
    fn drop(&mut self) {
        for sleeper in &self.0 { sleeper.finish(); }
    }
}

struct Watch {
    sleeper: Arc<Sleeper>,
    wait: Wait,
    /// The epolls of the wait, kept open for it.
    _epolls: Vec<Fd>,
    asleep: bool,
}

impl Watch {
    fn new(sleeper: Arc<Sleeper>, style: Style, fd: i32) -> Result<Option<Watch>, CaseError> {
        let mut epolls = Vec::new();
        if let Style::Epoll(events) | Style::Nested(events) | Style::PollEpoll(events) = style {
            let inner = epoll_create()?;
            let added = epoll_ctl(inner.0, ADD, fd, events);
            // epoll(7): an epoll takes no exclusive wait, and only so many levels.
            if added < 0 && (style.exclusive() || added == -40) { return Ok(None); }
            zero("epoll_ctl", added)?;
            if let Style::Nested(_) = style {
                let outer = epoll_create()?;
                zero("epoll_ctl of an epoll", epoll_ctl(outer.0, ADD, inner.0, E_IN))?;
                epolls.push(outer);
            }
            epolls.push(inner);
        }
        let epoll = epolls.first().map_or(-1, |epoll| epoll.0);
        Ok(Some(Watch { sleeper, wait: Wait { style, fd, epoll }, _epolls: epolls, asleep: false }))
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        if self.asleep { self.sleeper.free(); }
    }
}

#[derive(Default)]
struct Found {
    /// Kind, step, and how it was found, one for each kind and step.
    faults: Vec<(String, String, String)>,
    steps: i64,
    sleeps: i64,
    wakes: i64,
    slowest_us: i64,
    slowest: String,
}

impl Found {
    fn enough(&self) -> bool { self.faults.len() >= FAULTS || case_ms_left() < 2500 }

    /// Look at each file that a thread sleeps on: when it is ready, the thread comes back.
    fn check(&mut self, kind: &str, watches: &mut [Watch], steps: &VecDeque<String>, settles: i64) -> CaseResult {
        for watch in watches.iter_mut().filter(|watch| watch.asleep) {
            let from = mono();
            if watch.sleeper.back() {
                watch.asleep = false;
                self.wakes += 1;
                let ret = watch.sleeper.ret.load(SeqCst);
                if ret < 0 { return err(format!("{} on {kind} returned {} after {}", watch.wait.style.text(), shown(ret), told(steps))); }
                continue;
            }
            if watch.wait.call(false) <= 0 { continue; }
            let last = steps.back().map(|step| step.split(" = ").next().unwrap_or("").to_string()).unwrap_or_default();
            let known = self.faults.iter().any(|(k, s, _)| k == kind && *s == last);
            if watch.sleeper.comes_back(if known { settles.max(50) } else { RETURN_MS }) {
                watch.asleep = false;
                self.wakes += 1;
                let us = (mono() - from) / 1000;
                if us > self.slowest_us {
                    self.slowest_us = us;
                    self.slowest = format!("{} on {kind} after {}", watch.wait.style.text(), told(steps));
                }
                continue;
            }
            // Ready still, so nothing took it away while the thread was on its way.
            if watch.wait.call(false) > 0 && !watch.sleeper.back() && !known {
                let text = format!("{} on {kind} sleeps on, though poll says {:#x}, after {}", watch.wait.style.text(), state(watch.wait.fd), told(steps));
                case_diagnostic(&text[..text.len().min(1000)]);
                self.faults.push((kind.to_string(), last, text));
            }
            if !watch.sleeper.free() { return err("a signal did not end a wait within 2 s"); }
            watch.asleep = false;
        }
        Ok(())
    }

    /// One round: files of one kind, some waits, and some steps.
    fn round(&mut self, kind: &str, mut files: Box<dyn Files + '_>, sleepers: &Sleepers, r: &mut Rng) -> CaseResult {
        let mut watches: Vec<Watch> = Vec::new();
        let mut steps = VecDeque::from([files.calm(r)]);
        // Often one alone: the wake of another wait can hide that one gets none.
        let wanted = r.of(&[1, 1, 2, 3, sleepers.0.len()]);
        for sleeper in &sleepers.0[..wanted] {
            // Of a few waits, the first that would sleep, or else the last.
            for left in (0..4).rev() {
                let style = r.of(STYLES);
                // Of exclusive waits, one is woken: two would not both come back.
                if style.exclusive() && watches.iter().any(|watch| watch.wait.style.exclusive()) { continue; }
                let Some(watch) = Watch::new(sleeper.clone(), style, files.watched())? else { continue };
                if left == 0 || watch.wait.call(false) == 0 {
                    watches.push(watch);
                    break;
                }
            }
        }
        for _ in 0..STEPS {
            if self.enough() { break; }
            self.check(kind, &mut watches, &steps, files.settles())?;
            let mut sent = false;
            for watch in watches.iter_mut().filter(|watch| !watch.asleep) {
                let ready = watch.wait.call(false);
                if ready < 0 { return err(format!("{} on {kind} returned {} after {}", watch.wait.style.text(), shown(ready), told(&steps))); }
                if ready == 0 {
                    watch.sleeper.give(watch.wait);
                    watch.asleep = true;
                    sent = true;
                    self.sleeps += 1;
                }
            }
            if sent {
                let end = mono() + 100 * MS;
                while watches.iter().any(|watch| watch.asleep && watch.sleeper.begun.load(SeqCst) != watch.sleeper.given.load(SeqCst)) && mono() < end {
                    std::thread::yield_now();
                }
                // Mostly asleep before the step, and sometimes on the way there.
                match r.below(8) {
                    0 => (),
                    1 => pause_us(20),
                    _ => pause_us(120),
                }
            }
            if steps.len() == 8 { steps.pop_front(); }
            // With no one asleep, a step tells nothing: often one that puts them to sleep.
            let idle = watches.iter().all(|watch| !watch.asleep);
            steps.push_back(if idle && !r.one_in(3) { files.calm(r) } else { files.step(r) });
            self.steps += 1;
            self.check(kind, &mut watches, &steps, files.settles())?;
        }
        if files.settles() > 0 && !self.enough() { pause_us(1000); }
        self.check(kind, &mut watches, &steps, files.settles())
    }
}

/// A datagram socket's peer that is not connected back: its room and its end reach a wait
/// that had not begun, and every exclusive one.
fn one_way_peers(sleepers: &Sleepers) -> CaseResult {
    let connected = || -> Result<(Fd, Fd), CaseError> {
        let (from, to, name) = (socket(AF_UNIX, SOCK_DGRAM, 0)?, socket(AF_UNIX, SOCK_DGRAM, 0)?, unix_name());
        zero("bind", bind(to.0, &name))?;
        zero("connect", connect(from.0, &name))?;
        Ok((from, to))
    };
    let watch = |i: usize, fd: i32, how: u32| {
        Watch::new(sleepers.0[i].clone(), Style::Epoll(E_OUT | how), fd)?.ok_or_else(|| CaseError::Fail("epoll_ctl refused a socket".into()))
    };
    let sleep = |watch: &mut Watch| {
        watch.sleeper.give(watch.wait);
        watch.asleep = true;
    };
    let returns = |watch: &mut Watch, what: &str| {
        if !watch.sleeper.comes_back(RETURN_MS) { return err(format!("{} sleeps on after {what}", watch.wait.style.text())); }
        watch.asleep = false;
        Ok(())
    };
    // To the last byte: with a byte of room, poll says that the socket can be written.
    let fill = |fd: i32| {
        for n in [1024, 1] { all(|| send(fd, n, 0, None)); }
        if state(fd) & OUT != 0 { err("a datagram socket still has room after it was filled") } else { Ok(()) }
    };
    let (from, to) = connected()?;
    let mut edge = watch(0, from.0, EDGE)?;
    if (edge.wait.call(false), edge.wait.call(false)) != (1, 0) { return err("EPOLLET did not report a socket with room once"); }
    fill(from.0)?;
    if edge.wait.call(false) != 0 { return err("EPOLLET reported a full socket"); }
    receive(to.0, 65536, 0);
    if edge.wait.call(false) != 1 { return err("EPOLLET did not report the room that a one-way peer had made"); }
    // It ends before any wait has slept, so it knows of none.
    drop(to);
    sleep(&mut edge);
    returns(&mut edge, "the end of a one-way peer")?;
    // One change wakes both, and so does the next.
    let (from, to) = connected()?;
    let mut to = Some(to);
    let mut two = [watch(1, from.0, EXCLUSIVE)?, watch(2, from.0, EXCLUSIVE)?];
    for what in ["room at a one-way peer", "the end of a one-way peer"] {
        fill(from.0)?;
        if two.iter().any(|watch| watch.wait.call(false) != 0) { return err("epoll reported a full socket"); }
        two.iter_mut().for_each(sleep);
        pause_us(5000);
        match &to {
            Some(peer) if what.starts_with("room") => { receive(peer.0, 65536, 0); }
            _ => to = None,
        }
        two.iter_mut().try_for_each(|watch| returns(watch, what))?;
    }
    Ok(())
}

/// The last steps in words.
fn told(steps: &VecDeque<String>) -> String { steps.iter().map(String::as_str).collect::<Vec<_>>().join("; ") }

pub fn ready_means_woken() -> CaseResult {
    let seed = std::env::var("IPC_SEED").ok().and_then(|text| text.trim().parse().ok()).unwrap_or(SEED);
    value("seed", seed as i64, "", None);
    set_action(SIGPIPE, &Sigaction::ignore())?;
    set_action(SIGUSR1, &Sigaction::new(on_signal))?;
    // For the signalfd, before there are other threads.
    block(SIGUSR2)?;
    block(SIGRT)?;
    let sleepers = Sleepers((0..WAITERS).map(|_| Sleeper::start()).collect());
    let fifo = Made::name(Kind::File, &tmp_path("ready"));
    zero("mkfifo", super::mkfifo(fifo.path(), 0o600)?)?;
    let fifo = &fifo.text();
    let console = Console::find();
    if let Err(why) = &console { case_diagnostic(&format!("console terminals left alone: {why}")); }
    let mut found = Found::default();
    let mut r = Rng(seed.max(1));
    one_way_peers(&sleepers)?;
    if let Ok(console) = &console { Screen::gives_back(console, &mut r)?; }
    let mut sums = std::collections::BTreeMap::new();
    let from = clock_ns(CLOCK_MONOTONIC);
    let only = std::env::var("IPC_KIND").ok();
    let root = sc(GETEUID, &[]) == 0;
    let _may_ping = if root { Some(MayPing::allow()?) } else { None };
    match (only.as_deref(), &console) {
        (Some("a console terminal"), Err(why)) => return err(format!("IPC_KIND: no console terminal can be tested: {why}")),
        (Some("a file server's /dev/ufs"), _) if !root => return err("IPC_KIND: only root can serve files"),
        (Some(only), _) if !KINDS.iter().any(|(kind, _)| *kind == only) => {
            let kinds: Vec<&str> = KINDS.iter().map(|(kind, _)| *kind).collect();
            return err(format!("IPC_KIND names no kind of file: {only:?}. The kinds: {}", kinds.join(", ")));
        }
        _ => (),
    }
    // How many rounds of each kind there are in one turn, by how much can be done to it.
    for _ in 0..TURNS {
        for (kind, rounds) in KINDS.iter().filter(|(kind, _)| only.as_ref().is_none_or(|only| only == kind)) {
            for _ in 0..*rounds {
                if found.enough() { break; }
                let files: Box<dyn Files + '_> = match *kind {
                    "a pipe" => Pipe::pipe(&mut r)?,
                    "a FIFO" => Pipe::fifo(&mut r, fifo)?,
                    "a pseudo-terminal" => Pty::new(&mut r)?,
                    "a Unix socket pair" => Pair::unix(&mut r)?,
                    "a named Unix datagram socket" => Pair::named(Net::Unix, &mut r)?,
                    "a Unix listener" => Listener::new(Net::Unix, &mut r)?,
                    "a TCP connection" => Pair::tcp(&mut r)?,
                    "a TCP listener" => Listener::new(Net::Tcp, &mut r)?,
                    "a UDP socket" => Pair::named(Net::Udp, &mut r)?,
                    "a socket that the kernel answers" => Asker::new(&mut r)?,
                    "a message queue" => Queue::new(&mut r)?,
                    "an eventfd" => Event::new(&mut r)?,
                    "a timerfd" => Timer::new(&mut r)?,
                    "a signalfd" => Signals::new(&mut r)?,
                    "an inotify instance" => Notes::new(&mut r)?,
                    "a pidfd" => Process::new(&mut r)?,
                    "/dev/kmsg" => Log::new(&mut r)?,
                    "an epoll" => Epoll::new(&mut r)?,
                    "a file server's /dev/ufs" if root => Server::new(&mut r)?,
                    "a console terminal" => match &console {
                        Ok(console) => Screen::new(console, &mut r)?,
                        Err(_) => continue,
                    },
                    _ => continue,
                };
                let before = (found.steps, found.sleeps, mono());
                found.round(kind, files, &sleepers, &mut r)?;
                let sum = sums.entry(*kind).or_insert([0i64; 3]);
                for (sum, more) in sum.iter_mut().zip([found.steps - before.0, found.sleeps - before.1, (mono() - before.2) / 1000]) { *sum += more; }
            }
        }
        for pid in LEFT.lock().map(|mut left| std::mem::take(&mut *left)).unwrap_or_default() { reap(pid); }
    }
    let sums: Vec<String> = sums.iter().map(|(kind, [steps, sleeps, us])| format!("{kind} {steps}/{sleeps}/{}", us / 1000)).collect();
    case_diagnostic(&format!("steps/sleeps/ms: {}", sums.join(", ")));
    if found.slowest_us > 5_000 { case_diagnostic(&format!("slowest: {}", &found.slowest[..found.slowest.len().min(1000)])); }
    value("steps", found.steps, "", None);
    value("sleeps", found.sleeps, "", None);
    value("returns", found.wakes, "", None);
    value("slowest-return", found.slowest_us, "us", Some((0, RETURN_MS * 1000)));
    value("took", (clock_ns(CLOCK_MONOTONIC) - from) / MS, "ms", None);
    if found.steps == 0 { return err("no kind of file was tested"); }
    if found.faults.is_empty() { return Ok(()); }
    fail(found.faults.into_iter().map(|(.., text)| text).collect::<Vec<_>>().join(" // "))
}

const TURNS: usize = 60;
const KINDS: &[(&str, usize)] = &[
    ("a pipe", 2),
    ("a FIFO", 2),
    ("a pseudo-terminal", 4),
    ("a Unix socket pair", 3),
    ("a named Unix datagram socket", 3),
    ("a Unix listener", 1),
    ("a TCP connection", 3),
    ("a TCP listener", 1),
    ("a UDP socket", 2),
    ("a socket that the kernel answers", 1),
    ("a message queue", 1),
    ("an eventfd", 1),
    ("a timerfd", 1),
    ("a signalfd", 1),
    ("an inotify instance", 1),
    ("a pidfd", 3),
    ("/dev/kmsg", 1),
    ("an epoll", 3),
    ("a file server's /dev/ufs", 1),
    ("a console terminal", 2),
];
