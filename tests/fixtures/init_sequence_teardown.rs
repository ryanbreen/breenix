use ::std::cell::RefCell;
use ::std::io::{ErrorKind, Read};

#[derive(Default)]
struct World {
    now: u64,
    events: Vec<String>,
    children: Vec<i32>,
    /// The process of this number is in the session of that one.
    workers: Vec<(i32, i32)>,
    /// When the first one is told to end, it starts the second one.
    forks: Option<(i32, i32)>,
    /// Between the list of processes and the look at its session, the first one starts the second one and
    /// makes a session of its own.
    escapes: Option<(i32, i32)>,
    /// This one makes a session of its own just before the signal.
    leaves: i32,
    /// Twice the number of processes of no service that end, one at each look for ended children.
    strangers: i32,
    /// Processes of no service, each with the time at which it ends.
    orphans: Vec<(u64, i32)>,
    /// Another process of no service has ended at each look, without an end.
    stream: bool,
    /// These are in the list of processes, and have ended.
    zombies: Vec<i32>,
    /// /proc cannot be read until then.
    unreadable_until: u64,
    ready: Vec<i32>,
    stubborn: i32,
    immortal: bool,
    mount_stuck: bool,
    orphan_holds_file: bool,
    mounted: bool,
    output_stuck: bool,
    interrupted: bool,
}
thread_local! { static WORLD: RefCell<World> = RefCell::new(World::default()); }
macro_rules! print { ($($arg:tt)*) => { crate::event(format!($($arg)*)) }; }
fn event(text: String) { WORLD.with(|w| w.borrow_mut().events.push(text)); }
fn now_ms() -> u64 { WORLD.with(|w| w.borrow().now) }
mod std {
    pub mod process { pub fn id() -> u32 { 1 } }
    pub mod fs {
        /// The table of mounts has one more, whose name is not UTF-8, and neither are the names of processes.
        pub fn read(path: &str) -> Result<Vec<u8>, ::std::io::Error> {
            if path.ends_with("/stat") {
                let zombie = crate::WORLD.with(|w| w.borrow().zombies.iter().any(|z| path == format!("/proc/{z}/stat")));
                return Ok([&b"1 (a) \xc3) "[..], if zombie { b"Z" } else { b"S" }, b" 1 1 1"].concat());
            }
            Ok([&b"\xff /odd tmpfs rw 0 0\n"[..], read_to_string(path)?.as_bytes()].concat())
        }
        pub fn read_to_string(path: &str) -> Result<String, ::std::io::Error> {
            crate::event(format!("read {path}"));
            Ok(match path {
                "/etc/shares" => "//site/share /shares/data smb credfile=/etc/fixture\n\
                    //site/other /shares/not-mounted smb credfile=/etc/fixture\n\
                    //site/local /local smb credfile=/etc/fixture\n".into(),
                "/proc/mounts" => crate::WORLD.with(|w| {
                    let mut mounts = "none / ext2 rw 0 0\nnone /local ext2 rw 0 0\n".to_string();
                    if w.borrow().mounted { mounts.push_str("//site/share /shares/data ufs rw 0 0\n"); }
                    mounts
                }),
                "/proc/pids" => return crate::WORLD.with(|w| {
                    let w = w.borrow();
                    if w.now < w.unreadable_until { return Err(::std::io::Error::other("no memory")); }
                    Ok(w.children.iter().chain(&w.zombies).map(|p| format!("{p}\n")).collect())
                }),
                _ => panic!("unexpected read {path}"),
            })
        }
    }
}
mod libbreenix {
    #[derive(Debug, PartialEq, Eq)]
    pub enum Errno { ECHILD, EINTR, ESRCH, EBUSY }
    pub mod error {
        #[derive(Debug)]
        pub enum Error { Os(super::Errno) }
        impl ::std::fmt::Display for Error {
            fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result { write!(f, "{self:?}") }
        }
    }
    pub mod time {
        pub struct Timespec;
        impl Timespec { pub fn as_nanos(&self) -> u128 { crate::now_ms() as u128 * 1_000_000 } }
        pub fn now_monotonic() -> Result<Timespec, super::error::Error> { Ok(Timespec) }
        pub fn sleep_ms(ms: u64) -> Result<(), super::error::Error> {
            crate::WORLD.with(|w| {
                let mut w = w.borrow_mut();
                w.now += ms;
                assert!(w.now <= 50_000, "teardown never returned");
            });
            Ok(())
        }
    }
    pub mod fs {
        pub const MNT_FORCE: u32 = 1;
        pub fn umount2(path: &str, flags: u32) -> Result<(), super::error::Error> {
            assert_eq!(path, "/shares/data");
            assert!(flags == 0 || flags == MNT_FORCE);
            if crate::WORLD.with(|w| w.borrow().orphan_holds_file) {
                crate::event(format!("unmount flags={flags}"));
                if flags == 0 { return Err(super::error::Error::Os(super::Errno::EBUSY)); }
            } else { assert_eq!(flags, 0); }
            crate::event(format!("umount {path}"));
            crate::WORLD.with(|w| { let mut w = w.borrow_mut(); if !w.mount_stuck { w.mounted = false; } });
            Ok(())
        }
    }
}
mod process {
    pub const WNOHANG: i32 = 1;
    pub struct Pid(i32);
    impl Pid {
        pub fn raw(&self) -> i32 { self.0 }
        pub fn from_raw(pid: u64) -> Pid { Pid(pid as i32) }
    }
    pub fn pidfd_open(pid: Pid) -> Result<Pid, ()> {
        crate::WORLD.with(|w| {
            let mut w = w.borrow_mut();
            if w.leaves == pid.0 { w.workers.retain(|w| w.0 != pid.0); }
        });
        Ok(pid)
    }
    pub fn pidfd_send_signal(process: &Pid, signal: i32) -> Result<(), crate::libbreenix::error::Error> {
        crate::signal::kill(process.0, signal)
    }
    pub fn getsid(pid: i32) -> Result<Pid, ()> {
        let session = crate::WORLD.with(|w| {
            let mut w = w.borrow_mut();
            if let Some((_, child)) = w.escapes.take_if(|escapes| escapes.0 == pid) {
                w.workers.retain(|w| w.0 != pid);
                w.children.push(child);
                w.workers.push((child, 30));
            }
            w.workers.iter().find(|w| w.0 == pid).map(|w| w.1)
        });
        Ok(Pid(session.unwrap_or(pid)))
    }
    pub fn waitpid(pid: i32, status: &mut i32, flags: i32) -> Result<Pid, crate::libbreenix::error::Error> {
        assert_eq!((pid, flags), (-1, WNOHANG));
        crate::WORLD.with(|w| {
            let mut w = w.borrow_mut();
            if !w.interrupted {
                w.interrupted = true;
                return Err(crate::libbreenix::error::Error::Os(crate::libbreenix::Errno::EINTR));
            }
            let now = w.now;
            if let Some(at) = w.orphans.iter().position(|&(end, _)| end <= now) {
                let (_, pid) = w.orphans.remove(at);
                w.events.push(format!("reap {pid} at {now}")); *status = 9;
                Ok(Pid(pid))
            } else if !w.ready.is_empty() {
                let pid = w.ready.remove(0);
                w.children.retain(|p| *p != pid);
                w.events.push(format!("reap {pid}")); *status = 0;
                Ok(Pid(pid))
            } else if w.stream {
                w.events.push("orphan".into());
                Ok(Pid(500))
            } else if w.strangers > 0 {
                w.strangers -= 1;
                Ok(Pid(if w.strangers % 2 == 1 { 500 } else { 0 }))
            } else if w.children.is_empty() {
                w.events.push("ECHILD".into());
                Err(crate::libbreenix::error::Error::Os(crate::libbreenix::Errno::ECHILD))
            } else { Ok(Pid(0)) }
        })
    }
    pub fn wifsignaled(status: i32) -> bool { status & 127 != 0 }
    pub fn wtermsig(status: i32) -> i32 { status & 127 }
    pub fn wexitstatus(status: i32) -> i32 { status >> 8 }
}
mod signal {
    pub const SIGTERM: i32 = 15;
    pub const SIGKILL: i32 = 9;
    pub fn kill(pid: i32, sig: i32) -> Result<(), crate::libbreenix::error::Error> {
        crate::WORLD.with(|w| {
            let mut w = w.borrow_mut();
            let now = w.now;
            w.events.push(format!("signal {pid} {sig} at {now}"));
            if pid == -1 { assert!(!w.mounted, "sweep killed the mounted share's server"); }
            let targets: Vec<_> = w.children.iter().copied().filter(|p| pid == -1 || *p == pid).collect();
            if targets.is_empty() {
                return Err(crate::libbreenix::error::Error::Os(crate::libbreenix::Errno::ESRCH));
            }
            for target in targets {
                if target == w.stubborn && (sig != SIGKILL || w.immortal) { continue; }
                if let Some((_, child)) = w.forks.take_if(|forks| forks.0 == target) {
                    w.children.push(child);
                    w.workers.push((child, 30));
                }
                if !w.ready.contains(&target) { w.ready.push(target); }
            }
            Ok(())
        })
    }
}
mod smbfs {
    pub mod shares {
        pub struct Share { pub directory: String }
        pub struct ShareError { pub line: usize, pub message: &'static str }
        pub fn parse_shares(text: &str) -> (Vec<Share>, Vec<ShareError>) {
            (text.lines().map(|l| Share { directory: l.split_whitespace().nth(1).unwrap().into() }).collect(), vec![])
        }
    }
}
mod services {
    #[derive(Clone)]
    pub enum Need { Service(String), Entropy }
    pub struct AfterExit { pub restart: bool, pub crash_loop: bool, pub delay_ms: u64 }
    pub fn after_exit(_: (), _: u64, _: bool, _: u32) -> AfterExit {
        AfterExit { restart: true, crash_loop: false, delay_ms: 50 }
    }
}
use process::Pid;
use services::Need;
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State { Waiting, Running, Stopping, Stopped, Backoff }
impl State {
    fn is_live(self) -> bool { matches!(self, Self::Running | Self::Stopping) }
}
#[derive(PartialEq)]
enum AfterStop { Policy, Stay, Start, Remove }
struct Definition { name: String, needs: Vec<Need>, stop_timeout_ms: u64, restart: () }
struct Entry {
    def: Definition, ran: Definition, state: State, pid: i32, session: i32, ended: Option<Ended>, after_stop: AfterStop,
    stop_deadline_ms: u64, killed: bool, left_behind: bool, last_exit: String, started_ms: u64, ended_ms: u64,
    quick_failures: u32, crash_loop_reported: bool, failures: Failures,
    next_ms: u64, log: Option<Log>, outputs: Vec<Output>,
}
struct Failures;
impl Failures { fn clear(&mut self) {} }
impl Entry {
    fn set(&mut self, state: State, _: u64) { self.state = state; }
    fn answer(&mut self, _: bool, _: &str, _: &mut Vec<()>) {}
    // SURVIVED
}
struct Notices;
impl Notices { fn say(&mut self, text: &str) { event(text.into()); } }
struct Log(Vec<u8>);
impl Log {
    fn retry(&mut self) {}
    fn is_held(&self) -> bool { false }
    fn record(&mut self, text: &[u8]) { self.0.extend_from_slice(text); }
}
struct Lines(Vec<u8>);
impl Lines {
    fn finish(&mut self, _: &str, log: &mut Log) { log.record(&self.0); self.0.clear(); }
    fn feed_observed(&mut self, text: &[u8], _: &str, _: &mut Log, _: impl FnMut(&[u8])) { self.0.extend_from_slice(text); }
}
struct Reader;
impl Read for Reader {
    fn read(&mut self, _: &mut [u8]) -> ::std::io::Result<usize> {
        if WORLD.with(|w| w.borrow().output_stuck) { Err(ErrorKind::WouldBlock.into()) } else { Ok(0) }
    }
}
struct Output { reader: Reader, lines: Lines, stream: &'static str, ended: bool }
fn desktop_log_receipt(_: &[u8]) -> bool { false }
// drain_logs forwards serial receipts here; no fixture service makes one.
#[allow(dead_code)]
fn to_serial(_: &str) {}
fn login_terminal(_: &Definition) -> Option<Option<&str>> { None }
const TICK_MS: u64 = 50;
// CONSTANT
/// Sleeps until the next orphan ends. One signal can tell of several.
struct Wake;
impl Wake {
    fn lower(&mut self) { event("lower".into()); }
    fn sleep(&mut self, _: impl Iterator<Item = i32>, at_most_ms: Option<u64>) -> bool {
        WORLD.with(|w| {
            let mut w = w.borrow_mut();
            let end = w.now + at_most_ms.unwrap();
            let next = w.orphans.iter().map(|orphan| orphan.0).min().filter(|&next| next < end);
            w.now = next.unwrap_or(end);
            next.is_some()
        })
    }
}
struct Supervisor { entries: Vec<Entry>, changed: bool, notices: Notices, publish: bool, sweep_pending: bool, more_ended: bool, answers: Vec<()>, unit_ends: Vec<(i32, i32)> }
impl Supervisor {
    fn send_answers(&mut self) { self.answers.clear(); }
    fn publish_state(&mut self, _: u64) { if ::std::mem::take(&mut self.changed) { event("publish".into()); } }
    fn schedule(entry: &mut Entry, decision: services::AfterExit, _: u64, _: &mut Notices) {
        assert!(decision.restart); entry.state = State::Backoff;
    }
    // METHODS
}
// FUNCTIONS
fn supervisor() -> Supervisor {
    WORLD.with(|w| *w.borrow_mut() = World {
        children: vec![10, 20, 30, 99], stubborn: 20, mounted: true, ..World::default()
    });
    Supervisor {
        // Deliberately put blogd last and the leaf first: table reversal alone is wrong.
        entries: [("leaf", 30, vec![Need::Service("base".into())]),
                  ("base", 20, vec![Need::Entropy]), ("blogd", 10, vec![])].into_iter().map(|(name, pid, needs)| Entry {
            def: Definition { name: name.into(), needs: needs.clone(), stop_timeout_ms: 150, restart: () },
            ran: Definition { name: name.into(), needs, stop_timeout_ms: 150, restart: () },
            state: State::Running, pid, session: pid, ended: None, after_stop: AfterStop::Start, stop_deadline_ms: 0,
            killed: false, left_behind: false, last_exit: String::new(), started_ms: 0, ended_ms: 0, quick_failures: 0,
            crash_loop_reported: false, failures: Failures, next_ms: 0,
            log: Some(Log(vec![])), outputs: vec![Output {
                reader: Reader, lines: Lines(b"last partial line".to_vec()), stream: "stdout", ended: false,
            }],
        }).collect(), changed: false, notices: Notices, publish: false, sweep_pending: false, more_ended: false, answers: vec![], unit_ends: vec![],
    }
}
#[test]
fn dependency_stop_mount_readback_sweep_reap_and_log_drain() {
    let mut s = supervisor();
    assert_eq!(s.stop_for_sequence(), Ok(()));
    assert!(s.entries.iter().all(|e| e.state == State::Stopped && e.pid == 0 && e.outputs.is_empty()));
    assert!(s.entries.iter().all(|e| e.log.as_ref().unwrap().0 == b"last partial line"));
    WORLD.with(|w| {
        let w = w.borrow();
        let signals: Vec<_> = w.events.iter().filter(|e| e.starts_with("signal")).map(String::as_str).collect();
        assert_eq!(signals, ["signal 30 15 at 0", "signal 20 15 at 0", "signal 20 9 at 150",
                            "signal 10 15 at 200", "signal -1 15 at 200", "signal -1 9 at 2200"]);
        let at = |text: &str| w.events.iter().position(|e| e == text).unwrap();
        assert!(at("reap 10") < at("umount /shares/data"));
        let unmount = at("umount /shares/data");
        assert_eq!(w.events[unmount + 1], "read /proc/mounts");
        let receipt = at("[init] sequence shares readback pid=1 configured=3 mounted=0\n");
        assert!(unmount + 1 < receipt && receipt < at("signal -1 15 at 200"));
        assert!(at("reap 99") < w.events.iter().rposition(|e| e == "ECHILD").unwrap());
        assert!(w.children.is_empty());
    });
    // An in-flight remove/restart must become a final stop during handoff.
    let mut s = supervisor();
    s.entries[0].state = State::Stopping;
    s.entries[0].after_stop = AfterStop::Remove;
    s.entries[0].stop_deadline_ms = 150;
    WORLD.with(|w| w.borrow_mut().ready.push(30));
    assert_eq!(s.stop_for_sequence(), Ok(()));
    assert_eq!(s.entries.len(), 3);
    assert!(s.entries.iter().all(|e| e.state == State::Stopped));
}
#[test]
fn what_a_service_left_ends_before_its_next_run() {
    let run = |ends: &dyn Fn(&mut Supervisor), stubborn: i32| {
        let mut s = supervisor();
        WORLD.with(|w| { let mut w = w.borrow_mut(); w.children.push(31); w.workers.push((31, 30)); w.stubborn = stubborn; });
        ends(&mut s);
        while s.entries[0].state != State::Stopped && s.entries[0].state != State::Backoff {
            s.sequence_poll().unwrap();
            WORLD.with(|w| w.borrow_mut().now += 50);
        }
        WORLD.with(|w| {
            let w = w.borrow();
            assert_eq!(w.children, [10, 20, 99], "the other services and a process on its own go on");
            let signals = w.events.iter().filter(|e| e.starts_with("signal")).cloned().collect::<Vec<_>>();
            (s.entries[0].state, signals)
        })
    };
    let crash = |_: &mut Supervisor| WORLD.with(|w| w.borrow_mut().ready.push(30));
    assert_eq!(run(&crash, 0), (State::Backoff, vec!["signal 31 15 at 0".into()]));
    assert_eq!(run(&crash, 31), (State::Backoff, vec!["signal 31 15 at 0".into(), "signal 31 9 at 150".into()]));
    let stop = |s: &mut Supervisor| Supervisor::stop(&mut s.entries[0], AfterStop::Stay, 0);
    assert_eq!(run(&stop, 0), (State::Stopped, vec!["signal 30 15 at 0".into(), "signal 31 15 at 0".into()]));
}
/// The leaf's main process ends, and 31 is left. `change` says what is odd. What init did, and when it was through.
fn crash(change: impl Fn(&mut World)) -> (Vec<String>, u64) {
    let mut s = supervisor();
    WORLD.with(|w| {
        let mut w = w.borrow_mut();
        w.children.push(31);
        w.workers.push((31, 30));
        w.ready.push(30);
        change(&mut w);
    });
    while s.entries[0].state != State::Backoff && now_ms() < 200_000 {
        s.sequence_poll().unwrap();
        assert!(s.entries[0].pid == 0 && s.entries[1].state == State::Running);
        WORLD.with(|w| w.borrow_mut().now += 50);
    }
    WORLD.with(|w| {
        let w = w.borrow();
        let told = |e: &&String| e.starts_with("signal") || e.contains(" left");
        (w.events.iter().filter(told).cloned().collect(), w.now)
    })
}
const LEFT: &str = "[init] leaf left processes [31]; ending them";
#[test]
fn a_service_starts_only_when_its_session_is_empty() {
    // A worker that starts another one when it is told to end.
    let (events, _) = crash(|w| w.forks = Some((31, 32)));
    assert_eq!(events, ["signal 31 15 at 0", LEFT, "signal 32 15 at 0"]);
    // One that starts another one after init has the list, and is on its own when init asks for its session.
    let (events, _) = crash(|w| w.escapes = Some((31, 32)));
    assert_eq!(events, ["signal 32 15 at 0", "[init] leaf left processes [32]; ending them"]);
    // One that makes a session of its own just before the signal gets none.
    let (events, _) = crash(|w| w.leaves = 31);
    assert_eq!(events, [LEFT]);
    // The list of processes cannot be read: nothing starts, and the log has one line about it.
    let (events, end) = crash(|w| w.unreadable_until = 3_000);
    let why = "[init] cannot tell what leaf left: /proc/pids: no memory; trying again until none is left";
    assert_eq!(events[0], why);
    assert_eq!(events.iter().filter(|e| e.contains("cannot tell")).count(), 1);
    assert!(events.last().unwrap().starts_with("signal 31 9 at ") && (3_000..7_000).contains(&end), "{events:?} {end}");
    // One that SIGKILL does not end holds the service up, is named once, and is looked at more and more seldom.
    // Processes of no service that end meanwhile change nothing about that.
    let (events, end) = crash(|w| (w.stubborn, w.immortal, w.strangers) = (31, true, 8_000));
    let why = "[init] leaf left processes [31], which did not exit after SIGKILL; trying again until none is left";
    assert_eq!(end, 200_000);
    assert_eq!(events, ["signal 31 15 at 0", LEFT, "signal 31 9 at 150", why]);
    let looks = WORLD.with(|w| w.borrow().events.iter().filter(|e| *e == "read /proc/pids").count());
    assert!(looks < 40, "{looks}");
    // One that has ended and waits for its parent, which is not in the session, holds nothing.
    let (events, end) = crash(|w| { w.zombies.push(33); w.workers.push((33, 30)); });
    assert_eq!((events, end), (vec!["signal 31 15 at 0".to_string(), LEFT.to_string()], 50));
}
#[test]
fn all_that_ended_is_reaped_before_init_does_anything_about_it() {
    let mut s = supervisor();
    // The leaf ends between processes that init inherited, for which it writes nothing.
    WORLD.with(|w| { let mut w = w.borrow_mut(); w.ready = vec![30]; w.orphans = vec![(0, 500), (0, 501)]; });
    s.reap_children(None).1.unwrap();
    WORLD.with(|w| assert_eq!(w.borrow().events[..3], ["reap 500 at 0", "reap 501 at 0", "reap 30"]));
    WORLD.with(|w| assert!(!w.borrow().events.iter().any(|e| e.contains("Process")), "{:?}", w.borrow().events));
    assert!(s.entries[0].pid == 0 && s.entries[0].last_exit == "code:0");
}
#[test]
fn an_orphan_that_ends_between_two_passes_is_reaped_at_once() {
    let mut s = supervisor();
    WORLD.with(|w| w.borrow_mut().orphans = vec![(3, 500), (3, 501), (20, 502), (60, 503)]);
    s.pause(Some(&mut Wake));
    WORLD.with(|w| {
        let w = w.borrow();
        assert_eq!(w.events, ["lower", "reap 500 at 3", "reap 501 at 3", "lower", "reap 502 at 20"]);
        assert_eq!((w.now, w.orphans.len()), (50, 1));
    });
    // Without a signal to tell of them, the pause only passes.
    s.pause(None);
    assert_eq!(now_ms(), 100);
}
#[test]
fn a_stream_of_orphans_without_an_end_holds_up_no_service() {
    let mut s = supervisor();
    let orphans = || WORLD.with(|w| w.borrow().events.iter().filter(|e| *e == "orphan").count());
    WORLD.with(|w| w.borrow_mut().stream = true);
    // A look takes one portion, and says that more can have ended, so the next pass does not wait.
    assert!(!s.reap_children(None).1.unwrap());
    assert!(orphans() == PORTION && s.more_ended);
    s.pause(Some(&mut Wake));
    s.pause(None);
    assert_eq!((orphans(), now_ms()), (PORTION, 0));
    // A service that ends in the stream is seen to with its portion, and what it left ends in time.
    WORLD.with(|w| {
        let mut w = w.borrow_mut();
        w.children.push(31);
        w.workers.push((31, 30));
        w.stubborn = 31;
        w.ready.push(30);
    });
    s.reap_children(None).1.unwrap();
    assert!(orphans() < 2 * PORTION && s.entries[0].pid == 0 && s.entries[0].state == State::Stopping);
    while s.entries[0].state != State::Backoff {
        s.sequence_poll().unwrap();
        WORLD.with(|w| { let mut w = w.borrow_mut(); w.now += 50; assert!(w.now < 1_000); });
    }
    WORLD.with(|w| assert!(w.borrow().events.iter().any(|e| e == "signal 31 9 at 150")));
    // The stream over, nothing hurries the next pass.
    WORLD.with(|w| w.borrow_mut().stream = false);
    s.reap_children(None).1.unwrap();
    assert!(!s.more_ended);
}
#[test]
fn mount_left_after_successful_umount_is_an_error_before_sweep() {
    let mut s = supervisor();
    WORLD.with(|w| w.borrow_mut().mount_stuck = true);
    let error = s.stop_for_sequence().unwrap_err();
    assert!(error.contains("/shares/data"), "{error}");
    WORLD.with(|w| {
        let w = w.borrow();
        assert!(w.events.iter().any(|e| e == "[init] sequence shares readback pid=1 configured=3 mounted=1\n"));
        assert!(!w.events.iter().any(|e| e.starts_with("signal -1")));
    });
}
#[test]
fn service_that_outlives_sigkill_is_named_without_killing_share_server() {
    let mut s = supervisor();
    WORLD.with(|w| w.borrow_mut().immortal = true);
    let error = s.stop_for_sequence().unwrap_err();
    assert!(error.contains("base") && error.contains("20"), "{error}");
    WORLD.with(|w| assert!(!w.borrow().events.iter().any(|e| e.starts_with("signal -1"))));
}
#[test]
fn sweep_survivors_and_undrained_service_logs_are_named() {
    let mut s = supervisor();
    WORLD.with(|w| { let mut w = w.borrow_mut(); w.stubborn = 99; w.immortal = true; });
    let error = s.stop_for_sequence().unwrap_err();
    assert!(error.contains("99"), "{error}");
    let mut s = supervisor();
    WORLD.with(|w| w.borrow_mut().output_stuck = true);
    let error = s.stop_for_sequence().unwrap_err();
    assert!(error.contains("leaf") && error.contains("output"), "{error}");
}

#[test]
fn stalled_runner_open_file_does_not_prevent_handoff() {
    let mut s = supervisor();
    WORLD.with(|w| w.borrow_mut().orphan_holds_file = true);
    assert_eq!(s.stop_for_sequence(), Ok(()));
    WORLD.with(|w| {
        let w = w.borrow();
        assert!(!w.mounted && w.children.is_empty());
        assert!(w.events.iter().any(|e| e == "unmount flags=0"));
        assert!(w.events.iter().any(|e| e == "unmount flags=1"));
    });
}
