//! What a traced thread's row holds (K54, `docs/users/ptrace.md`): who traces
//! it, what the tracer asked for, the stop it is in, and what it has to do next
//! on its way back to user mode. `syscall::ptrace` has the requests and the
//! stop itself. Nothing here takes a lock: PROCESS_MANAGER guards the row.
//!
//! Sources: ptrace(2), wait(2), seccomp(2), and process_vm_readv(2); the
//! rust-lang libc crate (0.2.192) for the PTRACE_* and NT_* numbers. Where
//! those leave a choice open, the answer is what Linux 7.0 gave the probe in
//! `userspace/programs/src/ptrace_cases.rs`.

use crate::signal::constants::SIGTRAP;
use alloc::boxed::Box;
use core::sync::atomic::{AtomicU32, Ordering};

/// The requests (ptrace(2)).
pub mod request {
    pub const TRACEME: u64 = 0;
    pub const PEEKTEXT: u64 = 1;
    pub const PEEKDATA: u64 = 2;
    pub const POKETEXT: u64 = 4;
    pub const POKEDATA: u64 = 5;
    pub const CONT: u64 = 7;
    pub const KILL: u64 = 8;
    pub const ATTACH: u64 = 16;
    pub const DETACH: u64 = 17;
    pub const SYSCALL: u64 = 24;
    pub const SETOPTIONS: u64 = 0x4200;
    pub const GETEVENTMSG: u64 = 0x4201;
    pub const GETSIGINFO: u64 = 0x4202;
    pub const SETSIGINFO: u64 = 0x4203;
    pub const GETREGSET: u64 = 0x4204;
    pub const SETREGSET: u64 = 0x4205;
    pub const SEIZE: u64 = 0x4206;
    pub const INTERRUPT: u64 = 0x4207;
    pub const LISTEN: u64 = 0x4208;
    pub const GETSIGMASK: u64 = 0x420a;
    pub const SETSIGMASK: u64 = 0x420b;
    pub const GET_SYSCALL_INFO: u64 = 0x420e;
}

/// PTRACE_O_*: bit n asks for event n, where there is one.
pub mod option {
    pub const TRACESYSGOOD: u32 = 1;
    pub const EXITKILL: u32 = 1 << 20;
    /// The events 1 to 7 and the two above. PTRACE_O_SUSPEND_SECCOMP, for
    /// checkpoints, is refused as a bit the kernel does not know.
    pub const KNOWN: u32 = 0xff | EXITKILL;
}

/// PTRACE_EVENT_*.
pub mod event {
    pub const FORK: u32 = 1;
    pub const VFORK: u32 = 2;
    pub const CLONE: u32 = 3;
    pub const EXEC: u32 = 4;
    pub const VFORK_DONE: u32 = 5;
    pub const EXIT: u32 = 6;
    pub const SECCOMP: u32 = 7;
    /// PTRACE_EVENT_STOP: a group stop, or a trap the tracer asked for. A
    /// thread that was seized reports it, with no option to ask for it.
    pub const STOP: u32 = 128;
}

/// The words of `struct user_pt_regs` (ARM64: x0 to x30, sp, pc, and pstate)
/// or `struct user_regs_struct` (x86-64).
#[cfg(target_arch = "aarch64")]
pub const WORDS: usize = 34;
#[cfg(target_arch = "x86_64")]
pub const WORDS: usize = 27;
pub type Registers = [u64; WORDS];

/// `siginfo_t` in the Linux ABI's layout.
pub type Info = [u64; 16];

/// si_code of a system call's stop without PTRACE_O_TRACESYSGOOD.
const SI_CALL: i32 = SIGTRAP as i32;

/// How many threads are traced. While it is 0, a wait and an exit look for no
/// tracee. Changed under PROCESS_MANAGER.
static TRACED: AtomicU32 = AtomicU32::new(0);

/// Whether any thread is traced.
pub fn any() -> bool {
    TRACED.load(Ordering::Relaxed) != 0
}

/// Counts one traced thread, for as long as its `Trace` lives.
struct Counted;

