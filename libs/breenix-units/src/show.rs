//! What init tells of its units: the properties of `systemctl show`, by their names there, and the lists.
//!
//! A property is told when it is so here. What a unit file asks for and does not get stands in `NotInForce=`, and
//! its own property has the value that holds.

use bu_time::Timestamp;

use crate::{
    command::Command,
    manager::{link_names, Machine, Manager, Unit},
    names,
    service::{shown, Process},
    span::{self, INFINITY, SECOND},
    unit::{self, Body, Exec, Home, KillMode, Load, Preserve, Protection, Restart, Service, ServiceType, Step, Stream, System, Trigger, STEPS},
};

pub type Properties = Vec<(String, String)>;

fn yes(on: bool) -> String {
    if on { "yes" } else { "no" }.into()
}

/// A time on the wall as `Thu 2026-12-31 10:00:00 EST`.
pub fn date(m: &dyn Machine, at: i64) -> String {
    if at <= 0 { return String::new(); }
    let stamp = Timestamp::new(at.div_euclid(SECOND as i64), 0);
    stamp.ok().and_then(|stamp| m.zone().format(stamp, "%a %Y-%m-%d %H:%M:%S %Z").ok()).unwrap_or_default()
}

fn joined<'a>(words: impl IntoIterator<Item = &'a String>) -> String {
    words.into_iter().map(String::as_str).collect::<Vec<_>>().join(" ")
}

struct Shown<'a> {
    m: &'a mut dyn Machine,
    out: Properties,
}

impl Shown<'_> {
    fn put(&mut self, key: &str, value: impl Into<String>) {
        self.out.push((key.into(), value.into()));
    }
    /// Only when there is something to tell.
    fn some(&mut self, key: &str, value: String) {
        if !value.is_empty() { self.put(key, value); }
    }
    /// Both clocks of one moment.
    fn moment(&mut self, key: &str, (now, wall): (u64, i64)) {
        let date = date(self.m, wall);
        self.some(key, date);
        self.put(&format!("{key}Monotonic"), now.to_string());
    }
}

/// What everybody may see of a unit whose files not everybody can read: how it is, and nothing that they say.
const STATE: [&str; 39] = [
    "Id", "Names", "LoadState", "ActiveState", "SubState", "FragmentPath", "DropInPaths", "UnitFileState", "UnitFilePreset", "NeedDaemonReload",
    "Job", "InvocationID", "Processes", "ConditionResult", "AssertResult", "Transient", "Result", "ReloadResult", "NRestarts", "MainPID", "ControlPID",
    "StatusText", "StatusErrno", "ExecMainPID", "ExecMainCode", "ExecMainStatus", "NConnections", "NAccepted", "NRefused", "StateChangeTimestamp",
    "InactiveExitTimestamp", "ActiveEnterTimestamp", "ActiveExitTimestamp", "InactiveEnterTimestamp", "ConditionTimestamp", "ExecMainStartTimestamp",
    "ExecMainExitTimestamp", "TableState", "Type",
];

/// All properties of a unit, which has to be known. `NotShown=` names those that only root may see.
pub fn unit(manager: &Manager, m: &mut dyn Machine, name: &str, root: bool) -> Properties {
    let all = everything(manager, m, name);
    if root || manager.unit(name).is_none_or(|unit| unit.def.open) { return all; }
    let (mut shown, hidden): (Properties, Properties) = all.into_iter().partition(|(key, _)| STATE.contains(&key.strip_suffix("Monotonic").unwrap_or(key)));
    let mut names: Vec<String> = hidden.into_iter().map(|(key, _)| key).collect();
    names.dedup();
    shown.push(("NotShown".into(), names.join(" ")));
    shown
}

