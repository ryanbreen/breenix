use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
static NOW: AtomicU64 = AtomicU64::new(1);
static STOPPED: AtomicBool = AtomicBool::new(false);
/// Orphans of the case end without a pause.
static ORPHANS: AtomicBool = AtomicBool::new(false);
fn monotonic_ns() -> Option<i128> {
    if STOPPED.load(Ordering::SeqCst) {
        None
    } else {
        Some(NOW.fetch_add(1_000_000, Ordering::SeqCst) as i128)
    }
}
fn ms_since(start: Option<i128>) -> u64 {
    match (start, monotonic_ns()) {
        (Some(start), Some(now)) if now >= start => ((now - start) / 1_000_000) as u64,
        _ => 0,
    }
}
mod screen {
    use super::*;
    include!("../../libs/libbreenix/src/suite_checkpoint_clock.rs");
    static CLOCK: CheckpointClock = CheckpointClock::new();
    pub fn excluded_ns(now: u64) -> u64 {
        CLOCK.excluded_at(now)
    }
    pub fn window_excluded() -> u64 {
        CLOCK.window_excluded.load(Ordering::SeqCst)
    }
    pub fn start(t: u64) {
        assert!(!CLOCK.perturb_attempted.load(Ordering::SeqCst));
        CLOCK.start(t);
    }
    pub fn finish(t: u64) {
        CLOCK.stop(t);
        assert_eq!(CLOCK.elapsed(1, t), 0);
    }
    pub fn overdue(now: u64) -> bool {
        CLOCK.overdue(now)
    }
}
#[derive(Clone, Copy)]
struct Fd(u64);
impl Fd {
    fn from_raw(v: u64) -> Self {
        Self(v)
    }
    fn raw(self) -> u64 {
        self.0
    }
}
#[derive(Clone, Copy)]
struct PollFd {
    fd: i32,
    revents: i32,
}
impl PollFd {
    fn new(fd: Fd, _: i32) -> Self {
        Self {
            fd: fd.raw() as i32,
            revents: 0,
        }
    }
}
mod poll_events {
    pub const POLLIN: i32 = 1;
}
#[derive(Debug)]
struct Error;
const WNOHANG: i32 = 1;
mod process {
    use super::*;
    pub fn waitpid(pid: i32, status: &mut i32, _: i32) -> Result<Fd, Error> {
        match pid {
            8 => {
                *status = 256;
                Ok(Fd(8))
            }
            9 => Err(Error),
            -1 if ORPHANS.load(Ordering::SeqCst) => Ok(Fd(40)),
            // Two orphans of the case that runs, and then the case.
            -1 => {
                static LEFT: AtomicU64 = AtomicU64::new(3);
                let left = LEFT.fetch_sub(1, Ordering::SeqCst);
                Ok(Fd(if left == 1 { 11 } else { 40 + left }))
            }
            10 => {
                STOPPED.store(true, Ordering::SeqCst);
                Ok(Fd(0))
            }
            _ => Ok(Fd(0)),
        }
    }
}
mod io {
    use super::*;
    pub fn read(fd: Fd, bytes: &mut [u8]) -> Result<usize, Error> {
        if fd.0 == 2 {
            bytes.fill(7);
            Ok(bytes.len())
        } else {
            Ok(0)
        }
    }
    pub fn poll(_: &mut [PollFd], _: i32) -> Result<i32, Error> {
        Ok(0)
    }
}
fn read_message(_: Fd) -> Option<[u8; 1]> {
    None
}
fn write_message(_: Fd, _: &[u8; 1]) -> bool {
    true
}
mod suite_stage {
    pub fn serve(_: &[u8; 1]) -> [u8; 1] {
        [0]
    }
}
struct ResultPipe<'a>(std::marker::PhantomData<&'a ()>);
impl ResultPipe<'_> {
    fn drain(&mut self) {}
    fn poll_fd(&self) -> Option<Fd> {
        None
    }
}
include!("../../libs/libbreenix/src/suite_wait.rs");
#[test]
fn frozen_observation_and_dead_child_are_bounded() {
    screen::start(1);
    let waited = wait_exit(
        7,
        false,
        Some(1),
        10,
        &mut || {},
        None,
        None,
        Some(Fd(1)),
        None,
        None,
    );
    assert!(matches!(waited, Waited::TimedOut(0)));
    assert!(NOW.load(Ordering::SeqCst) >= 120_000_000_001);
    screen::finish(NOW.load(Ordering::SeqCst));
    let start = monotonic_ns();
    let waited = wait_exit(7, false, start, 1000, &mut || {}, None, None, None, None, None);
    assert!(matches!(waited,Waited::TimedOut(ms) if ms>=1000));
    assert!(NOW.load(Ordering::SeqCst) < 122_000_000_000);
    let waited = wait_exit(
        8,
        false,
        start,
        1000,
        &mut || {},
        None,
        None,
        Some(Fd(1)),
        None,
        None,
    );
    assert!(matches!(waited, Waited::Exited(256)));
}

#[test]
fn reports_and_wait_errors_are_preserved() {
    let start = monotonic_ns();
    let published = wait_exit(
        7,
        false,
        start,
        10,
        &mut || {},
        None,
        Some(Fd(2)),
        None,
        None,
        None,
    );
    assert!(matches!(published,Waited::Published(bytes) if bytes == [7; 24]));
    let failed = wait_exit(9, false, start, 10, &mut || {}, None, None, None, None, None);
    assert!(matches!(failed, Waited::Failed(Error)));
    let adopting = wait_exit(11, true, start, 10, &mut || {}, None, None, None, None, None);
    assert!(matches!(adopting, Waited::Exited(0)));
    ORPHANS.store(true, Ordering::SeqCst);
    let late = wait_exit(11, true, monotonic_ns(), 10, &mut || {}, None, None, None, None, None);
    assert!(matches!(late, Waited::TimedOut(ms) if (10..20).contains(&ms)));
    ORPHANS.store(false, Ordering::SeqCst);
    let stopped = wait_exit(10, false, start, 10, &mut || {}, None, None, None, None, None);
    assert!(matches!(stopped, Waited::ClockStopped(0)));
    STOPPED.store(false, Ordering::SeqCst);
}
