//! Jobs and job control, POSIX.1-2024 XCU 2.11, and the built-ins `bg`,
//! `fg`, `jobs`, `kill`, and `wait`.
use crate::{
    ast::Bytes,
    builtins::{letters, number, operands, usage, write_out},
    shell::{exit_status, Flow, Opt, Shell, Unwind},
    traps::{self, Session, Traps},
};
use bu_diag::{file_error, NOT_FOUND};
use bu_sys::{
    set_terminal_attributes,
    shell::{self as sys, Fork},
    signal::{
        kill as send, signame, Signal, REAL_TIME, SIGCONT, SIGHUP, SIGINT, SIGKILL, SIGTERM,
        SIGTSTP, SIGTTIN,
    },
    terminal::TCSADRAIN,
    terminal_attributes, Termios,
};
use std::{
    fs::File,
    io,
    os::{
        fd::{AsFd, AsRawFd},
        unix::process::ExitStatusExt,
    },
    process::ExitStatus,
    rc::Rc,
};

/// Ended jobs stay until a script asks for their status. With this many jobs
/// the oldest one that ended goes.
const MOST_JOBS: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum State {
    Running,
    Stopped(i32),
    /// Without a status, something else took the process away.
    Ended(Option<ExitStatus>),
}

impl State {
    fn new(status: ExitStatus) -> Self {
        match status.stopped_signal() {
            Some(signal) => Self::Stopped(signal),
            None if status.code().is_none() && status.signal().is_none() => Self::Running,
            None => Self::Ended(Some(status)),
        }
    }

    fn status(self) -> i32 {
        match self {
            Self::Running => 0,
            Self::Stopped(signal) => 128 + signal,
            Self::Ended(status) => status.map_or(NOT_FOUND.into(), exit_status),
        }
    }

    fn text(self) -> String {
        match self {
            Self::Running => "Running".into(),
            Self::Stopped(SIGTSTP) => "Stopped".into(),
            Self::Stopped(signal) => format!("Stopped ({})", signame(signal)),
            Self::Ended(Some(status)) if status.signal().is_some() => death(status),
            ended => match ended.status() {
                0 => "Done".into(),
                status => format!("Done({status})"),
            },
        }
    }
}

/// How a signal ended a command, in words.
fn death(status: ExitStatus) -> String {
    let signal = status.signal().and_then(Signal::from_number);
    let real_time = status.signal().filter(|n| REAL_TIME.contains(n));
    if let Some(number) = real_time {
        return format!("Real-time signal {}", number - REAL_TIME.start());
    }
    let name = match signal {
        Some(Signal::HUP) => "Hangup",
        Some(Signal::INT) => "Interrupt",
        Some(Signal::QUIT) => "Quit",
        Some(Signal::ILL) => "Illegal instruction",
        Some(Signal::TRAP) => "Trace/breakpoint trap",
        Some(Signal::ABRT) => "Aborted",
        Some(Signal::BUS) => "Bus error",
        Some(Signal::FPE) => "Floating point exception",
        Some(Signal::KILL) => "Killed",
        Some(Signal::SEGV) => "Segmentation fault",
        Some(Signal::PIPE) => "Broken pipe",
        Some(Signal::ALRM) => "Alarm clock",
        Some(Signal::TERM) => "Terminated",
        Some(Signal::USR1) => "User defined signal 1",
        Some(Signal::USR2) => "User defined signal 2",
        Some(signal) => signal.name(),
        None => "Unknown signal",
    };
    let core = if status.core_dumped() {
        " (core dumped)"
    } else {
        ""
    };
    format!("{name}{core}")
}

struct Process {
    pid: i32,
    state: State,
}

/// The processes that the shell started for one pipeline or list.
pub struct Job {
    /// 0 until the job is in the list.
    number: usize,
    /// Its process group, with job control.
    group: Option<i32>,
    processes: Vec<Process>,
    /// The first line of the command.
    text: Rc<[u8]>,
    pipefail: bool,
    /// Whether it has the terminal.
    terminal: bool,
    /// The terminal's modes when the job stopped.
    modes: Option<Termios>,
    /// Whether its state changed since the user heard of it.
    changed: bool,
    /// Whether the user heard of its end. It leaves the list at the next
    /// prompt, so that `wait` still finds it before that.
    told: bool,
}

