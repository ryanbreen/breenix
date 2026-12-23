//! A model of idle CPUs that stop their timer tick (`task::idle_tick`).
//!
//! Every order of the steps of two or three CPUs is explored, one of which
//! posts work and then goes idle itself: a wake for one CPU, a thread left on a
//! run queue that nobody can take until a later step, work that waits for every
//! CPU to enter the scheduler twice, and a deadline. With nothing left every CPU
//! sleeps with its timer off, until a device interrupts one, whose thread posts
//! work in turn. Time passes only when no CPU has a step to take, so whatever is
//! still pending when it does was left to the timers. The rule itself is the
//! kernel's code; the model supplies the idle loop, the interrupts, and the
//! clock around it.
//!
//! Run: scripts/run-structure-tests.sh idle_tick_model

#[allow(dead_code)]
#[path = "../kernel/src/task/idle_tick.rs"]
mod idle_tick;

use idle_tick::{wait_ns, IdleTicks, PollRecord};
use std::collections::HashSet;

const CPUS: usize = 3;
/// The hold, in ticks; the model runs for `HORIZON`.
const HOLD: u64 = 5;
const HORIZON: u64 = 14;
const NEVER: u64 = u64::MAX;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Act {
    /// Queue a thread for another CPU and send it a reschedule interrupt.
    Wake,
    /// Leave a thread on a run queue, its stack still in use, and tell nobody.
    Strand,
    /// Its stack is free: any CPU's scheduler entry may take it.
    Release,
    /// Switch out a thread that this CPU's next interrupt puts on a queue.
    SwitchOut,
    /// Defer work until every CPU has entered the scheduler twice.
    Defer,
    /// Run until the next tick.
    Run,
    /// Put a deadline this many ticks away in this CPU's heap.
    Sleep(u64),
    /// Publish one that every CPU answers for, as an interval timer's is.
    Timer(u64),
    /// Have the host stop CPU 0 for this many ticks.
    Stop(u64),
    /// Go idle. This many ticks later a device interrupts CPU 0, and the thread
    /// it wakes there does what follows.
    Device(u64),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum At {
    Script(u8),
    Gate,
    Decide,
    Stop(u64),
    Wait,
    Interrupt,
    Pass,
}

/// Which part of the protocol to leave out, to see that the model notices.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Without {
    Nothing,
    /// A CPU stops its tick without looking for work.
    TheCheck,
    /// Ticks do not wake the CPUs that stopped theirs.
    TheWake,
    /// A CPU stops its tick with a thread it switched out still to be queued.
    TheSwitchedOut,
    /// An idle CPU arms no deadline.
    TheDeadline,
    /// Deferred work is held for once, and not again while it still waits.
    TheRenewal,
    /// A wake's interrupt is lost. Nothing is checked on the way.
    TheInterrupt,
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
struct State {
    now: u64,
    at: [At; CPUS],
    /// `IdleTicks`, taken apart so that a state can be compared.
    stopped: [bool; CPUS],
    word_tick: [u64; CPUS],
    held_until: u64,
    timer: [u64; CPUS],
    kick: [bool; CPUS],
    timer_interrupts: [u8; CPUS],
    /// Until when the host has stopped CPU 0.
    host_stop: u64,
    /// When a device will interrupt CPU 0, and what its thread will do.
    device: Option<(u64, u8)>,
    arrived: Option<u8>,
    /// Work, with the tick it was posted at or is due at.
    wake: [Option<u64>; CPUS],
    stranded: Option<u64>,
    takable: bool,
    switched_out: [Option<u64>; CPUS],
    deferred: Option<(u64, [u8; CPUS])>,
    deadline: [u64; CPUS],
    shared_deadline: u64,
}

impl State {
    fn ticks(&self) -> IdleTicks<CPUS> {
        let ticks = IdleTicks::new();
        for cpu in 0..CPUS {
            if self.stopped[cpu] {
                ticks.stop(cpu, self.word_tick[cpu]);
            } else {
                ticks.resume(cpu, self.word_tick[cpu]);
            }
        }
        ticks.hold(0, self.held_until);
        ticks
    }

    fn with_ticks<T>(&mut self, act: impl FnOnce(&IdleTicks<CPUS>) -> T) -> T {
        let ticks = self.ticks();
        let result = act(&ticks);
        for cpu in 0..CPUS {
            self.stopped[cpu] = ticks.stopped(cpu);
            self.word_tick[cpu] = ticks.live_tick(cpu, NEVER);
        }
        self.held_until = (0..HORIZON * 2).take_while(|&tick| ticks.held(tick)).count() as u64;
        result
    }

    fn work(&self) -> bool {
        self.stranded.is_some() || self.ticks().held(self.now)
    }

    fn kick(&mut self, cpu: usize) {
        let now = self.now;
        self.with_ticks(|ticks| ticks.kicked(cpu, now));
        self.kick[cpu] = true;
    }

    fn hold(&mut self) {
        let now = self.now;
        self.with_ticks(|ticks| ticks.hold(now, HOLD));
    }

    /// Time passes: nobody has a step to take.
    fn pass_time(&mut self) {
        self.now += 1;
        if let Some((due, script)) = self.device.filter(|&(due, _)| due <= self.now) {
            self.device = None;
            self.arrived = Some(script);
            self.wake[0] = Some(due);
            self.kick[0] = true;
        }
    }

    /// One step of `cpu`, or None when it waits for an interrupt.
    fn step(&self, cpu: usize, cpus: usize, script: &[Act], without: Without) -> Option<State> {
        if cpu == 0 && self.now < self.host_stop {
            return None;
        }
        let mut next = self.clone();
        let interrupted = self.kick[cpu] || self.timer[cpu] <= self.now;
        next.at[cpu] = match self.at[cpu] {
            At::Script(i) => match script.get(i as usize) {
                None => At::Pass,
                Some(&Act::Device(ticks)) => {
                    next.device = Some((self.now + ticks, i + 1));
                    At::Pass
                }
                Some(act) => {
                    match *act {
                        Act::Wake => {
                            let to = if cpu == 0 { 1 } else { 0 };
                            next.wake[to] = Some(self.now);
                            next.kick(to);
                            next.kick[to] &= without != Without::TheInterrupt;
                        }
                        Act::Strand => {
                            next.stranded = Some(self.now);
                            next.takable = false;
                        }
                        Act::SwitchOut => next.switched_out[cpu] = Some(self.now),
                        Act::Release => next.takable = true,
                        Act::Defer => {
                            next.deferred = Some((self.now, [0; CPUS]));
                            next.hold();
                        }
                        Act::Sleep(ticks) => next.deadline[cpu] = self.now + ticks,
                        Act::Timer(ticks) => {
                            next.shared_deadline = self.shared_deadline.min(self.now + ticks);
                        }
                        Act::Stop(ticks) => next.host_stop = self.now + ticks,
                        Act::Device(_) => unreachable!(),
                        Act::Run => {
                            if !interrupted {
                                return None;
                            }
                            next.take_interrupt(cpu, cpus, without);
                        }
                    }
                    At::Script(i + 1)
                }
            },
            At::Gate if self.wake[cpu].is_some() => At::Pass,
            At::Gate => At::Decide,
            At::Decide => {
                let work = self.work() && without != Without::TheCheck
                    || self.switched_out[cpu].is_some() && without != Without::TheSwitchedOut;
                let deadline = match without {
                    Without::TheDeadline => NEVER,
                    _ => self.deadline[cpu].min(self.shared_deadline),
                };
                match wait_ns(work, self.now, deadline, 1) {
                    Some(ticks) => At::Stop(ticks),
                    None => At::Wait,
                }
            }
            At::Stop(ticks) => {
                let until = self.now.saturating_add(ticks);
                next.with_ticks(|state| state.stop(cpu, until));
                next.timer[cpu] = until;
                At::Wait
            }
            At::Wait => {
                if !interrupted {
                    return None;
                }
                if self.stopped[cpu] {
                    next.with_ticks(|ticks| ticks.resume(cpu, self.now));
                    next.timer[cpu] = self.timer[cpu].min(self.now + 1);
                }
                At::Interrupt
            }
            At::Interrupt => {
                next.take_interrupt(cpu, cpus, without);
                At::Pass
            }
            At::Pass => {
                next.enter_scheduler(cpu, cpus);
                if next.deferred.is_some() && without != Without::TheRenewal {
                    next.hold();
                }
                match next.arrived.take_if(|_| cpu == 0) {
                    Some(script) => At::Script(script),
                    None => At::Gate,
                }
            }
        };
        Some(next)
    }

    fn take_interrupt(&mut self, cpu: usize, cpus: usize, without: Without) {
        self.kick[cpu] = false;
        self.switched_out[cpu] = None;
        if self.timer[cpu] > self.now {
            return;
        }
        self.timer[cpu] = self.now + 1;
        self.timer_interrupts[cpu] += 1;
        if self.work() && without != Without::TheWake {
            for other in (0..cpus).filter(|&other| other != cpu) {
                if self.stopped[other] {
                    self.kick(other);
                }
            }
        }
    }

    fn enter_scheduler(&mut self, cpu: usize, cpus: usize) {
        self.wake[cpu] = None;
        if self.takable {
            self.stranded = None;
        }
        if self.deadline[cpu] <= self.now {
            self.deadline[cpu] = NEVER;
        }
        if self.shared_deadline <= self.now {
            self.shared_deadline = NEVER;
        }
        if let Some((_, entries)) = &mut self.deferred {
            entries[cpu] = (entries[cpu] + 1).min(2);
            if entries[..cpus].iter().all(|&entries| entries == 2) {
                self.deferred = None;
            }
        }
    }

    /// What was left waiting too long, as time is about to pass.
    fn overdue(&self, cpus: usize) -> Option<&'static str> {
        if self.now < self.host_stop {
            return None;
        }
        // What waited for a CPU that the host stopped waits from its end.
        let since = |tick: Option<u64>| tick.map_or(0, |tick| self.now - tick.max(self.host_stop));
        if self.wake.iter().any(Option::is_some) {
            return Some("a wake waited for a tick");
        }
        if self.takable && since(self.stranded) > 1 {
            return Some("a queued thread waited for more than a tick");
        }
        if self.switched_out.iter().any(|&out| since(out) > 1) {
            return Some("a thread switched out waited for more than a tick");
        }
        if since(self.deferred.map(|(posted, _)| posted)) > 3 {
            return Some("deferred work waited for more than three ticks");
        }
        if self.deadline.iter().any(|&deadline| deadline <= self.now) || self.shared_deadline <= self.now {
            return Some("a deadline passed unnoticed");
        }
        let ticks = self.ticks();
        for cpu in (0..cpus).filter(|&cpu| self.at[cpu] == At::Wait) {
            if self.stopped[cpu] && self.now > ticks.live_tick(cpu, self.now) {
                return Some("a waiting CPU looks stalled");
            }
        }
        None
    }
}

