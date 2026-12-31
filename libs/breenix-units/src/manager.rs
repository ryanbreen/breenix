//! The units that init has in mind, and the jobs that start and stop them in their order.
//!
//! `Manager` decides and never waits. Whatever touches the system goes through a `Machine`: init has the real one,
//! and the tests have one without processes and clocks.
//!
//! No unit can hold the others up for good. A job waits only for jobs that run, and each of those ends: by its
//! process, or by its time. Jobs that wait for each other in a circle are found when they are asked for, and one that
//! nothing requires is left out. Should some wait for each other all the same, because they were asked for one after
//! the other, the oldest goes on, and the log says so.
//!
//! What a request does is found in rounds (`plan`). In one round a unit only gets more to do, never less, and each
//! round but the last leaves out one job more for good, so that the search ends whatever the files say. However a job
//! ends, `follow_ends` is where the timers, the sockets, and the restarts that wait for it hear of it.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    rc::Rc,
};

use bu_time::Zone;
use bu_unit::Name;

use crate::{
    command::Command,
    load::{Found, Loader},
    service::Run,
    span::{INFINITY, SECOND},
    trigger::{SocketRun, TimerRun},
    unit::{Body, Condition, Definition, Dep, Deps, Exec, Load, Notify, ServiceType, Socket, Step, DEPS},
};

/// The most units that init keeps in mind.
const UNITS: usize = 4096;
/// The most units with a job that one request starts or stops.
const JOBS: usize = 4096;
/// So many units can be left out of one request, before it is refused as a whole.
const TRIES: usize = 512;
/// How much one pass does before init looks at its other work again.
const STEPS: usize = 256;
/// So long a start waits for the network, which may never come.
const ONLINE: u64 = 120 * SECOND;
/// The most starts of one unit that count for its limit.
const STARTS: usize = 4096;
/// The instances of units for connections that failed are kept to be looked at, up to so many.
const FAILED_INSTANCES: usize = 64;

/// How a process ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    Code(i32),
    Signal(i32),
}

/// One program to start for a unit.
pub struct Launch<'a> {
    pub unit: &'a str,
    pub step: Step,
    pub command: &'a Command,
    pub exec: &'a Exec,
    /// Marks this process and all that come from it.
    pub tag: u64,
    /// More variables, which go before those of the unit.
    pub environment: Vec<(String, String)>,
    /// `$NOTIFY_SOCKET` is there.
    pub notify: bool,
    pub watchdog: u64,
    /// Listening sockets with their names, from descriptor 3 on.
    pub sockets: Vec<(i32, String)>,
    /// The connection that this instance serves.
    pub connection: Option<i32>,
    /// The main process of the unit, or one beside it.
    pub main: bool,
    /// The log begins a run with this one.
    pub first: bool,
}

/// What a service of init's own table does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Table {
    /// The words of `svc`: `running`, `done`, `waiting`, and the others.
    pub state: String,
    pub pid: i32,
    pub enabled: bool,
    pub user: String,
    /// It has not started yet, and will without anybody asking.
    pub coming: bool,
    /// When it got into this state.
    pub since: u64,
}

/// What happens to the machine as a whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Reboot,
    PowerOff,
    Halt,
    Rescue,
    /// Back from rescue mode.
    Usual,
}

/// A connection that a socket unit took.
pub struct Connection {
    pub descriptor: i32,
    /// The two ends as a part of a name of a unit: `127.0.0.1:22-127.0.0.1:50000`, or the process and the user.
    pub peer: String,
    pub description: String,
    pub environment: Vec<(String, String)>,
}

/// The system below the units.
pub trait Machine {
    /// Microseconds since the machine started.
    fn now(&self) -> u64;
    /// Microseconds since 1970.
    fn wall(&self) -> i64;
    fn zone(&self) -> Rc<Zone>;
    fn fact(&self, letter: char) -> String;
    /// A line of init's log, and of the log of the unit if there is one.
    fn log(&mut self, unit: &str, text: &str);
    fn holds(&mut self, condition: &Condition) -> bool;
    fn launch(&mut self, launch: Launch) -> Result<i32, String>;
    fn signal(&mut self, process: i32, signal: i32);
    /// To every process with the tag.
    fn signal_all(&mut self, tag: u64, signal: i32);
    fn any_left(&mut self, tag: u64) -> bool;
    /// The numbers of all processes with the tag, to be told.
    fn processes(&mut self, tag: u64) -> Vec<i32>;
    fn has_tag(&mut self, process: i32, tag: u64) -> bool;
    /// The one process with the tag, if it is one.
    fn only(&mut self, tag: u64) -> Option<i32>;
    fn read_pid(&mut self, path: &str) -> Option<i32>;
    /// What a service leaves behind: its folders below /run, its file with the process number, and the folders of its
    /// own for temporary files, which have the invocation in their names.
    fn remove(&mut self, folders: &[String], file: Option<&str>, private: Option<&str>);
    fn listen(&mut self, unit: &str, socket: &Socket) -> Result<Vec<i32>, String>;
    fn accept(&mut self, listening: i32) -> Option<Connection>;
    fn close(&mut self, descriptors: &[i32]);
    /// The files of a socket unit go when it stops.
    fn unlink(&mut self, socket: &Socket);
    fn table(&self, name: &str) -> Option<Table>;
    /// The names of all services of the table.
    fn table_names(&self) -> Vec<String>;
    /// Whether a service of the table starts with the system.
    fn enable(&mut self, name: &str, on: bool) -> Result<(), String>;
    /// Another name for a service of the table.
    fn table_alias(&self, name: &str) -> Option<String>;
    /// Ask for a change of a service of the table. The number is for `answer`.
    fn ask(&mut self, name: &str, verb: &str) -> u32;
    fn answer(&mut self, number: u32) -> Option<Result<(), String>>;
    fn online(&mut self) -> bool;
    fn level(&mut self, level: Level);
    /// When a persistent timer last elapsed, in microseconds since 1970.
    fn stamp(&mut self, timer: &str) -> Option<i64>;
    fn set_stamp(&mut self, timer: &str);
    fn random(&mut self, below: u64) -> u64;
    /// Whether what a unit of another type stands for is there: a mount or a device.
    fn present(&self, name: &Name) -> bool;
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Active {
    #[default]
    Inactive,
    Activating,
    Active,
    Reloading,
    Deactivating,
    Failed,
}

impl Active {
    pub fn name(self) -> &'static str {
        match self {
            Active::Inactive => "inactive",
            Active::Activating => "activating",
            Active::Active => "active",
            Active::Reloading => "reloading",
            Active::Deactivating => "deactivating",
            Active::Failed => "failed",
        }
    }
    pub fn is_up(self) -> bool {
        matches!(self, Active::Active | Active::Reloading)
    }
    pub fn is_down(self) -> bool {
        matches!(self, Active::Inactive | Active::Failed)
    }
}

/// How the last run of a unit went.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Outcome {
    #[default]
    Success,
    Protocol,
    Timeout,
    ExitCode,
    Signal,
    Watchdog,
    StartLimit,
    Resources,
    ExecCondition,
    TriggerLimit,
    ServiceStartLimit,
}

impl Outcome {
    pub fn name(self) -> &'static str {
        match self {
            Outcome::Success => "success",
            Outcome::Protocol => "protocol",
            Outcome::Timeout => "timeout",
            Outcome::ExitCode => "exit-code",
            Outcome::Signal => "signal",
            Outcome::Watchdog => "watchdog",
            Outcome::StartLimit => "start-limit-hit",
            Outcome::Resources => "resources",
            Outcome::ExecCondition => "exec-condition",
            Outcome::TriggerLimit => "trigger-limit-hit",
            Outcome::ServiceStartLimit => "service-start-limit-hit",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Start,
    /// Only that the unit is up already.
    Verify,
    Stop,
    Restart,
    Reload,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Start => "start",
            Kind::Verify => "verify-active",
            Kind::Stop => "stop",
            Kind::Restart => "restart",
            Kind::Reload => "reload",
        }
    }
    fn starts(self) -> bool {
        matches!(self, Kind::Start | Kind::Verify | Kind::Reload)
    }
    /// It has to run a unit that may be down.
    fn begins(self) -> bool {
        matches!(self, Kind::Start | Kind::Restart)
    }
    /// The one of two jobs for a unit that has to be up which does what both do.
    fn and(self, other: Self) -> Self {
        let order = [Kind::Restart, Kind::Start, Kind::Reload, Kind::Verify];
        order.into_iter().find(|&kind| self == kind || other == kind).unwrap_or(self)
    }
}

/// How a job ended, in the words of systemctl(1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Done {
    Done,
    Canceled,
    Timeout,
    Failed,
    Dependency,
    Assert,
    Unsupported,
    Invalid,
}

