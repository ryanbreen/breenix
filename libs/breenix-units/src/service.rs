//! The run of a service: its commands one after the other, its end, and its next start, by systemd.service(5) and
//! systemd.kill(5).
//!
//! Every phase that waits for a process has a time at which it ends without one.
use std::rc::Rc;

use crate::{
    manager::{Active, Exit, Launch, Machine, Manager, Outcome},
    names,
    span::{INFINITY, MS, SECOND},
    unit::{Body, Definition, Dep, KillMode, Notify, Preserve, Restart, Service, ServiceType, Statuses, Step},
};

/// What SIGKILL has not ended in this time is stuck in the kernel.
const KILL_WAIT: u64 = 10 * SECOND;
/// The first and the longest pause between two looks at what a service has left.
const LOOKS: (u64, u64) = (10 * MS, 500 * MS);
/// The longest text of `STATUS=`.
const STATUS: usize = 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Dead,
    Condition,
    StartPre,
    Start,
    StartPost,
    Running,
    Exited,
    Reload,
    Stop,
    StopSigterm,
    StopSigkill,
    StopPost,
    FinalSigterm,
    FinalSigkill,
    Failed,
    AutoRestart,
}

impl Phase {
    fn active(self) -> Active {
        match self {
            Phase::Dead => Active::Inactive,
            Phase::Condition | Phase::StartPre | Phase::Start | Phase::StartPost | Phase::AutoRestart => Active::Activating,
            Phase::Running | Phase::Exited => Active::Active,
            Phase::Reload => Active::Reloading,
            Phase::Failed => Active::Failed,
            _ => Active::Deactivating,
        }
    }
    fn is_signal(self) -> bool {
        matches!(self, Phase::StopSigterm | Phase::StopSigkill | Phase::FinalSigterm | Phase::FinalSigkill)
    }
}

/// One process that a service had: its number, its two times on both clocks, and its end.
#[derive(Clone, Copy, Debug, Default)]
pub struct Process {
    pub pid: i32,
    pub started: (u64, i64),
    pub ended: (u64, i64),
    pub exit: Option<Exit>,
}

#[derive(Default)]
pub struct Run {
    pub phase: Phase,
    /// Which command of the phase runs.
    index: usize,
    pub control: Option<i32>,
    pub main: Option<i32>,
    pub main_process: Process,
    pub control_process: Process,
    /// The main command says that its failure is none.
    main_ignored: bool,
    tag: u64,
    /// When the phase ends without its process.
    deadline: Option<u64>,
    /// The next look at the processes that are left, and the pause before it.
    look: Option<(u64, u64)>,
    started: u64,
    pub restarts: u32,
    restart_at: Option<u64>,
    /// Somebody asked for the end, so that no restart follows.
    asked_to_stop: bool,
    pub status: String,
    pub error: i32,
    /// When the service last said that it is well.
    watchdog: Option<u64>,
    watchdog_span: u64,
    /// The service itself told that it reloads.
    reloads_itself: bool,
    pub reload_result: Outcome,
    /// The connection that an instance serves.
    pub connection: Option<i32>,
    /// The definition that the processes were started with.
    def: Option<Rc<Definition>>,
    launched: bool,
}

impl Run {
    pub(crate) fn waits_to_restart(&self) -> bool {
        self.phase == Phase::AutoRestart
    }
    /// It waits for its next start, and no time and no job brings that any more.
    pub(crate) fn lost_restart(&self) -> bool {
        self.waits_to_restart() && self.restart_at.is_none()
    }
    pub(crate) fn reloaded(&self) -> bool {
        self.reload_result == Outcome::Success
    }
    pub(crate) fn failed(&mut self) {
        self.phase = Phase::Failed;
        self.restart_at = None;
    }
    pub(crate) fn reset(&mut self) {
        if self.phase == Phase::Failed { self.phase = Phase::Dead; }
        self.reload_result = Outcome::Success;
    }
    pub(crate) fn sub(&self) -> &'static str {
        match self.phase {
            Phase::Dead => "dead",
            Phase::Condition => "condition",
            Phase::StartPre => "start-pre",
            Phase::Start => "start",
            Phase::StartPost => "start-post",
            Phase::Running => "running",
            Phase::Exited => "exited",
            Phase::Reload => "reload",
            Phase::Stop => "stop",
            Phase::StopSigterm => "stop-sigterm",
            Phase::StopSigkill => "stop-sigkill",
            Phase::StopPost => "stop-post",
            Phase::FinalSigterm => "final-sigterm",
            Phase::FinalSigkill => "final-sigkill",
            Phase::Failed => "failed",
            Phase::AutoRestart => "auto-restart",
        }
    }
    pub(crate) fn next(&self) -> Option<u64> {
        let watchdog = self.watchdog.filter(|_| self.watchdog_span > 0).map(|at| at + self.watchdog_span);
        [self.deadline, self.look.map(|(at, _)| at), self.restart_at, watchdog].into_iter().flatten().min()
    }
    /// `$EXIT_CODE` and `$EXIT_STATUS`.
    pub(crate) fn exit_words(&self) -> (String, String) {
        match self.main_process.exit {
            None => (String::new(), String::new()),
            Some(Exit::Code(code)) => ("exited".into(), code.to_string()),
            Some(Exit::Signal(signal)) => (if [3, 4, 5, 6, 7, 8, 11, 24, 25, 31].contains(&signal) { "dumped" } else { "killed" }.into(), names::signal_name(signal)),
        }
    }
}

