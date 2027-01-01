//! The units of systemd's files beside the services of init's own table (`init_services`).
//!
//! `breenix_units` decides: which units there are, what starts and stops when, and what a request means. This file is
//! what it decides about: processes, sockets, clocks, logs, and the table, whose services are units too. units-files(5)
//! says what a unit file can ask for here, and units-control(7) how to ask init about units.
//!
//! init never waits for a unit. A new process does the slow parts of its start itself (`init_unit_child`). Requests
//! that read or write files have a process of their own, which ends after `WORK_SECONDS`, and so has each look at the
//! folders of unit files (`Look`). What a service gets of init's is nothing from which init itself takes connections,
//! and init sees to it before each of those calls that it cannot wait. Whatever a process, a message, or a request can make init
//! keep has a limit. The first look at the unit files begins after the table's services had their first start.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::rc::Rc;

use breenix_units::load::{self, Found, Loader, ANSWER};
use breenix_units::manager::{Connection as Taken, Exit, Kind, Launch, Level, Machine, Manager, Mode, Table};
use breenix_units::request::{self, Request, Task, LINE};
use breenix_units::unit::{Address, Condition, Listen, Socket, Stream};
use bu_glob::{Charset, Pattern};
use bu_time::Zone;
use bu_unit::Name;
use libbreenix::io::{self, poll_events::POLLIN, PollFd};
use libbreenix::process::{self, ForkResult};
use libbreenix::service_logs::{Lines, Log};
use libbreenix::signal;

use super::child::{self, call, text};
use super::folder::Place;
use super::{Connection, Scope, State, Supervisor, REQUESTS, REQUEST_MS, STATE_RETRY_MS};

/// Where init answers systemctl(1), and where services send what sd_notify(3) has for them.
const CONTROL: &str = "/run/breenix/units.sock";
const NOTIFY: &str = "/run/breenix/notify";
/// The time stamps of `Persistent=` timers.
const STAMPS: &str = "/var/lib/systemd/timers";
/// So many questions of ordinary users have a process at once. The next ones wait their turn for so long.
const QUESTIONS: usize = 8;
const TURN_MS: u64 = 10_000;
/// So long a process that answers a request may live, with one that takes the answer slowly.
const WORK_SECONDS: u64 = 30;
/// So long init waits for the first look at the unit files, and for each later one.
const FIRST_MS: u64 = 5_000;
const LATER_MS: u64 = 30_000;
/// So many times one pass looks for connections. Each time it takes one from each socket.
const ACCEPTS: usize = 16;
/// It ends with this status when init has to read its unit files again.
const CHANGED: i32 = 10;
/// So long units may take to stop before a shutdown goes on without them.
const STOP_MS: u64 = 120_000;
/// So many messages are read in one pass, and so many bytes of each.
const MESSAGES: usize = 256;
const MESSAGE: usize = 8192;
/// What a new process may say about its start.
const REPORT: usize = 65_536;
/// So many outputs of one unit are read at once. All units together have half of init's descriptors, up to `OUTPUTS`.
const READERS: usize = 16;
const OUTPUTS: usize = 2048;
/// So many questions to the table can wait for their answers.
const ASKED: usize = 256;
/// The logs of units that do nothing are forgotten when there are more than these.
const LOGS: usize = 256;
/// So long a service of the table can be waited for that has not started yet.
const COMING_MS: u64 = 90_000;
/// The time zone can become another one while the machine runs.
const ZONE_MS: u64 = 60_000;
/// A look at a file of a mounted share may take so long. One that did not answer is left alone for a while.
const LOOK_MS: u64 = 2_000;
const SILENT_MS: u64 = 30_000;

/// Names that programs know a service of the table by. The first one that the table has is the service.
const SAME: [&[&str]; 6] = [
    &["sshd", "ssh"], &["crond", "cron"], &["syslogd", "syslog", "rsyslog", "inetutils-syslogd"],
    &["ntpd", "ntp", "ntpsec", "chrony", "chronyd", "systemd-timesyncd"], &["bdm", "display-manager"], &["teapot", "nginx"],
];

/// A process that has not begun its program yet.
struct Launched {
    pid: i32,
    unit: String,
    reader: std::fs::File,
    report: Vec<u8>,
}

/// The output of a process of a unit.
struct Output {
    unit: String,
    reader: std::fs::File,
    stream: &'static str,
    lines: Lines,
    log: String,
    console: bool,
}

/// A process that answers a request.
struct Worker {
    pid: i32,
    root: bool,
    /// Kept when init itself has to say the last line.
    stream: Option<UnixStream>,
}

/// Somebody who waits for the end of jobs.
struct Waiting {
    number: u32,
    stream: UnixStream,
    head: String,
}

/// A process that reads all unit files, and what goes on after it.
struct Look {
    pid: i32,
    reader: std::fs::File,
    bytes: Vec<u8>,
    until_ms: u64,
    after: Vec<After>,
}

/// What waits for a look at the unit files that begins after it was asked for.
enum After {
    /// Go by them from now on. This one hears of it with this line, after what a worker has said.
    Reload(UnixStream, &'static str),
    /// A request of root's with names that had no file before.
    Begin(Request, UnixStream, Vec<String>),
}

/// All but the units themselves.
struct Side {
    listener: Option<UnixListener>,
    socket: (u64, u64),
    listen_again_ms: u64,
    connections: Vec<Connection>,
    workers: Vec<Worker>,
    waiting: Vec<Waiting>,
    /// There is one look at a time. What comes meanwhile needs the next one.
    look: Option<Look>,
    wanted: Vec<After>,
    launched: Vec<Launched>,
    outputs: Vec<Output>,
    most_outputs: usize,
    /// What the kernel said at the start of init about binds of files.
    binds: bool,
    logs: HashMap<String, Log>,
    notify: Option<OwnedFd>,
    /// Requests to the table that have no answer yet.
    asked: BTreeMap<u32, UnixStream>,
    last_asked: u32,
    zone: Rc<Zone>,
    zone_ms: u64,
    /// The level before rescue mode.
    level: u8,
    /// The mounts, by folder with their types, while a pass goes on.
    mounts: RefCell<Option<Rc<Vec<(String, String)>>>>,
    /// A share did not answer, and is not asked again before this.
    silent_share_ms: Cell<u64>,
    tags: HashMap<i32, u64>,
    removed: u32,
    /// This is a process that only answers, so it writes no log.
    silent: bool,
}

pub(super) struct Units {
    manager: Option<Manager>,
    side: Side,
    /// The first pass of the table is over.
    due: bool,
    rescue: bool,
    next_ms: Option<u64>,
}

impl Units {
    pub fn new() -> Self {
        let mut limit = [0u64; 2];
        // RLIMIT_NOFILE.
        let known = call("prlimit64", &[0, 7, 0, limit.as_mut_ptr() as u64]).is_ok();
        let side = Side {
            listener: None, socket: (0, 0), listen_again_ms: 0, connections: Vec::new(), workers: Vec::new(), waiting: Vec::new(),
            look: None, wanted: Vec::new(), launched: Vec::new(), outputs: Vec::new(),
            most_outputs: if known { (limit[0] / 2).min(OUTPUTS as u64) as usize } else { OUTPUTS / 4 }, binds: true,
            logs: HashMap::new(), notify: None, asked: BTreeMap::new(), last_asked: 0,
            zone: Rc::new(Zone::utc()), zone_ms: 0, level: b'3', mounts: RefCell::new(None), silent_share_ms: Cell::new(0), tags: HashMap::new(), removed: 0, silent: false,
        };
        Self { manager: None, side, due: false, rescue: false, next_ms: Some(0) }
    }

    /// The descriptors on which something for units comes in.
    pub fn readable(&self) -> impl Iterator<Item = i32> + '_ {
        let side = &self.side;
        side.listener.iter().map(|listener| listener.as_raw_fd())
            .chain(side.connections.iter().map(|connection| connection.stream.as_raw_fd()))
            .chain(side.notify.iter().map(|socket| socket.as_raw_fd()))
            .chain(side.look.iter().map(|look| look.reader.as_raw_fd()))
            .chain(side.launched.iter().map(|launched| launched.reader.as_raw_fd()))
            .chain(side.outputs.iter().map(|output| output.reader.as_raw_fd()))
            .chain(self.manager.iter().flat_map(Manager::listening))
    }