impl Done {
    pub fn name(self) -> &'static str {
        match self {
            Done::Done => "done",
            Done::Canceled => "canceled",
            Done::Timeout => "timeout",
            Done::Failed => "failed",
            Done::Dependency => "dependency",
            Done::Assert => "assert",
            Done::Unsupported => "unsupported",
            Done::Invalid => "invalid",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Job {
    pub unit: String,
    pub kind: Kind,
    /// The unit is at it. Else the job waits for others.
    pub running: bool,
    since: u64,
    /// Requests that wait for the end.
    askers: Vec<u32>,
    /// The question to init's table that this job waits for.
    asked: Option<u32>,
    /// It goes on whatever it would wait for.
    forced: bool,
    /// It was one of the jobs that start the system.
    boot: bool,
    ignore: bool,
}

/// What a request does with jobs that are there already.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Replace,
    /// Refuse when one of them would go.
    Fail,
    /// Stop what the new unit does not need.
    Isolate,
    /// Look at no other unit.
    Ignore,
}

/// The four changes of a state, each by the clock of the machine and by that on the wall.
#[derive(Clone, Copy, Debug, Default)]
pub struct Times {
    pub change: (u64, i64),
    pub inactive_exit: (u64, i64),
    pub active_enter: (u64, i64),
    pub active_exit: (u64, i64),
    pub inactive_enter: (u64, i64),
    pub condition: (u64, i64),
}

pub struct Unit {
    pub def: Rc<Definition>,
    /// The links of the unit itself and those of others to it.
    pub links: Deps,
    pub active: Active,
    pub result: Outcome,
    pub job: Option<u32>,
    pub times: Times,
    pub invocation: String,
    /// When it was started lately, for the limit.
    pub(crate) starts: VecDeque<u64>,
    pub conditions: Option<bool>,
    pub asserts: Option<bool>,
    /// What started this unit, for its variables.
    pub(crate) cause: Vec<(String, String)>,
    pub run: Run,
    pub timer: TimerRun,
    pub socket: SocketRun,
    /// A socket unit made this instance for a connection.
    pub from_socket: Option<String>,
    /// The last state of a service of the table.
    pub table: Option<Table>,
    /// More than what the files say, for the instance of a connection.
    pub(crate) description: Option<String>,
    /// Settings that the last start could not make hold.
    pub not_held: Vec<String>,
}

/// A request that waits for jobs.
struct Wait {
    number: u32,
    left: usize,
    lines: Vec<String>,
}

#[derive(Clone, Copy)]
struct Planned {
    kind: Kind,
    /// The request cannot do without it.
    needed: bool,
}

/// What a request leaves out: a unit, and whether it is its stop.
type Left = (String, bool);

/// Why a request does nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    /// One word for programs.
    pub code: &'static str,
    pub text: String,
}

fn refuse<T>(code: &'static str, text: String) -> Result<T, Refusal> {
    Err(Refusal { code, text })
}

enum Trouble {
    /// Plan again without these, each with a line for the log or an empty one.
    Without(Vec<(Left, String)>),
    Refused(Refusal),
}

pub struct Manager {
    pub loader: Loader,
    pub units: BTreeMap<String, Unit>,
    aliases: HashMap<String, String>,
    pub jobs: BTreeMap<u32, Job>,
    last_job: u32,
    waits: Vec<Wait>,
    /// Requests that are done, each with a line for every job.
    pub finished: Vec<(u32, Vec<String>)>,
    last_request: u32,
    /// Units whose state has changed, with the state before.
    changes: VecDeque<(String, Active)>,
    /// Units whose job has ended, and how.
    ended: VecDeque<(String, Done)>,
    /// Which unit has a process, and whether it is the main one.
    pub(crate) processes: HashMap<i32, (String, bool)>,
    pub(crate) last_tag: u64,
    pub ready: bool,
    pub stopping: bool,
    /// The work of a pass was more than one takes.
    more: bool,
    /// How far the clock on the wall is from that of the machine, to see when somebody sets it.
    pub(crate) offset: i64,
    /// Units whose names others had before they were known: the name, and who has it how.
    named: HashMap<String, Vec<(String, Dep)>>,
}

/// Tags of units lie above those of sessions, which count from 1.
pub const TAGS: u64 = 1 << 48;

impl Manager {
    pub fn new(loader: Loader) -> Self {
        Self {
            loader, units: BTreeMap::new(), aliases: HashMap::new(), jobs: BTreeMap::new(), last_job: 0, waits: Vec::new(),
            finished: Vec::new(), last_request: 0, changes: VecDeque::new(), ended: VecDeque::new(), processes: HashMap::new(), last_tag: TAGS, ready: false,
            stopping: false, more: false, offset: 0, named: HashMap::new(),
        }
    }

    /// Start what the system starts with.
    pub fn begin(&mut self, m: &mut dyn Machine) {
        self.offset = m.wall() - m.now() as i64;
        for name in ["sysinit.target", "default.target"] {
            let result = self.ask(m, name, Kind::Start, Mode::Replace, None);
            if let Err(why) = result { m.log(name, &format!("{name}: {}", why.text)); }
        }
        for job in self.jobs.values_mut() { job.boot = true; }
        self.ready = true;
    }

    pub fn is_starting(&self) -> bool {
        !self.ready || self.jobs.values().any(|job| job.boot)
    }

    /// The real name of a unit that is known.
    pub fn name_of<'a>(&'a self, name: &'a str) -> &'a str {
        self.aliases.get(name).map_or(name, String::as_str)
    }

    pub fn unit(&self, name: &str) -> Option<&Unit> {
        self.units.get(self.name_of(name))
    }

    pub(crate) fn job_of(&self, name: &str) -> Option<(u32, &Job)> {
        let number = self.units.get(name)?.job?;
        Some((number, self.jobs.get(&number)?))
    }

    /// A name that nothing here knows. It can be that of a file which came after the last look at the folders.
    pub fn is_unknown(&self, m: &dyn Machine, name: &str) -> bool {
        let table = || name.strip_suffix(".service").is_some_and(|name| m.table(name).is_some() || m.table_alias(name).is_some());
        !self.unit(name).is_some_and(|unit| unit.def.load != Load::Missing) && !self.loader.has(name) && !self.loader.is_masked(name)
            && Name::new(name).is_some() && !table()
    }

    /// Have a unit and all that it names in mind, and give its real name.
    pub fn have(&mut self, m: &mut dyn Machine, name: &str) -> Result<String, Refusal> {
        if let Some(name) = self.aliases.get(name) { return Ok(name.clone()); }
        let mut asked = VecDeque::from([name.to_string()]);
        let mut first = None;
        while let Some(name) = asked.pop_front() {
            if self.aliases.contains_key(&name) { continue; }
            let Some(parsed) = Name::new(&name).filter(|name| !name.is_template()) else {
                if first.is_none() { return refuse("name", format!("Unit name {name} is not valid.")); }
                continue;
            };
            if self.units.len() >= UNITS {
                if first.is_none() { return refuse("limit", format!("init has {UNITS} units already, and takes no more")); }
                m.log("", &format!("{name}: init has {UNITS} units already, and takes no more"));
                break;
            }
            let def = self.define(m, &parsed);
            let real = def.name.to_string();
            first.get_or_insert_with(|| real.clone());
            for known in &def.names { self.aliases.insert(known.clone(), real.clone()); }
            if let Some(unit) = self.units.get_mut(&real) {
                // Another name of a unit that is there: its folders can hang more on it.
                let old = Rc::make_mut(&mut unit.def);
                old.names.extend(def.names.iter().cloned());
                old.open &= def.open;
                for (dep, names) in &def.deps { old.deps.entry(*dep).or_default().extend(names.iter().cloned()); }
            } else {
                let mut unit = Unit::new(def.clone());
                if let Body::Table(name) = &def.body {
                    unit.table = m.table(name);
                    unit.active = table_active(unit.table.as_ref());
                    if let Some(table) = &unit.table {
                        let now = m.now();
                        let since = (table.since, m.wall() - now.saturating_sub(table.since) as i64);
                        unit.times.change = since;
                        if unit.active.is_up() { (unit.times.inactive_exit, unit.times.active_enter) = (since, since); }
                    }
                } else if matches!(def.body, Body::Other) && m.present(&def.name) {
                    unit.active = Active::Active;
                }
                self.units.insert(real.clone(), unit);
            }
            asked.extend(def.deps.values().flatten().filter(|name| !self.aliases.contains_key(*name)).cloned());
            self.link(&real);
        }
        // Nothing is left here but names past the limit.
        self.named.clear();
        Ok(first.unwrap_or_else(|| name.to_string()))
    }

    /// What a unit is: a service of init's table, or what its files say. The table goes before a file of the same
    /// name, and a file before another name of the table's service.
    fn define(&self, m: &mut dyn Machine, name: &Name) -> Definition {
        let mut lines = Vec::new();
        let own = if name.kind() == "service" { m.table(name.stem()).map(|_| name.stem().to_string()) } else { None };
        let file = own.is_some() || self.loader.has(name.as_str()) || self.loader.is_masked(name.as_str());
        let own = own.or_else(|| if name.kind() == "service" && !file { m.table_alias(name.stem()) } else { None });
        let def = match own {
            Some(own) => {
                let real = Name::new(&format!("{own}.service")).unwrap_or_else(|| name.clone());
                let mut def = Definition::new(&real, Load::Loaded);
                def.names.insert(name.to_string());
                def.description = format!("{own}, a service of init's table");
                if self.loader.is_masked(real.as_str()) { def.load = Load::Masked; }
                else if self.loader.has(real.as_str()) { lines.push(format!("{real}: the service of init's table goes before the unit file of the same name")); }
                def.body = Body::Table(own);
                def
            }
            None => self.loader.load(name, &|letter| m.fact(letter), &mut |line| lines.push(line)),
        };
        for line in lines { m.log(def.name.as_str(), &line); }
        def
    }