impl Counted {
    fn new() -> Self {
        TRACED.fetch_add(1, Ordering::Relaxed);
        Self
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        TRACED.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Who traces a thread. `Id` is the kernel's process ID; the host tests use a
/// number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tracer<Id> {
    /// The tracer's process, which is told of stops and which waits.
    pub process: Id,
    /// The thread that attached. Only it may make requests, and the tracees
    /// are let go when it ends.
    pub thread: Id,
    /// It had CAP_SYS_PTRACE when it attached: a set-user-ID program that the
    /// tracee executes keeps its rights.
    pub capable: bool,
}

/// The kinds of stop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Before a system call runs.
    Enter,
    /// A filter answered SECCOMP_RET_TRACE with this data.
    Filter(u32),
    /// After a system call.
    Leave,
    /// fork, vfork, clone, exec, the end of a vfork, or the exit.
    Event,
    /// Before a signal is delivered.
    Signal,
    /// The process is stopped, or the tracer asked for a trap.
    Group,
}

/// The system call a stop is at, for PTRACE_GET_SYSCALL_INFO.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Call {
    pub number: u64,
    pub args: [u64; 6],
}

/// A thread's stop, as its tracer sees it.
#[derive(Clone, Debug)]
pub struct Stop {
    pub kind: Kind,
    /// The high half of what wait reports: the signal, with the event above it.
    pub code: u32,
    /// None in the group stop of a thread that was not seized: there is no
    /// signal to look at (ptrace(2), "Group-stop").
    pub info: Option<Info>,
    pub registers: Registers,
    /// The tracer has set the registers.
    pub changed: bool,
    pub call: Call,
    /// A wait has told the tracer.
    pub reported: bool,
    /// PTRACE_LISTEN: it stays stopped, and tells of the next change.
    pub listening: bool,
    /// The tracer has let it go on, with this signal (0 for none).
    pub answer: Option<u32>,
    /// Who gave the answer: the tracer's process and its real user, whom a
    /// signal in place of the one it saw comes from.
    pub from: (u32, u32),
}

/// What a thread that is traced does next on its way to user mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Work {
    /// Report the event with this number.
    Event(u32, u64),
    /// Report the end of its system call.
    Leave,
    /// Report the stop of its process, or the trap the tracer asked for.
    Group,
    /// Report the next signal before it is delivered.
    Signal,
}

/// One traced thread.
pub struct Trace<Id> {
    pub tracer: Tracer<Id>,
    /// The tracer let it go while it was in a stop. The thread takes the answer
    /// as it wakes, and then drops this.
    pub gone: bool,
    pub seized: bool,
    pub options: u32,
    /// The tracer let it go on with PTRACE_SYSCALL.
    pub calls: bool,
    /// The end of the call it is in is to be reported.
    pub leave: bool,
    /// PTRACE_INTERRUPT: any stop answers it.
    pub asked: bool,
    /// SIGCONT for the process, which it has not reported yet.
    pub continued: bool,
    /// Its process stopped, and it has not reported that yet.
    pub group: bool,
    /// An event that happened inside its system call.
    pub event: Option<(u32, u64)>,
    /// PTRACE_GETEVENTMSG.
    pub message: u64,
    pub call: Call,
    /// The tracer has been told that the thread has ended.
    pub end_told: bool,
    /// The number it had before an exec made it the process's first thread.
    pub former: Option<u64>,
    pub stop: Option<Stop>,
    _counted: Counted,
}

/// Why a request is refused, before it becomes an errno.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// Not traced by the caller, or not in a stop: ESRCH.
    NotStopped,
    /// A request that this tracee or this stop does not have: EIO.
    Wrong,
}

impl<Id: Copy + PartialEq> Trace<Id> {
    /// A trace that is not on a row yet. Refused without memory.
    pub fn try_new(tracer: Tracer<Id>, seized: bool, options: u32) -> Result<Box<Self>, alloc::alloc::AllocError> {
        Box::try_new(Self {
            tracer,
            gone: false,
            seized,
            options,
            calls: false,
            leave: false,
            asked: false,
            continued: false,
            group: false,
            event: None,
            message: 0,
            call: Call::default(),
            end_told: false,
            former: None,
            stop: None,
            _counted: Counted::new(),
        })
    }

    /// Attach again to a thread whose last tracer let it go in a stop that it
    /// has not left yet: it still takes that tracer's answer.
    pub fn attach_again(&mut self, fresh: &Self) {
        self.tracer = fresh.tracer;
        self.gone = false;
        self.seized = fresh.seized;
        self.options = fresh.options;
        self.calls = false;
        self.leave = false;
        self.asked = false;
        self.continued = false;
        self.group = false;
        self.event = None;
    }

