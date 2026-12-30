#![allow(dead_code, unused_imports, unused_mut)]
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

mod services;
use services::{Need, Service, Status};
mod etc_reconcile { pub const STAGE: &str = "/etc/staged"; }
mod signal {
    pub const SIGHUP: i32 = 1; pub const SIGUSR1: i32 = 10; pub const SIGUSR2: i32 = 12; pub const SIGTERM: i32 = 15;
    pub fn kill(_: i32, _: i32) -> Result<(), String> { Ok(()) }
}
mod ssh { pub(crate) use crate::account; }
mod account {
    pub fn valid_name(_: &str) -> bool { true }
    pub struct Account { pub uid: u32 }
    pub fn read_account(_: &std::path::Path, _: &str) -> Result<Account, String> { Ok(Account { uid: 0 }) }
}
mod bu_initctl {
    pub struct Records;
    impl Records { pub fn level(&self, _: u8, _: u8) -> Result<(), String> { Ok(()) } }
    pub fn records() -> Records { Records }
}
fn reboot(_: u64) -> i64 { EBUSY }
fn session_processes(_: i32) -> Result<Vec<i32>, String> { Ok(vec![]) }
static NOW: AtomicU64 = AtomicU64::new(1_000);
fn now_ms() -> u64 { NOW.load(Ordering::Relaxed) }
static UID: AtomicU32 = AtomicU32::new(0);
fn peer_uid(_: &UnixStream) -> Option<u32> { Some(UID.load(Ordering::Relaxed)) }
thread_local! { static ROOT: std::cell::RefCell<PathBuf> = Default::default(); }
fn root() -> PathBuf { ROOT.with(|root| root.borrow().clone()) }
fn state() -> String { root().join("run/breenix/services").to_string_lossy().into_owned() }

// CONSTANTS
struct Log;
struct Output;
struct Notices;
impl Notices {
    fn say(&mut self, _: &str) {}
    fn alert(&mut self, _: &str) {}
}
// ITEMS
struct Supervisor {
    scope: Scope, publish: bool, entries: Vec<Entry>, facts: services::Supervisor, listener: Option<UnixListener>,
    connections: Vec<Connection>, answers: Vec<(UnixStream, String)>, changed: bool, unrecorded: Option<(u64, String)>,
    notices: Notices, level: u8, shutdown: Option<(u64, u8, u64)>,
}
impl Supervisor {
    fn begin_shutdown(&mut self, command: u64, _: bool, _: bool) { self.shutdown = Some((command, 0, 0)); }
// METHODS
    /// A pass without the parts that look at processes.
    fn pass(&mut self) {
        self.serve();
        self.publish_state(now_ms());
        self.answer_overtaken();
        self.send_answers();
    }
    fn state(&self, name: &str) -> Option<State> { self.entries.iter().find(|e| e.def.name == name).map(|e| e.state) }
}

const TABLE: &str = "[sshd]\ncommand = /usr/sbin/sshd\n[web]\ncommand = /srv/web\n[getty-console]\ncommand = /bin/getty\nneeds = network-up\n";