    /// Tie a unit to the others that are known, in both directions.
    fn link(&mut self, name: &str) {
        let Some(def) = self.units.get(name).map(|unit| unit.def.clone()) else { return };
        for (dep, others) in &def.deps {
            for other in others {
                if self.aliases.contains_key(other) { self.tie(name, *dep, other); }
                else { self.named.entry(other.clone()).or_default().push((name.into(), *dep)); }
            }
        }
        for known in &def.names {
            for (other, dep) in self.named.remove(known).unwrap_or_default() { self.tie(&other, dep, name); }
        }
    }

    fn tie(&mut self, name: &str, dep: Dep, other: &str) {
        let other = self.name_of(other).to_string();
        if other == name || !self.units.contains_key(&other) || !self.units.contains_key(name) { return; }
        let mut add = |name: &str, dep: Dep, other: &str| {
            if let Some(unit) = self.units.get_mut(name) { unit.links.entry(dep).or_default().insert(other.into()); }
        };
        add(name, dep, &other);
        add(&other, dep.inverse(), name);
        // A target comes after what it pulls in, unless one of the two says something else.
        let (target, one) = match dep {
            Dep::Wants | Dep::Requires | Dep::Requisite | Dep::BindsTo | Dep::Upholds => (name, other.as_str()),
            Dep::WantedBy | Dep::RequiredBy => (other.as_str(), name),
            _ => return,
        };
        let is = |name: &str| self.units.get(name).map(|unit| unit.def.clone());
        let (Some(target_def), Some(one_def)) = (is(target), is(one)) else { return };
        let free = matches!(target_def.body, Body::Target) && target_def.default_deps && one_def.default_deps;
        let against = |a: &Definition, b: &Definition, dep: Dep| a.deps(dep).any(|name| b.names.contains(name));
        if free && !against(&target_def, &one_def, Dep::Before) && !against(&one_def, &target_def, Dep::After) {
            let (target, one) = (target.to_string(), one.to_string());
            for (name, dep, other) in [(&target, Dep::After, &one), (&one, Dep::Before, &target)] {
                if let Some(unit) = self.units.get_mut(name) { unit.links.entry(dep).or_default().insert(other.clone()); }
            }
        }
    }

    /// Go by other files. What runs goes on, and what a unit has done stays known.
    pub fn reload(&mut self, m: &mut dyn Machine, found: Found) {
        self.loader.renew(found);
        let old = std::mem::take(&mut self.units);
        self.aliases.clear();
        let _ = self.have(m, "default.target");
        for (name, unit) in &old {
            if !unit.active.is_down() || unit.job.is_some() || unit.result != Outcome::Success || matches!(unit.def.body, Body::Table(_)) {
                let _ = self.have(m, name);
            }
        }
        let (mut without_files, mut other_listeners) = (Vec::new(), Vec::new());
        for (name, mut unit) in old {
            let idle = unit.active.is_down() && unit.job.is_none() && unit.result == Outcome::Success;
            if !self.units.contains_key(&name) {
                // Its name leads to another unit now, but this one still has processes or a job.
                if idle { continue; }
                self.units.insert(name.clone(), Unit::new((*unit.def).clone()));
                self.aliases.insert(name.clone(), name.clone());
            }
            let Some(new) = self.units.get_mut(&name) else { continue };
            let same = std::mem::discriminant(&new.def.body) == std::mem::discriminant(&unit.def.body);
            if new.def.load != Load::Loaded && !idle || !same {
                // The files are gone or wrong. How the unit stops is known from before.
                let mut kept = (*unit.def).clone();
                if same { kept.load = new.def.load.clone(); }
                without_files.push((name.clone(), kept.deps(Dep::Triggers).cloned().collect::<Vec<_>>()));
                new.def = Rc::new(kept);
            }
            if let Body::Socket(socket) = &new.def.body {
                if !unit.socket.descriptors.is_empty() && unit.socket.accept != socket.accept {
                    // Who takes the connections of a listener is settled when it is made.
                    unit.socket.close(m, &unit.def);
                    other_listeners.push(name.clone());
                }
            }
            unit.def = new.def.clone();
            unit.links = std::mem::take(&mut new.links);
            *new = unit;
        }
        // A timer or a socket goes on without its file, and has to hear of the unit that it starts.
        for (name, targets) in without_files {
            for target in targets { if let Ok(target) = self.have(m, &target) { self.tie(&name, Dep::Triggers, &target); } }
        }
        let lost: Vec<u32> = self.jobs.iter().filter(|(_, job)| !self.units.contains_key(&job.unit)).map(|(&number, _)| number).collect();
        for number in lost { self.finish(m, number, Done::Canceled); }
        for name in self.units.keys().cloned().collect::<Vec<_>>() {
            self.rearm(m, &name);
            // What a timer or a socket waits for can be another unit now, or none.
            self.ended.push_back((name, Done::Done));
        }
        for name in other_listeners {
            m.log(&name, &format!("{name}: Accept= is another one now, and the socket is made anew"));
            self.set_active(m, &name, Active::Inactive);
            if self.job_of(&name).is_some() { continue; }
            if let Err(why) = self.ask(m, &name, Kind::Start, Mode::Replace, None) { m.log(&name, &format!("{name}: {}", why.text)); }
        }
    }

    /// Go by another look at the folders for these names, which had no file before. All other units stay as they are.
    pub fn find(&mut self, m: &mut dyn Machine, found: Found, names: &[String]) {
        self.loader.renew(found);
        for name in names {
            // One that others name is there already, without anything that a file would say.
            let Some(parsed) = Name::new(name).filter(|name| self.units.get(name.as_str()).is_some_and(|unit| unit.def.load == Load::Missing)) else { continue };
            let def = self.define(m, &parsed);
            if def.load == Load::Missing || def.name != parsed { continue; }
            for other in def.deps.values().flatten() { let _ = self.have(m, other); }
            for known in &def.names { self.aliases.entry(known.clone()).or_insert_with(|| name.clone()); }
            if let Some(unit) = self.units.get_mut(name) { unit.def = Rc::new(def); }
            self.link(name);
        }
    }

    /// Ask for a change. The number is that of a request in `finished`, once all its jobs have ended.
    pub fn request(&mut self, m: &mut dyn Machine, wanted: &[(String, Kind)], mode: Mode) -> (u32, Vec<(String, Refusal)>) {
        self.last_request += 1;
        let number = self.last_request;
        self.waits.push(Wait { number, left: 1, lines: Vec::new() });
        let mut refused = Vec::new();
        for (name, kind) in wanted {
            if let Err(why) = self.ask(m, name, *kind, mode, Some(number)) { refused.push((name.clone(), why)); }
        }
        self.told(number, None);
        (number, refused)
    }

    /// Nobody waits for the end of this request any more.
    pub fn drop_request(&mut self, number: u32) {
        self.waits.retain(|wait| wait.number != number);
        for job in self.jobs.values_mut() { job.askers.retain(|asker| *asker != number); }
    }

    /// One job of a request has ended, or all of them were asked for.
    fn told(&mut self, number: u32, line: Option<String>) {
        let Some(at) = self.waits.iter().position(|wait| wait.number == number) else { return };
        let wait = &mut self.waits[at];
        wait.lines.extend(line);
        wait.left -= 1;
        if wait.left == 0 {
            let wait = self.waits.swap_remove(at);
            self.finished.push((wait.number, wait.lines));
        }
    }

    pub(crate) fn ask(&mut self, m: &mut dyn Machine, name: &str, kind: Kind, mode: Mode, asker: Option<u32>) -> Result<(), Refusal> {
        if self.stopping && kind != Kind::Stop { return refuse("stopping", format!("{name}: the system is going down, and nothing starts any more")); }
        let name = self.have(m, name)?;
        let Some(unit) = self.units.get(&name) else { return refuse("not-loaded", format!("Unit {name} not loaded.")) };
        let def = unit.def.clone();
        if asker.is_some() {
            let refused = match kind { Kind::Stop => def.refuse_stop, Kind::Start | Kind::Restart => def.refuse_start, _ => false };
            if refused {
                return refuse("manual", format!("Operation refused, unit {name} may be requested by dependency only (it is configured to refuse manual start/stop)."));
            }
        }
        if mode == Mode::Isolate && !def.allow_isolate { return refuse("isolate", "Operation refused, unit may not be isolated.".into()); }
        if kind == Kind::Stop && unit.active.is_down() && matches!(def.load, Load::Missing) {
            self.forget(&name);
            return refuse("not-loaded", format!("Unit {name} not loaded."));
        }
        if kind == Kind::Reload {
            let can = match &def.body {
                Body::Service(service) => !service.commands(Step::Reload).is_empty(),
                Body::Table(_) => true,
                _ => false,
            };
            if !can { return refuse("no-reload", format!("Job type reload is not applicable for unit {name}.")); }
            if !unit.active.is_up() { return refuse("inactive", format!("{name} is not active, cannot reload.")); }
        }
        let plan = self.plan(m, &name, kind, mode).inspect_err(|_| self.forget(&name))?;
        self.install(m, &name, plan, mode, asker)
    }

    /// A unit that is only a name, and that nothing names any more, goes.
    fn forget(&mut self, name: &str) {
        let gone = |unit: &Unit| unit.def.load != Load::Loaded && unit.active == Active::Inactive && unit.job.is_none() && unit.links.values().all(BTreeSet::is_empty);
        if self.units.get(name).is_some_and(gone) { self.remove(name); }
    }

