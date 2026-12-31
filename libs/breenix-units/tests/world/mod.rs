//! A machine for the tests: its clock goes on only when nothing is left to do, and its programs do what their names say.
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::PathBuf,
    rc::Rc,
};

use breenix_units::{
    load::{answer, look, Found, Loader},
    manager::{Connection, Exit, Launch, Level, Machine, Manager, Table},
    span::{MS, SECOND},
    unit::{Condition, Socket},
};
use bu_time::Zone;
use bu_unit::Name;

/// 2026-12-31 12:00:00 UTC.
pub const START: i64 = 1_798_718_400_000_000;

pub struct Process {
    pub tag: u64,
    /// What it takes no notice of.
    deaf: bool,
    ends: Option<(u64, Exit)>,
}

#[derive(Default)]
pub struct Machinery {
    pub now: u64,
    pub skew: i64,
    pub log: Vec<String>,
    /// Each start: the time in milliseconds, the unit, and the words.
    pub runs: Vec<(u64, String, String)>,
    pub environments: Vec<Vec<(String, String)>>,
    pub sockets: Vec<Vec<(i32, String)>>,
    pub processes: BTreeMap<i32, Process>,
    messages: Vec<(u64, i32, String)>,
    executed: Vec<(i32, bool)>,
    files: HashMap<String, i32>,
    last: i32,
    pub tables: BTreeMap<String, Table>,
    pub asked: Vec<String>,
    pub levels: Vec<Level>,
    stamps: HashMap<String, i64>,
    pub waiting: usize,
    pub closed: Vec<i32>,
    pub offline: bool,
    pub paths: Vec<String>,
    /// A program that there is not only fails.
    pub forgiving: bool,
}