    /// The trace of a child that this thread makes, when the tracer asked for
    /// `event`. It goes on the child's row before the row is published.
    pub fn for_child(&self, event: u32) -> Option<Result<Box<Self>, alloc::alloc::AllocError>> {
        (!self.gone && self.wants(event)).then(|| Self::try_new(self.tracer, self.seized, self.options))
    }

    /// Whether the tracer asked for `event`.
    pub fn wants(&self, event: u32) -> bool {
        event < 32 && self.options & 1 << event != 0
    }

    /// Whether its system calls are to be looked at as it makes them.
    pub fn watches_calls(&self) -> bool {
        !self.gone && self.calls
    }

    /// What it does next: `stopped` says that its process is stopped, and
    /// `signal` that a signal waits that its tracer has not seen.
    pub fn work(&self, signal: bool) -> Option<Work> {
        if self.gone {
            return None;
        }
        if let Some((event, message)) = self.event {
            return Some(Work::Event(event, message));
        }
        if self.leave {
            return Some(Work::Leave);
        }
        if self.group || self.asked || self.continued {
            return Some(Work::Group);
        }
        signal.then_some(Work::Signal)
    }

    /// Whether something other than a signal is to be reported at once, so that
    /// a wait ends for it. The end of a call is reported when the call ends.
    pub fn owes_stop(&self) -> bool {
        !self.gone && (self.event.is_some() || self.group || self.asked || self.continued)
    }

    /// Its process stopped.
    pub fn process_stopped(&mut self) {
        self.group = true;
    }

    /// SIGCONT continued its process, or came while it ran. True when it is to
    /// be woken from a PTRACE_LISTEN.
    pub fn process_continued(&mut self) {
        self.group = false;
        // An attached thread sees the SIGCONT itself, and nothing else.
        self.continued |= self.seized;
    }

    /// Enter a stop. `stopped` is the signal that stopped the process, if it is
    /// stopped; `own` the number of the thread itself and its real user, which
    /// the siginfo of its own traps names.
    pub fn enter(
        &mut self,
        kind: Kind,
        what: What,
        stopped: Option<u32>,
        own: (u32, u32),
        registers: Registers,
        call: Call,
    ) {
        let trap = |code: i32, signal: u32| info(signal, code, own);
        self.message = 0;
        self.asked = false;
        let (code, info) = match what {
            What::Call => {
                let leave = kind == Kind::Leave;
                self.leave = false;
                self.message = if leave { 2 } else { 1 };
                let good = self.options & option::TRACESYSGOOD != 0;
                let code = if good { SIGTRAP | 0x80 } else { SIGTRAP };
                (code, Some(trap(if good { code as i32 } else { SI_CALL }, SIGTRAP)))
            }
            What::Event(event, message) => {
                self.event = None;
                self.message = message;
                let code = event << 8 | SIGTRAP;
                (code, Some(trap(code as i32, SIGTRAP)))
            }
            What::Group => {
                self.group = false;
                self.continued = false;
                let signal = stopped.unwrap_or(SIGTRAP);
                if self.seized {
                    let code = event::STOP << 8 | signal;
                    (code, Some(trap(code as i32, signal)))
                } else {
                    (signal, None)
                }
            }
            What::Signal(signal, info) => (signal, Some(info)),
        };
        self.stop = Some(Stop {
            kind,
            code,
            info,
            registers,
            changed: false,
            call,
            reported: false,
            listening: false,
            answer: None,
            from: (0, 0),
        });
    }

    /// Whether it is in a stop that its tracer has not ended.
    pub fn held(&self) -> bool {
        self.stop.as_ref().is_some_and(|stop| stop.answer.is_none())
    }

    /// The stop that a request may look at or change: one the tracer has not
    /// ended, and does not leave to itself with PTRACE_LISTEN.
    pub fn stopped(&mut self) -> Result<&mut Stop, Refused> {
        self.stop
            .as_mut()
            .filter(|stop| stop.answer.is_none() && !stop.listening)
            .ok_or(Refused::NotStopped)
    }

    /// What a wait of the tracer reports, once unless `leave` says that the
    /// wait leaves it (WNOWAIT).
    pub fn report(&mut self, leave: bool) -> Option<u32> {
        let stop = self.stop.as_mut().filter(|stop| !stop.reported && stop.answer.is_none())?;
        stop.reported = !leave;
        Some(stop.code)
    }

    /// Take the stop from a thread that goes on. The call that it stopped
    /// before is from then on what its tracer made of it.
    pub fn leave_stop(&mut self) -> Option<Stop> {
        let stop = self.stop.take()?;
        if matches!(stop.kind, Kind::Enter | Kind::Filter(_)) {
            self.call = stop.call;
        }
        Some(stop)
    }