    /// A unit with a job stays: its end comes first.
    pub(crate) fn remove(&mut self, name: &str) {
        if self.units.get(name).is_some_and(|unit| unit.job.is_some()) { return; }
        let Some(unit) = self.units.remove(name) else { return };
        for known in &unit.def.names { self.aliases.remove(known); }
        for (dep, others) in &unit.links {
            for other in others {
                if let Some(links) = self.units.get_mut(other).and_then(|other| other.links.get_mut(&dep.inverse())) { links.remove(name); }
            }
        }
    }

    // What one request does

    /// Every unit that has to start or stop for this one, without a circle.
    fn plan(&mut self, m: &mut dyn Machine, anchor: &str, kind: Kind, mode: Mode) -> Result<BTreeMap<String, Planned>, Refusal> {
        let mut without: BTreeSet<Left> = BTreeSet::new();
        for _ in 0..TRIES {
            let left = match self.collect(anchor, kind, mode, &without) {
                Err(Trouble::Refused(why)) => return Err(why),
                Err(Trouble::Without(left)) => left,
                Ok(plan) => {
                    let Some(circle) = self.circle(&plan, anchor) else { return Ok(plan) };
                    let word = |name: &str| plan.get(name).map_or("", |planned| planned.kind.name());
                    let first = circle.first().map_or(anchor, String::as_str);
                    for (n, name) in circle.iter().map(String::as_str).enumerate().skip(1).chain([(0, first)]) {
                        let what = if n == 1 { "Found ordering cycle on" } else { "Found dependency on" };
                        m.log(first, &format!("{first}: {what} {name}/{}", word(name)));
                    }
                    let victim = circle.iter().find_map(|name| plan.get(name).filter(|planned| !planned.needed && name != anchor).map(|planned| (name, planned.kind)));
                    let Some((victim, kind)) = victim else {
                        m.log(first, &format!("{first}: Unable to break cycle starting with {first}/{}", word(first)));
                        return refuse("cycle", "Transaction order is cyclic. See system logs for details.".into());
                    };
                    let line = format!("{first}: Job {victim}/{} deleted to break ordering cycle", kind.name());
                    vec![((victim.clone(), kind == Kind::Stop), line)]
                }
            };
            let before = without.len();
            for (left, line) in left {
                if without.contains(&left) { continue; }
                if !line.is_empty() { m.log(&left.0, &line); }
                without.insert(left);
            }
            // Each round leaves out one more, or there would be no end to them.
            if without.len() == before { return refuse("conflict", format!("{anchor}: the units that it needs contradict each other")); }
        }
        refuse("limit", format!("more than {TRIES} units would have to be left out"))
    }

    /// One round of `plan`. First come all jobs of units that have to be up, then the conflicts between those, and then
    /// all stops. A unit has one job at the end, and none that was left out before.
    fn collect(&self, anchor: &str, kind: Kind, mode: Mode, without: &BTreeSet<Left>) -> Result<BTreeMap<String, Planned>, Trouble> {
        let refused = |code: &'static str, text: String| Err(Trouble::Refused(Refusal { code, text }));
        let many = || refused("limit", format!("more than {JOBS} units would start or stop"));
        let contradiction = |name: &str, why: String| refused("conflict", format!("Transaction contains conflicting jobs 'stop' and 'start' for {name}: {why}."));
        let up = |name: &str| self.units.get(name).is_some_and(|unit| !unit.active.is_down() || self.job_of(name).is_some_and(|(_, job)| job.kind != Kind::Stop));
        let links = |name: &str, dep: Dep| self.units.get(name).and_then(|unit| unit.links.get(&dep)).into_iter().flatten();

        let mut starts: BTreeMap<String, Planned> = BTreeMap::new();
        let mut left = VecDeque::new();
        if kind != Kind::Stop { left.push_back((anchor.to_string(), kind, true)); }
        while let Some((name, kind, needed)) = left.pop_front() {
            if !self.units.contains_key(&name) || without.contains(&(name.clone(), false)) { continue; }
            let known = starts.get(&name).copied();
            let (kind, needed) = known.map_or((kind, needed), |known| (known.kind.and(kind), known.needed || needed));
            if known.is_some_and(|known| (known.kind, known.needed) == (kind, needed)) { continue; }
            if starts.len() >= JOBS { return many(); }
            starts.insert(name.clone(), Planned { kind, needed });
            if mode == Mode::Ignore { continue; }
            let mut pull = |dep: Dep, kind: Kind, needed: bool, when: &dyn Fn(&str) -> bool| {
                left.extend(links(&name, dep).filter(|other| when(other)).map(|other| (other.clone(), kind, needed)));
            };
            if kind.begins() {
                for dep in [Dep::Requires, Dep::BindsTo] { pull(dep, Kind::Start, needed, &|_| true); }
                pull(Dep::Requisite, Kind::Verify, needed, &|_| true);
                for dep in [Dep::Wants, Dep::Upholds] { pull(dep, Kind::Start, false, &|_| true); }
            }
            if kind == Kind::Restart {
                for dep in [Dep::RequiredBy, Dep::RequisiteOf, Dep::BoundBy, Dep::ConsistsOf] { pull(dep, Kind::Restart, needed, &up); }
            }
            if kind == Kind::Reload { pull(Dep::ReloadsTo, kind, false, &|name| self.units.get(name).is_some_and(|unit| unit.active.is_up())); }
        }

        // What cannot start ends the request, or only leaves out who asked for it.
        let mut out: Vec<(Left, String)> = Vec::new();
        let mine = starts.get_key_value(anchor);
        for (name, planned) in mine.into_iter().chain(starts.iter().filter(|(name, _)| *name != anchor)) {
            let Some(unit) = self.units.get(name).filter(|_| planned.kind.begins()) else { continue };
            let is_up = unit.active.is_up();
            let wrong = match &unit.def.load {
                _ if is_up => None,
                Load::Loaded => None,
                Load::Missing => Some(("not-found", format!("Unit {name} not found."))),
                Load::Masked => Some(("masked", format!("Unit {name} is masked."))),
                Load::Bad(_) => Some(("bad-setting", format!("Unit {name} has a bad unit file setting."))),
                Load::Error(why) => Some(("error", format!("Unit {name} failed to load properly: {why}"))),
            };
            let gone = || [Dep::Requires, Dep::BindsTo].into_iter().filter(|_| !is_up || planned.kind == Kind::Restart).flat_map(|dep| links(name, dep))
                .find(|other| without.contains(&((*other).clone(), false)) && !self.units.get(*other).is_some_and(|other| other.active.is_up()));
            let wrong = wrong.or_else(|| gone().map(|gone| ("cycle", format!("Unit {gone} had to be left out, and {name} requires it."))));
            let Some((code, text)) = wrong else { continue };
            if planned.needed { return refused(code, text); }
            out.push(((name.clone(), false), String::new()));
        }
        if !out.is_empty() { return Err(Trouble::Without(out)); }

        // Of two that conflict and both have to start, one stays down: the one that is not needed, or else the one that
        // the other names.
        for (name, planned) in starts.iter().filter(|(_, planned)| planned.kind.begins() && mode != Mode::Ignore) {
            for other in links(name, Dep::Conflicts) {
                let Some(theirs) = starts.get(other).filter(|theirs| theirs.kind != Kind::Verify || up(other)) else { continue };
                if out.iter().any(|((lost, _), _)| lost == name || lost == other) { continue; }
                let (lost, stays) = match (planned.needed, theirs.needed) {
                    (true, true) => return contradiction(other, format!("{anchor} needs both {name} and {other}, and the two conflict")),
                    (false, true) => (name, other),
                    _ => (other, name),
                };
                out.push(((lost.clone(), false), format!("{lost}: left out of the start of {anchor}, because {name} conflicts with {other}, and {stays} starts")));
            }
        }
        if !out.is_empty() { return Err(Trouble::Without(out)); }

        // Each stop with who starts and makes it necessary, and with the first unit that this one makes stop.
        let mut stops: BTreeMap<String, Planned> = BTreeMap::new();
        let mut left: VecDeque<(String, bool, Option<&str>, String)> = VecDeque::new();
        if kind == Kind::Stop { left.push_back((anchor.to_string(), true, None, anchor.to_string())); }
        for (name, planned) in starts.iter().filter(|(_, planned)| planned.kind.begins() && mode != Mode::Ignore) {
            for (dep, needed) in [(Dep::Conflicts, planned.needed), (Dep::ConflictedBy, false)] {
                left.extend(links(name, dep).filter(|other| up(other)).map(|other| (other.clone(), needed, Some(name.as_str()), other.clone())));
            }
        }
        while let Some((name, needed, cause, first)) = left.pop_front() {
            if !self.units.contains_key(&name) || without.contains(&(name.clone(), true)) { continue; }
            if let Some(start) = starts.get(&name) {
                let by = cause.unwrap_or(anchor);
                let why = format!("{by} stops {first}, and {name} would stop with it");
                out.push(match (needed, start.needed) {
                    (true, true) => return contradiction(&name, format!("{anchor} needs both {by} and {name}, but {why}")),
                    (_, false) => ((name.clone(), false), format!("{name}: left out of the start of {anchor}, because {why}")),
                    // The stop is only a wish: who makes it goes, or the stop itself does.
                    (false, true) if starts.get(by).is_some_and(|by| !by.needed) => ((by.to_string(), false), format!("{by}: left out of the start of {anchor}, because {why}")),
                    (false, true) => ((first.clone(), true), format!("{first}: does not stop with the start of {anchor}, because {why}")),
                });
                continue;
            }
            if stops.get(&name).is_some_and(|known| known.needed || !needed) { continue; }
            if starts.len() + stops.len() >= JOBS { return many(); }
            stops.insert(name.clone(), Planned { kind: Kind::Stop, needed });
            if mode == Mode::Ignore { continue; }
            for dep in [Dep::RequiredBy, Dep::RequisiteOf, Dep::BoundBy, Dep::ConsistsOf, Dep::StopsTo] {
                left.extend(links(&name, dep).filter(|other| up(other)).map(|other| (other.clone(), needed, cause, first.clone())));
            }
        }
        if !out.is_empty() { return Err(Trouble::Without(out)); }

        if mode == Mode::Isolate {
            for (name, unit) in &self.units {
                let stays = unit.def.ignore_on_isolate || matches!(unit.def.body, Body::Table(_) | Body::Other) || unit.active.is_down() && unit.job.is_none();
                if stays || starts.contains_key(name) || without.contains(&(name.clone(), true)) { continue; }
                stops.entry(name.clone()).or_insert(Planned { kind: Kind::Stop, needed: false });
            }
        }
        let mut plan = starts;
        plan.append(&mut stops);
        // What is so already needs no job.
        plan.retain(|name, planned| {
            let Some(unit) = self.units.get(name) else { return false };
            let so = match planned.kind { Kind::Start | Kind::Verify => unit.active.is_up(), Kind::Stop => unit.active.is_down() && !unit.run.waits_to_restart(), _ => false };
            name == anchor || unit.job.is_some() || !so
        });
        Ok(plan)
    }