    /// When a pass has something to do that no event tells of, by the clock of `now_ms`.
    pub fn next_ms(&self) -> Option<u64> {
        self.next_ms
    }

    /// A unit starts or stops, which goes on with each process that ends, or the unit files are read.
    pub fn is_busy(&self) -> bool {
        self.side.look.is_some() || self.manager.as_ref().is_some_and(|manager| !manager.jobs.is_empty())
    }

    /// The machine slept for so many nanoseconds, by which the clock on the wall was set forward just now.
    pub fn slept(&mut self, span: u64) {
        if let Some(manager) = &mut self.manager { manager.slept(span / 1000); }
        // A time of the calendar can have come meanwhile.
        self.next_ms = Some(0);
    }

    /// One pass. Whether a shutdown can go on, as far as units go.
    pub fn pass(&mut self, init: &mut Supervisor) -> bool {
        let now = super::now_ms();
        self.side.mounts.take();
        self.side.tags.clear();
        let ended: Vec<(i32, i32)> = std::mem::take(&mut init.unit_ends);
        let shutdown = init.shutdown;
        // The table's services go first.
        if self.manager.is_none() && (shutdown.is_some() || !std::mem::replace(&mut self.due, true)) { return true; }
        self.side.listen(init, now);
        if self.manager.is_none() && self.side.look.is_none() {
            child::make_nothing();
            self.side.binds = child::has_binds();
            self.side.begin_look(init, now + FIRST_MS);
        }
        let mut looked = self.side.end_look(init, now);
        if self.manager.is_none() && looked.is_none() {
            // Requests wait in the socket.
            self.next_ms = self.side.look.as_ref().map(|look| look.until_ms);
            return true;
        }
        if now >= self.side.zone_ms {
            self.side.zone_ms = now + ZONE_MS;
            if let Ok(zone) = Zone::load(None) { self.side.zone = Rc::new(zone); }
        }
        let Units { manager, side, rescue, .. } = self;
        let mut h = Host { init, side };
        let manager = manager.get_or_insert_with(|| {
            let usual = if h.init.scope == Scope::Desktop { "graphical.target" } else { "multi-user.target" };
            let (found, _) = looked.take().unwrap_or_default();
            let mut manager = Manager::new(Loader::new(Path::new("/"), usual, found.unwrap_or_default()));
            manager.begin(&mut h);
            manager
        });
        // What a process said comes before its end.
        h.messages(manager);
        h.reports(manager);
        h.drain();
        for (pid, status) in ended { h.end(manager, pid, status); }
        if let Some((found, after)) = looked { h.go_on(manager, found, after); }

        let stopped = match shutdown {
            None => {
                if manager.stopping { manager.resume(&mut h); }
                h.follow_level(manager, rescue);
                h.triggers(manager);
                manager.pass(&mut h);
                // One of them can have asked for a shutdown just now, and no unit has stopped yet.
                h.init.shutdown.is_none()
            }
            Some((_, 0, since)) => {
                if !manager.stopping { manager.stop_all(&mut h); }
                manager.pass(&mut h);
                let late = now >= since + STOP_MS;
                if late && !manager.all_stopped() && !manager.jobs.is_empty() {
                    let names: Vec<&str> = manager.jobs.values().map(|job| job.unit.as_str()).collect();
                    h.init.notices.alert(&format!("[shutdown] going on without the end of {}", names.join(", ")));
                    for number in manager.jobs.keys().copied().collect::<Vec<_>>() { manager.cancel(&mut h, number); }
                }
                late || manager.all_stopped()
            }
            Some(_) => true,
        };
        if h.serve(manager, now) && shutdown.is_none() { manager.pass(&mut h); }
        h.answer(manager);
        let goes_on = shutdown.is_none_or(|(_, phase, _)| phase == 0);
        if goes_on && h.side.look.is_none() && !h.side.wanted.is_empty() { h.side.begin_look(h.init, now + LATER_MS); }

        let soon = h.side.logs.values().any(Log::waits);
        let units = if shutdown.is_some_and(|(_, phase, _)| phase > 0) { None } else { manager.next(&h).map(|at| at.div_ceil(1000)) };
        let lines = self.side.connections.iter().map(until).min();
        let look = self.side.look.as_ref().map(|look| look.until_ms);
        self.next_ms = [units, lines, look, soon.then_some(0), self.side.listener.is_none().then_some(self.side.listen_again_ms)].into_iter().flatten().min();
        stopped
    }
}

impl Side {
    /// Have another process read all unit files, for what waits in `wanted`.
    fn begin_look(&mut self, init: &mut Supervisor, until_ms: u64) {
        let begun = pipe().and_then(|(reader, tell)| match process::fork() {
            Ok(ForkResult::Child) => {
                helper(WORK_SECONDS);
                let tell = only(tell.as_raw_fd());
                // Nobody hears of it if init has given up on this look.
                let _ = std::io::Write::write_all(&mut { tell }, &load::answer(load::look(Path::new("/"))));
                process::exit(0)
            }
            Ok(ForkResult::Parent(pid)) => Ok((pid.raw() as i32, reader)),
            Err(why) => Err(format!("fork: {why:?}")),
        });
        let after = std::mem::take(&mut self.wanted);
        self.look = match begun {
            Ok((pid, reader)) => Some(Look { pid, reader, bytes: Vec::new(), until_ms, after }),
            Err(why) => {
                init.notices.say(&format!("[init] unit files: {why}"));
                // The end of this file is that of a look without a result.
                std::fs::File::open("/dev/null").ok().map(|reader| Look { pid: 0, reader, bytes: Vec::new(), until_ms, after })
            }
        };
    }

    /// What a look has found, once it is over, and what goes on now. Without a result init keeps what it had.
    fn end_look(&mut self, init: &mut Supervisor, now: u64) -> Option<(Option<Found>, Vec<After>)> {
        let look = self.look.as_mut()?;
        let mut bytes = vec![0u8; 65_536];
        let open = loop {
            // It keeps to this limit itself. init does not count on that.
            if look.bytes.len() > ANSWER { break true; }
            match look.reader.read(&mut bytes) {
                Ok(0) => break false,
                Ok(n) => look.bytes.extend_from_slice(&bytes[..n]),
                Err(why) if why.kind() == ErrorKind::Interrupted => {}
                Err(why) => break why.kind() == ErrorKind::WouldBlock,
            }
        };
        let large = look.bytes.len() > ANSWER;
        if open && !large && now < look.until_ms { return None; }
        let Look { pid, bytes, after, .. } = self.look.take()?;
        // It has not ended, so that no other process has its number.
        if open { let _ = signal::kill(pid, 9); }
        let found = if large { Err(format!("they are more than {ANSWER} bytes together")) }
            else if open { Err("it took too long".into()) }
            else { Found::from_bytes(&bytes) };
        if let Err(why) = &found { init.notices.say(&format!("[init] the unit files could not be read: {why}; going on without them")); }
        Some((found.ok(), after))
    }

    /// Whether a path is on a mounted share, which may be slow or gone.
    fn is_shared(&self, path: impl AsRef<Path>) -> bool {
        self.mounts().iter().any(|(point, kind)| kind == "ufs" && path.as_ref().starts_with(point))
    }

    fn mounts(&self) -> Rc<Vec<(String, String)>> {
        self.mounts.borrow_mut().get_or_insert_with(|| {
            let table = std::fs::read("/proc/self/mounts").unwrap_or_default();
            let table = String::from_utf8_lossy(&table).into_owned();
            Rc::new(table.lines().filter_map(|line| {
                let mut words = line.split(' ').skip(1);
                let point = words.next()?.replace("\\040", " ").replace("\\011", "\t").replace("\\012", "\n").replace("\\134", "\\");
                Some((point, words.next()?.to_string()))
            }).collect())
        }).clone()
    }

    /// Read the outputs of a new process of `unit`. A unit that has too many, or the one with the most when all have
    /// too many, loses the oldest.
    fn read_from(&mut self, init: &mut Supervisor, unit: &str, outputs: Vec<Output>) {
        self.outputs.extend(outputs);
        let count = |all: &[Output], unit: &str| all.iter().filter(|output| output.unit == unit).count();
        loop {
            let full = if count(&self.outputs, unit) > READERS {
                unit.to_string()
            } else if self.outputs.len() > self.most_outputs {
                let mut counts: HashMap<&str, usize> = HashMap::new();
                for output in &self.outputs { *counts.entry(&output.unit).or_default() += 1; }
                let Some((unit, _)) = counts.into_iter().max_by_key(|(_, count)| *count) else { return };
                unit.to_string()
            } else {
                return;
            };
            let Some(at) = self.outputs.iter().position(|output| output.unit == full) else { return };
            let mut oldest = self.outputs.remove(at);
            let line = format!("[init] {full}: too many of its processes write to the log; the oldest {} is closed", oldest.stream);
            init.notices.say(&line);
            if let Some(log) = self.logs.get_mut(&oldest.log) {
                oldest.lines.finish(oldest.stream, log);
                log.record(format!("{line}\n").as_bytes());
            }
        }
    }