impl Job {
    fn state(&self) -> State {
        let states = || self.processes.iter().map(|process| process.state);
        // One process that stops suspends the job, also if others still run.
        let stopped = states().rfind(|state| matches!(state, State::Stopped(_)));
        if let Some(state) = stopped.or(states().find(|state| *state == State::Running)) {
            return state;
        }
        let last = states().next_back().unwrap_or(State::Ended(None));
        let failed = states().rfind(|state| self.pipefail && state.status() != 0);
        failed.unwrap_or(last)
    }
    fn ended(&self) -> bool {
        matches!(self.state(), State::Ended(_))
    }
    /// Add a process that was just started.
    pub fn join(&mut self, pid: i32) {
        self.processes.push(Process {
            pid,
            state: State::Running,
        });
    }
    /// The process whose number `$!` has after `bg`, and after `&` without job
    /// control.
    fn last(&self) -> i32 {
        self.processes.last().map_or(0, |process| process.pid)
    }
    /// The process whose number `$!` has after `&`. With job control it leads
    /// the group, so that a script can signal the whole job.
    fn id(&self) -> i32 {
        self.group.unwrap_or(self.last())
    }
    fn leader(&self) -> i32 {
        self.processes.first().map_or(0, |process| process.pid)
    }
    /// Send a signal to the group, or to each process without one.
    fn signal(&self, signal: i32) -> io::Result<()> {
        if let Some(group) = self.group {
            return send(-group, signal);
        }
        let running = self
            .processes
            .iter()
            .filter(|process| !matches!(process.state, State::Ended(_)));
        let sent: Vec<_> = running.map(|process| send(process.pid, signal)).collect();
        sent.into_iter().collect()
    }
    fn running(&self) -> Vec<i32> {
        let running = self.processes.iter().filter(|p| p.state == State::Running);
        running.map(|process| process.pid).collect()
    }
    fn note(&mut self, pid: i32, state: State) {
        for process in self.processes.iter_mut().filter(|p| p.pid == pid) {
            process.state = state;
        }
    }
    fn resume(&mut self) -> io::Result<()> {
        self.signal(SIGCONT)?;
        self.resumed(None);
        self.changed = false;
        Ok(())
    }
    /// Expect news of a stopped process, or of each one, after a signal
    /// that ends the stop.
    fn resumed(&mut self, pid: Option<i32>) {
        for process in &mut self.processes {
            let chosen = pid.is_none_or(|pid| process.pid == pid);
            if chosen && matches!(process.state, State::Stopped(_)) {
                process.state = State::Running;
            }
        }
    }
}

#[derive(Default)]
pub struct Jobs {
    list: Vec<Job>,
    /// The numbers, from the first used to the last.
    recent: Vec<usize>,
    /// A subshell can list the jobs of its parent, but they are not its own.
    pub inherited: bool,
    /// Above 0 if `exit` warned about stopped jobs in this command or the
    /// one before it.
    pub warned: u8,
}

enum Missing {
    Job,
    Ambiguous,
}

impl Jobs {
    /// Use a job, which makes it the current one.
    fn touch(&mut self, number: usize) {
        self.recent.retain(|&n| n != number);
        self.recent.push(number);
    }

    fn add(&mut self, mut job: Job) -> usize {
        self.disown();
        if self.list.len() >= MOST_JOBS {
            if let Some(index) = self.list.iter().position(Job::ended) {
                self.remove(index);
            }
        }
        if job.number == 0 {
            job.number = self.list.iter().map(|job| job.number).max().unwrap_or(0) + 1;
        }
        let number = job.number;
        self.touch(number);
        let place = self.list.partition_point(|other| other.number < number);
        self.list.insert(place, job);
        number
    }

    fn remove(&mut self, index: usize) -> Job {
        let job = self.list.remove(index);
        self.recent.retain(|&n| n != job.number);
        job
    }

    /// Forget the parent's jobs.
    fn disown(&mut self) {
        if std::mem::take(&mut self.inherited) {
            self.list.clear();
            self.recent.clear();
        }
    }

    fn index(&self, number: usize) -> Option<usize> {
        self.list.iter().position(|job| job.number == number)
    }

    /// The current job and the previous one. Suspended jobs come first.
    fn order(&self) -> [Option<usize>; 2] {
        let suspended = |number: &usize| {
            self.index(*number)
                .is_some_and(|i| matches!(self.list[i].state(), State::Stopped(_)))
        };
        let newest = || self.recent.iter().rev().copied();
        let mut order = newest()
            .filter(suspended)
            .chain(newest().filter(|number| !suspended(number)));
        [order.next(), order.next()]
    }