fn contains(set: &Statuses, exit: Exit) -> bool {
    match exit { Exit::Code(code) => set.codes.contains(&code), Exit::Signal(signal) => set.signals.contains(&signal) }
}

/// Whether this end of a process is a good one.
fn is_clean(service: &Service, exit: Exit) -> bool {
    let usual = match exit {
        Exit::Code(code) => code == 0,
        // HUP, INT, PIPE, and TERM ask a daemon to end.
        Exit::Signal(signal) => service.is() != ServiceType::Oneshot && [1, 2, 13, 15].contains(&signal),
    };
    usual || contains(&service.success, exit)
}

fn outcome(exit: Exit) -> Outcome {
    match exit { Exit::Code(_) => Outcome::ExitCode, Exit::Signal(_) => Outcome::Signal }
}

pub fn shown(exit: Exit) -> String {
    match exit {
        Exit::Code(code) => format!("code=exited, status={}", names::status(code)),
        Exit::Signal(signal) => format!("code=killed, status={signal}/{}", names::signal_name(signal)),
    }
}

impl Manager {
    /// The service of a run, as it was when the run began.
    fn service_of(&self, name: &str) -> Option<(Rc<Definition>, &Run)> {
        let unit = self.units.get(name)?;
        let def = unit.run.def.clone().unwrap_or_else(|| unit.def.clone());
        def.service()?;
        Some((def, &unit.run))
    }

    fn run(&mut self, name: &str) -> Option<&mut Run> {
        self.units.get_mut(name).map(|unit| &mut unit.run)
    }

    /// The unit as the log names it.
    pub(crate) fn title_of(&self, name: &str) -> String {
        self.units.get(name).map_or_else(|| name.to_string(), |unit| unit.title(name))
    }

    fn has_control(&self, name: &str) -> bool {
        self.units.get(name).is_some_and(|unit| unit.run.control.is_some())
    }

    pub(crate) fn start_service(&mut self, m: &mut dyn Machine, name: &str) {
        self.last_tag += 1;
        let (tag, now) = (self.last_tag, m.now());
        let Some(unit) = self.units.get_mut(name) else { return };
        let def = unit.def.clone();
        let Some(service) = def.service() else { return };
        // A start that somebody asked for begins the count anew.
        let restarts = if unit.run.phase == Phase::AutoRestart { unit.run.restarts } else { 0 };
        let connection = unit.run.connection;
        unit.run = Run { tag, restarts, connection, def: Some(def.clone()), started: now, watchdog_span: service.watchdog, ..Run::default() };
        let oneshot = !matches!(service.is(), ServiceType::Simple | ServiceType::Idle) || !service.commands(Step::StartPre).is_empty();
        if oneshot { m.log(name, &format!("Starting {}...", unit.title(name))); }
        self.enter_step(m, name, Step::Condition);
    }

    fn enter_phase(&mut self, m: &mut dyn Machine, name: &str, phase: Phase, limit: u64) {
        let at = m.now().saturating_add(limit);
        let Some(run) = self.run(name) else { return };
        run.phase = phase;
        run.look = None;
        run.deadline = (at != INFINITY).then_some(at);
        self.set_active(m, name, phase.active());
    }

    /// Run the commands of a step, or go on after it when it has none.
    fn enter_step(&mut self, m: &mut dyn Machine, name: &str, step: Step) {
        let Some((def, _)) = self.service_of(name) else { return };
        let Some(service) = def.service() else { return };
        let (phase, limit) = match step {
            Step::Condition => (Phase::Condition, service.start_timeout()),
            Step::StartPre => (Phase::StartPre, service.start_timeout()),
            Step::Start => (Phase::Start, service.start_timeout()),
            Step::StartPost => (Phase::StartPost, service.start_timeout()),
            Step::Reload => (Phase::Reload, service.start_timeout()),
            Step::Stop => (Phase::Stop, service.stop_timeout),
            Step::StopPost => (Phase::StopPost, service.stop_timeout),
        };
        if service.commands(step).is_empty() { return self.after_step(m, name, step); }
        self.enter_phase(m, name, phase, limit);
        if let Some(run) = self.run(name) { run.index = 0; }
        self.launch(m, name, step, 0);
    }

    fn after_step(&mut self, m: &mut dyn Machine, name: &str, step: Step) {
        match step {
            Step::Condition => self.enter_step(m, name, Step::StartPre),
            Step::StartPre => self.enter_step(m, name, Step::Start),
            Step::Start => self.enter_step(m, name, Step::StartPost),
            Step::StartPost => self.enter_running(m, name),
            Step::Reload => self.enter_running(m, name),
            Step::Stop => self.enter_signal(m, name, Phase::StopSigterm, Outcome::Success),
            Step::StopPost => self.enter_signal(m, name, Phase::FinalSigterm, Outcome::Success),
        }
    }