/// Explore every order of steps in which CPU 1 runs `script` and then goes
/// idle, beside idle CPUs. Returns the first thing left waiting too long, and
/// the states at the horizon.
fn explore(cpus: usize, script: &[Act], without: Without) -> (Option<&'static str>, Vec<State>) {
    let mut at = [At::Pass; CPUS];
    at[1] = At::Script(0);
    let start = State {
        now: 0,
        at,
        stopped: [false; CPUS],
        word_tick: [0; CPUS],
        held_until: 0,
        timer: [1; CPUS],
        kick: [false; CPUS],
        timer_interrupts: [0; CPUS],
        host_stop: 0,
        device: None,
        arrived: None,
        wake: [None; CPUS],
        stranded: None,
        takable: false,
        switched_out: [None; CPUS],
        deferred: None,
        deadline: [NEVER; CPUS],
        shared_deadline: NEVER,
    };
    let mut seen = HashSet::from([start.clone()]);
    let mut open = vec![start];
    let mut ends = Vec::new();
    while let Some(state) = open.pop() {
        let mut nexts: Vec<State> =
            (0..cpus).filter_map(|cpu| state.step(cpu, cpus, script, without)).collect();
        if nexts.is_empty() {
            if let Some(what) = state.overdue(cpus).filter(|_| without != Without::TheInterrupt) {
                return (Some(what), ends);
            }
            if state.now == HORIZON {
                ends.push(state);
                continue;
            }
            let mut later = state;
            later.pass_time();
            nexts.push(later);
        }
        for next in nexts {
            if seen.insert(next.clone()) {
                open.push(next);
            }
        }
    }
    (None, ends)
}