    /// Whether the job of one unit has to wait for that of another.
    fn waits_for(&self, name: &str, kind: Kind, other: &str, other_kind: Kind) -> bool {
        let Some(links) = self.units.get(name).map(|unit| &unit.links) else { return false };
        let has = |dep: Dep| links.get(&dep).is_some_and(|names| names.contains(other));
        if kind.starts() {
            // A stop comes before a start, whichever way the two are ordered.
            has(Dep::After) || has(Dep::Before) && !other_kind.starts()
        } else {
            has(Dep::Before) && !other_kind.starts()
        }
    }

    /// The names of a circle of jobs that would wait for each other.
    fn circle(&self, plan: &BTreeMap<String, Planned>, anchor: &str) -> Option<Vec<String>> {
        let ahead = |name: &str| -> Vec<&String> {
            let (Some(kind), Some(links)) = (plan.get(name).map(|planned| planned.kind), self.units.get(name).map(|unit| &unit.links)) else { return Vec::new() };
            let near = [Dep::After, Dep::Before].iter().flat_map(|dep| links.get(dep).into_iter().flatten());
            near.filter(|other| plan.get(*other).is_some_and(|planned| self.waits_for(name, kind, other, planned.kind))).collect()
        };
        let mut clear: BTreeSet<&str> = BTreeSet::new();
        // From the unit that was asked for on, so that the log tells of the circle as that unit meets it.
        for start in plan.get_key_value(anchor).map(|(name, _)| name).into_iter().chain(plan.keys()) {
            if clear.contains(start.as_str()) { continue; }
            let mut path = vec![(start, ahead(start))];
            let mut on: BTreeSet<&str> = BTreeSet::from([start.as_str()]);
            while let Some((name, next)) = path.last_mut() {
                let name: &String = name;
                match next.pop() {
                    Some(other) if on.contains(other.as_str()) => {
                        let from = path.iter().position(|(name, _)| *name == other).unwrap_or(0);
                        return Some(path[from..].iter().map(|(name, _)| (*name).clone()).collect());
                    }
                    Some(other) if clear.contains(other.as_str()) => {}
                    Some(other) => {
                        on.insert(other);
                        path.push((other, ahead(other)));
                    }
                    None => {
                        on.remove(name.as_str());
                        clear.insert(name);
                        path.pop();
                    }
                }
            }
        }
        None
    }

    fn install(&mut self, m: &mut dyn Machine, anchor: &str, plan: BTreeMap<String, Planned>, mode: Mode, asker: Option<u32>) -> Result<(), Refusal> {
        let clash = |old: Kind, new: Kind| (old == Kind::Stop) != (new == Kind::Stop) || old.starts() && new == Kind::Restart;
        if mode == Mode::Fail {
            let taken = plan.iter().find_map(|(name, planned)| {
                let (_, job) = self.job_of(name)?;
                clash(job.kind, planned.kind).then_some((name, job.kind, planned.kind))
            });
            if let Some((name, old, new)) = taken {
                return refuse("destructive", format!("Transaction for {anchor}/{} is destructive ({name} has '{}' job queued, but '{}' is included in transaction).",
                    plan.get(anchor).map_or("", |planned| planned.kind.name()), old.name(), new.name()));
            }
        }
        // All old ones go before a new one comes: the end of one can end those of the units that require it.
        for (name, planned) in &plan {
            if let Some(number) = self.job_of(name).filter(|(_, job)| clash(job.kind, planned.kind)).map(|(number, _)| number) { self.finish(m, number, Done::Canceled); }
        }
        for (name, planned) in plan {
            let mine = name == anchor;
            if let Some((number, _)) = self.job_of(&name) {
                // One that only waits to see the unit up would never see it without this start.
                let up = self.units.get(&name).is_some_and(|unit| unit.active.is_up());
                if let Some(job) = self.jobs.get_mut(&number).filter(|job| !job.running && planned.kind == Kind::Start && !up) { job.kind = job.kind.and(Kind::Start); }
                if let Some(asker) = asker.filter(|_| mine) {
                    if let Some(job) = self.jobs.get_mut(&number) { job.askers.push(asker); }
                    if let Some(wait) = self.waits.iter_mut().find(|wait| wait.number == asker) { wait.left += 1; }
                }
                continue;
            }
            self.last_job = self.last_job.checked_add(1).unwrap_or(1);
            let askers: Vec<u32> = asker.filter(|_| mine).into_iter().collect();
            for asker in &askers {
                if let Some(wait) = self.waits.iter_mut().find(|wait| wait.number == *asker) { wait.left += 1; }
            }
            let job = Job { unit: name.clone(), kind: planned.kind, running: false, since: m.now(), askers, asked: None, forced: false, boot: false, ignore: mode == Mode::Ignore };
            self.jobs.insert(self.last_job, job);
            if let Some(unit) = self.units.get_mut(&name) { unit.job = Some(self.last_job); }
        }
        Ok(())
    }

    // The work of a pass

    /// Do all that can be done now.
    pub fn pass(&mut self, m: &mut dyn Machine) {
        self.look_at_table(m);
        self.more = false;
        for _ in 0..STEPS {
            let mut moved = false;
            for _ in 0..self.changes.len() { moved |= self.follow_changes(m); }
            for _ in 0..self.ended.len() { moved |= self.follow_ends(m); }
            moved |= self.pass_services(m);
            moved |= self.pass_triggers(m);
            moved |= self.run_jobs(m);
            if !moved { return; }
        }
        self.more = true;
    }

    /// When the next pass has something to do that no process and no descriptor tells of, in microseconds.
    pub fn next(&self, m: &dyn Machine) -> Option<u64> {
        if self.more || !self.changes.is_empty() || !self.ended.is_empty() { return Some(0); }
        let mut next: Option<u64> = None;
        let mut by = |at: u64| if at != INFINITY { next = Some(next.map_or(at, |next| next.min(at))); };
        for unit in self.units.values() {
            if let Some(at) = unit.run.next() { by(at); }
            if let Some(at) = unit.timer.next(m).filter(|_| !self.stopping) { by(at); }
        }
        for job in self.jobs.values() {
            let Some(unit) = self.units.get(&job.unit) else { return Some(0) };
            by(job.since.saturating_add(unit.def.job_timeout));
            if self.is_held(job) || unit.is_idle() { by(m.now() + SECOND / 4); }
        }
        next
    }

    fn is_for_idle(&self, job: &Job) -> bool {
        self.units.get(&job.unit).is_some_and(Unit::is_idle)
    }

    /// It waits for something of the machine, which comes or not without any job.
    fn is_held(&self, job: &Job) -> bool {
        if job.running || job.kind != Kind::Start { return false; }
        self.units.get(&job.unit).is_some_and(|unit| job.unit == "network-online.target" || unit.is_coming() || self.table_ahead(&unit.links))
    }

    /// A service of the table that is to come first has not started yet.
    fn table_ahead(&self, links: &Deps) -> bool {
        links.get(&Dep::After).into_iter().flatten()
            .any(|other| self.units.get(other).is_some_and(Unit::is_coming))
    }

    fn look_at_table(&mut self, m: &mut dyn Machine) {
        let mut changed = Vec::new();
        for (name, unit) in &mut self.units {
            let Body::Table(service) = &unit.def.body else {
                if matches!(unit.def.body, Body::Other) {
                    let active = if m.present(&unit.def.name) { Active::Active } else { Active::Inactive };
                    if active != unit.active { changed.push((name.clone(), active)); }
                }
                continue;
            };
            let table = m.table(service);
            let active = table_active(table.as_ref());
            if active != unit.active { changed.push((name.clone(), active)); }
            unit.table = table;
        }
        for (name, active) in changed { self.set_active(m, &name, active); }
    }