    fn launch(&mut self, m: &mut dyn Machine, name: &str, step: Step, index: usize) {
        let sockets = if step == Step::Start { self.sockets_for(m, name) } else { Vec::new() };
        let Some(unit) = self.units.get(name) else { return };
        let def = unit.run.def.clone().unwrap_or_else(|| unit.def.clone());
        let Some(service) = def.service() else { return };
        let run = &unit.run;
        let Some(command) = service.commands(step).get(index) else { return };
        let kind = service.is();
        let main = step == Step::Start && kind != ServiceType::Forking;
        let mut environment = vec![("INVOCATION_ID".to_string(), unit.invocation.clone())];
        if let Some(pid) = run.main.filter(|_| !main) { environment.push(("MAINPID".into(), pid.to_string())); }
        if matches!(step, Step::Stop | Step::StopPost) {
            environment.push(("SERVICE_RESULT".into(), unit.result.name().into()));
            let (code, status) = run.exit_words();
            if !code.is_empty() { environment.extend([("EXIT_CODE".into(), code), ("EXIT_STATUS".into(), status)]); }
        }
        environment.extend(unit.cause.iter().cloned());
        if let Some(path) = &service.pid_file { environment.push(("PIDFILE".into(), path.clone())); }
        let access = service.notify();
        let launch = Launch {
            unit: name, step, command, exec: &service.exec, tag: run.tag, environment, main, sockets,
            notify: match access { Notify::None => false, Notify::Main => main, Notify::Exec | Notify::All => true },
            watchdog: if main { service.watchdog } else { 0 }, connection: run.connection, first: !run.launched,
        };
        let result = m.launch(launch);
        let started = (m.now(), m.wall());
        let limit = if matches!(step, Step::Stop | Step::StopPost) { service.stop_timeout } else { service.start_timeout() };
        let Some(run) = self.run(name) else { return };
        run.launched = true;
        match result {
            Ok(pid) => {
                let process = Process { pid, started, ..Process::default() };
                run.index = index;
                // Each command has the time of the phase for itself.
                let at = started.0.saturating_add(limit);
                run.deadline = (at != INFINITY).then_some(at);
                if main {
                    (run.main, run.main_process, run.main_ignored) = (Some(pid), process, command.ignore);
                } else {
                    (run.control, run.control_process) = (Some(pid), process);
                }
                self.processes.insert(pid, (name.into(), main));
                if step == Step::Start && matches!(kind, ServiceType::Simple | ServiceType::Idle) { self.enter_step(m, name, Step::StartPost); }
            }
            Err(why) => {
                m.log(name, &format!("{name}: Failed to run '{}' task: {why}", step_word(step)));
                self.step_failed(m, name, step, Outcome::Resources);
            }
        }
    }

    /// The program of a process runs now, or could not be started, which its exit status tells too.
    pub fn executed(&mut self, m: &mut dyn Machine, pid: i32, started: bool) {
        let Some((name, true)) = self.processes.get(&pid).cloned() else { return };
        let Some((def, run)) = self.service_of(&name) else { return };
        let exec = def.service().is_some_and(|service| service.is() == ServiceType::Exec);
        if started && exec && run.phase == Phase::Start && run.main == Some(pid) { self.enter_step(m, &name, Step::StartPost); }
    }

    /// A command that a phase needs has failed or could not run.
    fn step_failed(&mut self, m: &mut dyn Machine, name: &str, step: Step, result: Outcome) {
        match step {
            Step::Condition | Step::StartPre | Step::Start | Step::StartPost => self.enter_signal(m, name, Phase::StopSigterm, result),
            Step::Reload => {
                if let Some(run) = self.run(name) { (run.reload_result, run.reloads_itself) = (result, false); }
                self.enter_running(m, name);
            }
            Step::Stop => self.enter_signal(m, name, Phase::StopSigterm, result),
            Step::StopPost => self.enter_signal(m, name, Phase::FinalSigterm, result),
        }
    }

    fn enter_running(&mut self, m: &mut dyn Machine, name: &str) {
        let now = m.now();
        let Some((def, run)) = self.service_of(name) else { return };
        let Some(service) = def.service() else { return };
        // It has said that it reloads, and not yet that it is ready again.
        if run.reloads_itself && run.main.is_some() {
            return self.enter_phase(m, name, Phase::Reload, service.start_timeout());
        }
        let (first, main, exit) = (!run.phase.active().is_up(), run.main, run.main_process.exit);
        // What was forked can be there although nobody knows which process is the main one.
        let lives = main.is_some() || service.is() == ServiceType::Forking && m.any_left(run.tag);
        let (since, ignored) = (run.started, run.main_ignored);
        let title = self.title_of(name);
        if lives {
            let limit = service.run_limit;
            let left = if limit == INFINITY { INFINITY } else { limit.saturating_sub(now.saturating_sub(since)) };
            self.enter_phase(m, name, Phase::Running, left);
            if let Some(run) = self.run(name) {
                run.watchdog = Some(now).filter(|_| run.watchdog_span > 0);
                // Only looks at the processes tell of the end of one that is not the main one.
                if main.is_none() { run.look = Some((now + LOOKS.1, LOOKS.1)); }
            }
            if first { m.log(name, &format!("Started {title}.")); }
            return;
        }
        let failed = exit.is_some_and(|exit| !is_clean(service, exit) && !ignored);
        let oneshot = service.is() == ServiceType::Oneshot;
        if first && !failed { m.log(name, &format!("{} {title}.", if oneshot { "Finished" } else { "Started" })); }
        if service.remain && !failed { return self.enter_phase(m, name, Phase::Exited, INFINITY); }
        match exit.filter(|_| failed) {
            Some(exit) => self.enter_signal(m, name, Phase::StopSigterm, outcome(exit)),
            None => self.enter_step(m, name, Step::Stop),
        }
    }