    /// Find a job by its ID, as XBD 3.182 defines it.
    fn find(&self, id: &[u8]) -> Result<usize, Missing> {
        let name = id.strip_prefix(b"%").unwrap_or(id);
        let [current, previous] = self.order();
        let by_number = |n: Option<usize>| n.and_then(|n| self.index(n)).ok_or(Missing::Job);
        match name {
            b"" | b"%" | b"+" => return by_number(current),
            b"-" => return by_number(previous),
            _ => {}
        }
        if name.iter().all(u8::is_ascii_digit) {
            return by_number(number(name).and_then(|n| n.try_into().ok()));
        }
        let matches = |job: &Job| match name.strip_prefix(b"?") {
            Some(part) => part.is_empty() || job.text.windows(part.len()).any(|w| w == part),
            None => job.text.starts_with(name),
        };
        let mut found = (0..self.list.len()).filter(|&i| matches(&self.list[i]));
        match (found.next(), found.next()) {
            (Some(index), None) => Ok(index),
            (None, _) => Err(Missing::Job),
            _ => Err(Missing::Ambiguous),
        }
    }

    pub fn any_stopped(&self) -> bool {
        let stopped = |job: &Job| matches!(job.state(), State::Stopped(_));
        !self.inherited && self.list.iter().any(stopped)
    }

    fn line(&self, job: &Job, long: bool) -> Bytes {
        let [current, previous] = self.order();
        let mark = match Some(job.number) {
            number if number == current => '+',
            number if number == previous => '-',
            _ => ' ',
        };
        let id = if long {
            format!("{} ", job.group.unwrap_or(job.leader()))
        } else {
            String::new()
        };
        let state = job.state().text();
        let start = format!("[{}] {mark} {id}{state} ", job.number);
        [start.as_bytes(), &job.text, b"\n"].concat()
    }
}

/// The terminal of a shell with job control.
#[derive(Default)]
pub struct Terminal {
    /// Out of the way of the numbers that scripts use.
    pub file: Option<File>,
    /// The group to go back to when the shell ends.
    original: Option<i32>,
    /// The modes for the shell itself.
    modes: Option<Termios>,
}

impl Terminal {
    fn has_group(&self, group: i32) -> bool {
        let file = self.file.as_ref();
        file.is_some_and(|file| sys::foreground_group(file.as_raw_fd()) == group)
    }
    fn give_to(&self, group: i32) {
        if let Some(file) = &self.file {
            // The terminal can be gone, and the job still runs.
            let _ = sys::give_terminal(file.as_raw_fd(), group);
        }
    }
    fn modes_now(&self) -> Option<Termios> {
        terminal_attributes(self.file.as_ref()?.as_fd()).ok()
    }
    fn set_modes(&self, modes: Option<Termios>) {
        if let (Some(file), Some(modes)) = (&self.file, modes) {
            let _ = set_terminal_attributes(file.as_fd(), TCSADRAIN, &modes);
        }
    }
}

fn open_terminal() -> Option<File> {
    let file = match sys::open(c"/dev/tty", sys::O_RDWR) {
        Ok(tty) => Ok(File::from(tty)),
        Err(error) => [io::stderr().as_fd(), io::stdin().as_fd()]
            .into_iter()
            .find(|fd| sys::foreground_group(fd.as_raw_fd()) != -1)
            .ok_or(error)
            .and_then(|fd| fd.try_clone_to_owned())
            .map(File::from),
    };
    sys::duplicate_owned(file.ok()?.as_fd())
        .ok()
        .map(File::from)
}

impl Shell {
    /// Put each job in a process group of its own from now on. An interactive
    /// shell needs a terminal for it.
    pub fn start_control(&mut self) -> bool {
        if self.control {
            return true;
        }
        self.terminal.file = open_terminal();
        if self.interactive {
            if self.terminal.file.is_none() {
                return false;
            }
            // Wait in the background until the user brings the shell forward.
            // An orphaned group does not stop.
            let mut tries = 0;
            while !self.terminal.has_group(sys::own_group()) {
                tries += 1;
                if tries > 16 || send(0, SIGTTIN).is_err() {
                    self.terminal.file = None;
                    return false;
                }
            }
            let (original, own) = (sys::own_group(), std::process::id() as i32);
            if original != own && sys::set_group(0, 0).is_err() {
                self.terminal.file = None;
                return false;
            }
            self.terminal.give_to(own);
            self.terminal.original = Some(original);
            self.terminal.modes = self.terminal.modes_now();
            self.traps.enter(Session {
                interactive: true,
                control: true,
            });
        }
        self.control = true;
        true
    }

    pub fn stop_control(&mut self) {
        if self.control {
            self.release_terminal();
            self.control = false;
            let interactive = self.interactive;
            self.traps.enter(Session {
                interactive,
                control: false,
            });
        }
    }

    /// Give the terminal back to the group that started the shell.
    pub fn release_terminal(&mut self) {
        if let Some(original) = self.terminal.original.take() {
            if original != sys::own_group() && sys::set_group(0, original).is_ok() {
                self.terminal.give_to(original);
            }
        }
        self.terminal.file = None;
    }