    /// What `report` would report.
    pub fn reportable(&self) -> Option<u32> {
        self.stop.as_ref().filter(|stop| !stop.reported && stop.answer.is_none()).map(|stop| stop.code)
    }

    /// PTRACE_CONT and PTRACE_SYSCALL (`calls`) by `from`, with a signal to
    /// deliver.
    pub fn resume(&mut self, calls: bool, signal: u32, from: (u32, u32)) -> Result<(), Refused> {
        let stop = self.stopped()?;
        (stop.answer, stop.from) = (Some(signal), from);
        let kind = stop.kind;
        self.calls = calls;
        // The end of the call is told to a tracer that asks for it at the
        // call's start or at a stop inside it.
        let inside = matches!(kind, Kind::Enter | Kind::Filter(_))
            || kind == Kind::Event && self.message_is_of_a_call();
        self.leave = calls && inside;
        Ok(())
    }

    /// The event it is stopped at happened inside a system call that returns.
    fn message_is_of_a_call(&self) -> bool {
        self.stop.as_ref().is_some_and(|stop| stop.code >> 8 != event::EXIT)
    }

    /// PTRACE_LISTEN: only in the stops that PTRACE_EVENT_STOP reports.
    pub fn listen(&mut self) -> Result<(), Refused> {
        if !self.seized {
            return Err(Refused::Wrong);
        }
        let stop = self.stopped()?;
        if stop.code >> 8 != event::STOP {
            return Err(Refused::Wrong);
        }
        stop.listening = true;
        Ok(())
    }

    /// PTRACE_INTERRUPT.
    pub fn interrupt(&mut self) -> Result<(), Refused> {
        if !self.seized {
            return Err(Refused::Wrong);
        }
        // A thread in a stop has nothing to interrupt, unless it listens.
        if self.stop.as_ref().is_none_or(|stop| stop.answer.is_some() || stop.listening) {
            self.asked = true;
        }
        Ok(())
    }

    /// PTRACE_DETACH by `from`, and the end of the tracer: the thread goes on
    /// with `signal`. True when the trace is to be dropped now, by the caller; else
    /// the thread, in its stop, takes the answer first.
    pub fn let_go(&mut self, signal: u32, from: (u32, u32)) -> bool {
        self.gone = true;
        self.calls = false;
        self.leave = false;
        self.event = None;
        match self.stop.as_mut() {
            Some(stop) => {
                if stop.answer.is_none() {
                    (stop.answer, stop.from) = (Some(signal), from);
                }
                false
            }
            None => true,
        }
    }

    /// Whether the thread goes on from its stop: the tracer said so, or it
    /// listens and there is something new to report.
    pub fn may_leave_stop(&self) -> bool {
        self.stop.as_ref().is_none_or(|stop| {
            stop.answer.is_some() || stop.listening && (self.asked || self.continued || self.group || self.event.is_some())
        })
    }
}

/// What a stop reports.
#[derive(Clone, Copy, Debug)]
pub enum What {
    Call,
    Event(u32, u64),
    Group,
    Signal(u32, Info),
}

/// A `siginfo_t` that names `(number, user)` as the sender.
pub fn info(signal: u32, code: i32, (number, user): (u32, u32)) -> Info {
    let mut words = [0u64; 16];
    words[0] = u64::from(signal);
    words[1] = u64::from(code as u32);
    words[2] = u64::from(number) | u64::from(user) << 32;
    words
}

/// What the access check looks at in the thread to be traced or read.
#[derive(Clone, Copy, Debug)]
pub struct Target {
    /// It is a thread of the caller's own process.
    pub own: bool,
    /// The caller's credentials let it look into this one
    /// (`ProcessCredentials::may_inspect`).
    pub open: bool,
    /// It has ended, or is being killed.
    pub ended: bool,
    /// It is traced already.
    pub traced: bool,
}

/// What a caller wants with another process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    /// Trace it.
    Attach,
    /// Trace it because it asks for that itself (PTRACE_TRACEME).
    Accept,
    /// Read or write its memory, or read what /proc keeps to its owner.
    Look,
}

/// Who may trace whom, and who may see another process's memory: the access
/// mode checks of ptrace(2). A process may look into itself, and may not trace
/// itself.
pub fn may(access: Access, target: Target) -> bool {
    match access {
        Access::Attach | Access::Accept => !target.own && target.open && !target.ended && !target.traced,
        Access::Look => target.own || target.open,
    }
}