    /// Have the processes end that are left, and go on when there are none.
    fn enter_signal(&mut self, m: &mut dyn Machine, name: &str, phase: Phase, result: Outcome) {
        let now = m.now();
        let restarts = self.job_of(name).is_some_and(|(_, job)| job.kind == crate::manager::Kind::Restart);
        let Some(unit) = self.units.get_mut(name) else { return };
        if unit.result == Outcome::Success { unit.result = result; }
        let def = unit.run.def.clone().unwrap_or_else(|| unit.def.clone());
        let Some(service) = def.service() else { return };
        unit.run.watchdog = None;
        let kill = matches!(phase, Phase::StopSigkill | Phase::FinalSigkill);
        let (tag, main, control) = (unit.run.tag, unit.run.main, unit.run.control);
        let signal = if kill { service.final_signal }
            else if result == Outcome::Watchdog && phase == Phase::StopSigterm { service.watchdog_signal }
            else if restarts { service.restart_signal.unwrap_or(service.kill_signal) }
            else { service.kill_signal };
        let own: Vec<i32> = main.into_iter().chain(control).collect();
        let all = match service.kill_mode { KillMode::ControlGroup => signal != service.watchdog_signal || result != Outcome::Watchdog, KillMode::Mixed => kill, _ => false };
        if self.is_over(m, name) { return self.after_signal(m, name, phase); }
        if service.kill_mode != KillMode::None {
            if kill { m.log(name, &format!("{name}: Killing processes with signal SIG{}.", names::signal_name(signal))); }
            for &pid in &own { m.signal(pid, signal); }
            if all { m.signal_all(tag, signal); }
            if !kill {
                if service.hang_up { if all { m.signal_all(tag, 1); } else { own.iter().for_each(|&pid| m.signal(pid, 1)); } }
                // One that is stopped takes no other signal.
                if all { m.signal_all(tag, 18); } else { own.iter().for_each(|&pid| m.signal(pid, 18)); }
            }
        }
        self.enter_phase(m, name, phase, if kill { KILL_WAIT } else { service.stop_timeout });
        if let Some(run) = self.run(name) { run.look = Some((now + LOOKS.0, LOOKS.0)); }
    }

    /// Whether the processes that a phase waits for are gone.
    fn is_over(&self, m: &mut dyn Machine, name: &str) -> bool {
        let Some((def, run)) = self.service_of(name) else { return true };
        let Some(service) = def.service() else { return true };
        if run.main.is_some() || run.control.is_some() { return service.kill_mode == KillMode::None; }
        !matches!(service.kill_mode, KillMode::ControlGroup | KillMode::Mixed) || !m.any_left(run.tag)
    }

    fn after_signal(&mut self, m: &mut dyn Machine, name: &str, phase: Phase) {
        // What no signal ended is left behind, and is not of this unit any more.
        if let Some(run) = self.run(name) {
            let left: Vec<i32> = run.main.take().into_iter().chain(run.control.take()).collect();
            for pid in left { self.processes.remove(&pid); }
        }
        match phase {
            Phase::StopSigterm | Phase::StopSigkill => self.enter_step(m, name, Step::StopPost),
            _ => self.enter_dead(m, name),
        }
    }

    fn enter_dead(&mut self, m: &mut dyn Machine, name: &str) {
        let now = m.now();
        let job = self.job_of(name).map(|(_, job)| job.kind);
        let Some(unit) = self.units.get_mut(name) else { return };
        let def = unit.run.def.clone().unwrap_or_else(|| unit.def.clone());
        let Some(service) = def.service() else { return };
        let result = unit.result;
        let title = unit.title(name);
        if unit.run.launched && result == Outcome::Success { m.log(name, &format!("{name}: Deactivated successfully.")); }
        if result != Outcome::Success && result != Outcome::ExecCondition { m.log(name, &format!("{name}: Failed with result '{}'.", result.name())); }
        let run = &mut unit.run;
        if matches!(service.kill_mode, KillMode::Process | KillMode::None) && m.any_left(run.tag) {
            m.log(name, &format!("{name}: Unit processes remain running after unit stopped."));
        }
        if run.asked_to_stop { m.log(name, &format!("Stopped {title}.")); }
        let at = now.saturating_add(service.restart_delay);
        // A pause without an end is no restart.
        let again = !run.asked_to_stop && !self.stopping && at != INFINITY && unit.from_socket.is_none() && restarts(service, result, run.main_process.exit);
        let kept = match service.exec.preserve { Preserve::Yes => true, Preserve::Restart => again || job.is_some_and(|kind| kind != crate::manager::Kind::Stop), Preserve::No => false };
        let folders: Vec<String> = if kept { Vec::new() } else { service.exec.folders[0].iter().map(|folder| format!("/run/{folder}")).collect() };
        let private = service.exec.protection.private_tmp.then_some(unit.invocation.as_str());
        if !folders.is_empty() || service.pid_file.is_some() || private.is_some() { m.remove(&folders, service.pid_file.as_deref(), private); }
        if let Some(connection) = run.connection.take() { m.close(&[connection]); }
        (run.deadline, run.look, run.watchdog, run.def) = (None, None, None, None);
        if result == Outcome::ExecCondition { unit.result = Outcome::Success; }
        let result = unit.result;
        if again {
            unit.run.phase = Phase::AutoRestart;
            unit.run.restart_at = Some(at);
            self.set_active(m, name, Active::Activating);
            // A start that failed before the service was up is over too, although the state is the same as before.
            return self.settle(m, name);
        }
        unit.run.phase = if result == Outcome::Success { Phase::Dead } else { Phase::Failed };
        if result == Outcome::Success { unit.cause.clear(); }
        self.set_active(m, name, if result == Outcome::Success { Active::Inactive } else { Active::Failed });
    }