    /// Copy the shell. The process joins a job, or stays with the shell.
    pub fn spawn(&mut self, job: Option<(&mut Job, bool)>) -> Flow<Fork> {
        // A subshell can list the jobs, but it cannot wait for them.
        self.poll_jobs();
        let mut muted = false;
        let mut place = None;
        if let Some((job, foreground)) = job {
            muted = !foreground && !self.control;
            if self.control {
                job.terminal |= foreground && self.terminal.has_group(sys::own_group());
                place = Some(job);
            }
        }
        // A signal between the fork and the child's own actions waits.
        let mut waits = self.traps.handled();
        if muted {
            waits.insert(Signal::INT);
            waits.insert(Signal::QUIT);
        }
        let blocked = (muted || self.traps.handles_any()).then_some(waits);
        let old = blocked.and_then(|set| set.block().ok());
        if self.interactive && self.traps.interrupting() == Some(SIGINT) {
            if let Some(old) = old {
                let _ = old.restore();
            }
            self.run_traps()?;
            return Err(Unwind::Interrupt);
        }
        let result = sys::fork();
        let mut handed = None;
        if let (Some(job), Ok(fork)) = (place, &result) {
            // Both sides do this, so neither can be too early.
            let pid = match fork {
                Fork::Child => std::process::id() as i32,
                Fork::Parent(pid) => *pid,
            };
            let group = *job.group.get_or_insert(pid);
            // It fails after the child has run a program, which did it first.
            let _ = sys::set_group(pid, group);
            if job.terminal {
                self.terminal.give_to(group);
                handed = Some(group);
            }
        }
        if let Ok(Fork::Child) = result {
            self.enter_child(muted);
        }
        if let Some(old) = old {
            let _ = old.restore();
        }
        if let Some(group) = handed {
            self.pass_interrupt(group);
        }
        result.map_err(|error| {
            self.error_about(b"cannot fork", &file_error(&error));
            self.status = 254;
            Unwind::Abort
        })
    }

    /// An interrupt from just before a job had the terminal is for the job.
    fn pass_interrupt(&mut self, group: i32) {
        let caught = self.interactive && self.traps.interrupting() == Some(SIGINT);
        if caught && !self.traps.traps_interrupt() {
            self.traps.forget_interrupt();
            let _ = send(-group, SIGINT);
        }
    }

    pub fn new_job(&self, text: Rc<[u8]>) -> Job {
        Job {
            number: 0,
            group: None,
            processes: Vec::new(),
            text,
            pipefail: self.option(Opt::PipeFail),
            terminal: false,
            modes: None,
            changed: false,
            told: false,
        }
    }

    /// Start the processes of a job. `run` is what each of them does.
    pub fn launch(
        &mut self,
        count: usize,
        text: Rc<[u8]>,
        foreground: bool,
        run: &dyn Fn(&mut Shell, usize) -> Flow,
    ) -> Flow<Job> {
        let mut job = self.new_job(text);
        let result = self.start_stages(&mut job, count, foreground, run);
        if let Err(unwind) = result {
            self.take_terminal(&mut job);
            return Err(unwind);
        }
        Ok(job)
    }

    /// Wait until one of these children ends, or with `changes` until it
    /// stops. There is no result if `wakes` finds a signal first.
    fn await_child(
        &mut self,
        pids: &[i32],
        changes: bool,
        wakes: fn(&Traps) -> Option<i32>,
    ) -> Option<(i32, State)> {
        let look = |pid: i32, hang: bool| match sys::wait(pid, hang, changes) {
            Ok(status) => status.map(|(_, status)| (pid, State::new(status))),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => None,
            Err(_) => Some((pid, State::Ended(None))),
        };
        if let ([pid], false) = (pids, self.traps.handles_any()) {
            loop {
                if let Some(found) = look(*pid, true) {
                    return Some(found);
                }
            }
        }
        // A blocked signal cannot arrive between the look and the wait.
        self.traps.watch_children();
        let handled = self.traps.handled();
        let old = handled.block().ok()?;
        let result = loop {
            // The signal comes before the child whose end it can report.
            if wakes(&self.traps).is_some() {
                break None;
            }
            let found = pids.iter().find_map(|&pid| look(pid, false));
            if found.is_some() {
                break found;
            }
            if self.notifies() {
                self.poll_other_jobs(pids);
                let text = self.changes();
                self.error_text(&text);
            }
            // Its one result is the error of an interrupted call.
            let _ = old.suspend_without(handled);
        };
        let _ = old.restore();
        result
    }

