//! What starts other units: timers, by systemd.timer(5), and sockets, by systemd.socket(5).
use std::collections::VecDeque;

use bu_unit::{escape, Name};

use crate::{
    manager::{Active, Kind, Machine, Manager, Mode, Outcome, Refusal},
    span::{INFINITY, SECOND},
    unit::{Body, Definition, Dep, Listen, Load, Trigger},
};

/// A clock on the wall can be set. A timer of the calendar looks at it so often.
const CLOCK: u64 = 30 * SECOND;
/// The most starts by one socket that count for its limit.
const TRIGGERS: usize = 4096;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Wait {
    #[default]
    Dead,
    Waiting,
    /// The unit that it started runs.
    Running,
    /// No time comes any more.
    Elapsed,
}

#[derive(Default)]
pub struct TimerRun {
    wait: Wait,
    /// When it was started.
    began: (u64, i64),
    /// When it last started its unit, by both clocks.
    pub last: (u64, i64),
    pub next_monotonic: Option<u64>,
    pub next_real: Option<i64>,
    /// The next time of each trigger, for `show`.
    pub each: Vec<Option<u64>>,
    /// It has elapsed since it was started.
    elapsed: bool,
}

impl TimerRun {
    pub(crate) fn sub(&self) -> &'static str {
        match self.wait { Wait::Dead => "dead", Wait::Waiting => "waiting", Wait::Running => "running", Wait::Elapsed => "elapsed" }
    }
    pub(crate) fn reset(&mut self) {
        self.wait = Wait::Dead;
    }
    pub(crate) fn next(&self, m: &dyn Machine) -> Option<u64> {
        if self.wait != Wait::Waiting { return None; }
        let real = self.next_real.map(|at| m.now().saturating_add(u64::try_from(at - m.wall()).unwrap_or(0).min(CLOCK)));
        self.next_monotonic.into_iter().chain(real).min()
    }
    fn is_due(&self, now: u64, wall: i64) -> bool {
        self.wait == Wait::Waiting && (self.next_monotonic.is_some_and(|at| at <= now) || self.next_real.is_some_and(|at| at <= wall))
    }
}

#[derive(Default)]
pub struct SocketRun {
    /// Each with the way it listens.
    pub descriptors: Vec<(i32, Listen)>,
    /// init takes the connections of these descriptors itself, and nobody else has them. Else the service gets them,
    /// and init only sees whether something is there. That stays as it is for as long as they are open, whatever the
    /// files say by now.
    pub(crate) accept: bool,
    /// The start that this socket asked for last.
    asked: Option<u32>,
    /// The service runs, and looks at the sockets itself.
    busy: bool,
    triggers: VecDeque<u64>,
    pub accepted: u64,
    pub refused: u64,
}

impl SocketRun {
    pub(crate) fn sub(&self) -> &'static str {
        if self.descriptors.is_empty() { "dead" } else if self.busy { "running" } else { "listening" }
    }
    pub(crate) fn reset(&mut self) {
        self.triggers.clear();
    }
    /// Close all, by the definition that they were made with.
    pub(crate) fn close(&mut self, m: &mut dyn Machine, def: &Definition) {
        let descriptors: Vec<i32> = std::mem::take(&mut self.descriptors).into_iter().map(|(descriptor, _)| descriptor).collect();
        m.close(&descriptors);
        if let Body::Socket(socket) = &def.body { if socket.remove { m.unlink(socket); } }
    }
}

impl Manager {
    // Timers