    pub(crate) fn stop_service(&mut self, m: &mut dyn Machine, name: &str) {
        let Some(unit) = self.units.get_mut(name) else { return };
        unit.run.asked_to_stop = true;
        let title = unit.title(name);
        let phase = unit.run.phase;
        m.log(name, &format!("Stopping {title}..."));
        match phase {
            Phase::Running | Phase::Exited => self.enter_step(m, name, Step::Stop),
            Phase::Reload | Phase::StartPost if unit.run.main.is_some() && unit.run.control.is_none() => self.enter_step(m, name, Step::Stop),
            Phase::Dead | Phase::Failed | Phase::AutoRestart => self.forget_restart(m, name),
            phase if phase.active() == Active::Deactivating => {}
            _ => self.enter_signal(m, name, Phase::StopSigterm, Outcome::Success),
        }
    }

    /// A stop while the service waits for its next start.
    pub(crate) fn forget_restart(&mut self, m: &mut dyn Machine, name: &str) {
        let Some(unit) = self.units.get_mut(name).filter(|unit| unit.run.waits_to_restart()) else { return };
        unit.run.restart_at = None;
        unit.run.phase = Phase::Dead;
        unit.result = Outcome::Success;
        self.set_active(m, name, Active::Inactive);
    }

    pub(crate) fn start_reload(&mut self, m: &mut dyn Machine, name: &str) {
        m.log(name, &format!("Reloading {name}..."));
        if let Some(run) = self.run(name) { run.reload_result = Outcome::Success; }
        self.enter_step(m, name, Step::Reload);
        // Another unit can hand its reload on to one that has nothing to do for it.
        self.settle(m, name);
    }

    /// A process has ended. False if it is of no unit.
    pub fn ended(&mut self, m: &mut dyn Machine, pid: i32, exit: Exit) -> bool {
        let Some((name, main)) = self.processes.remove(&pid) else { return false };
        let stamp = (m.now(), m.wall());
        let Some((def, _)) = self.service_of(&name) else { return true };
        let Some(service) = def.service() else { return true };
        let Some(run) = self.run(&name) else { return true };
        if main || run.main == Some(pid) {
            if run.main != Some(pid) { return true; }
            run.main = None;
            (run.main_process.ended, run.main_process.exit) = (stamp, Some(exit));
            let ignored = run.main_ignored;
            self.main_ended(m, &name, service, exit, ignored);
        } else if run.control == Some(pid) {
            run.control = None;
            (run.control_process.ended, run.control_process.exit) = (stamp, Some(exit));
            self.control_ended(m, &name, service, exit);
        }
        true
    }

    fn main_ended(&mut self, m: &mut dyn Machine, name: &str, service: &Service, exit: Exit, ignored: bool) {
        let clean = ignored || is_clean(service, exit);
        if !clean { m.log(name, &format!("{name}: Main process exited, {}", shown(exit))); }
        let result = if clean { Outcome::Success } else { outcome(exit) };
        let Some(run) = self.run(name) else { return };
        let (phase, index) = (run.phase, run.index);
        match phase {
            Phase::Start => match service.is() {
                ServiceType::Oneshot if clean => {
                    if service.commands(Step::Start).len() > index + 1 { self.launch(m, name, Step::Start, index + 1); } else { self.enter_step(m, name, Step::StartPost); }
                }
                ServiceType::Notify if clean => self.enter_signal(m, name, Phase::StopSigterm, Outcome::Protocol),
                _ if clean => self.enter_step(m, name, Step::StartPost),
                _ => self.enter_signal(m, name, Phase::StopSigterm, result),
            },
            // The commands beside the main process go on, and what this end means comes after them.
            Phase::StartPost if clean => {}
            Phase::Reload if clean && self.has_control(name) => {}
            Phase::StartPost => self.enter_signal(m, name, Phase::StopSigterm, result),
            Phase::Running | Phase::Reload => {
                if service.remain && clean { return self.enter_phase(m, name, Phase::Exited, INFINITY); }
                if clean { self.enter_step(m, name, Step::Stop); } else { self.enter_signal(m, name, Phase::StopSigterm, result); }
            }
            phase if phase.is_signal() => {
                if let Some(unit) = self.units.get_mut(name) { if unit.result == Outcome::Success { unit.result = result; } }
                self.look(m, name);
            }
            // The stop command still runs.
            Phase::Stop | Phase::StopPost => if let Some(unit) = self.units.get_mut(name) { if unit.result == Outcome::Success { unit.result = result; } },
            _ => {}
        }
    }

