//! What systemctl(1) asks init, and what init says to it. units-control(7) describes both for other programs.
//!
//! A request is one line: a verb, options as `KEY=VALUE`, and names. The last line of an answer is `ok`, or `error`
//! with a text. Words with a blank or a quote stand in double quotes.
use std::{
    fs,
    io::{self, Write},
    path::Path,
};

use bu_unit::{Change, How, Mode as Presets, Name, Outcome, Problem, Units};

use crate::{
    command, load,
    manager::{Active, Kind, Machine, Manager, Mode},
    names, show,
    unit::{Body, Load, Step},
};

/// The longest request, with its end.
pub const LINE: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verb {
    Start,
    Stop,
    Restart,
    Reload,
    ReloadOrRestart,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Files {
    Enable,
    Disable,
    Reenable,
    Preset,
    PresetAll,
    Mask,
    Unmask,
    Link,
    Revert,
    SetDefault,
    AddWants,
    AddRequires,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum List {
    Units,
    Files,
    Jobs,
    Timers,
    Sockets,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// Jobs for units. `tries` leaves alone what does not run.
    Change { verb: Verb, tries: bool, mode: Mode, wait: bool, names: Vec<String> },
    Kill { whom: String, signal: i32, names: Vec<String> },
    ResetFailed(Vec<String>),
    /// None cancels every job.
    Cancel(Vec<u32>),
    DaemonReload,
    Files { verb: Files, runtime: bool, force: bool, presets: Presets, names: Vec<String> },
    /// Without a name it is about init.
    Show(Vec<String>),
    List(List),
}

/// What there is to do for a request.
pub enum Task {
    /// The whole answer.
    Told(String),
    /// Lines to begin with. The rest comes with the end of these jobs, in `Manager::finished`.
    Jobs(u32, String),
    /// Lines to begin with. The rest is for `work`, which reads and writes files, so that init has another process
    /// do it.
    Work(String, Request),
    /// `ok` comes when all unit files were read again, which another process does too.
    Reload,
}

pub fn quoted(word: &str) -> String {
    if !word.is_empty() && !word.contains(|c: char| c.is_whitespace() || c.is_control() || ['"', '\'', '\\', ';'].contains(&c)) { return word.into(); }
    let mut out = String::from("\"");
    for c in word.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            '\n' => out += "\\n",
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out + "\""
}

fn row<S: AsRef<str>>(words: &[S]) -> String {
    words.iter().map(|word| quoted(word.as_ref())).collect::<Vec<_>>().join(" ") + "\n"
}

fn error(text: &str) -> String {
    format!("error {}\n", text.replace('\n', " "))
}

impl Request {
    pub fn parse(line: &str) -> Result<Self, String> {
        let (words, _) = command::words(line).map_err(|_| "a quote has no end")?;
        let mut words = words.into_iter().map(|word| word.text);
        let verb = words.next().ok_or("an empty request")?;
        let (mut options, mut names, mut only_names) = (Vec::new(), Vec::new(), false);
        for word in words {
            match word.split_once('=') {
                _ if !only_names && word == "--" => only_names = true,
                Some((key, value)) if !only_names => options.push((key.to_string(), value.to_string())),
                _ => names.push(word),
            }
        }
        let mut option = |wanted: &str| options.iter().position(|(key, _)| key == wanted).map(|at| options.swap_remove(at).1);
        let mut flag = |wanted: &str, usual: bool| match option(wanted).as_deref() {
            None => Ok(usual),
            Some("yes") => Ok(true),
            Some("no") => Ok(false),
            Some(_) => Err(format!("{wanted}= is yes or no")),
        };
        let change = match verb.as_str() {
            "start" | "isolate" => Some((Verb::Start, false)),
            "stop" => Some((Verb::Stop, false)),
            "restart" => Some((Verb::Restart, false)),
            "try-restart" => Some((Verb::Restart, true)),
            "reload" => Some((Verb::Reload, false)),
            "reload-or-restart" => Some((Verb::ReloadOrRestart, false)),
            "try-reload-or-restart" => Some((Verb::ReloadOrRestart, true)),
            _ => None,
        };
        let files = match verb.as_str() {
            "enable" => Some(Files::Enable),
            "disable" => Some(Files::Disable),
            "reenable" => Some(Files::Reenable),
            "preset" => Some(Files::Preset),
            "preset-all" => Some(Files::PresetAll),
            "mask" => Some(Files::Mask),
            "unmask" => Some(Files::Unmask),
            "link" => Some(Files::Link),
            "revert" => Some(Files::Revert),
            "set-default" => Some(Files::SetDefault),
            "add-wants" => Some(Files::AddWants),
            "add-requires" => Some(Files::AddRequires),
            _ => None,
        };
        let list = match verb.as_str() {
            "list-units" => Some(List::Units),
            "list-unit-files" => Some(List::Files),
            "list-jobs" => Some(List::Jobs),
            "list-timers" => Some(List::Timers),
            "list-sockets" => Some(List::Sockets),
            _ => None,
        };
        let some = |names: Vec<String>, least: usize| if names.len() < least { Err(format!("{verb} needs a name")) } else { Ok(names) };
        let request = if let Some((change, tries)) = change {
            let wait = flag("wait", true)?;
            let mode = match option("mode").as_deref() {
                None | Some("replace") => Mode::Replace,
                Some("fail") => Mode::Fail,
                Some("isolate") => Mode::Isolate,
                Some("ignore-dependencies") => Mode::Ignore,
                Some(other) => return Err(format!("mode={other} is not done here")),
            };
            let mode = if verb == "isolate" { Mode::Isolate } else { mode };
            if mode == Mode::Isolate && (names.len() != 1 || change != Verb::Start) { return Err("isolate starts one unit".into()); }
            Self::Change { verb: change, tries, mode, wait, names: some(names, 1)? }
        } else if let Some(verb) = files {
            let (runtime, force) = (flag("runtime", false)?, flag("force", false)?);
            let presets = match option("presets").as_deref() {
                None | Some("full") => Presets::Full,
                Some("enable-only") => Presets::EnableOnly,
                Some("disable-only") => Presets::DisableOnly,
                Some(_) => return Err("presets= is full, enable-only, or disable-only".into()),
            };
            let least = match verb { Files::PresetAll => 0, Files::AddWants | Files::AddRequires => 2, _ => 1 };
            Self::Files { verb, runtime, force, presets, names: some(names, least)? }
        } else if let Some(list) = list {
            Self::List(list)
        } else {
            match verb.as_str() {
                "kill" => {
                    let signal = option("signal").map_or(Ok(15), |signal| names::signal(&signal).ok_or_else(|| format!("no such signal: {signal}")))?;
                    Self::Kill { whom: option("whom").unwrap_or_else(|| "all".into()), signal, names: some(names, 1)? }
                }
                "reset-failed" => Self::ResetFailed(names),
                "cancel" => {
                    let numbers: Result<Vec<u32>, _> = names.iter().map(|name| name.parse()).collect();
                    Self::Cancel(numbers.map_err(|_| "cancel takes numbers of jobs")?)
                }
                "daemon-reload" => Self::DaemonReload,
                "show" => Self::Show(names),
                _ => return Err(format!("no such request: {verb}")),
            }
        };
        match options.first() { Some((key, _)) => Err(format!("{verb} has no option {key}=")), None => Ok(request) }
    }

    /// The names of units to start that only another look at the folders can find.
    pub fn unknown(&self, manager: &Manager, m: &dyn Machine) -> Vec<String> {
        let Self::Change { verb: Verb::Start | Verb::Restart | Verb::ReloadOrRestart, names, .. } = self else { return Vec::new() };
        names.iter().filter(|name| manager.is_unknown(m, name)).cloned().collect()
    }

    /// Whether it changes nothing, so that every user may ask it.
    pub fn is_question(&self) -> bool {
        matches!(self, Self::Show(_) | Self::List(_))
    }
}

/// Do what a request of root asks for as far as init does it itself.
pub fn begin(manager: &mut Manager, m: &mut dyn Machine, request: Request) -> Task {
    match request {
        Request::Show(_) | Request::List(_) => Task::Work(String::new(), request),
        Request::Change { verb, tries, mode, wait, names } => {
            let mut head = String::new();
            let mut wanted = Vec::new();
            for name in names {
                let unit = manager.have(m, &name).ok().and_then(|name| manager.units.get(&name));
                let down = unit.is_some_and(|unit| unit.active.is_down());
                if tries && down && unit.is_some_and(|unit| unit.def.load == Load::Loaded) { continue; }
                let reloads = unit.is_some_and(|unit| unit.active == Active::Active && match &unit.def.body {
                    Body::Service(service) => !service.commands(Step::Reload).is_empty(),
                    _ => false,
                });
                let kind = match verb {
                    Verb::Start => Kind::Start,
                    Verb::Stop => Kind::Stop,
                    Verb::Reload => Kind::Reload,
                    Verb::ReloadOrRestart if reloads => Kind::Reload,
                    Verb::Restart | Verb::ReloadOrRestart => Kind::Restart,
                };
                wanted.push((name, kind));
            }
            let (number, refused) = manager.request(m, &wanted, mode);
            for (name, why) in refused { head += &row(&["refused", &name, why.code, &why.text]); }
            if wait { return Task::Jobs(number, head); }
            manager.drop_request(number);
            Task::Told(head + "ok\n")
        }
        Request::Kill { whom, signal, names } => {
            let mut head = String::new();
            for name in names {
                if let Err(why) = manager.kill(m, &name, &whom, signal) { head += &row(&["refused", &name, "kill", &why]); }
            }
            Task::Told(head + "ok\n")
        }
        Request::ResetFailed(names) => {
            let mut head = String::new();
            if names.is_empty() { manager.reset_failed(m, None); }
            for name in names {
                if manager.unit(&name).is_some() { manager.reset_failed(m, Some(&name)); }
                else { head += &row(&["refused", &name, "not-loaded", &format!("Unit {name} not loaded.")]); }
            }
            Task::Told(head + "ok\n")
        }
        Request::Cancel(numbers) => {
            let mut head = String::new();
            let numbers = if numbers.is_empty() { manager.jobs.keys().copied().collect() } else { numbers };
            for number in numbers {
                if !manager.cancel(m, number) { head += &row(&["refused", &number.to_string(), "no-job", &format!("Job {number} does not exist.")]); }
            }
            Task::Told(head + "ok\n")
        }
        Request::DaemonReload => Task::Reload,
        Request::Files { verb, runtime, force, presets, mut names } => {
            // Whether a service of the table starts with the system is in the table.
            let mut head = String::new();
            if let Some(on) = match verb { Files::Enable | Files::Reenable => Some(true), Files::Disable => Some(false), _ => None } {
                names.retain(|name| {
                    let own = manager.have(m, name).ok().and_then(|name| manager.units.get(&name));
                    let Some(Body::Table(service)) = own.map(|unit| unit.def.body.clone()) else { return true };
                    if runtime {
                        // Without this it would be for good, and nobody would know.
                        head += &row(&["failed", &format!("{name} is a service of the table, whose list has no part that ends with this run of the system, so --runtime is not for it")]);
                        return false;
                    }
                    head += &match m.enable(&service, on) {
                        Ok(()) => row(&[if on { "enabled" } else { "disabled" }, name]),
                        Err(why) => row(&["failed", &why]),
                    };
                    false
                });
                if names.is_empty() { return Task::Told(head + "ok\n"); }
            }
            Task::Work(head, Request::Files { verb, runtime, force, presets, names })
        }
    }
}

/// The part of a request that reads or writes files, with the end of its answer. True if init has to read its unit
/// files again, and says `ok` itself after that. Who is not `root` does not see the text of files that not everybody
/// can read.
pub fn work(manager: &mut Manager, m: &mut dyn Machine, request: &Request, root: bool, version: &str, out: &mut dyn Write) -> io::Result<bool> {
    if matches!(request, Request::List(List::Units)) {
        // The services of the table are units too, although nothing names most of them.
        for name in m.table_names() { let _ = manager.have(m, &format!("{name}.service")); }
    }
    match request {
        Request::Show(names) if names.is_empty() => {
            for (key, value) in show::manager(manager, m, version) { property(out, &key, &value)?; }
        }
        Request::Show(names) => {
            if names.iter().any(|name| manager.is_unknown(m, name)) {
                if let Ok(found) = manager.loader.look() { manager.find(m, found, names); }
            }
            for (index, name) in names.iter().enumerate() {
                if index > 0 { out.write_all(b"\n")?; }
                match manager.have(m, name) {
                    Ok(real) => for (key, value) in show::unit(manager, m, &real, root) { property(out, &key, &value)?; },
                    Err(why) => out.write_all(row(&["refused", name, why.code, &why.text]).as_bytes())?,
                }
            }
        }
        Request::List(list) => {
            let rows = match list {
                List::Units => show::units(manager, root),
                List::Files => show::files(manager, m),
                List::Jobs => show::jobs(manager),
                List::Timers => show::timers(manager, m),
                List::Sockets => show::sockets(manager, root),
            };
            for words in rows { out.write_all(row(&words).as_bytes())?; }
        }
        Request::Files { verb, runtime, force, presets, names } => {
            let Some(units) = manager.loader.units() else {
                out.write_all(error("the folders of unit files cannot be read").as_bytes())?;
                return Ok(false);
            };
            let how = How { runtime: *runtime, force: *force };
            let words: Vec<&str> = names.iter().map(String::as_str).collect();
            let outcome = match verb {
                Files::Enable => units.enable(&words, how),
                Files::Disable => units.disable(&words, how),
                Files::Reenable => units.reenable(&words, how),
                Files::Preset => units.preset(&words, *presets, how),
                Files::PresetAll => units.preset_all(*presets, how),
                Files::Mask => units.mask(&words, how),
                Files::Unmask => units.unmask(&words, how),
                Files::Link => units.link_files(&words, how),
                Files::Revert => units.revert(&words),
                Files::SetDefault => match words.first().copied().unwrap_or("") {
                    word if is_fileless(&units, word) => {
                        let link = Path::new(load::FOLDERS[0]).join("default.target");
                        out.write_all(own_link(&manager.loader, &link, &Path::new(load::FOLDERS[3]).join(word), true).as_bytes())?;
                        return Ok(true);
                    }
                    word => units.set_default(word),
                },
                Files::AddWants | Files::AddRequires => match words.split_first() {
                    Some((target, words)) => {
                        let kind = if *verb == Files::AddWants { "wants" } else { "requires" };
                        if !is_fileless(&units, target) { units.depend(target, words, kind, how) }
                        else {
                            out.write_all(hang(&manager.loader, &units, &format!("{target}.{kind}"), words, how).as_bytes())?;
                            return Ok(true);
                        }
                    }
                    None => Outcome::default(),
                },
            };
            changes(&outcome, out)?;
            // It matters only to who wanted to have it started from now on.
            if !outcome.installable && matches!(verb, Files::Enable | Files::Disable | Files::Reenable | Files::Preset) { out.write_all(b"no-install\n")?; }
            return Ok(true);
        }
        _ => out.write_all(error("this is for init itself").as_bytes()).map(|()| ())?,
    }
    out.write_all(b"ok\n")?;
    Ok(false)
}

fn property(out: &mut dyn Write, key: &str, value: &str) -> io::Result<()> {
    writeln!(out, "{key}={}", value.replace('\n', " "))
}

/// Whether a name is one of init's own targets, and has no file, nor a link that masks it.
fn is_fileless(units: &Units, name: &str) -> bool {
    load::builtin(name).is_some() && Name::new(name).is_some_and(|name| matches!(units.files(&name), Err(Problem::Missing(_))))
}

/// Hangs units on one of init's own targets, by links in its `folder`. All of them have to be there before one is made.
fn hang(loader: &load::Loader, units: &Units, folder: &str, words: &[&str], how: How) -> String {
    let find = |word: &&str| {
        let name = Name::new(word).ok_or_else(|| Problem::Name((*word).into()))?;
        if name.is_template() { return Err(Problem::Template(name, folder.rsplit_once('.').map_or(folder, |(target, _)| target).into())); }
        let file = units.files(&name)?.into_iter().next().ok_or_else(|| Problem::Missing((*word).into()))?;
        Ok((units.at(how).join(folder).join(word), loader.above(&file)))
    };
    match words.iter().map(find).collect::<Result<Vec<_>, _>>() {
        Ok(links) => links.iter().map(|(link, to)| own_link(loader, link, to, how.force)).collect(),
        Err(why) => row(&["failed", &why.to_string()]),
    }
}

/// A link that has to do with one of init's own targets, as default.target to where a file of the target would be. As
/// with every other link of a unit, only a link gives way to it, and never a file that somebody wrote.
fn own_link(loader: &load::Loader, link: &Path, to: &Path, force: bool) -> String {
    let place = loader.below(link);
    let make = || -> Result<bool, Problem> {
        let wrong = |why: io::Error| Problem::Io(Some(link.into()), why);
        fs::create_dir_all(place.parent().unwrap_or(&place)).map_err(wrong)?;
        match std::os::unix::fs::symlink(to, &place) {
            Err(why) if why.kind() == io::ErrorKind::AlreadyExists => {}
            made => return made.map(|()| true).map_err(wrong),
        }
        match fs::read_link(&place) {
            // Not a link.
            Err(why) if why.kind() == io::ErrorKind::InvalidInput => return Err(Problem::Exists(link.into(), None)),
            there => match there.map_err(wrong)? {
                old if old == to => return Ok(false),
                old if !force => return Err(Problem::Exists(link.into(), Some(old))),
                _ => {}
            },
        }
        let new = place.with_file_name(format!(".link.{}", std::process::id()));
        std::os::unix::fs::symlink(to, &new).map_err(wrong)?;
        fs::rename(&new, &place).map(|()| true).map_err(|why| { let _ = fs::remove_file(&new); wrong(why) })
    };
    match make() {
        Ok(true) => row(&["made", &link.to_string_lossy(), &to.to_string_lossy()]),
        Ok(false) => String::new(),
        Err(why) => row(&["failed", &why.to_string()]),
    }
}

fn changes(outcome: &Outcome, out: &mut dyn Write) -> io::Result<()> {
    for change in &outcome.changes {
        let line = match change {
            Change::Made(link, to) => row(&["made", &link.to_string_lossy(), &to.to_string_lossy()]),
            Change::Removed(path) => row(&["removed", &path.to_string_lossy()]),
            Change::Ignored(path) => row(&["masked", &path.to_string_lossy()]),
            Change::Auxiliary(name) => row(&["auxiliary", name]),
            // One of init's own targets has no file, and is there.
            Change::Absent(_, name) if load::builtin(name).is_some() => continue,
            Change::Absent(path, name) => row(&["absent", &path.to_string_lossy(), name]),
            Change::Failed(problem) => row(&["failed", &problem.to_string()]),
        };
        out.write_all(line.as_bytes())?;
    }

    Ok(())
}