    fn run_jobs(&mut self, m: &mut dyn Machine) -> bool {
        let mut moved = false;
        let now = m.now();
        for number in self.jobs.keys().copied().collect::<Vec<_>>() {
            let Some(job) = self.jobs.get(&number) else { continue };
            let Some(unit) = self.units.get(&job.unit) else {
                m.log("", &format!("{}: job {number} has no unit any more, and ends", job.unit));
                self.finish(m, number, Done::Canceled);
                moved = true;
                continue;
            };
            if now >= job.since.saturating_add(unit.def.job_timeout) {
                m.log(&job.unit.clone(), &format!("{}: Job {}/{} timed out.", job.unit, job.unit, job.kind.name()));
                self.finish(m, number, Done::Timeout);
                moved = true;
                continue;
            }
            if let Some(asked) = job.asked {
                if let Some(answer) = m.answer(asked) {
                    let unit = job.unit.clone();
                    if let Err(why) = &answer { m.log(&unit, &format!("{unit}: {why}")); }
                    self.look_at_table(m);
                    self.finish(m, number, if answer.is_ok() { Done::Done } else { Done::Failed });
                    moved = true;
                }
                continue;
            }
            if job.running || !job.forced && self.is_blocked(job, number, m) { continue; }
            moved |= self.run_job(m, number);
        }
        // Whoever waits now waits for somebody that waits.
        let stuck = !moved && !self.jobs.is_empty() && self.jobs.values().all(|job| !job.running && job.asked.is_none() && !self.is_held(job));
        if stuck {
            let settled = self.changes.is_empty() && self.units.values().all(|unit| !matches!(unit.active, Active::Activating | Active::Deactivating) || unit.run.waits_to_restart());
            // Others can wait for a service that only waits for them all. That is no circle.
            let idle = self.jobs.iter().find(|(&number, job)| !job.forced && self.is_for_idle(job) && !self.is_behind(job, number)).map(|(&number, _)| number);
            if let Some(job) = idle.filter(|_| settled).and_then(|number| self.jobs.get_mut(&number)) {
                job.forced = true;
                return true;
            }
        }
        // The jobs of several requests can wait for each other, whatever else runs meanwhile.
        if !moved {
            let waiting = self.jobs.values().filter(|job| !job.running && !job.forced && !job.ignore);
            let waiting = waiting.map(|job| (job.unit.clone(), Planned { kind: job.kind, needed: false })).collect();
            let oldest = self.circle(&waiting, "").and_then(|circle| circle.iter().filter_map(|name| self.units.get(name)?.job).min());
            if let Some(job) = oldest.and_then(|number| self.jobs.get_mut(&number)) {
                job.forced = true;
                m.log(&job.unit.clone(), &format!("{}: jobs wait for each other in a circle; {}/{} goes on first", job.unit, job.unit, job.kind.name()));
                return true;
            }
        }
        moved
    }

    /// Whether the job of another unit has to be over first.
    fn is_behind(&self, job: &Job, number: u32) -> bool {
        let Some(unit) = self.units.get(&job.unit) else { return false };
        let kind = if job.kind == Kind::Restart { Kind::Stop } else { job.kind };
        let near = [Dep::After, Dep::Before].iter().flat_map(|dep| unit.links.get(dep).into_iter().flatten());
        for other in near {
            let Some((_, theirs)) = self.job_of(other).filter(|(theirs, _)| *theirs != number) else { continue };
            if self.waits_for(&job.unit, kind, other, theirs.kind) { return true; }
        }
        false
    }

    fn is_blocked(&self, job: &Job, number: u32, m: &mut dyn Machine) -> bool {
        let Some(unit) = self.units.get(&job.unit) else { return false };
        if job.ignore { return false; }
        if self.is_behind(job, number) { return true; }
        if job.kind != Kind::Start { return false; }
        if unit.is_coming() || self.table_ahead(&unit.links) { return true; }
        if job.unit == "network-online.target" { return !m.online() && m.now() < job.since + ONLINE; }
        // The others first, but not for longer than this.
        unit.is_idle() && m.now() < job.since + 5 * SECOND && self.jobs.iter().any(|(&other, job)| other != number && !self.is_for_idle(job))
    }

    /// Begin a job, or end one that has nothing to do. False if it has to wait for the state that its unit is in.
    fn run_job(&mut self, m: &mut dyn Machine, number: u32) -> bool {
        let Some(job) = self.jobs.get(&number).cloned() else { return false };
        let Some(unit) = self.units.get(&job.unit) else { return false };
        let def = unit.def.clone();
        let active = unit.active;
        let name = job.unit.as_str();
        if let Body::Table(service) = &def.body {
            let verb = match job.kind {
                Kind::Verify => { self.finish(m, number, if active.is_up() { Done::Done } else { Done::Dependency }); return true; }
                Kind::Start if active.is_up() => { self.finish(m, number, Done::Done); return true; }
                Kind::Stop if active.is_down() => { self.finish(m, number, Done::Done); return true; }
                kind => kind.name(),
            };
            let asked = m.ask(service, verb);
            if let Some(job) = self.jobs.get_mut(&number) { (job.running, job.asked) = (true, Some(asked)); }
            return true;
        }
        match job.kind {
            Kind::Verify => {
                if active == Active::Activating && !unit.run.lost_restart() { return false; }
                if !active.is_up() { m.log(name, &format!("{name} is {}.", active.name())); }
                self.finish(m, number, if active.is_up() { Done::Done } else { Done::Dependency });
            }
            Kind::Start => match active {
                Active::Active | Active::Reloading => self.finish(m, number, Done::Done),
                Active::Deactivating => return false,
                Active::Activating if !unit.run.waits_to_restart() => self.mark(number),
                _ => {
                    // What this one cannot be without, and what comes before it, has to be there by now.
                    let missing = [Dep::Requisite, Dep::BindsTo].iter().flat_map(|dep| unit.links.get(dep).into_iter().flatten())
                        .find(|other| unit.links.get(&Dep::After).is_some_and(|after| after.contains(*other)) && self.units.get(*other).is_some_and(|other| !other.active.is_up()));
                    if let Some(missing) = missing.filter(|_| !job.ignore) {
                        m.log(name, &format!("{missing} is not active."));
                        m.log(name, &format!("Dependency failed for {name}."));
                        self.finish(m, number, Done::Dependency);
                        return true;
                    }
                    if name == "network-online.target" && !m.online() {
                        m.log(name, &format!("{name}: no network after {} s", ONLINE / SECOND));
                        self.finish(m, number, Done::Timeout);
                        return true;
                    }
                    self.mark(number);
                    self.start(m, name, number);
                }
            },
            Kind::Stop | Kind::Restart => {
                if active.is_down() || unit.run.waits_to_restart() {
                    self.forget_restart(m, name);
                    if job.kind == Kind::Stop {
                        self.finish(m, number, Done::Done);
                    } else if let Some(job) = self.jobs.get_mut(&number) {
                        (job.kind, job.running) = (Kind::Start, false);
                    }
                } else {
                    self.mark(number);
                    // Also one that ends on its own already: it must not start again by itself after that.
                    self.stop(m, name);
                }
            }
            Kind::Reload => {
                if !active.is_up() { self.finish(m, number, Done::Failed); return true; }
                if active == Active::Reloading { return false; }
                self.mark(number);
                self.start_reload(m, name);
            }
        }
        true
    }

    fn mark(&mut self, number: u32) {
        if let Some(job) = self.jobs.get_mut(&number) { job.running = true; }
    }

    /// Begin to start a unit whose turn it is.
    fn start(&mut self, m: &mut dyn Machine, name: &str, number: u32) {
        let Some(unit) = self.units.get(name) else { return };
        let def = unit.def.clone();
        let now = m.now();
        if let Body::Other = def.body {
            m.log(name, &format!("{name}: units of this type are not started here"));
            return self.finish(m, number, Done::Unsupported);
        }
        if unit.starts_too_often(now) {
            m.log(name, &format!("{name}: Start request repeated too quickly."));
            let result = if unit.result == Outcome::Success { Outcome::StartLimit } else { unit.result };
            self.fail(m, name, result);
            return self.refused_too_often(m, name, number);
        }
        let stamp = (now, m.wall());
        let asserts = all_hold(m, &def.asserts);
        let conditions = all_hold(m, &def.conditions);
        if let Some(unit) = self.units.get_mut(name) {
            unit.times.condition = stamp;
            (unit.conditions, unit.asserts) = (Some(conditions.is_none()), Some(asserts.is_none()));
        }
        if let Some(wrong) = conditions {
            m.log(name, &format!("{name} skipped, unmet condition check Condition{}={}{}", wrong.kind, if wrong.negated { "!" } else { "" }, wrong.value));
            return self.finish(m, number, Done::Done);
        }
        if let Some(wrong) = asserts {
            m.log(name, &format!("{name}: Starting requested but asserts failed: Assert{}={}{}", wrong.kind, if wrong.negated { "!" } else { "" }, wrong.value));
            return self.finish(m, number, Done::Assert);
        }
        let invocation = format!("{:016x}{:016x}", m.random(u64::MAX), m.random(u64::MAX));
        if let Some(unit) = self.units.get_mut(name) {
            unit.starts.push_back(now);
            while unit.starts.len() > (def.limit_burst as usize).clamp(1, STARTS) { unit.starts.pop_front(); }
            unit.not_held.clear();
            unit.invocation = invocation;
            unit.result = Outcome::Success;
        }
        match &def.body {
            Body::Service(_) => self.start_service(m, name),
            Body::Timer(_) => self.start_timer(m, name),
            Body::Socket(_) => self.start_socket(m, name),
            _ => {
                let level = match name { "reboot.target" => Some(Level::Reboot), "poweroff.target" => Some(Level::PowerOff), "halt.target" => Some(Level::Halt), "rescue.target" => Some(Level::Rescue), _ => None };
                self.set_active(m, name, Active::Active);
                if self.loader.any() { m.log(name, &format!("Reached target {name}.")); }
                if let Some(level) = level { m.level(level); }
            }
        }
    }