    fn control_ended(&mut self, m: &mut dyn Machine, name: &str, service: &Service, exit: Exit) {
        let Some(run) = self.run(name) else { return };
        let (phase, index) = (run.phase, run.index);
        if phase.is_signal() { return self.look(m, name); }
        let step = match phase {
            Phase::Condition => Step::Condition,
            Phase::StartPre => Step::StartPre,
            Phase::Start => Step::Start,
            Phase::StartPost => Step::StartPost,
            Phase::Reload => Step::Reload,
            Phase::Stop => Step::Stop,
            Phase::StopPost => Step::StopPost,
            _ => return,
        };
        let command = service.commands(step).get(index);
        let clean = exit == Exit::Code(0) || command.is_some_and(|command| command.ignore);
        if step == Step::Condition && !clean {
            return match exit {
                Exit::Code(1..=254) => {
                    m.log(name, &format!("{name}: Skipped due to 'exec-condition'."));
                    if let Some(unit) = self.units.get_mut(name) { unit.conditions = Some(false); }
                    self.enter_signal(m, name, Phase::StopSigterm, Outcome::ExecCondition);
                }
                _ => self.enter_signal(m, name, Phase::StopSigterm, outcome(exit)),
            };
        }
        if !clean {
            m.log(name, &format!("{name}: Control process exited, {}", shown(exit)));
            return self.step_failed(m, name, step, outcome(exit));
        }
        if service.commands(step).len() > index + 1 { return self.launch(m, name, step, index + 1); }
        if step == Step::Start { return self.forked(m, name, service, false); }
        self.after_step(m, name, step);
    }

    /// The first process of a service that forks has ended: find the main one.
    fn forked(&mut self, m: &mut dyn Machine, name: &str, service: &Service, late: bool) {
        let Some(tag) = self.run(name).map(|run| run.tag) else { return };
        let now = m.now();
        let main = match &service.pid_file {
            Some(path) => m.read_pid(path).filter(|&pid| m.has_tag(pid, tag)),
            None if service.guess_main => m.only(tag),
            None => None,
        };
        if main.is_none() && service.pid_file.is_some() {
            // The file can come a moment later, until the start takes too long.
            if !late { m.log(name, &format!("{name}: Can't open PID file yet: {}", service.pid_file.as_deref().unwrap_or(""))); }
            if !m.any_left(tag) { return self.enter_signal(m, name, Phase::StopSigterm, Outcome::Protocol); }
            if let Some(run) = self.run(name) {
                let pause = run.look.map_or(LOOKS.0, |(_, pause)| (pause * 2).min(LOOKS.1));
                run.look = Some((now + pause, pause));
            }
            return;
        }
        if let Some(pid) = main { self.set_main(m, name, pid); }
        self.enter_step(m, name, Step::StartPost);
    }

    fn set_main(&mut self, m: &mut dyn Machine, name: &str, pid: i32) {
        let started = (m.now(), m.wall());
        let Some(run) = self.run(name) else { return };
        if run.main == Some(pid) { return; }
        let old = run.main.replace(pid);
        run.main_process = Process { pid, started, ..Process::default() };
        if let Some(old) = old { self.processes.remove(&old); }
        self.processes.insert(pid, (name.into(), true));
    }

    /// Look whether a phase is over whose processes have other parents than init.
    fn look(&mut self, m: &mut dyn Machine, name: &str) {
        let now = m.now();
        let Some((def, run)) = self.service_of(name) else { return };
        let Some(service) = def.service() else { return };
        let phase = run.phase;
        let pause = run.look.map_or(LOOKS.0, |(_, pause)| (pause * 2).min(LOOKS.1));
        match phase {
            Phase::Start => return self.forked(m, name, service, true),
            Phase::Running if run.main.is_none() => {
                if !m.any_left(run.tag) {
                    if service.remain { return self.enter_phase(m, name, Phase::Exited, INFINITY); }
                    return self.enter_step(m, name, Step::Stop);
                }
            }
            phase if phase.is_signal() => if self.is_over(m, name) { return self.after_signal(m, name, phase); },
            _ => return,
        }
        if let Some(run) = self.run(name) { run.look = Some((now + pause, pause)); }
    }

    pub(crate) fn pass_services(&mut self, m: &mut dyn Machine) -> bool {
        let now = m.now();
        let due: Vec<String> = self.units.iter().filter(|(_, unit)| unit.run.next().is_some_and(|at| at <= now)).map(|(name, _)| name.clone()).collect();
        for name in &due {
            let Some((def, run)) = self.service_of(name) else { continue };
            let Some(service) = def.service() else { continue };
            let phase = run.phase;
            if run.restart_at.is_some_and(|at| at <= now) {
                self.restart(m, name);
            } else if run.watchdog.is_some_and(|at| run.watchdog_span > 0 && at + run.watchdog_span <= now) {
                m.log(name, &format!("{name}: Watchdog timeout (limit {})!", crate::span::show(run.watchdog_span)));
                self.enter_signal(m, name, Phase::StopSigterm, Outcome::Watchdog);
            } else if run.deadline.is_some_and(|at| at <= now) {
                self.timed_out(m, name, service, phase);
            } else {
                self.look(m, name);
            }
        }
        !due.is_empty()
    }