    /// Wait for a process of the shell that is not a job.
    pub fn wait_child(&mut self, pid: i32) -> Flow<i32> {
        loop {
            match self.await_child(&[pid], false, Traps::ending) {
                Some((_, state)) => {
                    self.report_death(state);
                    return Ok(state.status());
                }
                None => self.run_traps()?,
            }
        }
    }

    /// Say how a command died, except by the signals that end one quietly.
    fn report_death(&self, state: State) {
        let State::Ended(Some(status)) = state else {
            return;
        };
        let quiet = [
            Some(Signal::INT.number()),
            Some(Signal::PIPE.number()),
            None,
        ];
        // The reference is silent for `-c`.
        if !quiet.contains(&status.signal()) && !self.from_string {
            self.error(death(status).as_bytes());
        }
    }

    /// Wait for the job that has the shell's place, and set the status.
    pub fn finish_foreground(&mut self, mut job: Job) -> Flow {
        let control = job.group.is_some();
        while job.state() == State::Running {
            let mut pids = job.running();
            if !control {
                pids.truncate(1);
            }
            match self.await_child(&pids, control, Traps::ending) {
                Some((pid, state)) => {
                    self.report_death(state);
                    job.note(pid, state);
                }
                None => self.run_traps()?,
            }
        }
        self.take_terminal(&mut job);
        let state = job.state();
        self.status = state.status();
        if let State::Stopped(_) = state {
            let number = self.jobs.add(job);
            if self.interactive {
                let job = self.jobs.index(number).map(|i| &self.jobs.list[i]);
                let line = job.map(|job| self.jobs.line(job, false));
                self.error_text(&[b"\n", &line.unwrap_or_default()[..]].concat());
            } else {
                self.check()?;
            }
            // The rest of the list does not run without this command.
            return Err(Unwind::Interrupt);
        } else if self.interactive && !self.traps.traps_interrupt() {
            // Without job control the keyboard reached the shell as well.
            self.traps.forget_interrupt();
            if self.status == 128 + SIGINT
                && matches!(state, State::Ended(Some(s)) if s.signal().is_some())
            {
                self.error_text(b"\n");
                return Err(Unwind::Interrupt);
            }
        }
        Ok(())
    }

    /// Take the terminal back from a job that stopped or ended.
    pub fn take_terminal(&mut self, job: &mut Job) {
        if !std::mem::take(&mut job.terminal) {
            return;
        }
        self.terminal.give_to(sys::own_group());
        if !self.interactive {
            return;
        }
        match job.state() {
            // What a command like stty(1) set is for the shell too.
            State::Ended(Some(status)) if status.signal().is_none() => {
                self.terminal.modes = self.terminal.modes_now();
            }
            state => {
                if let State::Stopped(_) = state {
                    job.modes = self.terminal.modes_now();
                }
                self.terminal.set_modes(self.terminal.modes);
            }
        }
    }

    /// Let a started job run beside the shell.
    pub fn finish_background(&mut self, job: Job) {
        let pid = job.id();
        let number = self.jobs.add(job);
        self.background = Some(pid);
        self.status = 0;
        if self.interactive {
            self.error_text(format!("[{number}] {pid}\n").as_bytes());
        }
    }

    /// See which jobs have changed, without waiting.
    pub fn poll_jobs(&mut self) {
        self.poll_other_jobs(&[]);
    }

    /// The same, without the job that has one of these processes.
    fn poll_other_jobs(&mut self, pids: &[i32]) {
        if self.jobs.inherited {
            return;
        }
        let other = |job: &&mut Job| !job.processes.iter().any(|p| pids.contains(&p.pid));
        for job in self.jobs.list.iter_mut().filter(other) {
            let before = job.state();
            let control = job.group.is_some();
            for process in &mut job.processes {
                while !matches!(process.state, State::Ended(_)) {
                    process.state = match sys::wait(process.pid, false, control) {
                        Ok(Some((_, status))) => State::new(status),
                        Ok(None) => break,
                        Err(_) => State::Ended(None),
                    };
                }
            }
            job.changed |= job.state() != before;
        }
    }

    /// Whether the user hears of a job at once, for `set -b`.
    pub fn notifies(&self) -> bool {
        self.interactive && self.control && self.option(Opt::Notify)
    }

    /// Tell the user which jobs have changed.
    pub fn notify(&mut self) -> bool {
        let text = self.news();
        self.error_text(&text);
        !text.is_empty()
    }

    /// The lines for jobs that stopped or ended since the last call, before
    /// a prompt.
    pub fn news(&mut self) -> Bytes {
        self.poll_jobs();
        let text = self.changes();
        self.drop_ended(|job| job.told);
        text
    }