    /// Have the control socket under its name.
    fn listen(&mut self, init: &mut Supervisor, now: u64) {
        let named = std::fs::symlink_metadata(CONTROL).is_ok_and(|file| (file.dev(), file.ino()) == self.socket);
        if self.listener.is_some() && named || now < self.listen_again_ms { return; }
        self.listen_again_ms = now + STATE_RETRY_MS;
        let open = || -> std::io::Result<(UnixListener, (u64, u64))> {
            let _ = std::fs::remove_file(CONTROL);
            let listener = UnixListener::bind(CONTROL)?;
            // Anybody may ask. What a request may do goes by who sends it.
            std::fs::set_permissions(CONTROL, std::fs::Permissions::from_mode(0o666))?;
            listener.set_nonblocking(true)?;
            let file = std::fs::symlink_metadata(CONTROL)?;
            Ok((listener, (file.dev(), file.ino())))
        };
        match open() {
            Ok((listener, socket)) => (self.listener, self.socket) = (Some(listener), socket),
            Err(why) => init.notices.keep(&format!("[init] {CONTROL}: {why}; trying again")),
        }
    }

    /// The socket for messages of services, which is there from the first service on that can send one.
    fn open_notify(&mut self) -> std::io::Result<()> {
        if self.notify.is_some() && Path::new(NOTIFY).exists() { return Ok(()); }
        let _ = std::fs::remove_file(NOTIFY);
        let socket = new_socket(1, 2)?;
        option(&socket, 1, 16, 1)?;
        bind(&socket, &unix_address(NOTIFY.as_bytes())?)?;
        std::fs::set_permissions(NOTIFY, std::fs::Permissions::from_mode(0o666))?;
        self.notify = Some(socket);
        Ok(())
    }
}

/// The table and everything around the units, while a pass goes on.
struct Host<'a> {
    init: &'a mut Supervisor,
    side: &'a mut Side,
}

/// How long a connection may wait: first for its line, and then for a process that answers.
fn until(connection: &Connection) -> u64 {
    connection.opened_ms + if connection.line.contains(&b'\n') { TURN_MS } else { REQUEST_MS }
}

/// The name of the log of a unit. The instances for connections have one together.
fn log_name(unit: &str) -> String {
    let stem = unit.strip_suffix(".service").unwrap_or(unit);
    let shared = stem.split_once('@').filter(|(_, instance)| {
        instance.split_once('-').is_some_and(|(count, _)| !count.is_empty() && count.bytes().all(|b| b.is_ascii_digit()))
    });
    shared.map_or_else(|| stem.to_string(), |(name, _)| format!("{name}@"))
}

/// A log's name as a file. A program can write a file of its own where the log of its unit would be.
fn log_file(name: &str) -> String {
    let mut begin = [0u8; 14];
    let file = std::fs::File::open(format!("/var/log/{name}.log"));
    let strange = file.is_ok_and(|mut file| file.read(&mut begin).is_ok_and(|n| n > 0 && !begin[..n].starts_with(b"BREENIX-LOG 1 ")));
    if strange || ["init", "auth", "kernel", "console_login"].contains(&name) { format!("{name}.service") } else { name.into() }
}

fn exit_of(status: i32) -> Exit {
    if process::wifsignaled(status) { Exit::Signal(process::wtermsig(status)) } else { Exit::Code(process::wexitstatus(status)) }
}