    fn timed_out(&mut self, m: &mut dyn Machine, name: &str, service: &Service, phase: Phase) {
        let word = self.run(name).map_or("", |run| run.sub());
        match phase {
            Phase::Condition | Phase::StartPre | Phase::Start | Phase::StartPost => {
                m.log(name, &format!("{name}: {word} operation timed out. Terminating."));
                self.enter_signal(m, name, Phase::StopSigterm, Outcome::Timeout);
            }
            Phase::Running => {
                m.log(name, &format!("{name}: Service reached runtime time limit. Stopping."));
                self.enter_signal(m, name, Phase::StopSigterm, Outcome::Timeout);
            }
            Phase::Reload => {
                m.log(name, &format!("{name}: Reload operation timed out. Killing reload process."));
                if let Some(run) = self.run(name) {
                    if let Some(pid) = run.control.take() { self.processes.remove(&pid); m.signal(pid, 9); }
                }
                self.step_failed(m, name, Step::Reload, Outcome::Timeout);
            }
            Phase::Stop => {
                m.log(name, &format!("{name}: Stopping timed out. Terminating."));
                self.enter_signal(m, name, Phase::StopSigterm, Outcome::Timeout);
            }
            Phase::StopPost => {
                m.log(name, &format!("{name}: State 'stop-post' timed out. Terminating."));
                self.enter_signal(m, name, Phase::FinalSigterm, Outcome::Timeout);
            }
            Phase::StopSigterm | Phase::FinalSigterm => {
                let next = if phase == Phase::StopSigterm { Phase::StopSigkill } else { Phase::FinalSigkill };
                m.log(name, &format!("{name}: State '{word}' timed out. {}", if service.kill { "Killing." } else { "Skipping SIGKILL." }));
                if service.kill { return self.enter_signal(m, name, next, Outcome::Timeout); }
                if let Some(unit) = self.units.get_mut(name) { if unit.result == Outcome::Success { unit.result = Outcome::Timeout; } }
                self.after_signal(m, name, phase);
            }
            Phase::StopSigkill | Phase::FinalSigkill => {
                m.log(name, &format!("{name}: Processes still around after SIGKILL. Ignoring."));
                self.after_signal(m, name, phase);
            }
            _ => if let Some(run) = self.run(name) { run.deadline = None; },
        }
    }

    /// The next start of a service that restarts on its own.
    fn restart(&mut self, m: &mut dyn Machine, name: &str) {
        // Somebody wants it down, and only the order of the stops holds that up.
        if self.job_of(name).is_some_and(|(_, job)| job.kind == crate::manager::Kind::Stop) { return self.forget_restart(m, name); }
        let Some(run) = self.run(name) else { return };
        run.restart_at = None;
        run.restarts += 1;
        let count = run.restarts;
        m.log(name, &format!("{name}: Scheduled restart job, restart counter is at {count}."));
        if let Err(why) = self.ask(m, name, crate::manager::Kind::Start, crate::manager::Mode::Replace, None) {
            m.log(name, &format!("{name}: Failed to schedule restart job: {}", why.text));
            self.fail(m, name, Outcome::Resources);
        }
    }

    /// What a process says on the socket of `$NOTIFY_SOCKET`, by sd_notify(3).
    pub fn notified(&mut self, m: &mut dyn Machine, sender: i32, text: &str) {
        let known = self.processes.get(&sender).map(|(name, _)| name.clone());
        let tagged = |m: &mut dyn Machine| self.units.iter().filter(|(_, unit)| unit.run.def.is_some() && unit.run.tag > 0)
            .find(|(_, unit)| m.has_tag(sender, unit.run.tag)).map(|(name, _)| name.clone());
        let Some(name) = known.or_else(|| tagged(m)) else { return };
        let Some((def, run)) = self.service_of(&name) else { return };
        let Some(service) = def.service() else { return };
        let allowed = match service.notify() {
            Notify::None => false,
            Notify::Main => run.main == Some(sender),
            Notify::Exec => [run.main, run.control].contains(&Some(sender)),
            Notify::All => true,
        };
        if !allowed {
            m.log(&name, &format!("{name}: Got notification message from PID {sender}, but reception is not permitted"));
            return;
        }
        let tag = run.tag;
        let now = m.now();
        let has = |wanted: &str| text.lines().any(|line| line == wanted);
        for (key, value) in text.lines().filter_map(|line| line.split_once('=')) {
            match key {
                "MAINPID" => if let Some(pid) = value.parse().ok().filter(|&pid| pid > 1 && m.has_tag(pid, tag)) { self.set_main(m, &name, pid); },
                "STATUS" => if let Some(run) = self.run(&name) {
                    let end = value.char_indices().map(|(at, c)| at + c.len_utf8()).take_while(|&end| end <= STATUS).last().unwrap_or(0);
                    run.status = value[..end].into();
                },
                "ERRNO" => if let (Some(run), Ok(error)) = (self.run(&name), value.parse()) { run.error = error; },
                "WATCHDOG" => match value {
                    "1" => if let Some(run) = self.run(&name) { if run.watchdog.is_some() { run.watchdog = Some(now); } },
                    "trigger" if self.run(&name).is_some_and(|run| run.watchdog.is_some()) => {
                        m.log(&name, &format!("{name}: Watchdog request received from the service."));
                        self.enter_signal(m, &name, Phase::StopSigterm, Outcome::Watchdog);
                    }
                    _ => {}
                },
                "WATCHDOG_USEC" => if let (Some(run), Ok(span)) = (self.run(&name), value.parse()) { run.watchdog_span = span; },
                "EXTEND_TIMEOUT_USEC" => if let (Some(run), Ok(span)) = (self.run(&name), value.parse::<u64>()) {
                    if let Some(at) = run.deadline.as_mut() { *at = (*at).max(now.saturating_add(span)); }
                },
                _ => {}
            }
        }
        let Some(phase) = self.run(&name).map(|run| run.phase) else { return };
        if has("STOPPING=1") {
            // It ends on its own, and has the time of a stop for that.
            if matches!(phase, Phase::Running | Phase::Reload) {
                self.enter_phase(m, &name, Phase::StopSigterm, service.stop_timeout);
                if let Some(run) = self.run(&name) { run.watchdog = None; run.look = Some((now + LOOKS.0, LOOKS.0)); }
            }
        } else if has("READY=1") {
            if let Some(run) = self.run(&name) { run.reloads_itself = false; }
            match phase {
                Phase::Start if service.is() == ServiceType::Notify => self.enter_step(m, &name, Step::StartPost),
                Phase::Reload if !self.has_control(&name) => self.enter_running(m, &name),
                _ => {}
            }
        } else if has("RELOADING=1") {
            if let Some(run) = self.run(&name) { run.reloads_itself = true; }
            if phase == Phase::Running { self.enter_phase(m, &name, Phase::Reload, service.start_timeout()); }
        }
    }