impl Machine for Machinery {
    fn now(&self) -> u64 { self.now }
    fn wall(&self) -> i64 { START + self.now as i64 + self.skew }
    fn zone(&self) -> Rc<Zone> { Rc::new(Zone::utc()) }
    fn fact(&self, letter: char) -> String { format!("<{letter}>") }
    fn log(&mut self, _: &str, text: &str) { self.log.push(text.into()); }
    fn holds(&mut self, condition: &Condition) -> bool { condition.kind != "PathExists" || self.paths.contains(&condition.value) }
    fn launch(&mut self, launch: Launch) -> Result<i32, String> {
        self.last += 1;
        let (pid, now) = (self.last + 100, self.now);
        self.runs.push((now / MS, launch.unit.into(), launch.command.words.join(" ")));
        self.environments.push(launch.environment);
        self.sockets.push(launch.sockets);
        let words: Vec<&str> = launch.command.words.iter().map(String::as_str).collect();
        let number = |at: usize| words.get(at).and_then(|word| word.parse::<u64>().ok()).unwrap_or(0);
        let mut process = Process { tag: launch.tag, deaf: false, ends: None };
        self.executed.push((pid, words[0] != "/p/missing"));
        match words[0] {
            "/p/run" => process.ends = Some((now + number(1) * MS, Exit::Code(number(2) as i32))),
            "/p/crash" => process.ends = Some((now + number(1) * MS, Exit::Signal(11))),
            "/p/missing" => process.ends = Some((now, Exit::Code(203))),
            "/p/stay" => {}
            "/p/deaf" => process.deaf = true,
            "/p/ready" => self.messages.push((now + number(1) * MS, pid, words.get(2).unwrap_or(&"READY=1").to_string())),
            "/p/fork" => {
                process.ends = Some((now + number(1) * MS, Exit::Code(0)));
                self.last += 1;
                self.processes.insert(self.last + 100, Process { tag: launch.tag, deaf: false, ends: None });
                self.files.insert(words.get(2).unwrap_or(&"").to_string(), self.last + 100);
            }
            "/p/refuse" => return Err("no memory".into()),
            _ if self.forgiving => process.ends = Some((now, Exit::Code(203))),
            other => panic!("no such program: {other}"),
        }
        self.processes.insert(pid, process);
        Ok(pid)
    }
    fn signal(&mut self, process: i32, signal: i32) {
        let now = self.now;
        if let Some(process) = self.processes.get_mut(&process) {
            if signal == 9 || !process.deaf && ![18, 1].contains(&signal) { process.ends = Some((now, Exit::Signal(signal))); }
        }
    }
    fn signal_all(&mut self, tag: u64, signal: i32) {
        for pid in self.processes(tag) { self.signal(pid, signal); }
    }
    fn any_left(&mut self, tag: u64) -> bool { self.processes.values().any(|process| process.tag == tag) }
    fn processes(&mut self, tag: u64) -> Vec<i32> { self.processes.iter().filter(|(_, process)| process.tag == tag).map(|(pid, _)| *pid).collect() }
    fn has_tag(&mut self, process: i32, tag: u64) -> bool { self.processes.get(&process).is_some_and(|process| process.tag == tag) }
    fn only(&mut self, tag: u64) -> Option<i32> { let all = self.processes(tag); if all.len() == 1 { Some(all[0]) } else { None } }
    fn read_pid(&mut self, path: &str) -> Option<i32> { self.files.get(path).copied() }
    fn remove(&mut self, _: &[String], file: Option<&str>, _: Option<&str>) { if let Some(file) = file { self.files.remove(file); } }
    fn listen(&mut self, _: &str, socket: &Socket) -> Result<Vec<i32>, String> { Ok((0..socket.listen.len() as i32).map(|n| 50 + n).collect()) }
    fn accept(&mut self, _: i32) -> Option<Connection> {
        if self.waiting == 0 { return None; }
        self.waiting -= 1;
        self.last += 1;
        Some(Connection { descriptor: 1000 + self.last, peer: "127.0.0.1:7-127.0.0.1:9".into(), description: "127.0.0.1:9".into(), environment: vec![("REMOTE_ADDR".into(), "127.0.0.1".into())] })
    }
    fn close(&mut self, descriptors: &[i32]) { self.closed.extend(descriptors); }
    fn unlink(&mut self, _: &Socket) {}
    fn table(&self, name: &str) -> Option<Table> { self.tables.get(name).cloned() }
    fn table_names(&self) -> Vec<String> { self.tables.keys().cloned().collect() }
    fn enable(&mut self, name: &str, on: bool) -> Result<(), String> {
        self.tables.get_mut(name).map(|table| table.enabled = on).ok_or_else(|| "no such service".into())
    }
    fn table_alias(&self, name: &str) -> Option<String> { (name == "cron").then(|| "crond".to_string()).filter(|name| self.tables.contains_key(name)) }
    fn ask(&mut self, name: &str, verb: &str) -> u32 {
        self.asked.push(format!("{verb} {name}"));
        if let Some(table) = self.tables.get_mut(name) { table.state = if verb == "stop" { "stopped" } else { "running" }.into(); }
        self.asked.len() as u32
    }
    fn answer(&mut self, _: u32) -> Option<Result<(), String>> { Some(Ok(())) }
    fn online(&mut self) -> bool { !self.offline }
    fn level(&mut self, level: Level) { self.levels.push(level); }
    fn stamp(&mut self, timer: &str) -> Option<i64> { self.stamps.get(timer).copied() }
    fn set_stamp(&mut self, timer: &str) { let wall = self.wall(); self.stamps.insert(timer.into(), wall); }
    fn random(&mut self, below: u64) -> u64 { self.last += 1; (self.last as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) % below }
    fn present(&self, name: &Name) -> bool { name.as_str() == "-.mount" }
}