impl Host<'_> {
    // What comes in

    /// Messages of sd_notify(3). Descriptors that come with them have no use here and are closed.
    fn messages(&mut self, manager: &mut Manager) {
        let Some(socket) = self.side.notify.as_ref().map(AsRawFd::as_raw_fd) else { return };
        let mut bytes = vec![0u8; MESSAGE];
        for _ in 0..MESSAGES {
            let Some((length, sender)) = receive(socket, &mut bytes) else { return };
            if let Some(sender) = sender { manager.notified(self, sender, &String::from_utf8_lossy(&bytes[..length])); }
        }
    }

    /// What new processes say about their start.
    fn reports(&mut self, manager: &mut Manager) {
        let mut index = 0;
        while index < self.side.launched.len() {
            let launched = &mut self.side.launched[index];
            let mut bytes = [0u8; 1024];
            let open = loop {
                match launched.reader.read(&mut bytes) {
                    Ok(0) => break false,
                    Ok(n) => if launched.report.len() < REPORT { launched.report.extend_from_slice(&bytes[..n]); },
                    Err(why) if why.kind() == ErrorKind::Interrupted => {}
                    Err(why) => break why.kind() == ErrorKind::WouldBlock,
                }
            };
            if open { index += 1; continue; }
            let Launched { pid, unit, report, .. } = self.side.launched.swap_remove(index);
            let mut started = true;
            for line in String::from_utf8_lossy(&report).lines() {
                let Some((kind, words)) = line.split_once(' ') else { continue };
                match kind {
                    "N" => {
                        let Some(unit) = manager.units.get_mut(&unit).filter(|unit| !unit.not_held.iter().any(|known| known == words)) else { continue };
                        unit.not_held.push(words.into());
                        let name = unit.def.name.to_string();
                        self.log(&name, &format!("{name}: not in force here: {words}"));
                    }
                    kind => {
                        started &= kind != "F";
                        self.log(&unit, &format!("{unit}: {words}"));
                    }
                }
            }
            manager.executed(self, pid, started);
        }
    }

    /// A process has ended that is no main process of the table.
    fn end(&mut self, manager: &mut Manager, pid: i32, status: i32) {
        let Some(at) = self.side.workers.iter().position(|worker| worker.pid == pid) else {
            manager.ended(self, pid, exit_of(status));
            return;
        };
        let worker = self.side.workers.swap_remove(at);
        let Some(stream) = worker.stream else { return };
        let last = match exit_of(status) {
            Exit::Code(0) => return,
            Exit::Code(CHANGED) => "ok\n",
            _ => "error the change took too long or failed, and part of it may be done\n",
        };
        // The worker shared its state with this descriptor.
        if stream.set_nonblocking(true).is_ok() { self.side.wanted.push(After::Reload(stream, last)); }
    }

    /// Do what waited for a look at the unit files.
    fn go_on(&mut self, manager: &mut Manager, found: Option<Found>, after: Vec<After>) {
        let is_found = found.is_some();
        if let Some(found) = found {
            if after.iter().any(|after| matches!(after, After::Reload(..))) {
                manager.reload(self, found);
            } else {
                let names: Vec<String> = after.iter().flat_map(|after| match after { After::Begin(_, _, names) => &names[..], After::Reload(..) => &[] }).cloned().collect();
                manager.find(self, found, &names);
            }
        }
        for after in after {
            match after {
                After::Reload(mut stream, last) => {
                    let last = if is_found { last } else { "error the unit files could not be read, and init goes by what it read before\n" };
                    let _ = stream.write_all(last.as_bytes());
                }
                After::Begin(_, mut stream, _) if self.init.shutdown.is_some() => { let _ = stream.write_all(b"error shutdown is in progress\n"); }
                After::Begin(asked, stream, _) => self.begin(manager, asked, stream, true),
            }
        }
    }

    /// Put what units write into their logs.
    fn drain(&mut self) {
        for log in self.side.logs.values_mut() { log.retry(); }
        let logs = &mut self.side.logs;
        self.side.outputs.retain_mut(|output| {
            let Some(log) = logs.get_mut(&output.log) else { return false };
            let mut bytes = [0u8; 4096];
            for _ in 0..16 {
                if log.is_held() { return true; }
                match output.reader.read(&mut bytes) {
                    Ok(0) => { output.lines.finish(output.stream, log); return false; }
                    Ok(n) => output.lines.feed_observed(&bytes[..n], output.stream, log, |line| {
                        if output.console { to_console(line); }
                    }),
                    Err(why) if why.kind() == ErrorKind::Interrupted => {}
                    Err(why) => return why.kind() == ErrorKind::WouldBlock,
                }
            }
            true
        });
        if self.side.logs.len() > LOGS {
            let used: HashSet<&String> = self.side.outputs.iter().map(|output| &output.log).collect();
            self.side.logs.retain(|name, log| used.contains(name) || log.waits());
        }
    }

    /// Connections and messages for socket units.
    fn triggers(&mut self, manager: &mut Manager) {
        for _ in 0..ACCEPTS {
            let mut all: Vec<PollFd> = manager.listening().map(|fd| PollFd { fd, events: POLLIN, revents: 0 }).collect();
            if all.is_empty() || !matches!(io::poll(&mut all, 0), Ok(1..)) { return; }
            for ready in all.iter().filter(|ready| ready.revents != 0) { manager.incoming(self, ready.fd); }
        }
    }

    /// `telinit` can begin and end rescue mode too.
    fn follow_level(&mut self, manager: &mut Manager, rescue: &mut bool) {
        let now = self.init.level == b'S';
        if !now { self.side.level = self.init.level; }
        if std::mem::replace(rescue, now) == now { return; }
        let up = manager.unit("rescue.target").is_some_and(|unit| !unit.active.is_down() || unit.job.is_some());
        if now != up {
            let target = if now { "rescue.target" } else { "default.target" };
            manager.request(self, &[(target.into(), Kind::Start)], Mode::Isolate);
        }
    }

    // Requests

    /// Take requests and begin them. True if one of them may have changed something.
    fn serve(&mut self, manager: &mut Manager, now: u64) -> bool {
        // Who does not wait any more needs no answer.
        self.side.waiting.retain_mut(|waiting| {
            let gone = matches!(waiting.stream.read(&mut [0u8; 16]), Ok(0));
            if gone { manager.drop_request(waiting.number); }
            !gone
        });
        let count = |side: &Side, root: bool| {
            let later = || side.waiting.len() + side.wanted.len() + side.look.as_ref().map_or(0, |look| look.after.len());
            side.connections.iter().filter(|connection| (connection.uid == 0) == root).count() + if root { later() } else { 0 }
        };
        if let (Some(listener), Ok(_spare)) = (self.side.listener.take(), super::spare_descriptors()) {
            for _ in 0..REQUESTS {
                let Ok((mut stream, _)) = listener.accept() else { break };
                if stream.set_nonblocking(true).is_err() { continue; }
                let Some(uid) = super::peer_uid(&stream) else { continue };
                if count(self.side, uid == 0) >= REQUESTS {
                    let _ = stream.write_all(b"error init is busy with other requests; ask again in a moment\n");
                    continue;
                }
                self.side.connections.push(Connection { stream, uid, opened_ms: now, line: Vec::new() });
            }
            self.side.listener = Some(listener);
        }
        let mut changed = false;
        let mut index = 0;
        while index < self.side.connections.len() {
            let busy = [false, true].map(|root| self.side.workers.iter().filter(|worker| worker.root == root).count() >= if root { REQUESTS } else { QUESTIONS });
            let connection = &mut self.side.connections[index];
            let mut buffer = [0u8; 512];
            let mut closed = false;
            while connection.line.len() <= LINE && !closed {
                match connection.stream.read(&mut buffer) {
                    Ok(0) => closed = true,
                    Ok(n) => connection.line.extend_from_slice(&buffer[..n]),
                    Err(why) if why.kind() == ErrorKind::Interrupted => {}
                    Err(why) => { closed = why.kind() != ErrorKind::WouldBlock; break; }
                }
            }
            let end = connection.line.iter().position(|byte| *byte == b'\n').filter(|end| *end < LINE);
            let waits = if end.is_some() { busy[usize::from(connection.uid == 0)] } else { connection.line.len() <= LINE };
            if waits && !closed && now < until(connection) { index += 1; continue; }
            let Connection { mut stream, uid, line, .. } = self.side.connections.swap_remove(index);
            if waits && end.is_some() {
                let _ = stream.write_all(b"error init is busy with other requests; ask again in a moment\n");
                continue;
            }
            let Some(end) = end else {
                let _ = stream.write_all(b"error no request line\n");
                continue;
            };
            let line = String::from_utf8_lossy(&line[..end]).into_owned();
            match Request::parse(&line) {
                Err(why) => { let _ = stream.write_all(format!("error {why}\n").as_bytes()); }
                Ok(asked) if uid != 0 && !asked.is_question() => { let _ = stream.write_all(b"error permission denied: only root changes units\n"); }
                Ok(asked) if self.init.shutdown.is_some() && !asked.is_question() => { let _ = stream.write_all(b"error shutdown is in progress\n"); }
                Ok(asked) => {
                    changed |= !asked.is_question();
                    let unknown = asked.unknown(manager, self);
                    if unknown.is_empty() { self.begin(manager, asked, stream, uid == 0); }
                    else { self.side.wanted.push(After::Begin(asked, stream, unknown)); }
                }
            }
        }
        changed
    }

    fn begin(&mut self, manager: &mut Manager, asked: Request, mut stream: UnixStream, root: bool) {
        match request::begin(manager, self, asked) {
            Task::Told(answer) => { let _ = stream.write_all(answer.as_bytes()); }
            Task::Jobs(number, head) => self.side.waiting.push(Waiting { number, stream, head }),
            Task::Reload => self.side.wanted.push(After::Reload(stream, "ok\n")),
            Task::Work(head, asked) => match process::fork() {
                Ok(ForkResult::Child) => self.work(manager, &asked, root, &head, stream),
                Ok(ForkResult::Parent(pid)) => {
                    let stream = Some(stream).filter(|_| !asked.is_question());
                    self.side.workers.push(Worker { pid: pid.raw() as i32, root, stream });
                }
                Err(why) => { let _ = stream.write_all(format!("error init cannot start a process: {why:?}\n").as_bytes()); }
            },
        }
    }

    /// Answer in a process of its own.
    fn work(&mut self, manager: &mut Manager, asked: &Request, root: bool, head: &str, stream: UnixStream) -> ! {
        helper(WORK_SECONDS);
        // Nothing of init's stays open here because somebody reads slowly.
        let mut out = std::io::BufWriter::new(only(stream.as_raw_fd()));
        self.side.silent = true;
        let version = format!("Breenix {}", kernel_release());
        let result = out.write_all(head.as_bytes()).and_then(|()| request::work(manager, self, asked, root, &version, &mut out));
        let changed = result.is_ok_and(|changed| changed) | matches!(asked, Request::Files { .. });
        let _ = out.flush();
        process::exit(if changed { CHANGED } else { 0 })
    }

    /// Tell those whose jobs are over.
    fn answer(&mut self, manager: &mut Manager) {
        for (number, lines) in std::mem::take(&mut manager.finished) {
            let Some(at) = self.side.waiting.iter().position(|waiting| waiting.number == number) else { continue };
            let Waiting { mut stream, head, .. } = self.side.waiting.swap_remove(at);
            let lines: String = lines.iter().map(|line| format!("{line}\n")).collect();
            let _ = stream.write_all(format!("{head}{lines}ok\n").as_bytes());
        }
    }

    // Files


    /// Ask something about a path. A share can be slow or gone, so that another process asks there.
    fn look(&self, path: &str, ask: &dyn Fn() -> bool) -> bool {
        if !self.side.is_shared(path) { return ask(); }
        if super::now_ms() < self.side.silent_share_ms.get() { return false; }
        let Ok((read, write)) = io::pipe2(io::status_flags::O_CLOEXEC) else { return false };
        let (read, write) = (libbreenix::types::OwnedFd::new(read), libbreenix::types::OwnedFd::new(write));
        match process::fork() {
            Ok(ForkResult::Child) => {
                helper(WORK_SECONDS);
                if ask() { let _ = io::write(write.fd(), b"y"); }
                process::exit(0)
            }
            Ok(ForkResult::Parent(_)) => {
                drop(write);
                // The end of the other process ends the wait too, with nothing to read.
                let mut all = [PollFd::new(read.fd(), POLLIN)];
                let end = super::now_ms() + LOOK_MS;
                let answered = loop {
                    let left = end.saturating_sub(super::now_ms());
                    match io::poll(&mut all, left as i32) {
                        Ok(1..) => break true,
                        _ if left == 0 => break false,
                        _ => {}
                    }
                };
                if !answered { self.side.silent_share_ms.set(super::now_ms() + SILENT_MS); }
                answered && matches!(io::read(read.fd(), &mut [0u8; 1]), Ok(1))
            }
            Err(_) => false,
        }
    }

    fn tag(&mut self, pid: i32) -> u64 {
        *self.side.tags.entry(pid).or_insert_with(|| tag_of(pid))
    }

    fn check(&self, kind: &str, value: &str) -> bool {
        let look = |ask: &dyn Fn(&Path) -> bool| self.look(value, &|| ask(Path::new(value)));
        match kind {
            "PathExists" => look(&Path::exists),
            "PathExistsGlob" => self.look(value, &|| any_path(value)),
            "PathIsDirectory" => look(&Path::is_dir),
            "PathIsSymbolicLink" => look(&Path::is_symlink),
            "PathIsMountPoint" => self.side.mounts().iter().any(|(point, _)| point == value),
            "PathIsReadWrite" => look(&|path| path.exists() && !read_only(path)),
            "DirectoryNotEmpty" => look(&|path| std::fs::read_dir(path).is_ok_and(|mut all| all.next().is_some())),
            "FileNotEmpty" => look(&|path| std::fs::metadata(path).is_ok_and(|file| file.is_file() && file.len() > 0)),
            "FileIsExecutable" => look(&|path| std::fs::metadata(path).is_ok_and(|file| file.is_file() && file.mode() & 0o111 != 0)),
            // The one who asks is init.
            "User" => ["root", "0", "@system"].contains(&value),
            "Group" => ["root", "0"].contains(&value),
            "Host" => matches(value, &hostname()) || value == machine_id(),
            "KernelCommandLine" => first_line("/proc/cmdline").split_ascii_whitespace()
                .any(|word| word == value || !value.contains('=') && word.split('=').next() == Some(value)),
            "KernelVersion" => value.split_ascii_whitespace().all(|value| {
                let release = kernel_release();
                match operator(value) { ("", glob) => matches(glob, &release), (op, wanted) => holds(op, versions(&release, wanted)) }
            }),
            "Architecture" => value == "native" || value == ARCHITECTURE,
            // The machine that init is on tells nothing of another one below it.
            "Virtualization" => ["no", "false", "0"].contains(&value),
            "ACPower" => breenix_units::unit::truth(value) == Some(true),
            "FirstBoot" => breenix_units::unit::truth(value) == Some(false),
            "Environment" => match value.split_once('=') {
                Some((name, value)) => std::env::var(name).is_ok_and(|there| there == value),
                None => std::env::var(value).is_ok(),
            },
            "Capability" => true,
            "Memory" => compared(value, memory()),
            "CPUs" => compared(value, std::thread::available_parallelism().map_or(1, |count| count.get() as u64)),
            "OSRelease" => value.split_ascii_whitespace().all(|value| {
                let Some(at) = value.find(['=', '<', '>', '!']) else { return false };
                let (op, wanted) = operator(&value[at..]);
                let there = release_word(&value[..at]);
                if op.contains(['<', '>']) { holds(op, versions(&there, wanted)) } else { (there == wanted.trim_matches('"')) != (op == "!=") }
            }),
            // Nothing here measures a pressure that could be too high.
            "MemoryPressure" | "CPUPressure" | "IOPressure" => true,
            _ => false,
        }
    }
}