/// A system whose services run, and which `disabled` names do not start on their own.
fn system(name: &str, disabled: &str) -> Supervisor {
    let folder = std::env::temp_dir().join(format!("init-requests-{}-{name}", std::process::id()));
    for part in ["etc/breenix", "run/breenix/services.d"] { std::fs::create_dir_all(folder.join(part)).unwrap(); }
    std::fs::write(folder.join("etc/breenix/services"), TABLE).unwrap();
    std::fs::write(folder.join("etc/breenix/disabled"), disabled).unwrap();
    ROOT.with(|root| *root.borrow_mut() = folder.clone());
    UID.store(0, Ordering::Relaxed);
    let listener = UnixListener::bind(folder.join("s")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut entries: Vec<Entry> = services::load(&folder).unwrap().0.into_iter().map(|def| Entry::new(def, 0)).collect();
    for (entry, pid) in entries.iter_mut().filter(|e| e.def.enabled).zip(100..) { (entry.state, entry.pid) = (State::Running, pid); }
    Supervisor {
        scope: Scope::All, publish: true, entries,
        facts: services::Supervisor { pid: 1, began_ms: 0, entropy_ms: 1, network_ms: 0 },
        listener: Some(listener), connections: vec![], answers: vec![], changed: true, unrecorded: None,
        notices: Notices, level: b'3', shutdown: None,
    }
}
fn ask(line: &str) -> UnixStream {
    let mut stream = UnixStream::connect(root().join("s")).unwrap();
    stream.write_all(format!("{line}\n").as_bytes()).unwrap();
    stream
}
/// The answer that has come, if there is one.
fn answer(stream: &UnixStream) -> Option<String> {
    stream.set_nonblocking(true).unwrap();
    let mut text = String::new();
    BufReader::new(stream).read_line(&mut text).ok().map(|_| text.trim_end().to_string())
}
fn done() { std::fs::remove_dir_all(root()).unwrap(); }

#[test]
fn many_requests_at_once_end_no_service_and_each_has_an_answer() {
    let mut init = system("many", "");
    init.pass();
    // Clients that say nothing hold every place that a user's request can have.
    UID.store(1000, Ordering::Relaxed);
    let silent: Vec<_> = (0..REQUESTS).map(|_| UnixStream::connect(root().join("s")).unwrap()).collect();
    init.pass();
    let busy = |streams: &[UnixStream]| streams.iter().filter(|s| answer(s).is_some_and(|a| a.starts_with("error init is busy"))).count();
    assert_eq!((init.connections.len(), busy(&silent)), (REQUESTS_OF_USERS, REQUESTS - REQUESTS_OF_USERS));
    // Root's reload has a place, and finds the table with descriptors to spare.
    UID.store(0, Ordering::Relaxed);
    let reload = ask("reload");
    init.pass();
    assert!(answer(&reload).unwrap().starts_with("ok reloaded 3 services: 0 added, 0 changed, 0 removed"));
    assert!(init.entries.iter().all(|e| e.state == State::Running));
    NOW.fetch_add(REQUEST_MS, Ordering::Relaxed);
    init.pass();
    assert!(init.connections.is_empty());
    done();
}

#[test]
fn a_table_that_cannot_be_read_changes_nothing() {
    let mut init = system("table", "");
    let table = root().join("etc/breenix/services");
    // As when no descriptor or memory is left: the file is there, and cannot be read.
    std::fs::remove_file(&table).unwrap();
    std::fs::create_dir(&table).unwrap();
    let (reload, enable) = (ask("reload"), ask("enable other"));
    init.pass();
    assert!(answer(&reload).unwrap().ends_with("; the services stay as they are"));
    assert!(answer(&enable).unwrap().starts_with("error /etc/breenix/services: "));
    assert_eq!(init.entries.iter().filter(|e| e.state == State::Running).count(), 3);
    // A stanza that has gone wrong does not end its service. One that is gone from a good table does.
    std::fs::remove_dir(&table).unwrap();
    std::fs::write(&table, TABLE.replace("[web]", "[web")).unwrap();
    let reload = ask("reload");
    init.pass();
    assert!(answer(&reload).unwrap().contains("0 removed, 2 problems; 1 that it lacks stay"));
    assert_eq!(init.state("web"), Some(State::Running));
    std::fs::write(&table, TABLE.replace("[web]\ncommand = /srv/web\n", "")).unwrap();
    let _reload = ask("reload");
    init.pass();
    assert_eq!((init.state("web"), init.state("sshd")), (Some(State::Stopping), Some(State::Running)));
    done();
}

#[test]
fn a_state_that_cannot_be_written_is_tried_again_and_the_answer_says_so() {
    let mut init = system("state", "");
    init.pass();
    let blocker = root().join("run/breenix/services.new");
    std::fs::create_dir(&blocker).unwrap();
    let stop = ask("disable web");
    init.pass();
    let text = answer(&stop).unwrap();
    assert!(text.starts_with("ok disabled web; done, but not recorded: "), "{text}");
    let published = || services::parse_state(&std::fs::read_to_string(state()).unwrap()).unwrap().1.iter().any(|s| s.name == "web" && s.enabled);
    std::fs::remove_dir(&blocker).unwrap();
    init.pass();
    assert!(published(), "too soon to try again");
    NOW.fetch_add(STATE_RETRY_MS, Ordering::Relaxed);
    init.pass();
    assert!(!published() && init.unrecorded.is_none());
    done();
}

#[test]
fn a_request_that_another_one_overtakes_is_told_so() {
    let mut init = system("overtaken", "");
    let restart = ask("restart web");
    init.pass();
    assert_eq!((answer(&restart), init.state("web")), (None, Some(State::Stopping)));
    let stop = ask("stop web");
    init.pass();
    assert_eq!(answer(&restart).unwrap(), format!("error web does not start: {OVERTAKEN}"));
    assert_eq!(answer(&stop), None, "it waits for the end of the process");
    // Nor does a shutdown leave one waiting.
    let restart = ask("restart sshd");
    init.pass();
    let _off = ask("shutdown poweroff");
    init.pass();
    assert!(answer(&restart).unwrap().ends_with(OVERTAKEN));
    done();
}

#[test]
fn rescue_mode_has_a_login_whatever_is_disabled_or_cannot_be_read() {
    for unreadable in [false, true] {
        let mut init = system("rescue", "getty-console\n");
        assert_eq!(init.state("getty-console"), Some(State::Stopped));
        if unreadable { std::fs::remove_file(root().join("etc/breenix/services")).unwrap(); }
        let rescue = ask("runlevel S");
        init.pass();
        assert_eq!(answer(&rescue).unwrap(), "ok runlevel S accepted");
        assert_eq!((init.state("getty-console"), init.state("sshd")), (Some(State::Waiting), Some(State::Stopping)));
        let login = init.entries.iter_mut().find(|e| e.def.name == "getty-console").unwrap();
        assert!(login.replacement.as_ref().unwrap_or(&login.def).needs.is_empty(), "the network does not come in rescue mode");
        login.state = State::Running;
        let stop = ask("stop getty-console");
        init.pass();
        assert!(answer(&stop).unwrap().starts_with("error getty-console is the one way in"));
        if unreadable {
            let back = ask("runlevel 3");
            init.pass();
            assert!(answer(&back).unwrap().starts_with("error "));
            assert_eq!((init.level, init.state("getty-console")), (b'S', Some(State::Running)));
        }
        done();
    }
}