const SCRIPTS: [&[Act]; 17] = [
    &[Act::Wake],
    &[Act::Run, Act::Run, Act::Wake],
    &[Act::Strand, Act::Release],
    &[Act::Run, Act::Run, Act::Strand, Act::Run, Act::Release],
    &[Act::Defer],
    &[Act::Run, Act::Run, Act::Defer, Act::Wake],
    &[Act::Run, Act::SwitchOut],
    &[Act::Sleep(3)],
    &[Act::Run, Act::Sleep(4), Act::Strand, Act::Release, Act::Defer],
    // Every CPU sleeps with its timer off or armed for later, and is woken.
    &[Act::Device(5)],
    &[Act::Device(5), Act::Wake],
    &[Act::Device(5), Act::Strand, Act::Run, Act::Release],
    &[Act::Device(5), Act::Defer],
    &[Act::Device(5), Act::Sleep(3)],
    &[Act::Timer(9), Act::Device(4), Act::Timer(3)],
    &[Act::Sleep(9), Act::Device(4), Act::Timer(2), Act::Wake],
    // The host stops a CPU for longer than a hold.
    HOST_STOP,
];

const HOST_STOP: &[Act] = &[Act::Run, Act::Stop(HOLD + 3), Act::Defer];

#[test]
fn nothing_posted_at_any_point_of_idle_entry_is_left_behind() {
    for cpus in 2..=CPUS {
        for script in SCRIPTS {
            let (left, ends) = explore(cpus, script, Without::Nothing);
            assert_eq!(left, None, "{cpus} CPUs, {script:?}");
            assert!(!ends.is_empty(), "{cpus} CPUs, {script:?} never reached the horizon");
        }
    }
}