/// `value` after its operator, which can be missing.
fn operator(value: &str) -> (&str, &str) {
    let end = value.find(|c| !"<>=!".contains(c)).unwrap_or(value.len());
    value.split_at(end)
}

fn holds(op: &str, order: std::cmp::Ordering) -> bool {
    match op { "<" => order.is_lt(), "<=" => order.is_le(), ">" => order.is_gt(), ">=" => order.is_ge(), "!=" | "<>" => order.is_ne(), _ => order.is_eq() }
}

/// A number after its operator, of which none is the same as `>=`.
fn compared(value: &str, there: u64) -> bool {
    let (op, wanted) = operator(value);
    let digits = wanted.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let shift = match &wanted[digits.len()..] { "" | "B" => 0, "K" => 10, "M" => 20, "G" => 30, "T" => 40, _ => return false };
    let Some(wanted) = digits.trim().parse::<u64>().ok().and_then(|n| n.checked_mul(1 << shift)) else { return false };
    holds(if op.is_empty() { ">=" } else { op }, there.cmp(&wanted))
}

/// Two versions, number by number.
fn versions(a: &str, b: &str) -> std::cmp::Ordering {
    let numbers = |text: &str| text.split(|c: char| !c.is_ascii_digit()).map_while(|part| part.parse::<u64>().ok()).collect::<Vec<_>>();
    numbers(a).cmp(&numbers(b))
}

fn matches(pattern: &str, text: &str) -> bool {
    Pattern::plain(pattern.as_bytes(), Charset::Utf8).matches(text.as_bytes())
}

/// Whether a path is there that fits the pattern.
fn any_path(pattern: &str) -> bool {
    let mut found = vec![std::path::PathBuf::from("/")];
    for part in pattern.split('/').filter(|part| !part.is_empty()) {
        found = found.into_iter().flat_map(|folder| {
            if !part.contains(['*', '?', '[']) { return vec![folder.join(part)]; }
            let names = std::fs::read_dir(&folder).into_iter().flatten().flatten().map(|entry| entry.file_name());
            names.filter(|name| name.to_str().is_some_and(|name| (part.starts_with('.') || !name.starts_with('.')) && matches(part, name))).map(|name| folder.join(name)).collect()
        }).filter(|path| path.symlink_metadata().is_ok()).take(4096).collect();
    }
    !found.is_empty()
}

#[cfg(target_arch = "aarch64")]
const ARCHITECTURE: &str = "arm64";
#[cfg(target_arch = "x86_64")]
const ARCHITECTURE: &str = "x86-64";

fn read_only(path: &Path) -> bool {
    let Some(name) = path.to_str().and_then(|path| text(path).ok()) else { return true };
    // access(2) with W_OK: init may write everything but what is on such a mount.
    call("faccessat", &[-100i64 as u64, name.as_ptr() as u64, 2]).is_err()
}

fn first_line(path: &str) -> String {
    child::read_small(path).unwrap_or_default().lines().next().unwrap_or("").trim().to_string()
}
fn hostname() -> String { first_line("/proc/sys/kernel/hostname") }
fn machine_id() -> String { first_line("/etc/machine-id") }
fn kernel_release() -> String { first_line("/proc/sys/kernel/osrelease") }

fn memory() -> u64 {
    let line = first_line("/proc/meminfo");
    line.split_ascii_whitespace().nth(1).and_then(|kilobytes| kilobytes.parse::<u64>().ok()).unwrap_or(0) * 1024
}

fn release_word(key: &str) -> String {
    let text = child::read_small("/etc/os-release").or_else(|_| child::read_small("/usr/lib/os-release")).unwrap_or_default();
    text.lines().find_map(|line| line.split_once('=').filter(|(name, _)| *name == key)).map_or(String::new(), |(_, value)| value.trim_matches('"').into())
}

fn tag_of(pid: i32) -> u64 {
    let status = child::read_small(&format!("/proc/{pid}/status")).unwrap_or_default();
    status.lines().find_map(|line| line.strip_prefix("LoginTag:")).and_then(|tag| tag.trim().parse().ok()).unwrap_or(0)
}

/// A process of init's that is no program ends after `seconds`, whatever it waits for.
fn helper(seconds: u64) {
    super::default_signals();
    let timer = [0, 0, seconds, 0];
    let _ = call("setitimer", &[0, timer.as_ptr() as u64, 0]);
}

/// Keep only this descriptor and the first three, and have writes to it wait.
fn only(descriptor: i32) -> std::fs::File {
    if descriptor != 3 { let _ = call("dup3", &[descriptor as u64, 3, 0]); }
    let _ = call("close_range", &[4, u32::MAX.into(), 0]);
    let _ = call("fcntl", &[3, 4, 0]);
    // SAFETY: descriptor 3 is open, and whoever had it before never comes back here.
    unsafe { std::fs::File::from_raw_fd(3) }
}

