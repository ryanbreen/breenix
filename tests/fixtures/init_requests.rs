#![allow(dead_code, unused_imports, unused_mut)]
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

mod services;
use services::{AfterExit, Need, Service, Status};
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
fn here(path: &str) -> String { root().join(&path[1..]).to_string_lossy().into_owned() }
fn state() -> String { here(services::STATE) }
mod process {
    pub fn wifsignaled(_: i32) -> bool { false }
    pub fn wtermsig(_: i32) -> i32 { 0 }
    pub fn wexitstatus(status: i32) -> i32 { status }
}
fn console_text_mode() {}
fn detach_console() {}
fn to_serial(_: &str) {}
thread_local! { static STARTED: std::cell::RefCell<Vec<String>> = Default::default(); }
/// The commands that init started since the last call.
fn started() -> Vec<String> { STARTED.with(|all| all.take()) }
fn launch(def: &Service, _: &account::Account, _: bool) -> Result<(i32, Vec<Output>), String> {
    STARTED.with(|all| all.borrow_mut().push(def.command.join(" ")));
    Ok((200, vec![]))
}

// CONSTANTS
struct Log;
impl Log {
    fn new(_: &Path, _: &str, _: &str) -> std::io::Result<Self> { Ok(Log) }
    fn deferred(_: &Path, _: &str, _: &str) -> Self { Log }
    fn begin(&mut self) {}
}
struct Output;
struct Notices { console_owned: bool }
impl Notices {
    fn say(&mut self, _: &str) {}
    fn alert(&mut self, _: &str) {}
}
// ITEMS
struct Supervisor {
    scope: Scope, publish: bool, entries: Vec<Entry>, facts: services::Supervisor, listener: Option<UnixListener>,
    connections: Vec<Connection>, answers: Vec<(UnixStream, String)>, changed: bool, unrecorded: Option<(u64, String)>,
    notices: Notices, level: u8, shutdown: Option<(u64, u8, u64)>, boot_id: String,
}
impl Supervisor {
    fn begin_shutdown(&mut self, command: u64, _: bool, _: bool) { self.shutdown = Some((command, 0, 0)); }
// METHODS
    /// A pass without the parts that look at processes.
    fn pass(&mut self) {
        self.serve();
        if self.shutdown.is_none() { self.start_due(now_ms()); }
        self.publish_state(now_ms());
        self.answer_waiting();
        self.send_answers();
    }
    /// The processes of a service end, by themselves or because init said so.
    fn end(&mut self, name: &str) {
        let index = self.entries.iter().position(|e| e.def.name == name).unwrap();
        let entry = &mut self.entries[index];
        if entry.state != State::Stopping { (entry.state, entry.after_stop) = (State::Stopping, AfterStop::Policy); }
        entry.last_exit = "code:0".into();
        entry.ended = Some(Ended { status: 0, at_ms: now_ms(), told: vec![], look_ms: 0, pause_ms: 0, said: false });
        self.finish(index, now_ms());
        self.changed = true;
    }
    fn state(&self, name: &str) -> Option<State> { self.entries.iter().find(|e| e.def.name == name).map(|e| e.state) }
}

const TABLE: &str = "[sshd]\ncommand = /usr/sbin/sshd\n[web]\ncommand = /srv/web\n[getty-console]\ncommand = /bin/getty\nneeds = network-up\n";

/// A system whose services run, and which `disabled` names do not start on their own.
fn system(name: &str, disabled: &str) -> Supervisor { system_of(name, disabled, TABLE) }