    fn stop(&mut self, m: &mut dyn Machine, name: &str) {
        let Some(def) = self.units.get(name).map(|unit| unit.def.clone()) else { return };
        match &def.body {
            Body::Service(_) => self.stop_service(m, name),
            Body::Timer(_) => self.stop_timer(m, name),
            Body::Socket(_) => self.stop_socket(m, name),
            Body::Target => {
                self.set_active(m, name, Active::Inactive);
                if self.loader.any() { m.log(name, &format!("Stopped target {name}.")); }
                if name == "rescue.target" && !self.stopping { m.level(Level::Usual); }
            }
            _ => {}
        }
    }

    /// A unit that could not be started at all.
    pub(crate) fn fail(&mut self, m: &mut dyn Machine, name: &str, result: Outcome) {
        if let Some(unit) = self.units.get_mut(name) { unit.result = result; unit.run.failed(); }
        m.log(name, &format!("{name}: Failed with result '{}'.", result.name()));
        self.set_active(m, name, Active::Failed);
        // It can have been failed before, which is no change.
        self.settle(m, name);
    }

    pub(crate) fn set_active(&mut self, m: &mut dyn Machine, name: &str, active: Active) {
        let stamp = (m.now(), m.wall());
        let Some(unit) = self.units.get_mut(name) else { return };
        let old = std::mem::replace(&mut unit.active, active);
        if old == active { return; }
        unit.times.change = stamp;
        if old.is_down() && !active.is_down() { unit.times.inactive_exit = stamp; }
        if !old.is_down() && active.is_down() { unit.times.inactive_enter = stamp; }
        if !old.is_up() && active.is_up() { unit.times.active_enter = stamp; }
        if old.is_up() && !active.is_up() { unit.times.active_exit = stamp; }
        self.changes.push_back((name.into(), old));
        self.settle(m, name);
    }

    /// End the job of a unit when the unit is where the job wants it, or cannot get there.
    pub(crate) fn settle(&mut self, m: &mut dyn Machine, name: &str) {
        let Some(unit) = self.units.get(name) else { return };
        let Some((number, job)) = self.job_of(name) else { return };
        if !job.running || job.asked.is_some() { return; }
        let waits = unit.run.waits_to_restart();
        let done = match (job.kind, unit.active) {
            (Kind::Start, Active::Active) => Some(Done::Done),
            (Kind::Start, Active::Inactive) => Some(Done::Done),
            (Kind::Start, Active::Failed) => Some(Done::Failed),
            (Kind::Start, Active::Activating) if waits => Some(if unit.result == Outcome::Success { Done::Done } else { Done::Failed }),
            (Kind::Stop, Active::Inactive | Active::Failed) => Some(Done::Done),
            (Kind::Reload, Active::Active) => Some(if unit.run.reloaded() { Done::Done } else { Done::Failed }),
            (Kind::Reload, active) if active != Active::Reloading => Some(Done::Failed),
            (Kind::Restart, Active::Inactive | Active::Failed) => {
                if let Some(job) = self.jobs.get_mut(&number) { (job.kind, job.running) = (Kind::Start, false); }
                None
            }
            _ => None,
        };
        if let Some(done) = done { self.finish(m, number, done); }
    }

    pub fn cancel(&mut self, m: &mut dyn Machine, number: u32) -> bool {
        let there = self.jobs.contains_key(&number);
        if there { self.finish(m, number, Done::Canceled); }
        there
    }

    pub(crate) fn finish(&mut self, m: &mut dyn Machine, number: u32, done: Done) {
        let mut left = VecDeque::from([(number, done)]);
        while let Some((number, done)) = left.pop_front() {
            let Some(job) = self.jobs.remove(&number) else { continue };
            let name = job.unit.as_str();
            if let Some(unit) = self.units.get_mut(name).filter(|unit| unit.job == Some(number)) { unit.job = None; }
            self.ended.push_back((name.into(), done));
            match (job.kind, done) {
                (Kind::Start, Done::Failed | Done::Timeout) => m.log(name, &format!("Failed to start {name}.")),
                (Kind::Reload, Done::Failed) => m.log(name, &format!("Reload failed for {name}.")),
                (_, Done::Dependency) => m.log(name, &format!("{name}: Job {name}/{} failed with result 'dependency'.", job.kind.name())),
                _ => {}
            }
            let result = self.units.get(name).map_or("", |unit| unit.result.name());
            for asker in &job.askers { self.told(*asker, Some(format!("job {name} {} {} {result}", job.kind.name(), done.name()))); }
            if done != Done::Done && matches!(job.kind, Kind::Start | Kind::Verify) {
                let links = self.units.get(name).map(|unit| &unit.links);
                for other in [Dep::RequiredBy, Dep::RequisiteOf, Dep::BoundBy].iter().flat_map(|dep| links.and_then(|links| links.get(dep)).into_iter().flatten()) {
                    let Some(theirs) = self.units.get(other).and_then(|unit| unit.job) else { continue };
                    if !self.jobs.get(&theirs).is_some_and(|job| matches!(job.kind, Kind::Start | Kind::Verify) && !job.ignore) { continue; }
                    m.log(other, &format!("Dependency failed for {other}."));
                    left.push_back((theirs, Done::Dependency));
                }
            }
        }
    }

    /// Do what follows from the end of a job, whatever its end was. A unit that is still down has no new state that
    /// would tell anybody: its timers and sockets, its own restart, and what a connection was to have.
    fn follow_ends(&mut self, m: &mut dyn Machine) -> bool {
        let Some((name, done)) = self.ended.pop_front() else { return false };
        // Another job is there already, and its end will be told.
        let Some(unit) = self.units.get(&name).filter(|unit| unit.job.is_none()) else { return true };
        if unit.run.lost_restart() {
            // The start that was to end the wait came to nothing.
            let bad = unit.result != Outcome::Success && !matches!(done, Done::Done | Done::Canceled);
            if bad { let result = unit.result; self.fail(m, &name, result); } else { self.forget_restart(m, &name); }
        }
        self.tell_triggers(m, &name);
        self.collect_instances(m, &name);
        true
    }

    /// Timers and sockets wait again once their unit is down.
    fn tell_triggers(&mut self, m: &mut dyn Machine, name: &str) {
        if self.stopping { return; }
        let triggers: Vec<String> = self.units.get(name).into_iter().flat_map(|unit| unit.links(Dep::TriggeredBy)).cloned().collect();
        for other in triggers { self.triggered_changed(m, &other, name); }
    }

    /// Do what follows from new states: for units that hang on others, and for timers and sockets.
    fn follow_changes(&mut self, m: &mut dyn Machine) -> bool {
        let Some((name, old)) = self.changes.pop_front() else { return false };
        let Some(unit) = self.units.get(&name) else { return true };
        let (active, result, links) = (unit.active, unit.result, unit.links.clone());
        let others = |dep: Dep| links.get(&dep).cloned().unwrap_or_default();
        let asked = unit.job.is_some();
        if active.is_down() && !old.is_down() && !self.stopping {
            // Those bound to this one cannot be without it. A restart has their jobs already.
            for other in others(Dep::BoundBy) {
                if self.units.get(&other).is_some_and(|unit| !unit.active.is_down() && unit.job.is_none()) && !asked {
                    let _ = self.ask(m, &other, Kind::Stop, Mode::Replace, None);
                }
            }
            for other in others(Dep::UpheldBy) {
                if self.units.get(&other).is_some_and(|unit| unit.active.is_up() && unit.job.is_none()) && !asked {
                    let _ = self.ask(m, &name, Kind::Start, Mode::Replace, None);
                }
            }
            for dep in [Dep::Requires, Dep::Wants, Dep::BindsTo] {
                for other in others(dep) { self.stop_unneeded(m, &other); }
            }
        }
        if !self.stopping {
            let failed = active == Active::Failed && old != Active::Failed;
            let went_well = active == Active::Inactive && !old.is_down() && result == Outcome::Success;
            let (dep, word) = if failed { (Dep::OnFailure, "OnFailure") } else { (Dep::OnSuccess, "OnSuccess") };
            let next = if failed || went_well { others(dep) } else { BTreeSet::new() };
            if !next.is_empty() { m.log(&name, &format!("{name}: Triggering {word}= dependencies.")); }
            for other in next {
                let cause = self.units.get(&name).map_or_else(Vec::new, |unit| unit.monitor(&name));
                if let Err(why) = self.ask(m, &other, Kind::Start, Mode::Replace, None) {
                    m.log(&name, &format!("{name}: Failed to enqueue {word}= job, ignoring: {}", why.text));
                } else if let Some(unit) = self.units.get_mut(&other) {
                    unit.cause = cause;
                }
            }
        }
        self.tell_triggers(m, &name);
        self.collect_instances(m, &name);
        true
    }