/// Copy a line to the console, unless that would wait.
fn to_console(line: &[u8]) {
    let Ok(path) = text("/dev/console") else { return };
    if let Ok(console) = call("openat", &[-100i64 as u64, path.as_ptr() as u64, 0o2_004_401, 0]) {
        let line = [line, b"\n"].concat();
        let _ = call("write", &[console, line.as_ptr() as u64, line.len() as u64]);
        let _ = call("close", &[console]);
    }
}

/// Whether nobody but root can have put something else on the way to `path`. The last folder may be a service's.
fn is_fixed(path: &Path) -> bool {
    path.parent().into_iter().flat_map(Path::ancestors).skip(1).all(|folder| {
        folder.symlink_metadata().is_ok_and(|folder| folder.is_dir() && folder.uid() == 0)
    }) && path.parent().is_some_and(|folder| folder.symlink_metadata().is_ok_and(|folder| folder.is_dir()))
}

// Sockets

fn new_socket(family: u64, kind: u64) -> std::io::Result<OwnedFd> {
    let socket = call("socket", &[family, kind | 0o2_004_000, 0])?;
    // SAFETY: the call has just made this descriptor.
    Ok(unsafe { OwnedFd::from_raw_fd(socket as i32) })
}

fn option(socket: &OwnedFd, level: u64, name: u64, value: i32) -> std::io::Result<()> {
    call("setsockopt", &[socket.as_raw_fd() as u64, level, name, &raw const value as u64, 4]).map(|_| ())
}

fn unix_address(name: &[u8]) -> std::io::Result<Vec<u8>> {
    if name.len() > 107 { return Err(std::io::Error::other("the path is longer than 107 bytes")); }
    let end: &[u8] = if name.first() == Some(&0) { b"" } else { b"\0" };
    Ok([&1u16.to_ne_bytes(), name, end].concat())
}

fn net_address(ip: std::net::IpAddr, port: u16) -> Vec<u8> {
    match ip {
        std::net::IpAddr::V4(ip) => [&2u16.to_ne_bytes()[..], &port.to_be_bytes(), &ip.octets(), &[0; 8]].concat(),
        std::net::IpAddr::V6(ip) => [&10u16.to_ne_bytes()[..], &port.to_be_bytes(), &[0; 4], &ip.octets(), &[0; 4]].concat(),
    }
}

/// An internet address of the kernel's. One of IPv4 can come as one of IPv6.
fn shown_address(bytes: &[u8]) -> Option<std::net::SocketAddr> {
    let port = u16::from_be_bytes(bytes.get(2..4)?.try_into().ok()?);
    let ip = match u16::from_ne_bytes(bytes.get(..2)?.try_into().ok()?) {
        2 => std::net::IpAddr::from(<[u8; 4]>::try_from(bytes.get(4..8)?).ok()?),
        10 => std::net::Ipv6Addr::from(<[u8; 16]>::try_from(bytes.get(8..24)?).ok()?).to_canonical(),
        _ => return None,
    };
    Some(std::net::SocketAddr::new(ip, port))
}

fn bind(socket: &OwnedFd, address: &[u8]) -> std::io::Result<()> {
    call("bind", &[socket.as_raw_fd() as u64, address.as_ptr() as u64, address.len() as u64]).map(|_| ())
}

/// One message with the process that sent it.
fn receive(socket: i32, bytes: &mut [u8]) -> Option<(usize, Option<i32>)> {
    #[repr(C)]
    struct Message { name: u64, name_length: u64, parts: u64, count: u64, control: u64, control_length: u64, flags: u64 }
    let mut control = [0u64; 128];
    let part = [bytes.as_mut_ptr() as u64, bytes.len() as u64];
    let mut message = Message {
        name: 0, name_length: 0, parts: part.as_ptr() as u64, count: 1, control: control.as_mut_ptr() as u64, control_length: 1024, flags: 0,
    };
    // MSG_DONTWAIT and MSG_CMSG_CLOEXEC.
    let length = call("recvmsg", &[socket as u64, &raw mut message as u64, 0x4000_0040]).ok()? as usize;
    let control: Vec<u8> = control.iter().flat_map(|word| word.to_ne_bytes()).collect();
    let mut left = &control[..(message.control_length as usize).min(control.len())];
    let word = |bytes: &[u8]| bytes.try_into().map_or(0, i32::from_ne_bytes);
    let mut sender = None;
    while left.len() >= 16 {
        let size = left[..8].try_into().map_or(0, usize::from_ne_bytes);
        if size < 16 || size > left.len() { break; }
        let data = &left[16..size];
        match (word(&left[8..12]), word(&left[12..16])) {
            (1, 1) => for descriptor in data.chunks_exact(4) { let _ = call("close", &[word(descriptor) as u64]); },
            (1, 2) if data.len() >= 4 => sender = Some(word(&data[..4])),
            _ => {}
        }
        left = &left[size.next_multiple_of(8).min(left.len())..];
    }
    Some((length.min(bytes.len()), sender))
}

/// Make one socket or pipe of a socket unit.
fn listen_on(socket: &Socket, kind: Listen, address: &Address, is_shared: &dyn Fn(&Path) -> bool) -> Result<OwnedFd, String> {
    let owner = |name: &Option<String>, number: &dyn Fn(&str) -> Option<u32>| match name {
        None => Ok(None),
        Some(name) => number(name).map(Some).ok_or_else(|| format!("no account '{name}'")),
    };
    let account = |name: &str| child::account(name).ok();
    let uid = owner(&socket.user, &|name| account(name).map(|account| account.uid))?;
    let gid = owner(&socket.group, &child::group)?.or_else(|| account(socket.user.as_deref()?).map(|account| account.gid));
    let (uid, gid) = (uid.unwrap_or(0), gid.unwrap_or(0));
    let wrong = |why: std::io::Error| why.to_string();
    let place = match address { Address::Path(path) => Some(Place::find(path, Some(socket.folder_mode), is_shared).map_err(wrong)?), _ => None };
    if let (Some(place), Listen::Fifo) = (&place, kind) { return fifo(place, socket.mode, uid, gid).map_err(wrong); }
    let kind_number = match kind { Listen::Stream => 1, Listen::Datagram => 2, Listen::Packet => 5, Listen::Fifo => return Err("a FIFO needs a path".into()) };
    let made = match address {
        Address::Path(_) => {
            let Some(place) = place else { return Err("no path".into()) };
            let made = new_socket(1, kind_number).map_err(wrong)?;
            if socket.credentials { option(&made, 1, 16, 1).map_err(wrong)?; }
            place.remove();
            // The file has its mode from its first moment on.
            let old = call("umask", &[u64::from(!socket.mode & 0o777)]).map_err(wrong)?;
            let bound = unix_address(&place.path()).and_then(|address| bind(&made, &address));
            let _ = call("umask", &[old]);
            bound.map_err(wrong)?;
            if (uid, gid) != (0, 0) { place.give_socket(uid, gid).map_err(wrong)?; }
            made
        }
        Address::Abstract(name) => {
            let made = new_socket(1, kind_number).map_err(wrong)?;
            if socket.credentials { option(&made, 1, 16, 1).map_err(wrong)?; }
            bind(&made, &unix_address(&[b"\0", name.as_bytes()].concat()).map_err(wrong)?).map_err(wrong)?;
            made
        }
        Address::Net(ip, port) => {
            let any = ip.unwrap_or(std::net::Ipv6Addr::UNSPECIFIED.into());
            let (made, any) = match new_socket(if any.is_ipv6() { 10 } else { 2 }, kind_number) {
                // Every address without IPv6 is every address of IPv4.
                Err(why) if ip.is_none() && why.raw_os_error() == Some(97) => (new_socket(2, kind_number).map_err(wrong)?, std::net::Ipv4Addr::UNSPECIFIED.into()),
                made => (made.map_err(wrong)?, any),
            };
            option(&made, 1, 2, 1).map_err(wrong)?;
            if any.is_ipv6() && (ip.is_none() || socket.ipv6_only.is_some()) { option(&made, 41, 26, i32::from(socket.ipv6_only.unwrap_or(false))).map_err(wrong)?; }
            for (on, level, name) in [(socket.reuse_port, 1, 15), (socket.keep_alive, 1, 9), (socket.no_delay && kind == Listen::Stream, 6, 1)] {
                if on { option(&made, level, name, 1).map_err(wrong)?; }
            }
            bind(&made, &net_address(any, *port)).map_err(wrong)?;
            made
        }
    };
    if kind != Listen::Datagram { call("listen", &[made.as_raw_fd() as u64, socket.backlog.into()]).map_err(wrong)?; }
    Ok(made)
}