    pub(crate) fn start_timer(&mut self, m: &mut dyn Machine, name: &str) {
        let Some(def) = self.units.get(name).map(|unit| unit.def.clone()) else { return };
        let Body::Timer(timer) = &def.body else { return };
        if !self.can_trigger(m, name, timer.unit.as_deref()) { return self.fail(m, name, Outcome::Resources); }
        let (now, wall) = (m.now(), m.wall());
        // One that is persistent knows when it last elapsed, also before the system started.
        let mut last = (0, 0);
        if timer.persistent && timer.triggers.iter().any(|trigger| matches!(trigger, Trigger::Calendar(_))) {
            match m.stamp(name) { Some(at) => last.1 = at.min(wall), None => m.set_stamp(name) }
        }
        if let Some(unit) = self.units.get_mut(name) {
            unit.timer = TimerRun { wait: Wait::Waiting, began: (now, wall), last, ..TimerRun::default() };
        }
        self.arm(m, name);
        self.set_active(m, name, Active::Active);
        m.log(name, &format!("Started {}.", self.title_of(name)));
        self.settle(m, name);
    }

    pub(crate) fn stop_timer(&mut self, m: &mut dyn Machine, name: &str) {
        if let Some(unit) = self.units.get_mut(name) { unit.timer = TimerRun { last: unit.timer.last, ..TimerRun::default() }; }
        m.log(name, &format!("{name}: Deactivated successfully."));
        self.set_active(m, name, Active::Inactive);
        m.log(name, &format!("Stopped {}.", self.title_of(name)));
    }

    /// Find the next times after the files were read again.
    pub(crate) fn rearm(&mut self, m: &mut dyn Machine, name: &str) {
        if self.units.get(name).is_some_and(|unit| matches!(unit.timer.wait, Wait::Waiting | Wait::Elapsed)) { self.arm(m, name); }
    }