#[test]
fn each_part_of_the_protocol_is_needed() {
    let strand: &[Act] = &[Act::Run, Act::Run, Act::Strand, Act::Release];
    let hold: &[Act] = &[Act::Run, Act::Run, Act::Defer];
    let switch_out: &[Act] = &[Act::Run, Act::SwitchOut];
    let sleep: &[Act] = &[Act::Sleep(3)];
    for (script, without) in [
        (hold, Without::TheCheck),
        (hold, Without::TheWake),
        (switch_out, Without::TheSwitchedOut),
        (sleep, Without::TheDeadline),
        (HOST_STOP, Without::TheRenewal),
    ] {
        assert!(explore(2, script, without).0.is_some(), "{script:?} did not need it");
    }
    // The CPU that leaves a thread behind takes it in its own next entry, so
    // one is stranded only where that entry comes before the stack is free.
    assert_eq!(explore(2, strand, Without::TheWake).0, None);
}

#[test]
fn an_idle_machine_takes_no_timer_interrupt() {
    let (left, ends) = explore(CPUS, &[], Without::Nothing);
    assert_eq!(left, None);
    for end in ends {
        for cpu in 0..CPUS {
            // One at most, when the wait began after its last tick was due.
            assert!(end.timer_interrupts[cpu] <= 1, "{end:?}");
            assert_eq!((end.timer[cpu], end.stopped[cpu]), (NEVER, true), "{end:?}");
        }
    }
}

/// The CPU it was sent to sleeps on, whatever else the machine does, and is seen
/// to have been silent since. Nothing comes round to hide it.
#[test]
fn a_lost_wake_is_a_hang() {
    let (_, ends) = explore(2, &[Act::Device(5), Act::Wake], Without::TheInterrupt);
    assert!(!ends.is_empty());
    for end in ends {
        assert_eq!((end.at[1], end.wake[1], end.timer[1]), (At::Wait, Some(5), NEVER), "{end:?}");
        assert_eq!(end.ticks().live_tick(1, end.now), 5, "{end:?}");
    }
}