fn fifo(place: &Place, mode: u32, uid: u32, gid: u32) -> std::io::Result<OwnedFd> {
    let [folder, name] = place.at();
    let made = call("mknodat", &[folder, name, 0o010_600, 0]);
    let opened = call("openat", &[folder, name, 0o2_004_002 | u64::from(libbreenix::fs::O_NOFOLLOW), 0]);
    // SAFETY: the call has just made this descriptor.
    let fifo = unsafe { std::fs::File::from_raw_fd(opened? as i32) };
    let there = fifo.metadata()?;
    if !std::os::unix::fs::FileTypeExt::is_fifo(&there.file_type()) || made.is_err() && (there.uid(), there.gid(), there.mode() & 0o7777) != (uid, gid, mode) {
        return Err(std::io::Error::from_raw_os_error(17));
    }
    if made.is_ok() {
        std::os::unix::fs::fchown(&fifo, Some(uid), Some(gid))?;
        fifo.set_permissions(std::fs::Permissions::from_mode(mode))?;
    }
    Ok(fifo.into())
}

/// Two ends of a pipe: the first one waits for nothing, and neither is left to other programs.
fn pipe() -> Result<(std::fs::File, OwnedFd), String> {
    let (read, write) = io::pipe2(io::status_flags::O_CLOEXEC).map_err(|why| format!("a pipe: {why:?}"))?;
    // SAFETY: the call has just made these descriptors.
    let ends = unsafe { (std::fs::File::from_raw_fd(read.raw() as i32), OwnedFd::from_raw_fd(write.raw() as i32)) };
    call("fcntl", &[read.raw(), 4, 0o4_000]).map_err(|why| format!("a pipe: {why}"))?;
    Ok(ends)
}