fn everything(manager: &Manager, m: &mut dyn Machine, name: &str) -> Properties {
    let name = manager.name_of(name);
    let Some(unit) = manager.units.get(name) else { return Vec::new() };
    let mut to = Shown { m, out: Vec::new() };
    let def = &unit.def;
    match &def.body {
        Body::Service(service) => about_service(&mut to, unit, service),
        Body::Timer(timer) => {
            to.some("Unit", timer.unit.clone().unwrap_or_default());
            for (index, trigger) in timer.triggers.iter().enumerate() {
                let next = unit.timer.each.get(index).copied().flatten();
                match trigger {
                    Trigger::After(kind, span) => {
                        let next = next.map_or("infinity".into(), span::show);
                        to.put("TimersMonotonic", format!("{{ {kind}USec={} ; next_elapse={next} }}", span::show(*span)));
                    }
                    Trigger::Calendar(calendar) => {
                        let next = next.map(|at| date(to.m, at as i64)).unwrap_or_default();
                        to.put("TimersCalendar", format!("{{ OnCalendar={calendar} ; next_elapse={next} }}"));
                    }
                }
            }
            let next = date(to.m, unit.timer.next_real.unwrap_or(0));
            to.put("NextElapseUSecRealtime", next);
            to.put("NextElapseUSecMonotonic", span::show(unit.timer.next_monotonic.unwrap_or(INFINITY)));
            let last = date(to.m, unit.timer.last.1);
            to.put("LastTriggerUSec", last);
            to.put("LastTriggerUSecMonotonic", span::show(unit.timer.last.0));
            to.put("Result", unit.result.name());
            to.put("AccuracyUSec", span::show(timer.accuracy));
            to.put("RandomizedDelayUSec", span::show(timer.delay));
            for (key, on) in [("FixedRandomDelay", timer.fixed_delay), ("Persistent", timer.persistent), ("RemainAfterElapse", timer.remain)] {
                to.put(key, yes(on));
            }
        }
        Body::Socket(socket) => {
            for (kind, address) in &socket.listen { to.put("Listen", format!("{address} ({})", kind.name())); }
            to.some("SocketUser", socket.user.clone().unwrap_or_default());
            to.some("SocketGroup", socket.group.clone().unwrap_or_default());
            to.put("SocketMode", format!("{:04o}", socket.mode));
            to.put("DirectoryMode", format!("{:04o}", socket.folder_mode));
            to.put("Backlog", socket.backlog.to_string());
            for (key, on) in [("Accept", socket.accept), ("KeepAlive", socket.keep_alive), ("NoDelay", socket.no_delay), ("ReusePort", socket.reuse_port),
                ("RemoveOnStop", socket.remove), ("PassCredentials", socket.credentials)] { to.put(key, yes(on)); }
            to.some("Symlinks", joined(&socket.links));
            to.put("FileDescriptorName", socket.name.clone().unwrap_or_else(|| name.into()));
            to.put("MaxConnections", socket.connections.to_string());
            to.put("NConnections", manager.connections(name).to_string());
            to.put("NAccepted", unit.socket.accepted.to_string());
            to.put("NRefused", unit.socket.refused.to_string());
            to.put("TriggerLimitIntervalUSec", span::show(socket.limit_interval));
            to.put("TriggerLimitBurst", socket.limit_burst.unwrap_or(if socket.accept { 200 } else { 20 }).to_string());
            to.put("Result", unit.result.name());
        }
        Body::Table(service) => {
            if let Some(table) = to.m.table(service) {
                to.put("Type", "simple");
                to.put("MainPID", table.pid.max(0).to_string());
                to.some("User", table.user);
                to.put("Result", if table.state == "failed" { "exit-code" } else { "success" });
                // For what only `svc` has a word for.
                to.put("TableState", table.state);
            }
        }
        Body::Target | Body::Other => {}
    }
    to.put("Id", name);
    to.put("Names", joined(&def.names));
    for (dep, word) in link_names() { to.some(word, joined(unit.links(dep))); }
    to.some("Documentation", joined(&def.documentation));
    to.put("Description", unit.description());
    to.put("LoadState", def.load.name());
    if let Load::Bad(why) | Load::Error(why) = &def.load { to.put("LoadError", why.as_str()); }
    to.put("ActiveState", unit.active.name());
    to.put("SubState", unit.sub());
    to.some("FragmentPath", def.file.as_deref().map(|path| path.display().to_string()).unwrap_or_default());
    to.some("DropInPaths", joined(&def.dropins.iter().map(|path| path.display().to_string()).collect::<Vec<_>>()));
    let (state, preset) = file_state(manager, to.m, unit);
    to.some("UnitFileState", state);
    to.some("UnitFilePreset", preset);
    let mut missing = def.not_in_force.clone();
    missing.extend(unit.not_held.iter().filter(|key| !def.not_in_force.contains(key)).cloned());
    to.some("NotInForce", joined(&missing));
    let times = &unit.times;
    for (key, at) in [("StateChangeTimestamp", times.change), ("InactiveExitTimestamp", times.inactive_exit), ("ActiveEnterTimestamp", times.active_enter),
        ("ActiveExitTimestamp", times.active_exit), ("InactiveEnterTimestamp", times.inactive_enter)] { to.moment(key, at); }
    let loaded = def.load == Load::Loaded;
    let reloads = match &def.body { Body::Service(service) => !service.commands(Step::Reload).is_empty(), Body::Table(_) => true, _ => false };
    for (key, on) in [
        ("CanStart", loaded && !matches!(def.body, Body::Other)), ("CanStop", loaded && !matches!(def.body, Body::Other)), ("CanReload", loaded && reloads),
        ("CanIsolate", loaded && def.allow_isolate), ("StopWhenUnneeded", def.unneeded), ("RefuseManualStart", def.refuse_start),
        ("RefuseManualStop", def.refuse_stop), ("AllowIsolate", def.allow_isolate), ("DefaultDependencies", def.default_deps),
        ("IgnoreOnIsolate", def.ignore_on_isolate), ("NeedDaemonReload", manager.loader.is_stale(def)),
    ] { to.put(key, yes(on)); }
    to.put("JobTimeoutUSec", span::show(def.job_timeout));
    if let Some(number) = unit.job { to.put("Job", number.to_string()); }
    to.put("ConditionResult", yes(unit.conditions == Some(true)));
    to.put("AssertResult", yes(unit.asserts == Some(true)));
    to.moment("ConditionTimestamp", times.condition);
    for (key, list) in [("Conditions", &def.conditions), ("Asserts", &def.asserts)] {
        let list: Vec<String> = list.iter().map(|one| format!("{}={}{}{}", one.kind, if one.triggers { "|" } else { "" }, if one.negated { "!" } else { "" }, one.value)).collect();
        to.some(key, list.join("; "));
    }
    to.put("Transient", yes(false));
    to.put("StartLimitIntervalUSec", span::show(def.limit_interval));
    to.put("StartLimitBurst", def.limit_burst.to_string());
    to.some("InvocationID", unit.invocation.clone());
    let processes = match (&def.body, unit.table.as_ref()) {
        (_, Some(table)) if table.pid > 0 => vec![table.pid],
        _ => manager.tag_of(name).map(|tag| to.m.processes(tag)).unwrap_or_default(),
    };
    to.some("Processes", joined(&processes.iter().map(i32::to_string).collect::<Vec<_>>()));
    to.out
}