    fn changes(&mut self) -> Bytes {
        let mut text = Vec::new();
        for job in self.jobs.list.iter().filter(|job| job.changed) {
            if job.state() != State::Running {
                text.extend(self.jobs.line(job, false));
            }
        }
        for job in &mut self.jobs.list {
            job.told |= job.changed && job.ended();
            job.changed = false;
        }
        text
    }

    fn drop_ended(&mut self, which: impl Fn(&Job) -> bool) {
        for index in (0..self.jobs.list.len()).rev() {
            let job = &self.jobs.list[index];
            if job.ended() && which(job) {
                self.jobs.remove(index);
            }
        }
    }

    /// Whether an interactive shell can end. The first time, stopped jobs
    /// hold it back.
    pub fn may_leave(&mut self) -> bool {
        self.poll_jobs();
        if !self.interactive || self.jobs.warned > 0 || !self.jobs.any_stopped() {
            return true;
        }
        self.error_text(b"There are stopped jobs.\n");
        self.jobs.warned = 2;
        false
    }

    /// Pass on the end of the session to the jobs.
    pub fn hang_up(&mut self) {
        if self.jobs.inherited || !self.interactive {
            return;
        }
        for job in self.jobs.list.iter().filter(|job| !job.ended()) {
            let _ = job.signal(SIGHUP);
            if let State::Stopped(_) = job.state() {
                let _ = job.signal(SIGCONT);
            }
        }
    }

    /// Find a job for a built-in, or write why it is missing.
    fn find_job(&self, command: &str, id: &[u8]) -> Option<usize> {
        let found = if self.jobs.inherited && ["bg", "fg", "wait"].contains(&command) {
            Err(Missing::Job)
        } else {
            self.jobs.find(id)
        };
        let subject = [command.as_bytes(), b": ", id].concat();
        match found {
            Ok(index) => return Some(index),
            Err(Missing::Job) => self.error_about(&subject, "no such job"),
            Err(Missing::Ambiguous) => self.error_about(&subject, "ambiguous job spec"),
        }
        None
    }
}

pub fn jobs(shell: &mut Shell, args: &[Bytes]) -> Flow<i32> {
    let (letters, ids) = match letters(shell, args, b"lp", "[-lp] [job_id ...]") {
        Ok(found) => found,
        Err(status) => return Ok(status),
    };
    shell.poll_jobs();
    let mut status = 0;
    let mut chosen = Vec::new();
    if ids.is_empty() {
        chosen.extend(0..shell.jobs.list.len());
    }
    for id in ids {
        match shell.find_job("jobs", id) {
            Some(index) => chosen.push(index),
            None => status = 1,
        }
    }
    let mut text = Vec::new();
    for &index in &chosen {
        let job = &shell.jobs.list[index];
        text.extend(match letters.last() {
            Some(b'p') => format!("{}\n", job.group.unwrap_or(job.leader())).into_bytes(),
            letter => shell.jobs.line(job, letter.is_some()),
        });
    }
    status = write_out(shell, b"jobs", &text)?.max(status);
    if letters.last() != Some(&b'p') {
        // The user knows now, so an ended job can go.
        let told: Vec<_> = chosen.iter().map(|&i| shell.jobs.list[i].number).collect();
        shell.drop_ended(|job| told.contains(&job.number));
        for job in &mut shell.jobs.list {
            job.changed &= !told.contains(&job.number);
        }
    }
    Ok(status)
}

/// The operands of `bg` and `fg`, or the status without job control.
fn controlled(shell: &mut Shell, args: &[Bytes], synopsis: &str) -> Result<Vec<Bytes>, i32> {
    let (_, ids) = letters(shell, args, b"", synopsis)?;
    if !shell.control {
        shell.error_about(&args[0], "no job control");
        return Err(1);
    }
    shell.poll_jobs();
    if ids.is_empty() {
        return Ok(vec![b"%+".to_vec()]);
    }
    Ok(ids.to_vec())
}

/// Whether a job can be resumed. If not, the reason is written.
fn can_resume(shell: &mut Shell, command: &str, index: usize) -> bool {
    let job = &shell.jobs.list[index];
    let reason = if job.ended() {
        "job has terminated".to_owned()
    } else if job.group.is_none() {
        format!("job {} started without job control", job.number)
    } else {
        return true;
    };
    shell.error_about(command.as_bytes(), &reason);
    false
}