    /// `systemctl kill`: a signal to the main process, to the one beside it, or to all.
    pub fn kill(&mut self, m: &mut dyn Machine, name: &str, whom: &str, signal: i32) -> Result<(), String> {
        let name = self.name_of(name).to_string();
        let Some(unit) = self.units.get(&name) else { return Err(format!("Unit {name} not loaded.")) };
        if let Some(table) = &unit.table {
            if table.pid <= 0 { return Err(format!("No main process to kill for {name}")); }
            m.signal(table.pid, signal);
            return Ok(());
        }
        let run = &unit.run;
        let (main, control) = (run.main, run.control);
        match whom {
            "main" | "main-fail" => m.signal(main.ok_or("No main process to kill")?, signal),
            "control" | "control-fail" => m.signal(control.ok_or("No control process to kill")?, signal),
            "all" | "all-fail" => {
                if run.def.is_none() { return if whom == "all" { Ok(()) } else { Err("No matching processes to kill".into()) }; }
                m.signal_all(run.tag, signal);
            }
            _ => return Err(format!("Failed to parse --kill-whom= argument: {whom}")),
        }
        Ok(())
    }

    /// The tag of what a unit runs, to list its processes.
    pub fn tag_of(&self, name: &str) -> Option<u64> {
        let unit = self.unit(name)?;
        (unit.run.tag > 0 && !unit.active.is_down()).then_some(unit.run.tag)
    }

    /// The listening sockets that a service gets, in the order of the names of their units. One from which init itself
    /// takes the connections is never among them: whoever has it too could take a connection away from init, or make
    /// it wait for one. From all others init reads nothing, and only sees whether something is there.
    fn sockets_for(&self, m: &mut dyn Machine, name: &str) -> Vec<(i32, String)> {
        let Some(unit) = self.units.get(name) else { return Vec::new() };
        let named = unit.def.service().map(|service| service.sockets.clone()).unwrap_or_default();
        let units: std::collections::BTreeSet<&str> = unit.links(Dep::TriggeredBy).chain(&named).map(|name| self.name_of(name)).collect();
        units.into_iter().filter_map(|name| {
            let unit = self.units.get(name)?;
            let Body::Socket(socket) = &unit.def.body else { return None };
            if unit.socket.accept {
                m.log(self.name_of(name), &format!("{name}: not passed on, because init takes its connections (Accept=yes)"));
                return None;
            }
            let title = socket.name.clone().unwrap_or_else(|| name.to_string());
            Some(unit.socket.descriptors.iter().map(move |&(descriptor, _)| (descriptor, title.clone())).collect::<Vec<_>>())
        }).flatten().collect()
    }
}

/// The table of `Restart=` in systemd.service(5).
fn restarts(service: &Service, result: Outcome, exit: Option<Exit>) -> bool {
    if let Some(exit) = exit {
        if contains(&service.prevent, exit) { return false; }
        if contains(&service.force, exit) { return true; }
    }
    match service.restart {
        Restart::No => false,
        _ if result == Outcome::ExecCondition => false,
        Restart::Always => true,
        Restart::OnSuccess => result == Outcome::Success,
        Restart::OnFailure => result != Outcome::Success,
        Restart::OnAbnormal => !matches!(result, Outcome::Success | Outcome::ExitCode),
        Restart::OnAbort => result == Outcome::Signal,
        Restart::OnWatchdog => result == Outcome::Watchdog,
    }
}

fn step_word(step: Step) -> &'static str {
    match step {
        Step::Condition => "exec-condition",
        Step::StartPre => "start-pre",
        Step::Start => "start",
        Step::StartPost => "start-post",
        Step::Reload => "reload",
        Step::Stop => "stop",
        Step::StopPost => "stop-post",
    }
}

impl crate::manager::Unit {
    /// The unit as the log names it.
    pub(crate) fn title(&self, name: &str) -> String {
        let description = self.description();
        if description == name || description.is_empty() { name.into() } else { format!("{name} - {description}") }
    }
}