/// How a unit is enabled, and what the presets say.
fn file_state(manager: &Manager, m: &dyn Machine, unit: &Unit) -> (String, String) {
    if let Body::Table(name) = &unit.def.body {
        if unit.def.load == Load::Masked { return ("masked".into(), String::new()); }
        return (if m.table(name).is_some_and(|table| table.enabled) { "enabled" } else { "disabled" }.into(), String::new());
    }
    let Some(units) = manager.loader.units() else { return Default::default() };
    let state = match unit.def.file {
        None if unit.def.load != Load::Masked => {
            if crate::load::builtin(unit.def.name.as_str()).is_none() { return Default::default(); }
            "static".into()
        }
        _ => units.state(&unit.def.name).map_or(String::new(), |state| state.name().into()),
    };
    (state, units.presets().rule(&unit.def.name).name().into())
}

fn line(command: &Command, unit: &Unit, main: bool, m: &dyn Machine) -> String {
    let run = |process: &Process| {
        let at = |(_, wall): (u64, i64)| if wall > 0 { format!("[{}]", date(m, wall)) } else { "[n/a]".into() };
        let end = match process.exit { None => "code=(null) ; status=0/0".into(), Some(exit) => shown(exit).replace(", ", " ; ") };
        format!("start_time={} ; stop_time={} ; pid={} ; {end}", at(process.started), at(process.ended), process.pid)
    };
    let process = if main { run(&unit.run.main_process) } else { run(&Process::default()) };
    format!("{{ path={} ; argv[]={} ; ignore_errors={} ; {process} }}", command.path, command.words.join(" "), yes(command.ignore))
}