pub fn fg(shell: &mut Shell, args: &[Bytes]) -> Flow<i32> {
    let ids = match controlled(shell, args, "[job_id]") {
        Ok(ids) => ids,
        Err(status) => return Ok(status),
    };
    let Some(index) = shell.find_job("fg", &ids[0]) else {
        return Ok(1);
    };
    if !can_resume(shell, "fg", index) {
        return Ok(1);
    }
    let line = [&shell.jobs.list[index].text, &b"\n"[..]].concat();
    write_out(shell, b"fg", &line)?;
    let mut job = shell.jobs.remove(index);
    job.terminal = shell.terminal.has_group(sys::own_group());
    if let Some(group) = job.group.filter(|_| job.terminal) {
        if shell.interactive {
            shell.terminal.set_modes(job.modes.take());
        }
        shell.terminal.give_to(group);
    }
    if let Err(error) = job.resume() {
        shell.error_about(b"fg", &file_error(&error));
    }
    if let Some(group) = job.group.filter(|_| job.terminal) {
        shell.pass_interrupt(group);
    }
    shell.finish_foreground(job)?;
    Ok(shell.status)
}

pub fn bg(shell: &mut Shell, args: &[Bytes]) -> Flow<i32> {
    let ids = match controlled(shell, args, "[job_id ...]") {
        Ok(ids) => ids,
        Err(status) => return Ok(status),
    };
    let mut status = 0;
    for id in ids {
        let Some(index) = shell.find_job("bg", &id) else {
            status = 1;
            continue;
        };
        if !can_resume(shell, "bg", index) {
            status = 1;
            continue;
        }
        let job = &mut shell.jobs.list[index];
        let (number, pid) = (job.number, job.last());
        if job.state() == State::Running {
            let reason = format!("job {number} already in background");
            shell.error_about(b"bg", &reason);
            continue;
        }
        let line = [format!("[{number}] ").as_bytes(), &job.text, b"\n"].concat();
        // The job writes only after its own line.
        status = write_out(shell, b"bg", &line)?.max(status);
        if let Err(error) = shell.jobs.list[index].resume() {
            shell.error_about(b"bg", &file_error(&error));
            status = 1;
            continue;
        }
        shell.jobs.touch(number);
        shell.background = Some(pid);
    }
    Ok(status)
}

impl Shell {
    /// Wait for a job in the list. The result is the number of a signal that
    /// interrupted the wait.
    fn wait_job(&mut self, number: usize, pid: Option<i32>) -> Result<i32, i32> {
        loop {
            let Some(index) = self.jobs.index(number) else {
                return Ok(NOT_FOUND.into());
            };
            let job = &self.jobs.list[index];
            // One that stopped has not ended, so it keeps the wait going.
            let ended = |p: &Process| matches!(p.state, State::Ended(_));
            let process = job
                .processes
                .iter()
                .position(|p| !ended(p) && pid.is_none_or(|pid| p.pid == pid));
            let Some(process) = process else {
                let one = job.processes.iter().find(|p| Some(p.pid) == pid);
                return Ok(one.map_or(job.state(), |p| p.state).status());
            };
            let (child, control) = (job.processes[process].pid, job.group.is_some());
            let Some((_, state)) = self.await_child(&[child], control, Traps::ending_wait) else {
                return Err(self.traps.ending_wait().unwrap_or(0));
            };
            // Ending a background command with SIGTERM is routine.
            if !matches!(state, State::Ended(Some(s)) if s.signal() == Some(SIGTERM)) {
                self.report_death(state);
            }
            let job = &mut self.jobs.list[index];
            job.processes[process].state = state;
            job.changed |= matches!(state, State::Stopped(_));
        }
    }
}

pub fn wait(shell: &mut Shell, args: &[Bytes]) -> Flow<i32> {
    let args = operands(args);
    shell.poll_jobs();
    if args.len() == 1 {
        shell.jobs.disown();
        let numbers: Vec<_> = shell.jobs.list.iter().map(|job| job.number).collect();
        for number in numbers {
            if let Err(signal) = shell.wait_job(number, None) {
                return Ok(128 + signal);
            }
        }
        shell.drop_ended(|_| true);
        return Ok(0);
    }
    let mut status = 0;
    for word in &args[1..] {
        let (index, pid) = if word.starts_with(b"%") {
            (shell.find_job("wait", word), None)
        } else {
            let pid = number(word).and_then(|n| i32::try_from(n).ok());
            let Some(pid) = pid.filter(|&pid| pid > 0) else {
                let subject = [b"wait: `", &word[..], b"'"].concat();
                shell.error_about(&subject, "not a pid or valid job spec");
                status = 1;
                continue;
            };
            let own =
                |job: &Job| !shell.jobs.inherited && job.processes.iter().any(|p| p.pid == pid);
            let index = shell.jobs.list.iter().position(own);
            if index.is_none() {
                shell.error(format!("wait: pid {pid} is not a child of this shell").as_bytes());
            }
            // Each number that `$!` can have stands for the job.
            let jobs = &shell.jobs.list;
            let whole = index.is_some_and(|i| [jobs[i].id(), jobs[i].last()].contains(&pid));
            (index, (!whole).then_some(pid))
        };
        let Some(index) = index else {
            status = NOT_FOUND.into();
            continue;
        };
        let number = shell.jobs.list[index].number;
        status = match shell.wait_job(number, pid) {
            Ok(status) => status,
            Err(signal) => return Ok(128 + signal),
        };
        if let Some(index) = shell.jobs.index(number).filter(|_| pid.is_none()) {
            if shell.jobs.list[index].ended() {
                shell.jobs.remove(index);
            }
        }
    }
    Ok(status)
}