// Run by tools/process-needs-host-tests. The expected codes are those that
// Linux 7.0 gave the probe.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::signal::constants::{SIGCONT, SIGSTOP};

    const OWN: (u32, u32) = (40, 1000);
    /// The tracer's process and user.
    const BY: (u32, u32) = (7, 0);
    const TRACER: Tracer<u64> = Tracer { process: 7, thread: 8, capable: false };

    fn trace(seized: bool, options: u32) -> Box<Trace<u64>> {
        Trace::try_new(TRACER, seized, options).unwrap()
    }

    fn stop(trace: &mut Trace<u64>, kind: Kind, what: What, stopped: Option<u32>) -> u32 {
        trace.enter(kind, what, stopped, OWN, [0; WORDS], Call::default());
        trace.reportable().unwrap()
    }

    /// Look into it, trace it: the owner's own process, another's, one that
    /// runs with rights the caller lacks, a zombie, and one with a tracer.
    #[test]
    fn who_may_trace_whom() {
        let other = Target { own: false, open: true, ended: false, traced: false };
        assert!(may(Access::Attach, other) && may(Access::Look, other));
        let closed = Target { open: false, ..other };
        assert!(!may(Access::Attach, closed) && !may(Access::Look, closed));
        // Its own memory is a process's to read, whatever its credentials say.
        let own = Target { own: true, open: false, ..other };
        assert!(!may(Access::Attach, own) && may(Access::Look, own));
        assert!(!may(Access::Attach, Target { ended: true, ..other }));
        assert!(!may(Access::Attach, Target { traced: true, ..other }));
        // A second tracer may still read what it may attach to.
        assert!(may(Access::Look, Target { traced: true, ..other }));
    }

    /// A stop is told once, WNOWAIT leaves it, and it ends with one answer.
    #[test]
    fn a_stop_is_told_once_and_answered_once() {
        let mut t = trace(true, option::TRACESYSGOOD);
        assert_eq!(t.stopped().unwrap_err(), Refused::NotStopped);
        assert_eq!(stop(&mut t, Kind::Enter, What::Call, None), 0x85);
        assert_eq!((t.message, t.report(true), t.report(false), t.report(false)), (1, Some(0x85), Some(0x85), None));
        assert!(!t.may_leave_stop());
        t.resume(true, 0, BY).unwrap();
        assert!(t.may_leave_stop() && t.leave);
        assert_eq!(t.resume(false, 9, BY).unwrap_err(), Refused::NotStopped);
        assert_eq!(t.reportable(), None);
        t.stop = None;
        assert_eq!(t.work(true), Some(Work::Leave));
        assert_eq!(stop(&mut t, Kind::Leave, What::Call, None), 0x85);
        assert_eq!((t.message, t.leave), (2, false));
        // Without the end of a call, PTRACE_SYSCALL owes none.
        t.resume(true, 0, BY).unwrap();
        assert!(!t.leave);
    }

    /// The end of a call follows from its start, from a filter's stop, and from
    /// an event inside it, when PTRACE_SYSCALL let the thread go on.
    #[test]
    fn the_end_of_a_call_is_owed_when_it_was_asked_for() {
        for (kind, what, calls, leave) in [
            (Kind::Enter, What::Call, true, true),
            (Kind::Enter, What::Call, false, false),
            (Kind::Filter(3), What::Event(event::SECCOMP, 3), true, true),
            (Kind::Filter(3), What::Event(event::SECCOMP, 3), false, false),
            (Kind::Event, What::Event(event::EXEC, 40), true, true),
            (Kind::Event, What::Event(event::EXIT, 0), true, false),
            (Kind::Signal, What::Signal(10, [0; 16]), true, false),
            (Kind::Group, What::Group, true, false),
        ] {
            let mut t = trace(true, option::KNOWN);
            stop(&mut t, kind, what, None);
            t.resume(calls, 0, BY).unwrap();
            assert_eq!(t.leave, leave, "{kind:?} {calls}");
        }
    }

    /// Group stops: who sees PTRACE_EVENT_STOP, who may listen, and what wakes
    /// a thread that listens.
    #[test]
    fn group_stops_and_listening() {
        let mut t = trace(true, 0);
        t.process_stopped();
        assert_eq!(t.work(true), Some(Work::Group));
        assert_eq!(stop(&mut t, Kind::Group, What::Group, Some(SIGSTOP)), 0x8013);
        assert_eq!(t.stop.as_ref().unwrap().info.unwrap()[1], 0x8013);
        // In a stop there is nothing to interrupt; listening, there is.
        t.interrupt().unwrap();
        assert!(!t.asked);
        t.listen().unwrap();
        assert_eq!(t.stopped().unwrap_err(), Refused::NotStopped);
        assert!(!t.may_leave_stop());
        t.interrupt().unwrap();
        assert!(t.may_leave_stop());
        t.stop = None;
        assert_eq!(stop(&mut t, Kind::Group, What::Group, Some(SIGSTOP)), 0x8013);
        t.listen().unwrap();
        t.process_continued();
        assert!(t.may_leave_stop());
        t.stop = None;
        assert_eq!(stop(&mut t, Kind::Group, What::Group, None), 0x8005);
        t.resume(false, 0, BY).unwrap();
        t.stop = None;
        // A signal's stop is not one to listen in.
        stop(&mut t, Kind::Signal, What::Signal(SIGCONT, [0; 16]), None);
        assert_eq!(t.listen().unwrap_err(), Refused::Wrong);

        // A thread that was attached: the bare signal, no siginfo, no trap.
        let mut t = trace(false, 0);
        t.process_stopped();
        assert_eq!(stop(&mut t, Kind::Group, What::Group, Some(SIGSTOP)), SIGSTOP);
        assert!(t.stop.as_ref().unwrap().info.is_none());
        assert_eq!((t.listen(), t.interrupt()), (Err(Refused::Wrong), Err(Refused::Wrong)));
        t.process_continued();
        assert_eq!(t.work(false), None);
    }

    /// Letting go: a running thread's trace goes at once; one in a stop takes
    /// the signal first, and a later tracer does not take that from it.
    #[test]
    fn letting_go_never_leaves_a_thread_in_its_stop() {
        let mut t = trace(true, option::KNOWN);
        assert!(t.let_go(0, (0, 0)));
        let mut t = trace(true, option::KNOWN);
        stop(&mut t, Kind::Enter, What::Call, None);
        assert!(!t.let_go(15, BY));
        assert!(t.may_leave_stop() && t.work(true).is_none() && !t.watches_calls());
        t.attach_again(&trace(true, 0));
        assert_eq!(t.stop.as_ref().unwrap().answer, Some(15));
        assert!(t.may_leave_stop() && !t.gone);
        // A tracer that ends after it let the thread go on changes no answer.
        let mut t = trace(true, 0);
        stop(&mut t, Kind::Signal, What::Signal(10, [0; 16]), None);
        t.resume(false, 10, BY).unwrap();
        t.let_go(0, (0, 0));
        let stop = t.leave_stop().unwrap();
        assert_eq!((stop.answer, stop.from), (Some(10), BY));
    }

    /// The call that a thread stopped before is what its tracer made of it, for
    /// the stops that follow; another stop's registers say nothing about it.
    #[test]
    fn a_changed_call_stays_changed() {
        let changed = Call { number: 5, args: [1, 2, 3, 4, 5, 6] };
        for (kind, what, kept) in [
            (Kind::Enter, What::Call, true),
            (Kind::Filter(3), What::Event(event::SECCOMP, 3), true),
            (Kind::Event, What::Event(event::FORK, 40), false),
        ] {
            let mut t = trace(true, option::KNOWN);
            stop(&mut t, kind, what, None);
            t.stop.as_mut().unwrap().call = changed;
            t.resume(false, 0, BY).unwrap();
            t.leave_stop().unwrap();
            assert_eq!(t.call.args == changed.args && t.call.number == 5, kept, "{kind:?}");
            assert!(t.leave_stop().is_none());
        }
    }

    /// Without TRACESYSGOOD a call's stop is a SIGTRAP with that si_code, and a
    /// child is traced only for the events that were asked for.
    #[test]
    fn options_choose_codes_and_children() {
        let mut t = trace(false, 1 << event::FORK);
        assert_eq!(stop(&mut t, Kind::Enter, What::Call, None), SIGTRAP);
        assert_eq!(t.stop.as_ref().unwrap().info.unwrap()[1], 5);
        assert!(t.for_child(event::CLONE).is_none() && t.for_child(event::STOP).is_none());
        let child = t.for_child(event::FORK).unwrap().unwrap();
        assert_eq!((child.tracer, child.options, child.seized), (TRACER, 2, false));
        assert!(any());
    }
}