    /// Find when a timer elapses next.
    fn arm(&mut self, m: &mut dyn Machine, name: &str) {
        let Some(def) = self.units.get(name).map(|unit| unit.def.clone()) else { return };
        let Body::Timer(timer) = &def.body else { return };
        let (now, wall, zone) = (m.now(), m.wall(), m.zone());
        let of_unit = timer.unit.as_deref().and_then(|unit| self.unit(unit)).map(|unit| unit.times).unwrap_or_default();
        let Some(run) = self.units.get(name).map(|unit| &unit.timer) else { return };
        let (began, last, elapsed) = (run.began, run.last, run.elapsed);
        let (mut monotonic, mut real): (Option<u64>, Option<i64>) = (None, None);
        let mut each = Vec::new();
        for trigger in &timer.triggers {
            each.push(match trigger {
                Trigger::Calendar(calendar) => {
                    // From when it last elapsed on, so that a time that went by while the machine slept counts once.
                    let base = if last.1 > 0 { last.1.min(wall) } else { began.1.min(wall) };
                    let next = calendar.next(base, &zone);
                    real = [real, next].into_iter().flatten().min();
                    next.map(|at| at as u64)
                }
                Trigger::After(kind, span) => {
                    let base = match *kind {
                        "OnActive" => Some(began.0),
                        "OnBoot" | "OnStartup" => Some(0),
                        "OnUnitActive" => Some(of_unit.inactive_exit.0.max(last.0)).filter(|&at| at > 0),
                        _ => Some(of_unit.inactive_enter.0).filter(|&at| at > 0),
                    };
                    let once = matches!(*kind, "OnActive" | "OnBoot" | "OnStartup");
                    let next = base.map(|base| base.saturating_add(*span)).filter(|&at| at != INFINITY)
                        // One that was over when the timer started counts still, but only once.
                        .filter(|&at| !once || !elapsed || at > now)
                        // A unit that did not start has the same times as before.
                        .map(|at| if elapsed && !once && at <= last.0 { last.0.saturating_add((*span).max(SECOND)) } else { at });
                    monotonic = [monotonic, next].into_iter().flatten().min();
                    next
                }
            });
        }
        let delay = if timer.delay == 0 { 0 } else if timer.fixed_delay {
            // The same for this timer each time: from its name.
            name.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, b| (hash ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)) % timer.delay
        } else {
            m.random(timer.delay)
        };
        let Some(unit) = self.units.get_mut(name) else { return };
        let run = &mut unit.timer;
        run.each = each;
        run.next_monotonic = monotonic.map(|at| at.saturating_add(delay));
        run.next_real = real.map(|at| at.saturating_add(delay as i64));
        run.wait = if run.next_monotonic.is_none() && run.next_real.is_none() { Wait::Elapsed } else { Wait::Waiting };
        if run.wait == Wait::Elapsed && !timer.remain && elapsed { self.stop_timer(m, name); }
    }

    fn elapse(&mut self, m: &mut dyn Machine, name: &str) {
        let Some(def) = self.units.get(name).map(|unit| unit.def.clone()) else { return };
        let Body::Timer(timer) = &def.body else { return };
        let (now, wall) = (m.now(), m.wall());
        if timer.persistent { m.set_stamp(name); }
        if let Some(unit) = self.units.get_mut(name) {
            unit.timer.last = (now, wall);
            (unit.timer.wait, unit.timer.elapsed) = (Wait::Running, true);
        }
        let Some(target) = timer.unit.clone() else { return };
        let result = self.ask(m, &target, Kind::Start, Mode::Replace, None);
        let target = self.name_of(&target).to_string();
        if let Err(why) = &result { m.log(name, &format!("{name}: Failed to queue unit startup job: {}", why.text)); }
        if let Some(unit) = self.units.get_mut(&target) {
            unit.cause = vec![
                ("TRIGGER_UNIT".into(), name.into()), ("TRIGGER_TIMER_REALTIME_USEC".into(), wall.to_string()),
                ("TRIGGER_TIMER_MONOTONIC_USEC".into(), now.to_string()),
            ];
        }
        if result.is_err() { self.arm(m, name); }
    }

    /// The unit of a timer or of a socket has another state, or its job is over.
    pub(crate) fn triggered_changed(&mut self, m: &mut dyn Machine, name: &str, triggered: &str) {
        let Some(unit) = self.units.get(name) else { return };
        let Some(state) = self.units.get(triggered) else { return };
        // With a job it is not at rest yet, and the end of that is told too.
        if !state.active.is_down() || state.job.is_some() { return; }
        if unit.timer.wait == Wait::Running { return self.arm(m, name); }
        if !unit.socket.descriptors.is_empty() && unit.active == Active::Active {
            if let Some(unit) = self.units.get_mut(name) { unit.socket.busy = false; }
        }
    }

    /// This job was one start too many. A socket that asked for it closes: what waits there would only ask for more.
    pub(crate) fn refused_too_often(&mut self, m: &mut dyn Machine, name: &str, job: u32) {
        let sockets: Vec<String> = self.units.get(name).into_iter().flat_map(|unit| unit.links(Dep::TriggeredBy)).cloned().collect();
        for other in sockets {
            if self.units.get(&other).is_some_and(|unit| !unit.socket.descriptors.is_empty() && unit.socket.asked == Some(job)) {
                self.drop_socket(m, &other, Some(Outcome::ServiceStartLimit));
            }
        }
    }

    /// The unit that this one is to start has to be there.
    fn can_trigger(&mut self, m: &mut dyn Machine, name: &str, target: Option<&str>) -> bool {
        let Some(target) = target else { return true };
        let known = self.have(m, target).ok().and_then(|target| self.units.get(&target)).is_some_and(|unit| unit.def.load == Load::Loaded);
        if !known { m.log(name, &format!("{name}: Refusing to start, unit {target} to trigger not loaded.")); }
        known
    }

    /// The machine slept for so many microseconds, and the clock on the wall went forward by them. That is no clock
    /// that somebody set: a time of the calendar that went by meanwhile counts, once.
    pub fn slept(&mut self, span: u64) {
        self.offset += span as i64;
    }

    pub(crate) fn pass_triggers(&mut self, m: &mut dyn Machine) -> bool {
        if self.stopping { return false; }
        let (now, wall) = (m.now(), m.wall());
        // Somebody set the clock: what was found by the old time is wrong, and so is when the timers started.
        let offset = wall - now as i64;
        let set = offset - std::mem::replace(&mut self.offset, offset);
        if set.unsigned_abs() > SECOND {
            let names: Vec<String> = self.units.iter().filter(|(_, unit)| unit.timer.next_real.is_some()).map(|(name, _)| name.clone()).collect();
            for name in names {
                if let Some(unit) = self.units.get_mut(&name) {
                    unit.timer.began.1 += set;
                    if unit.timer.elapsed { unit.timer.last.1 += set; }
                }
                self.rearm(m, &name);
            }
        }
        let due: Vec<String> = self.units.iter().filter(|(_, unit)| unit.timer.is_due(now, wall)).map(|(name, _)| name.clone()).collect();
        for name in &due { self.elapse(m, name); }
        !due.is_empty()
    }

    // Sockets

    pub(crate) fn start_socket(&mut self, m: &mut dyn Machine, name: &str) {
        let Some(def) = self.units.get(name).map(|unit| unit.def.clone()) else { return };
        let Body::Socket(socket) = &def.body else { return };
        let target = if socket.accept { Some(format!("{}@0.service", def.name.stem())) } else { socket.service.clone() };
        if socket.accept && !target.as_ref().is_some_and(|target| self.loader.has(target)) {
            m.log(name, &format!("{name}: Refusing to start, there is no unit {}@.service.", def.name.stem()));
            return self.fail(m, name, Outcome::Resources);
        }
        if !socket.accept {
            if !self.can_trigger(m, name, target.as_deref()) { return self.fail(m, name, Outcome::Resources); }
            let runs = target.as_deref().and_then(|target| self.unit(target)).is_some_and(|unit| !unit.active.is_down());
            if runs {
                m.log(name, &format!("{name}: Socket service {} already active, refusing.", target.unwrap_or_default()));
                return self.fail(m, name, Outcome::Resources);
            }
        }
        match m.listen(name, socket) {
            Ok(descriptors) => {
                if let Some(unit) = self.units.get_mut(name) {
                    unit.socket = SocketRun { descriptors: descriptors.into_iter().zip(socket.listen.iter().map(|(kind, _)| *kind)).collect(), accept: socket.accept, ..SocketRun::default() };
                }
                self.set_active(m, name, Active::Active);
                m.log(name, &format!("Listening on {}.", self.title_of(name)));
            }
            Err(why) => {
                m.log(name, &format!("{name}: Failed to listen on sockets: {why}"));
                self.fail(m, name, Outcome::Resources);
            }
        }
    }

    pub(crate) fn stop_socket(&mut self, m: &mut dyn Machine, name: &str) {
        self.drop_socket(m, name, None);
        m.log(name, &format!("Closed {}.", self.title_of(name)));
    }

    fn drop_socket(&mut self, m: &mut dyn Machine, name: &str, failed: Option<Outcome>) {
        let Some(unit) = self.units.get_mut(name) else { return };
        unit.socket.close(m, &unit.def);
        match failed { Some(result) => self.fail(m, name, result), None => self.set_active(m, name, Active::Inactive) }
    }

    /// The descriptors on which a connection or a message starts a unit.
    pub fn listening(&self) -> impl Iterator<Item = i32> + '_ {
        self.units.values().filter(|unit| !unit.socket.busy).flat_map(|unit| unit.socket.descriptors.iter().map(|(descriptor, _)| *descriptor))
    }

    /// Something has come in on a listening descriptor. This takes one connection, so that whoever calls it looks again
    /// before the next one.
    pub fn incoming(&mut self, m: &mut dyn Machine, descriptor: i32) {
        if self.stopping { return; }
        let is_it = |unit: &crate::manager::Unit| !unit.socket.busy && unit.socket.descriptors.iter().any(|(known, _)| *known == descriptor);
        let Some((name, unit)) = self.units.iter_mut().find(|(_, unit)| is_it(unit)) else { return };
        let (name, def, run) = (name.clone(), unit.def.clone(), &mut unit.socket);
        let Body::Socket(socket) = &def.body else { return };
        let now = m.now();
        let taken = if run.accept {
            match m.accept(descriptor) { Some(connection) => Some(connection), None => return }
        } else {
            None
        };
        let burst = (socket.limit_burst.unwrap_or(if run.accept { 200 } else { 20 }) as usize).min(TRIGGERS);
        run.triggers.retain(|&at| now.saturating_sub(at) < socket.limit_interval);
        if burst > 0 && socket.limit_interval > 0 && run.triggers.len() >= burst {
            if let Some(taken) = taken { m.close(&[taken.descriptor]); }
            m.log(&name, &format!("{name}: Trigger limit hit, refusing further activation."));
            return self.drop_socket(m, &name, Some(Outcome::TriggerLimit));
        }
        if burst > 0 { run.triggers.push_back(now); }
        let Some(taken) = taken else {
            run.busy = true;
            let Some(target) = &socket.service else { return };
            let result = self.ask(m, target, Kind::Start, Mode::Replace, None);
            let job = self.unit(target).and_then(|unit| unit.job);
            if let Some(unit) = self.units.get_mut(&name) { unit.socket.asked = job; }
            if let Err(why) = result {
                m.log(&name, &format!("{name}: Failed to queue service startup job: {}", why.text));
                self.drop_socket(m, &name, Some(Outcome::Resources));
            }
            return;
        };
        let count = run.accepted;
        run.accepted += 1;
        if self.connections(&name) >= socket.connections {
            m.log(&name, &format!("{name}: Too many incoming connections ({}), dropping connection.", socket.connections));
            m.close(&[taken.descriptor]);
            if let Some(unit) = self.units.get_mut(&name) { unit.socket.refused += 1; }
            return;
        }
        // Brackets of an IPv6 address are no part of a name.
        let peer: String = taken.peer.chars().map(|c| if c.is_ascii_alphanumeric() || ":-_.".contains(c) { c.to_string() } else { escape(c.to_string().as_bytes()) }).collect();
        let instance = Name::new(&format!("{}@{count}-{peer}.service", def.name.stem()));
        let started = match instance {
            Some(instance) => self.connect(m, &name, instance.as_str(), &taken.description, taken.environment, taken.descriptor),
            None => Err(Refusal { code: "name", text: "the name of the instance is too long".into() }),
        };
        if let Err(why) = started {
            m.log(&name, &format!("{name}: Failed to queue service startup job: {}", why.text));
            m.close(&[taken.descriptor]);
        }
    }

    fn connect(&mut self, m: &mut dyn Machine, socket: &str, instance: &str, description: &str, environment: Vec<(String, String)>, connection: i32) -> Result<(), Refusal> {
        let name = self.have(m, instance)?;
        if let Some(unit) = self.units.get_mut(&name) {
            unit.from_socket = Some(socket.into());
            unit.run.connection = Some(connection);
            unit.cause = environment;
            unit.description = Some(format!("{} ({description})", unit.def.description));
        }
        // It has no other start than this one, and goes with its connection.
        let result = self.ask(m, &name, Kind::Start, Mode::Replace, None);
        if result.is_err() { self.remove(&name); }
        result
    }

    /// The connections of a socket unit that services have at the moment.
    pub fn connections(&self, name: &str) -> usize {
        self.units.values().filter(|unit| unit.from_socket.as_deref() == Some(name) && (!unit.active.is_down() || unit.job.is_some())).count()
    }

    /// All timers, or all sockets, with the units that they start.
    pub fn triggering<'a>(&'a self, kind: &'a str) -> impl Iterator<Item = (&'a String, &'a crate::manager::Unit)> {
        self.units.iter().filter(move |(_, unit)| unit.def.name.kind() == kind && unit.def.load == Load::Loaded)
    }
}