pub fn kill(shell: &mut Shell, args: &[Bytes]) -> Flow<i32> {
    const SYNOPSIS: &str = "[-s signal | -signal] pid | job_id ... or kill -l [status ...]";
    let invalid = |shell: &Shell, word: &[u8]| {
        shell.error(&[b"kill: ", word, b": invalid signal specification"].concat());
        Ok(1)
    };
    let mut words = &args[1..];
    let mut signal = SIGTERM;
    match words.first().and_then(|word| word.strip_prefix(b"-")) {
        None | Some(b"" | b"-") => {}
        Some(b"l") => return list_signals(shell, &words[1..]),
        Some(b"s" | b"n") => {
            let Some(name) = words.get(1) else {
                let subject = [b"kill: ", &words[0][..]].concat();
                shell.error_about(&subject, "option requires an argument");
                return Ok(1);
            };
            match traps::parse(name) {
                Some(number) => signal = number,
                None => return invalid(shell, name),
            }
            words = &words[2..];
        }
        Some(name) => {
            match traps::parse(name) {
                Some(number) => signal = number,
                None => return invalid(shell, name),
            }
            words = &words[1..];
        }
    }
    if words.first().is_some_and(|word| word == b"--") {
        words = &words[1..];
    }
    if words.is_empty() {
        return Ok(usage(shell, "kill", SYNOPSIS));
    }
    let mut status = 0;
    for word in words {
        let result = if word.starts_with(b"%") {
            shell.poll_jobs();
            let Some(index) = shell.find_job("kill", word) else {
                status = 1;
                continue;
            };
            let job = &mut shell.jobs.list[index];
            let sent = job.signal(signal);
            // A stopped job could not act on these.
            let held = [SIGHUP, SIGTERM].contains(&signal);
            if held && matches!(job.state(), State::Stopped(_)) {
                let _ = job.signal(SIGCONT);
            }
            if sent.is_ok() && (held || [SIGCONT, SIGKILL].contains(&signal)) {
                job.resumed(None);
            }
            sent
        } else {
            let Some(pid) = number(word).and_then(|n| i32::try_from(n).ok()) else {
                let subject = [b"kill: ", &word[..]].concat();
                shell.error_about(&subject, "arguments must be process or job IDs");
                status = 1;
                continue;
            };
            let sent = send(pid, signal);
            if sent.is_ok() && pid > 0 && [SIGCONT, SIGKILL].contains(&signal) {
                for job in &mut shell.jobs.list {
                    job.resumed(Some(pid));
                }
            }
            sent
        };
        if let Err(error) = result {
            // The same number everywhere, which std does not name.
            const ESRCH: i32 = 3;
            let reason = match error.raw_os_error() {
                Some(ESRCH) => "No such process".to_owned(),
                _ => file_error(&error),
            };
            shell.error(&[b"kill: (", &word[..], b") - ", reason.as_bytes()].concat());
            status = 1;
        }
    }
    Ok(status)
}

/// `kill -l`: the list of names, or what a number or a name stands for.
fn list_signals(shell: &mut Shell, words: &[Bytes]) -> Flow<i32> {
    let mut text = String::new();
    let mut status = 0;
    if words.is_empty() {
        text = traps::named()
            .map(traps::name)
            .collect::<Vec<_>>()
            .join(" ")
            + "\n";
    }
    for word in words {
        // An exit status stands for the signal that caused it.
        let value = number(word).map(|n| if n > 128 { n - 128 } else { n });
        let short = value.map(|n| n.to_string().into_bytes());
        match traps::parse(short.as_ref().unwrap_or(word)) {
            Some(number) if value.is_some() => text += &format!("{}\n", traps::name(number)),
            Some(number) => text += &format!("{number}\n"),
            None => {
                shell.error(&[b"kill: ", &word[..], b": invalid signal specification"].concat());
                status = 1;
            }
        }
    }
    Ok(write_out(shell, b"kill", text.as_bytes())?.max(status))
}