#[test]
fn a_wait_ends_at_the_deadline_or_not_at_all() {
    const YEAR: u64 = 31_536_000_000_000_000;
    assert_eq!(wait_ns(false, 100, 350, 50), Some(250));
    assert_eq!(wait_ns(false, 100, 101, 50), Some(50));
    assert_eq!(wait_ns(false, 100, 0, 50), Some(50));
    assert_eq!(wait_ns(false, 100, 100 + YEAR, 50), Some(YEAR));
    assert_eq!(wait_ns(false, 100, u64::MAX, 50), Some(u64::MAX));
    assert_eq!(wait_ns(true, 100, 350, 50), None);
    // Armed ahead by no more than a host is late, however long.
    let ticks = IdleTicks::<1>::new();
    for wait in [YEAR, u64::MAX - 1] {
        assert!((1..=1_000).contains(&(wait - ticks.arm(0, wait, 1_000))), "{wait}");
    }
}

#[test]
fn waits_a_host_ends_late_still_meet_their_deadline() {
    const TICK: u64 = 1_000_000;
    // The cost of a wake on any host.
    const WAKE: u64 = 20_000;
    let ticks = IdleTicks::<1>::new();
    // Hosts whose timers are late by this many eighths of the time armed for,
    // each at most a tick, one after the other.
    for eighths in [1, 2, 0, 4, 2, 1] {
        let wait = |left: u64| {
            let armed = ticks.arm(0, left, TICK);
            let ended = armed + (armed / 8).min(TICK) * eighths + WAKE;
            ticks.ended(0, ended - armed);
            ended
        };
        // The first wait on a later host is late, and the first few on one that
        // is less so are early.
        for _ in 0..32 {
            wait(10 * TICK);
        }
        for left in (4..200).map(|step| step * TICK / 4).chain([1_000 * TICK]) {
            let ended = wait(left);
            assert!(ended <= left + WAKE + 8, "{eighths}/8 late: {left} ns away, over after {ended}");
            assert!(ended >= left, "{eighths}/8 late: {left} ns away, {ended} ns is early");
        }
        // Short waits, and those ended before they are due, teach nothing.
        for left in [50_000, 100_000, 400_000] {
            wait(left);
        }
        ticks.arm(0, 10 * TICK, TICK);
        ticks.ended(0, 0);
        assert!(wait(10 * TICK) <= 10 * TICK + WAKE + 8, "{eighths}/8 late, after short waits");
        // Two that something else ended just after they were due look punctual.
        for _ in 0..2 {
            ticks.arm(0, 10 * TICK, TICK);
            ticks.ended(0, 1);
        }
        assert!(wait(10 * TICK) <= 10 * TICK + TICK / 4 + WAKE + 8, "{eighths}/8 late, after two interrupted");
    }
}

#[test]
fn a_kicked_cpu_that_does_not_wake_goes_stale() {
    let ticks = IdleTicks::<1>::new();
    ticks.stop(0, 1_000);
    assert_eq!(ticks.live_tick(0, 600), 600, "a waiting CPU is live");
    assert_eq!(ticks.live_tick(0, 1_500), 1_000, "until its wait should have ended");
    ticks.kicked(0, 600);
    ticks.kicked(0, 700);
    assert!(ticks.stopped(0));
    assert_eq!(ticks.live_tick(0, 900), 600, "or it was sent an interrupt");
    ticks.resume(0, 901);
    ticks.kicked(0, 950);
    assert_eq!((ticks.stopped(0), ticks.live_tick(0, 2_000)), (false, 901));
    // One with no deadline is live for as long as nobody interrupts it.
    ticks.stop(0, u64::MAX);
    assert_eq!((ticks.stopped(0), ticks.live_tick(0, 1 << 50)), (true, 1 << 50));
    ticks.kicked(0, 1 << 50);
    assert_eq!(ticks.live_tick(0, 1 << 51), 1 << 50);
}

#[test]
fn polls_stop_when_they_find_nothing_and_resume_when_they_do() {
    let mut record = PollRecord::new();
    for _ in 0..3 {
        assert!(record.poll_now());
        record.note(false, 40);
    }
    let polled = (0..160).filter(|_| {
        let poll = record.poll_now();
        if poll {
            // Work that was there before the poll began does not count.
            record.note(true, 1);
        }
        poll
    });
    assert_eq!(polled.count(), 10);
    while !record.poll_now() {}
    record.note(true, 9);
    // One that found work pays for two that do not.
    for found in [false, false, true, false, false, true] {
        assert!(record.poll_now());
        record.note(found, 9);
    }
    assert!(record.poll_now());
}