fn stream(stream: &Stream) -> String {
    match stream {
        Stream::Null => "null".into(),
        Stream::Log(console) => if *console { "journal+console" } else { "journal" }.into(),
        Stream::Inherit => "inherit".into(),
        Stream::Tty => "tty".into(),
        Stream::Socket => "socket".into(),
        Stream::Named(name) => format!("fd:{name}"),
        Stream::File(path) => format!("file:{path}"),
        Stream::Append(path) => format!("append:{path}"),
        Stream::Truncate(path) => format!("truncate:{path}"),
        Stream::Data(_) => "data".into(),
    }
}

fn about_service(to: &mut Shown, unit: &Unit, service: &Service) {
    let kind = match service.is() {
        ServiceType::Simple => "simple", ServiceType::Exec => "exec", ServiceType::Forking => "forking",
        ServiceType::Oneshot => "oneshot", ServiceType::Notify => "notify", ServiceType::Idle => "idle",
    };
    let restart = match service.restart {
        Restart::No => "no", Restart::Always => "always", Restart::OnSuccess => "on-success", Restart::OnFailure => "on-failure",
        Restart::OnAbnormal => "on-abnormal", Restart::OnAbort => "on-abort", Restart::OnWatchdog => "on-watchdog",
    };
    let run = &unit.run;
    to.put("Type", kind);
    to.put("Restart", restart);
    to.some("PIDFile", service.pid_file.clone().unwrap_or_default());
    to.put("NotifyAccess", service.notify().name());
    to.put("RestartUSec", span::show(service.restart_delay));
    to.put("TimeoutStartUSec", span::show(service.start_timeout()));
    to.put("TimeoutStopUSec", span::show(service.stop_timeout));
    to.put("RuntimeMaxUSec", span::show(service.run_limit));
    to.put("WatchdogUSec", span::show(if service.watchdog == 0 { INFINITY } else { service.watchdog }));
    to.put("RemainAfterExit", yes(service.remain));
    to.put("GuessMainPID", yes(service.guess_main));
    for (key, set) in [("SuccessExitStatus", &service.success), ("RestartPreventExitStatus", &service.prevent), ("RestartForceExitStatus", &service.force)] {
        let words: Vec<String> = set.codes.iter().map(i32::to_string).chain(set.signals.iter().map(|&signal| names::signal_name(signal))).collect();
        to.some(key, joined(&words));
    }
    to.put("MainPID", run.main.unwrap_or(0).to_string());
    to.put("ControlPID", run.control.unwrap_or(0).to_string());
    to.some("StatusText", run.status.clone());
    to.put("StatusErrno", run.error.to_string());
    to.put("Result", unit.result.name());
    to.put("ReloadResult", run.reload_result.name());
    to.put("NRestarts", run.restarts.to_string());
    let process = &run.main_process;
    to.moment("ExecMainStartTimestamp", process.started);
    to.moment("ExecMainExitTimestamp", process.ended);
    to.put("ExecMainPID", process.pid.to_string());
    let (code, status) = run.exit_words();
    to.put("ExecMainCode", match code.as_str() { "" => "0", "exited" => "1", "killed" => "2", _ => "3" });
    to.put("ExecMainStatus", if code == "exited" || code.is_empty() { if status.is_empty() { "0".into() } else { status } } else { names::signal(&status).unwrap_or(0).to_string() });
    for (step, key) in STEPS {
        for (index, command) in service.commands(step).iter().enumerate() {
            let text = line(command, unit, step == Step::Start && index + 1 == service.commands(step).len(), to.m);
            to.put(key, text);
        }
    }
    about_exec(to, &service.exec);
    to.put("KillMode", match service.kill_mode { KillMode::ControlGroup => "control-group", KillMode::Mixed => "mixed", KillMode::Process => "process", KillMode::None => "none" });
    to.put("KillSignal", service.kill_signal.to_string());
    to.put("RestartKillSignal", service.restart_signal.unwrap_or(service.kill_signal).to_string());
    to.put("FinalKillSignal", service.final_signal.to_string());
    to.put("SendSIGKILL", yes(service.kill));
    to.put("SendSIGHUP", yes(service.hang_up));
    to.put("WatchdogSignal", service.watchdog_signal.to_string());
}