    fn stop_unneeded(&mut self, m: &mut dyn Machine, name: &str) {
        let Some(unit) = self.units.get(name).filter(|unit| unit.def.unneeded && unit.active.is_up() && unit.job.is_none()) else { return };
        let users = [Dep::RequiredBy, Dep::WantedBy, Dep::BoundBy, Dep::UpheldBy].iter().flat_map(|dep| unit.links.get(dep).into_iter().flatten());
        let needed = users.filter_map(|other| self.units.get(other)).any(|unit| !unit.active.is_down() || unit.job.is_some());
        if !needed { let _ = self.ask(m, name, Kind::Stop, Mode::Replace, None); }
    }

    /// Instances for connections go when they are done. Of those that failed, the newest stay.
    fn collect_instances(&mut self, m: &mut dyn Machine, name: &str) {
        let Some(unit) = self.units.get_mut(name).filter(|unit| unit.from_socket.is_some() && unit.job.is_none()) else { return };
        if let Some(connection) = unit.run.connection.take_if(|_| unit.active.is_down()) { m.close(&[connection]); }
        match unit.active {
            Active::Inactive => self.remove(name),
            Active::Failed => {
                let mut failed: Vec<(u64, String)> = self.units.iter().filter(|(_, unit)| unit.from_socket.is_some() && unit.active == Active::Failed && unit.job.is_none())
                    .map(|(name, unit)| (unit.times.change.0, name.clone())).collect();
                failed.sort();
                let gone = failed.len().saturating_sub(FAILED_INSTANCES);
                for (_, name) in &failed[..gone] { self.remove(name); }
            }
            _ => {}
        }
    }

    pub fn reset_failed(&mut self, m: &mut dyn Machine, name: Option<&str>) {
        let names: Vec<String> = match name {
            Some(name) => vec![self.name_of(name).to_string()],
            None => self.units.keys().cloned().collect(),
        };
        for name in names {
            let Some(unit) = self.units.get_mut(&name) else { continue };
            unit.starts.clear();
            unit.run.restarts = 0;
            if unit.active == Active::Failed && !matches!(unit.def.body, Body::Table(_)) {
                unit.result = Outcome::Success;
                unit.run.reset();
                unit.timer.reset();
                unit.socket.reset();
                self.set_active(m, &name, Active::Inactive);
            }
        }
    }

    /// Stop everything, in order, for a shutdown. From here on nothing starts: `ask` refuses it, no timer elapses, no
    /// socket takes anything, and no service waits for its next start.
    pub fn stop_all(&mut self, m: &mut dyn Machine) {
        self.stopping = true;
        for number in self.jobs.keys().copied().collect::<Vec<_>>() { self.finish(m, number, Done::Canceled); }
        for name in self.units.iter().filter(|(_, unit)| unit.run.waits_to_restart()).map(|(name, _)| name.clone()).collect::<Vec<_>>() { self.forget_restart(m, &name); }
        self.changes.clear();
        let up: Vec<String> = self.units.iter()
            .filter(|(_, unit)| !matches!(unit.def.body, Body::Table(_) | Body::Other | Body::Target) && !unit.active.is_down())
            .map(|(name, _)| name.clone()).collect();
        let plan = up.into_iter().map(|name| (name, Planned { kind: Kind::Stop, needed: false })).collect();
        // Two orders that make a circle: the guard in `run_jobs` lets one of them go on.
        let _ = self.install(m, "", plan, Mode::Replace, None);
    }

    pub fn all_stopped(&self) -> bool {
        self.stopping && self.jobs.is_empty()
    }

    /// Start again what belongs to the system, after a shutdown that the kernel refused.
    pub fn resume(&mut self, m: &mut dyn Machine) {
        self.stopping = false;
        for name in ["shutdown.target", "reboot.target", "poweroff.target", "halt.target"] {
            if self.units.get(name).is_some_and(|unit| !unit.active.is_down()) { self.set_active(m, name, Active::Inactive); }
        }
        let wanted: Vec<String> = self.units.iter().filter(|(_, unit)| matches!(unit.def.body, Body::Target) && unit.active.is_up()).map(|(name, _)| name.clone()).collect();
        for name in wanted {
            let others: Vec<String> = self.units.get(&name).into_iter().flat_map(|unit| unit.links(Dep::Wants).chain(unit.links(Dep::Requires))).cloned().collect();
            for other in others {
                let _ = self.ask(m, &other, Kind::Start, Mode::Replace, None);
            }
        }
    }

    /// systemd's word for how the system is.
    pub fn system_state(&self) -> &'static str {
        if self.stopping { "stopping" }
        else if self.unit("rescue.target").is_some_and(|unit| unit.active.is_up()) { "maintenance" }
        else if self.is_starting() { "starting" }
        else if self.units.values().any(|unit| unit.active == Active::Failed) { "degraded" }
        else { "running" }
    }
}

pub(crate) fn table_active(table: Option<&Table>) -> Active {
    match table.map_or("", |table| table.state.as_str()) {
        "running" | "done" => Active::Active,
        "waiting" | "backoff" | "crash-loop" => Active::Activating,
        "stopping" => Active::Deactivating,
        "failed" => Active::Failed,
        _ => Active::Inactive,
    }
}

/// The first check that does not hold. Of those that trigger, one has to.
fn all_hold(m: &mut dyn Machine, conditions: &[Condition]) -> Option<Condition> {
    let mut trigger = None;
    for condition in conditions {
        let holds = m.holds(condition) != condition.negated;
        if condition.triggers {
            trigger = Some((trigger.is_some_and(|(before, _)| before) || holds, condition));
        } else if !holds {
            return Some(condition.clone());
        }
    }
    trigger.filter(|(any, _)| !any).map(|(_, condition)| condition.clone())
}

impl Unit {
    fn new(def: Definition) -> Self {
        Self {
            def: Rc::new(def), links: Deps::new(), active: Active::Inactive, result: Outcome::Success, job: None, times: Times::default(),
            invocation: String::new(), starts: VecDeque::new(), conditions: None, asserts: None, cause: Vec::new(), run: Run::default(),
            timer: TimerRun::default(), socket: SocketRun::default(), from_socket: None, table: None, description: None,
            not_held: Vec::new(),
        }
    }

    fn is_idle(&self) -> bool {
        self.def.service().is_some_and(|service| service.is() == ServiceType::Idle)
    }

    /// A service of the table that starts soon without anybody asking.
    fn is_coming(&self) -> bool {
        self.table.as_ref().is_some_and(|table| table.coming)
    }

    pub fn description(&self) -> &str {
        self.description.as_deref().unwrap_or(&self.def.description)
    }

    /// The word for the state within the type of the unit.
    pub fn sub(&self) -> &'static str {
        if let Some(table) = &self.table {
            return match table.state.as_str() {
                "running" => "running",
                "done" => "exited",
                "backoff" | "crash-loop" => "auto-restart",
                "waiting" => "waiting",
                "stopping" => "stop-sigterm",
                "failed" => "failed",
                _ => "dead",
            };
        }
        match (&self.def.body, self.active) {
            (_, Active::Failed) => "failed",
            (Body::Service(_), _) => self.run.sub(),
            (Body::Timer(_), _) => self.timer.sub(),
            (Body::Socket(_), _) => self.socket.sub(),
            (Body::Target, Active::Active) => "active",
            (Body::Other, Active::Active) => match self.def.name.kind() { "mount" => "mounted", "device" => "plugged", _ => "active" },
            _ => "dead",
        }
    }

    pub(crate) fn starts_too_often(&self, now: u64) -> bool {
        let (interval, burst) = (self.def.limit_interval, self.def.limit_burst as usize);
        interval > 0 && burst > 0 && self.starts.iter().filter(|&&at| now.saturating_sub(at) < interval).count() >= burst
    }

    pub fn links(&self, dep: Dep) -> impl Iterator<Item = &String> {
        self.links.get(&dep).into_iter().flatten()
    }

    /// The variables that tell a unit of `OnFailure=` what happened.
    fn monitor(&self, name: &str) -> Vec<(String, String)> {
        let (code, status) = self.run.exit_words();
        [("MONITOR_SERVICE_RESULT", self.result.name().to_string()), ("MONITOR_EXIT_CODE", code), ("MONITOR_EXIT_STATUS", status),
            ("MONITOR_INVOCATION_ID", self.invocation.clone()), ("MONITOR_UNIT", name.into())].into_iter().map(|(key, value)| (key.to_string(), value)).collect()
    }
}

/// The names of all links of a unit for `show`, in the order of the manual.
pub fn link_names() -> impl Iterator<Item = (Dep, &'static str)> {
    DEPS.iter().map(|(dep, name, _)| (*dep, *name))
}

impl Notify {
    pub fn name(self) -> &'static str {
        match self { Notify::None => "none", Notify::Main => "main", Notify::Exec => "exec", Notify::All => "all" }
    }
}