pub struct World {
    pub m: Machinery,
    pub units: Manager,
    pub root: PathBuf,
    pub root_asks: bool,
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl World {
    /// The files are names with their texts. A text of `-> PATH` is a link.
    pub fn new(test: &str, files: &[(&str, &str)]) -> Self {
        let root = std::env::temp_dir().join(format!("breenix-units-{}-{test}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        for (name, text) in files { write(&root, name, text); }
        let m = Machinery { now: 5 * SECOND, ..Machinery::default() };
        let units = Manager::new(Loader::new(&root, "multi-user.target", found(&root)));
        Self { m, units, root, root_asks: true }
    }

    pub fn boot(test: &str, files: &[(&str, &str)]) -> Self {
        let mut world = Self::new(test, files);
        world.units.begin(&mut world.m);
        world.go(0);
        world
    }

    pub fn write(&self, name: &str, text: &str) {
        write(&self.root, name, text);
    }

    pub fn reload(&mut self) {
        self.units.reload(&mut self.m, found(&self.root));
    }

    /// Let so many milliseconds go by.
    pub fn go(&mut self, ms: u64) {
        let end = self.m.now + ms * MS;
        let mut passes = 0;
        loop {
            passes += 1;
            assert!(passes < 200_000, "init has no rest: {:?}", &self.m.log[self.m.log.len().saturating_sub(20)..]);
            self.units.pass(&mut self.m);
            for (pid, started) in std::mem::take(&mut self.m.executed) { self.units.executed(&mut self.m, pid, started); }
            let now = self.m.now;
            let ended: Vec<(i32, Exit)> = self.m.processes.iter().filter_map(|(pid, p)| p.ends.filter(|(at, _)| *at <= now).map(|(_, exit)| (*pid, exit))).collect();
            let messages: Vec<(u64, i32, String)> = self.m.messages.extract_if(.., |(at, ..)| *at <= now).collect();
            let events = !ended.is_empty() || !messages.is_empty();
            for (_, pid, text) in messages { self.units.notified(&mut self.m, pid, &text); }
            for (pid, exit) in ended {
                self.m.processes.remove(&pid);
                self.units.ended(&mut self.m, pid, exit);
            }
            if events { continue; }
            let next = self.units.next(&self.m).into_iter()
                .chain(self.m.processes.values().filter_map(|p| p.ends.map(|(at, _)| at)))
                .chain(self.m.messages.iter().map(|(at, ..)| *at)).min();
            match next {
                Some(at) if at <= self.m.now => {}
                Some(at) if at <= end => self.m.now = at,
                _ if self.m.now < end => self.m.now = end,
                _ => return,
            }
        }
    }

    pub fn state(&self, name: &str) -> String {
        self.units.unit(name).map_or("none".into(), |unit| format!("{}/{} {}", unit.active.name(), unit.sub(), unit.result.name()))
    }

    /// Ask as systemctl does, let the time go by, and give the whole answer.
    pub fn ask(&mut self, line: &str, ms: u64) -> String {
        use breenix_units::request::{begin, work, Request, Task};
        let request = match Request::parse(line) { Ok(request) => request, Err(why) => return format!("error {why}\n") };
        let unknown = request.unknown(&self.units, &self.m);
        if !unknown.is_empty() { self.units.find(&mut self.m, found(&self.root), &unknown); }
        match begin(&mut self.units, &mut self.m, request) {
            Task::Told(text) => { self.go(ms); text }
            Task::Reload => { self.reload(); "ok\n".into() }
            Task::Jobs(number, head) => {
                self.go(ms);
                match self.units.finished.iter().position(|(done, _)| *done == number) {
                    Some(at) => head + &self.units.finished.swap_remove(at).1.iter().map(|line| format!("{line}\n")).collect::<String>() + "ok\n",
                    None => head + "waits\n",
                }
            }
            Task::Work(head, request) => {
                let mut out = head.into_bytes();
                if work(&mut self.units, &mut self.m, &request, self.root_asks, "1", &mut out).unwrap() {
                    self.reload();
                    out.extend(b"ok\n");
                }
                String::from_utf8(out).unwrap()
            }
        }
    }

    pub fn said(&self, text: &str) -> bool {
        self.m.log.iter().any(|line| line.contains(text))
    }

    /// What ran, without the times.
    pub fn ran(&self) -> Vec<&str> {
        self.m.runs.iter().map(|(_, _, words)| words.as_str()).collect()
    }
}

/// A look at the folders as init gets it from another process.
fn found(root: &std::path::Path) -> Found {
    let bytes = answer(look(root));
    assert!(Found::from_bytes(&bytes[..bytes.len() - 1]).is_err());
    Found::from_bytes(&bytes).unwrap()
}

fn write(root: &std::path::Path, name: &str, text: &str) {
    let path = if name.starts_with('/') { root.join(&name[1..]) } else { root.join("etc/systemd/system").join(name) };
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let _ = fs::remove_file(&path);
    match text.strip_prefix("-> ") { Some(to) => std::os::unix::fs::symlink(to, &path).unwrap(), None => fs::write(&path, text).unwrap() }
}