impl Machine for Host<'_> {
    fn now(&self) -> u64 {
        libbreenix::time::now_monotonic().map_or(0, |now| (now.as_nanos() / 1000) as u64)
    }
    fn wall(&self) -> i64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.as_micros() as i64)
    }
    fn zone(&self) -> Rc<Zone> {
        self.side.zone.clone()
    }
    fn fact(&self, letter: char) -> String {
        match letter {
            'H' => hostname(),
            'l' => hostname().split('.').next().unwrap_or("").into(),
            'q' => hostname(),
            'm' => machine_id(),
            'b' => first_line("/proc/sys/kernel/random/boot_id").replace('-', ""),
            'v' => kernel_release(),
            'a' => ARCHITECTURE.into(),
            'o' => release_word("ID"),
            'w' => release_word("VERSION_ID"),
            'W' => release_word("VARIANT_ID"),
            'B' => release_word("BUILD_ID"),
            'M' => release_word("IMAGE_ID"),
            'A' => release_word("IMAGE_VERSION"),
            's' => "/bin/sh".into(),
            _ => String::new(),
        }
    }
    fn log(&mut self, unit: &str, text: &str) {
        if self.side.silent { return; }
        let text = format!("[init] {}", text.replace('\n', " "));
        self.init.notices.say(&text);
        if let Some(log) = self.side.logs.get_mut(&log_name(unit)) { log.record(format!("{text}\n").as_bytes()); }
    }
    fn holds(&mut self, condition: &Condition) -> bool {
        self.check(&condition.kind, &condition.value)
    }

    fn launch(&mut self, launch: Launch) -> Result<i32, String> {
        let exec = launch.exec;
        let name = log_name(launch.unit);
        let output = child::output(exec);
        let streams = [output, exec.error.as_ref().unwrap_or(output)];
        let mut ends = [None, None];
        let mut outputs = Vec::new();
        for ((stream, end), title) in streams.into_iter().zip(&mut ends).zip(["stdout", "stderr"]) {
            let Stream::Log(console) = stream else { continue };
            let (reader, writer) = pipe()?;
            *end = Some(writer);
            outputs.push(Output { unit: launch.unit.into(), reader, stream: title, lines: Lines::new(), log: name.clone(), console: *console });
        }
        // `inherit` is the same descriptor as the one before it.
        if exec.error.is_none() { ends[1] = None; outputs.truncate(1); }
        if launch.notify { self.side.open_notify().map_err(|why| format!("{NOTIFY}: {why}"))?; }
        child::make_nothing();
        let boot = &self.init.boot_id;
        let log = self.side.logs.entry(name.clone()).or_insert_with(|| Log::deferred(Path::new("/var/log"), &log_file(&name), boot));
        if launch.first { log.begin(); }
        let (reader, tell) = pipe()?;
        match process::fork().map_err(|why| format!("fork: {why:?}"))? {
            ForkResult::Child => child::run(&launch, child::Given { tell, logs: ends, notify: NOTIFY, binds: self.side.binds }),
            ForkResult::Parent(pid) => {
                let pid = pid.raw() as i32;
                self.side.read_from(self.init, launch.unit, outputs);
                // One that never came to its program, and that no signal ended.
                while self.side.launched.iter().filter(|launched| launched.unit == launch.unit).count() >= READERS {
                    let Some(at) = self.side.launched.iter().position(|launched| launched.unit == launch.unit) else { break };
                    self.side.launched.remove(at);
                }
                self.side.launched.push(Launched { pid, unit: launch.unit.into(), reader, report: Vec::new() });
                Ok(pid)
            }
        }
    }

    fn signal(&mut self, process: i32, signal: i32) {
        if process > 1 { let _ = signal::kill(process, signal); }
    }
    fn signal_all(&mut self, tag: u64, signal: i32) {
        let _ = process::kill_login_tag(tag, signal);
    }
    fn any_left(&mut self, tag: u64) -> bool {
        process::kill_login_tag(tag, 0).is_ok()
    }
    fn processes(&mut self, tag: u64) -> Vec<i32> {
        let all = std::fs::read_to_string("/proc/pids").unwrap_or_default();
        all.split_ascii_whitespace().filter_map(|pid| pid.parse().ok()).filter(|&pid| tag_of(pid) == tag).collect()
    }
    fn has_tag(&mut self, process: i32, tag: u64) -> bool {
        self.tag(process) == tag
    }
    fn only(&mut self, tag: u64) -> Option<i32> {
        match self.processes(tag)[..] { [one] => Some(one), _ => None }
    }
    fn read_pid(&mut self, path: &str) -> Option<i32> {
        let mut found = None;
        // Shares are no place for these, and a slow one must not hold init up.
        if !self.side.is_shared(path) {
            found = child::read_small(path).ok()?.trim().parse().ok().filter(|&pid| pid > 1);
        }
        // It can be a new process that has the number since this pass began.
        if let Some(pid) = found { self.side.tags.remove(&pid); }
        found
    }

    fn remove(&mut self, folders: &[String], file: Option<&str>, private: Option<&str>) {
        if let Some(file) = file.filter(|file| !self.side.is_shared(file) && is_fixed(Path::new(file))) { let _ = std::fs::remove_file(file); }
        let mut gone = Vec::new();
        for folder in folders.iter().filter(|folder| is_fixed(Path::new(folder))) {
            // The name is free at once, and what is in the folder goes in its own time.
            self.side.removed = self.side.removed.wrapping_add(1);
            let aside = format!("/run/breenix/gone-{}", self.side.removed);
            if std::fs::rename(folder, &aside).is_ok() { gone.push(aside); }
        }
        if let Some(invocation) = private { gone.extend(child::PRIVATE.map(|base| child::private_name(base, invocation))); }
        if gone.is_empty() { return; }
        if let Ok(ForkResult::Child) = process::fork() {
            helper(600);
            let _ = call("close_range", &[3, u32::MAX.into(), 0]);
            for folder in gone { let _ = std::fs::remove_dir_all(folder); }
            process::exit(0)
        }
    }

    fn listen(&mut self, _: &str, socket: &Socket) -> Result<Vec<i32>, String> {
        let mut all: Vec<OwnedFd> = Vec::new();
        let shared = |path: &Path| self.side.is_shared(path);
        for (kind, address) in &socket.listen { all.push(listen_on(socket, *kind, address, &shared).map_err(|why| format!("{address}: {why}"))?); }
        let first = socket.listen.iter().find_map(|(_, address)| match address { Address::Path(path) => Some(path), _ => None });
        for (path, link) in first.iter().flat_map(|path| socket.links.iter().map(move |link| (path, link))) {
            let made = Place::find(link, Some(socket.folder_mode), &|path| self.side.is_shared(path)).and_then(|place| place.link_to(path));
            if let Err(why) = made { self.log("", &format!("{link}: {why}")); }
        }
        // From here on the manager knows them by their numbers.
        Ok(all.into_iter().map(std::os::fd::IntoRawFd::into_raw_fd).collect())
    }

    fn accept(&mut self, listening: i32) -> Option<Taken> {
        // Whether this call waits goes by a flag of the listener, which nobody else should have changed. A connection that
        // poll(2) has seen can also be gone again.
        let flags = call("fcntl", &[listening as u64, 3]).ok()?;
        call("fcntl", &[listening as u64, 4, flags | 0o4_000]).ok()?;
        let mut address = [0u8; 128];
        let mut length = 128u32;
        let descriptor = call("accept4", &[listening as u64, address.as_mut_ptr() as u64, &raw mut length as u64, 0o2_000_000]).ok()? as i32;
        let remote = shown_address(&address[..(length as usize).min(128)]);
        let (peer, description, environment) = match remote {
            Some(remote) => {
                let (mut own, mut length) = ([0u8; 128], 128u32);
                let _ = call("getsockname", &[descriptor as u64, own.as_mut_ptr() as u64, &raw mut length as u64]);
                let local = shown_address(&own).map_or(String::new(), |local| local.to_string());
                let environment = vec![("REMOTE_ADDR".into(), remote.ip().to_string()), ("REMOTE_PORT".into(), remote.port().to_string())];
                (format!("{local}-{remote}"), remote.to_string(), environment)
            }
            None => {
                let (mut who, mut length) = ([0u32; 3], 12u32);
                let _ = call("getsockopt", &[descriptor as u64, 1, 17, who.as_mut_ptr() as u64, &raw mut length as u64]);
                (format!("{}-{}", who[0], who[1]), format!("PID {}/UID {}", who[0], who[1]), Vec::new())
            }
        };
        Some(Taken { descriptor, peer, description, environment })
    }

    fn close(&mut self, descriptors: &[i32]) {
        for &descriptor in descriptors {
            // A service can have asked with SO_LINGER that the last close of its connection waits for the other end.
            let (mut linger, mut length) = ([0i32; 2], 8u32);
            let known = call("getsockopt", &[descriptor as u64, 1, 13, linger.as_mut_ptr() as u64, &raw mut length as u64]).is_ok();
            if known && linger[0] != 0 && linger[1] != 0 {
                let off = [0i32; 2];
                let _ = call("setsockopt", &[descriptor as u64, 1, 13, off.as_ptr() as u64, 8]);
            }
            let _ = call("close", &[descriptor as u64]);
        }
    }
    fn unlink(&mut self, socket: &Socket) {
        let find = |path: &str| Place::find(path, None, &|path| self.side.is_shared(path)).ok();
        for (_, address) in &socket.listen { if let Address::Path(path) = address { if let Some(place) = find(path) { place.remove(); } } }
        for link in &socket.links { if let Some(place) = find(link) { place.remove_link(); } }
    }

    fn table(&self, name: &str) -> Option<Table> {
        let now = super::now_ms();
        let entry = self.init.entries.iter().find(|entry| entry.def.name == name)?;
        let coming = entry.state == State::Waiting && entry.starts == 0 && entry.def.enabled && now < entry.since_ms + COMING_MS;
        Some(Table { state: entry.state.name().into(), pid: entry.pid, enabled: entry.def.enabled, user: entry.current().user.clone(), coming, since: entry.since_ms * 1000 })
    }
    fn table_names(&self) -> Vec<String> {
        self.init.entries.iter().map(|entry| entry.def.name.clone()).filter(|name| name != super::OWN_LOGIN).collect()
    }
    fn enable(&mut self, name: &str, on: bool) -> Result<(), String> {
        self.init.changed = true;
        self.init.enable(name, on).map(|_| ())
    }
    fn table_alias(&self, name: &str) -> Option<String> {
        let has = |name: &str| self.init.entries.iter().any(|entry| entry.def.name == name);
        // The logins on terminals are instances of one template elsewhere.
        if let Some(line) = name.strip_prefix("getty@") { return Some(format!("getty-{line}")).filter(|name| has(name)); }
        SAME.iter().find(|same| same.contains(&name))?.iter().find(|name| has(name)).map(|name| name.to_string())
    }
    fn ask(&mut self, name: &str, verb: &str) -> u32 {
        self.side.last_asked = self.side.last_asked.wrapping_add(1);
        let number = self.side.last_asked;
        if let Some(own) = self.request(&format!("{verb} {name}")) { self.side.asked.insert(number, own); }
        // Those of jobs that are over have nobody who takes the answer.
        while self.side.asked.len() > ASKED { self.side.asked.pop_first(); }
        number
    }
    fn answer(&mut self, number: u32) -> Option<Result<(), String>> {
        let Some(stream) = self.side.asked.get_mut(&number) else { return Some(Err("init could not ask for it".into())) };
        let mut bytes = [0u8; 1024];
        let result = match stream.read(&mut bytes) {
            Err(why) if why.kind() == ErrorKind::WouldBlock => return None,
            Ok(n) if bytes[..n].starts_with(b"ok") => Ok(()),
            Ok(n) => Err(String::from_utf8_lossy(&bytes[..n]).lines().next().unwrap_or("no answer").trim_start_matches("error ").to_string()),
            Err(why) => Err(why.to_string()),
        };
        self.side.asked.remove(&number);
        Some(result)
    }
    fn online(&mut self) -> bool {
        self.init.facts.network_ms != 0 || super::network_up()
    }
    fn level(&mut self, level: Level) {
        let line = match level {
            Level::Reboot => "shutdown reboot".into(),
            Level::PowerOff => "shutdown poweroff".into(),
            Level::Halt => "shutdown halt".into(),
            Level::Rescue => "runlevel S".into(),
            Level::Usual if self.init.level == b'S' => format!("runlevel {}", char::from(self.side.level)),
            Level::Usual => return,
        };
        // The log has what comes of it.
        self.request(&line);
    }

    fn stamp(&mut self, timer: &str) -> Option<i64> {
        let changed = std::fs::metadata(format!("{STAMPS}/stamp-{timer}")).ok()?;
        Some(changed.mtime() * 1_000_000 + changed.mtime_nsec() / 1000)
    }
    fn set_stamp(&mut self, timer: &str) {
        let path = format!("{STAMPS}/stamp-{timer}");
        let set = std::fs::create_dir_all(STAMPS).and_then(|()| std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path))
            .and_then(|file| file.set_modified(std::time::SystemTime::now()));
        if let Err(why) = set { self.log(timer, &format!("{timer}: {path}: {why}")); }
    }
    fn random(&mut self, below: u64) -> u64 {
        let mut number = 0u64;
        // Without a ready pool the clock has to do: this spreads times and names runs, and keeps no secret.
        if !matches!(call("getrandom", &[&raw mut number as u64, 8, 1]), Ok(8)) {
            number = libbreenix::time::now_monotonic().map_or(1, |now| now.as_nanos() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            number ^= number >> 29;
        }
        number % below.max(1)
    }
    fn present(&self, name: &Name) -> bool {
        let path = || String::from_utf8(bu_unit::unescape(name.stem())?).ok().map(|path| format!("/{}", path.trim_matches('/')));
        // Anybody may ask whether a device is there, but not whether some other file is.
        let is_device = |path: &str| path.starts_with("/dev/") && !path.split('/').any(|part| part == "..") && std::fs::metadata(path).is_ok_and(|there| {
            use std::os::unix::fs::FileTypeExt;
            there.file_type().is_block_device() || there.file_type().is_char_device()
        });
        match name.kind() {
            "mount" if name.stem() == "-" => true,
            "mount" => path().is_some_and(|path| self.side.mounts().iter().any(|(point, _)| *point == path)),
            "device" => path().is_some_and(|path| is_device(&path)),
            "slice" => true,
            _ => false,
        }
    }
}

impl Host<'_> {
    /// Ask the table as `svc` does. The answer comes on the other end.
    fn request(&mut self, line: &str) -> Option<UnixStream> {
        let (own, theirs) = UnixStream::pair().ok()?;
        own.set_nonblocking(true).and_then(|()| theirs.set_nonblocking(true)).ok()?;
        self.init.request(theirs, 0, line, super::now_ms());
        Some(own)
    }
}