fn about_exec(to: &mut Shown, exec: &Exec) {
    let quoted = |text: String| if text.contains([' ', '"', '\\', '\n', '\t']) { format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n")) } else { text };
    let environment: Vec<String> = exec.environment.iter().map(|(key, value)| quoted(format!("{key}={value}"))).collect();
    to.some("Environment", joined(&environment));
    for (path, missing) in &exec.environment_files { to.put("EnvironmentFiles", format!("{path} (ignore_errors={})", yes(*missing))); }
    to.some("PassEnvironment", joined(&exec.pass));
    to.some("UnsetEnvironment", joined(&exec.unset));
    to.put("UMask", format!("{:04o}", exec.umask));
    for (name, kind) in unit::limit_names() {
        let Some((soft, hard)) = exec.limits.get(&kind) else { continue };
        let show = |value: u64| if value == INFINITY { "infinity".into() } else { value.to_string() };
        to.put(&format!("Limit{name}"), show(*hard));
        to.put(&format!("Limit{name}Soft"), show(*soft));
    }
    to.some("WorkingDirectory", exec.working.as_ref().map(|(path, missing)| format!("{}{path}", if *missing { "!" } else { "" })).unwrap_or_default());
    to.some("RootDirectory", exec.root.clone().unwrap_or_default());
    if let Some(adjust) = exec.oom { to.put("OOMScoreAdjust", adjust.to_string()); }
    to.put("Nice", exec.nice.unwrap_or(0).to_string());
    to.put("StandardInput", stream(&exec.input));
    to.put("StandardOutput", stream(exec.output.as_ref().unwrap_or(&Stream::Log(false))));
    to.put("StandardError", stream(exec.error.as_ref().unwrap_or(&Stream::Inherit)));
    to.some("TTYPath", exec.tty.clone().unwrap_or_default());
    to.some("User", exec.user.clone().unwrap_or_default());
    to.some("Group", exec.group.clone().unwrap_or_default());
    to.some("SupplementaryGroups", joined(&exec.supplementary));
    for (index, (key, ..)) in unit::FOLDERS.iter().enumerate() {
        if exec.folders[index].is_empty() { continue; }
        to.put(key, joined(&exec.folders[index]));
        to.put(&format!("{key}Mode"), format!("{:04o}", exec.folder_modes[index]));
    }
    to.put("RuntimeDirectoryPreserve", match exec.preserve { Preserve::No => "no", Preserve::Yes => "yes", Preserve::Restart => "restart" });
    to.put("IgnoreSIGPIPE", yes(!exec.keep_sigpipe));
    about_protection(to, &exec.protection);
}

fn about_protection(to: &mut Shown, has: &Protection) {
    let capabilities = |set: u64| {
        unit::CAPABILITIES.iter().enumerate().filter(|(bit, _)| set >> bit & 1 == 1).map(|(_, name)| format!("cap_{name}")).collect::<Vec<_>>().join(" ")
    };
    to.put("CapabilityBoundingSet", capabilities(has.bounding.unwrap_or(u64::MAX)));
    to.some("AmbientCapabilities", capabilities(has.ambient));
    to.put("ProtectSystem", match has.system { System::No => "no", System::Yes => "yes", System::Full => "full", System::Strict => "strict" });
    to.put("ProtectHome", match has.home { Home::No => "no", Home::Yes => "yes", Home::ReadOnly => "read-only", Home::Tmpfs => "tmpfs" });
    for (key, on) in [
        ("NoNewPrivileges", has.no_new_privileges), ("PrivateTmp", has.private_tmp), ("PrivateIPC", has.private_ipc), ("ProtectHostname", has.hostname),
        ("ProtectClock", has.clock), ("ProtectKernelModules", has.modules), ("ProtectKernelTunables", has.tunables),
        ("ProtectKernelLogs", has.kernel_log), ("ProtectControlGroups", has.control_groups), ("RestrictRealtime", has.realtime), ("RestrictSUIDSGID", has.set_user_id),
        ("LockPersonality", has.personality), ("MemoryDenyWriteExecute", has.write_execute), ("RestrictNamespaces", has.namespaces != 0),
        // These do not hold whatever a file says, and `NotInForce=` has those that one asks for.
        ("PrivateDevices", false), ("PrivateNetwork", false), ("PrivateUsers", false), ("DynamicUser", false),
    ] { to.put(key, yes(on)); }
    let folders = |list: &[(String, bool)]| list.iter().map(|(path, missing)| format!("{}{path}", if *missing { "-" } else { "" })).collect::<Vec<_>>().join(" ");
    to.some("ReadOnlyPaths", folders(&has.read_only));
    to.some("ReadWritePaths", folders(&has.read_write));
    to.some("InaccessiblePaths", folders(&has.inaccessible));
    for (key, read_only) in [("BindPaths", false), ("BindReadOnlyPaths", true)] {
        let list: Vec<String> = has.binds.iter().filter(|bind| bind.3 == read_only).map(|(from, onto, missing, _)| format!("{}{from}:{onto}", if *missing { "-" } else { "" })).collect();
        to.some(key, list.join(" "));
    }
    to.some("TemporaryFileSystem", has.empty.iter().map(|(path, read_only)| format!("{path}{}", if *read_only { ":ro" } else { "" })).collect::<Vec<_>>().join(" "));
    if let Some((allowed, set)) = &has.families {
        to.put("RestrictAddressFamilies", format!("{}{}", if *allowed { "" } else { "~" }, unit::families(set)));
    }
    if let Some((allowed, set)) = &has.calls { to.put("SystemCallFilter", format!("{}{}", if *allowed { "" } else { "~" }, joined(set))); }
    if has.native_calls { to.put("SystemCallArchitectures", "native"); }
}

/// The properties of init itself.
pub fn manager(manager: &Manager, m: &mut dyn Machine, version: &str) -> Properties {
    let mut to = Shown { m, out: Vec::new() };
    to.put("Version", version);
    to.put("NNames", manager.units.values().map(|unit| unit.def.names.len()).sum::<usize>().to_string());
    to.put("NFailedUnits", manager.units.values().filter(|unit| unit.active == crate::manager::Active::Failed).count().to_string());
    to.put("NJobs", manager.jobs.len().to_string());
    to.put("SystemState", manager.system_state());
    to.put("DefaultUnit", manager.unit("default.target").map_or(manager.loader.default(), |unit| unit.def.name.as_str()));
    to.put("UnitPath", crate::load::FOLDERS.join(" "));
    let started = to.m.wall() - to.m.now() as i64;
    to.moment("UserspaceTimestamp", (0, started));
    to.put("NeedDaemonReload", yes(manager.units.values().any(|unit| manager.loader.is_stale(&unit.def))));
    to.out
}

/// One row for each unit: its name, how it was loaded, its two states, and its description. That is the name again
/// when a file has it that the one who asks may not read.
pub fn units(manager: &Manager, root: bool) -> Vec<Vec<String>> {
    manager.units.iter().map(|(name, unit)| {
        let job = unit.job.and_then(|job| manager.jobs.get(&job)).map_or("", |job| job.kind.name());
        let description = if root || unit.def.open { unit.description() } else { name };
        vec![name.clone(), unit.def.load.name().into(), unit.active.name().into(), unit.sub().into(), job.into(), description.into()]
    }).collect()
}

/// One row for each unit file, and for each service of the table: its name, whether it is enabled, and what the presets say.
pub fn files(manager: &Manager, m: &dyn Machine) -> Vec<Vec<String>> {
    let mut all: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    for (name, state, preset) in manager.loader.units().map(|units| units.list(|_| true)).unwrap_or_default() {
        // What its link names is there, though no file is.
        let row = if name.as_str() == "default.target" && state.name() == "bad" && manager.loader.is_default_own() {
            vec![name.to_string(), "alias".into(), String::new()]
        } else {
            vec![name.to_string(), state.name().into(), preset.map_or("", |preset| preset.name()).into()]
        };
        all.insert(name.to_string(), row);
    }
    for name in m.table_names() {
        let unit = format!("{name}.service");
        if manager.loader.is_masked(&unit) { continue; }
        let state = if m.table(&name).is_some_and(|table| table.enabled) { "enabled" } else { "disabled" };
        all.insert(unit.clone(), vec![unit, state.into(), String::new()]);
    }
    for name in crate::load::builtins() { all.entry(name.into()).or_insert_with(|| vec![name.into(), "static".into(), String::new()]); }
    all.into_values().collect()
}

/// One row for each job: its number, its unit, what it does, and whether it runs or waits.
pub fn jobs(manager: &Manager) -> Vec<Vec<String>> {
    manager.jobs.iter().map(|(number, job)| {
        vec![number.to_string(), job.unit.clone(), job.kind.name().into(), if job.running { "running" } else { "waiting" }.into()]
    }).collect()
}

/// One row for each timer: when it elapses next and when it did last, in microseconds since 1970 or 0, its name, and
/// the unit that it starts.
pub fn timers(manager: &Manager, m: &dyn Machine) -> Vec<Vec<String>> {
    let offset = m.wall() - m.now() as i64;
    manager.triggering("timer").map(|(name, unit)| {
        let next = [unit.timer.next_real, unit.timer.next_monotonic.map(|at| at as i64 + offset)].into_iter().flatten().min();
        let target = match &unit.def.body { Body::Timer(timer) => timer.unit.clone().unwrap_or_default(), _ => String::new() };
        vec![next.unwrap_or(0).to_string(), unit.timer.last.1.to_string(), name.clone(), target]
    }).collect()
}

/// One row for each address: the address, its type, the socket unit, and the unit that it starts. A socket unit whose
/// file the one who asks may not read has `-` for its addresses.
pub fn sockets(manager: &Manager, root: bool) -> Vec<Vec<String>> {
    manager.triggering("socket").flat_map(|(name, unit)| {
        let Body::Socket(socket) = &unit.def.body else { return Vec::new() };
        let target = socket.service.clone().unwrap_or_else(|| {
            let runs: Vec<&String> = manager.units.iter().filter(|(_, unit)| unit.from_socket.as_ref() == Some(name)).map(|(name, _)| name).collect();
            joined(runs)
        });
        let shown = |address: String| if root || unit.def.open { address } else { "-".into() };
        socket.listen.iter().map(|(kind, address)| vec![shown(address.to_string()), kind.name().into(), name.clone(), target.clone()]).collect()
    }).collect()
}