fn system_of(name: &str, disabled: &str, table: &str) -> Supervisor {
    let folder = std::env::temp_dir().join(format!("init-requests-{}-{name}", std::process::id()));
    for part in ["etc/breenix", "run/breenix/services.d"] { std::fs::create_dir_all(folder.join(part)).unwrap(); }
    std::fs::write(folder.join("etc/breenix/services"), table).unwrap();
    std::fs::write(folder.join("etc/breenix/disabled"), disabled).unwrap();
    ROOT.with(|root| *root.borrow_mut() = folder.clone());
    UID.store(0, Ordering::Relaxed);
    started();
    let listener = UnixListener::bind(folder.join("s")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut entries: Vec<Entry> = services::load(&folder).unwrap().0.into_iter().map(|def| Entry::new(def, 0)).collect();
    for (entry, pid) in entries.iter_mut().filter(|e| e.def.enabled).zip(100..) { (entry.state, entry.pid) = (State::Running, pid); }
    Supervisor {
        scope: Scope::All, publish: true, entries,
        facts: services::Supervisor { pid: 1, began_ms: 0, entropy_ms: 1, network_ms: 0 },
        listener: Some(listener), connections: vec![], answers: vec![], changed: true, unrecorded: None,
        notices: Notices { console_owned: false }, level: b'3', shutdown: None, boot_id: String::new(),
    }
}
fn ask(line: &str) -> UnixStream {
    let mut stream = UnixStream::connect(root().join("s")).unwrap();
    stream.write_all(format!("{line}\n").as_bytes()).unwrap();
    stream
}
/// The answer that has come, if there is one, with its notes.
fn lines(stream: &UnixStream) -> Option<Vec<String>> {
    stream.set_nonblocking(true).unwrap();
    let mut text = String::new();
    BufReader::new(stream).read_to_string(&mut text).ok().map(|_| text.lines().map(str::to_string).collect())
}
fn answer(stream: &UnixStream) -> Option<String> { lines(stream).map(|lines| lines.first().cloned().unwrap_or_default()) }
/// Write the table anew, and have init read it.
fn reload(init: &mut Supervisor, table: &str) -> String {
    std::fs::write(root().join("etc/breenix/services"), table).unwrap();
    let reload = ask("reload");
    init.pass();
    answer(&reload).unwrap()
}
fn done() { std::fs::remove_dir_all(root()).unwrap(); }

#[test]
fn many_requests_at_once_end_no_service_and_each_has_an_answer() {
    let mut init = system("many", "");
    init.pass();
    // Clients that say nothing hold every place that a user's request can have.
    UID.store(1000, Ordering::Relaxed);
    let silent: Vec<_> = (0..64).map(|_| UnixStream::connect(root().join("s")).unwrap()).collect();
    init.pass();
    let busy = |streams: &[UnixStream]| streams.iter().filter(|s| answer(s).is_some_and(|a| a.starts_with("error init is busy"))).count();
    assert_eq!((init.connections.len(), busy(&silent)), (48, 16));
    // Root's reload has a place, and finds the table with descriptors to spare.
    UID.store(0, Ordering::Relaxed);
    let reload = ask("reload");
    init.pass();
    assert!(answer(&reload).unwrap().starts_with("ok reloaded 3 services: 0 added, 0 changed, 0 removed"));
    assert!(init.entries.iter().all(|e| e.state == State::Running));
    NOW.fetch_add(REQUEST_MS, Ordering::Relaxed);
    init.pass();
    assert!(init.connections.is_empty());
    // What root waits for takes no place from users.
    let restarts: Vec<_> = (0..16).map(|_| ask("restart web")).collect();
    init.pass();
    UID.store(1000, Ordering::Relaxed);
    let silent: Vec<_> = (0..48).map(|_| UnixStream::connect(root().join("s")).unwrap()).collect();
    init.pass();
    assert_eq!((init.connections.len(), busy(&silent)), (48, 0));
    assert!(restarts.iter().all(|restart| answer(restart).is_none()));
    done();
}

#[test]
fn what_init_could_not_make_is_tried_again_the_socket_too() {
    let mut init = system("socket", "");
    init.listener = None;
    // As on a full /run.
    let run = root().join("run");
    std::fs::remove_dir_all(&run).unwrap();
    std::fs::write(&run, "").unwrap();
    init.pass();
    assert!(init.listener.is_none() && init.unrecorded.is_some());
    std::fs::remove_file(&run).unwrap();
    std::fs::create_dir(&run).unwrap();
    NOW.fetch_add(STATE_RETRY_MS, Ordering::Relaxed);
    init.pass();
    assert!(init.unrecorded.is_none() && std::fs::exists(state()).unwrap());
    let mut off = UnixStream::connect(here(services::SOCKET)).unwrap();
    off.write_all(b"shutdown poweroff\n").unwrap();
    init.pass();
    assert_eq!(lines(&off).unwrap(), ["ok shutdown poweroff accepted"]);
    done();
}

#[test]
fn a_start_takes_what_the_last_table_says() {
    let mut init = system("wanted", "");
    init.pass();
    let other = TABLE.replace("/srv/web", "/srv/other\nstop-timeout = 9");
    let restart = |init: &mut Supervisor| {
        let restart = ask("restart web");
        init.pass();
        let entry = init.entries.iter().find(|e| e.def.name == "web").unwrap();
        let patience = entry.stop_deadline_ms - now_ms();
        init.end("web");
        init.pass();
        assert_eq!(answer(&restart).unwrap(), "ok started web pid 200");
        (started(), patience)
    };
    // There and back: nothing of the change is left.
    assert!(reload(&mut init, &other).contains("0 added, 1 changed, 0 removed"));
    assert!(reload(&mut init, TABLE).contains("0 added, 1 changed, 0 removed"));
    assert_eq!(restart(&mut init), (vec!["/srv/web".to_string()], 5_000));
    // What runs stops as it was started, and the next one is what the table says now.
    reload(&mut init, &other);
    assert_eq!(restart(&mut init), (vec!["/srv/other".to_string()], 5_000));
    assert_eq!(restart(&mut init), (vec!["/srv/other".to_string()], 9_000));
    done();
}

#[test]
fn a_start_that_waits_for_another_service_is_told_so() {
    let table = "[sshd]\ncommand = /usr/sbin/sshd\n[database]\ncommand = /srv/database\n[web]\ncommand = /srv/web\nneeds = database\n";
    let mut init = system_of("needs", "", table);
    let restart = ask("restart web");
    init.pass();
    let _stop = ask("stop database");
    init.pass();
    init.end("database");
    init.pass();
    assert_eq!(answer(&restart), None, "the end of web is a matter of time");
    init.end("web");
    init.pass();
    assert_eq!(answer(&restart).unwrap(), "ok web waits for database");
    let start = ask("start web");
    init.pass();
    assert_eq!(answer(&start).unwrap(), "ok web waits for database");
    assert!(started().is_empty());
    done();
}

#[test]
fn a_table_without_a_way_to_sign_in_is_refused() {
    let mut init = system("empty", "");
    init.pass();
    let text = reload(&mut init, "");
    assert!(text.starts_with("error ") && text.ends_with("; the services stay as they are"), "{text}");
    assert_eq!(init.entries.iter().filter(|e| e.state == State::Running).count(), 3);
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
    // The first line is what clients know, and the note comes after it.
    let text = lines(&stop).unwrap();
    assert!(text[0] == "ok disabled web" && text[1].starts_with("done, but not recorded: ") && text.len() == 2, "{text:?}");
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
    let table = TABLE.replace("/bin/getty\nneeds = network-up", "/bin/getty\nneeds = cron\n[cron]\ncommand = /usr/sbin/cron");
    for (unreadable, disabled) in [(false, true), (true, true), (false, false), (true, false)] {
        let mut init = system_of("rescue", if disabled { "getty-console\n" } else { "" }, &table);
        let runs = if disabled { State::Stopped } else { State::Running };
        assert_eq!(init.state("getty-console"), Some(runs));
        if unreadable { std::fs::remove_file(root().join("etc/breenix/services")).unwrap(); }
        let rescue = ask("runlevel S");
        init.pass();
        assert_eq!(answer(&rescue).unwrap(), "ok runlevel S accepted");
        assert_eq!((init.state("getty-console"), init.state("sshd")), (Some(State::Running), Some(State::Stopping)));
        // Whoever logs out gets a login again, and what it needs otherwise is gone.
        init.end("cron");
        started();
        init.end("getty-console");
        NOW.fetch_add(services::MAX_DELAY_MS, Ordering::Relaxed);
        init.pass();
        assert_eq!((init.state("getty-console"), started()), (Some(State::Running), vec!["/bin/getty".to_string()]));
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
