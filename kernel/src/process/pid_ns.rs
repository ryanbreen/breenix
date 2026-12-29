//! PID namespaces (pid_namespaces(7)): which number a process has at each level
//! (`docs/users/namespaces.md`).
//!
//! The kernel knows a process, a thread, a process group, and a session by one
//! `ProcessId`, its number in the first PID namespace, which is given once in a
//! boot. A program passes and reads the numbers of its own namespace: `find` and
//! `number` are the only way from one to the other, and 0 is what stands for a
//! process that the reader's namespace does not show.
//!
//! A process of the first namespace holds no `Made`, so for it both are the
//! number itself. In another, `Made::numbers` has a line for each process from its
//! making until nothing goes by its number any more: a process group or a session
//! can outlive the process whose number it has.
//!
//! Sources: pid_namespaces(7) and namespaces(7); clone(2) for set_tid; and
//! proc_sys_kernel(5) for ns_last_pid and pid_max. What they leave open is what
//! Linux 7.0 answered to `userspace/programs/src/pid_ns_cases.rs`.

use super::user_ns::UserNs;
use crate::process::ProcessId;
use crate::irq_safe_mutex::IrqSafeMutex;
use crate::syscall::errno::{EEXIST, EINVAL, ENOMEM};
use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

/// How deep PID namespaces nest below the first one.
pub const MAX_LEVEL: u32 = 32;
/// No number reaches it (proc_sys_kernel(5), pid_max).
pub const PID_MAX: u32 = 4_194_304;
/// No process has it: a boot does not give out so many.
pub const NOBODY: ProcessId = ProcessId::new(u64::MAX);

/// Whether one was ever made.
static MADE: AtomicBool = AtomicBool::new(false);

/// A PID namespace: the first one, or one that a process made.
#[derive(Clone, Default)]
pub struct PidNs(Option<Arc<Made>>);

pub struct Made {
    parent: PidNs,
    level: u32,
    /// The user namespace that owns it.
    owner: UserNs,
    inode: u64,
    /// A leaf lock.
    numbers: IrqSafeMutex<Numbers>,
    /// What it counts for in the limits.
    _charge: Option<Box<dyn Send + Sync>>,
}

/// The numbers of one namespace.
#[derive(Debug, Default)]
pub struct Numbers {
    /// Each number given, in order, with its process.
    given: Vec<(u32, ProcessId)>,
    /// The same by process, in order.
    of: Vec<(ProcessId, u32)>,
    /// The number given last (proc_sys_kernel(5), ns_last_pid).
    last: u32,
    /// The first process, whose end ends the others.
    init: Option<ProcessId>,
    ended: bool,
    /// How many lines there may be before those that nothing goes by are looked for.
    full: usize,
}

impl Numbers {
    fn find(&self, number: u32) -> Option<ProcessId> {
        self.given.binary_search_by_key(&number, |line| line.0).ok().map(|at| self.given[at].1)
    }

    fn number(&self, process: ProcessId) -> Option<u32> {
        self.of.binary_search_by_key(&process, |line| line.0).ok().map(|at| self.of[at].1)
    }

    fn drop_unused(&mut self, used: &dyn Fn(ProcessId) -> bool) {
        self.given.retain(|line| used(line.1));
        self.of.retain(|line| used(line.0));
    }

    /// Whether `number` can be given: nothing goes by it, and a line that is left of a
    /// process that has gone is taken out.
    fn is_free(&mut self, number: u32, used: &dyn Fn(ProcessId) -> bool) -> bool {
        let Ok(at) = self.given.binary_search_by_key(&number, |line| line.0) else { return true };
        let process = self.given[at].1;
        if used(process) {
            return false;
        }
        self.given.remove(at);
        self.of.retain(|line| line.0 != process);
        true
    }

    /// Give `process` a number: `chosen`, or the next one that is free. The first
    /// process has number 1. ENOMEM in a namespace whose first process has ended,
    /// "since it is no longer possible to create a new process". `used` tells
    /// whether anything still goes by a process's number.
    pub fn give(
        &mut self, process: ProcessId, chosen: Option<u32>, used: &dyn Fn(ProcessId) -> bool,
    ) -> Result<u32, i32> {
        if self.ended {
            return Err(ENOMEM);
        }
        if self.given.len() >= self.full.max(64) {
            self.drop_unused(used);
            self.full = 2 * self.given.len();
        }
        let number = match (chosen, self.init) {
            (Some(1) | None, None) => 1,
            // "The first process has PID 1", whatever is asked for.
            (Some(_), None) => return Err(EINVAL),
            (Some(number), Some(_)) => {
                if !self.is_free(number, used) {
                    return Err(EEXIST);
                }
                number
            }
            (None, Some(_)) => {
                let mut next = self.last;
                loop {
                    next = if next + 1 >= PID_MAX { 2 } else { next + 1 };
                    if next > 1 && self.is_free(next, used) {
                        break next;
                    }
                }
            }
        };
        self.given.try_reserve(1).map_err(|_| ENOMEM)?;
        self.of.try_reserve(1).map_err(|_| ENOMEM)?;
        let at = |found: Result<usize, usize>| found.unwrap_or_else(|at| at);
        self.given.insert(at(self.given.binary_search_by_key(&number, |line| line.0)), (number, process));
        self.of.insert(at(self.of.binary_search_by_key(&process, |line| line.0)), (process, number));
        if chosen.is_none() || self.init.is_none() {
            self.last = number;
        }
        self.init.get_or_insert(process);
        Ok(number)
    }

    /// No process came of the number that `process` was given.
    pub fn take_back(&mut self, process: ProcessId) {
        self.drop_unused(&|other| other != process);
        if self.init == Some(process) {
            self.init = None;
        }
    }
}

/// The numbers that a process of a created namespace has, for good. A number of the
/// tables above is another process's once this one has gone.
#[derive(Debug)]
pub struct Names {
    /// The namespace that the process is in.
    pids: PidNs,
    /// Its number there and in each one above, without the first.
    numbers: Vec<u32>,
}

/// A process that something is kept of, such as a message that it sent: whoever reads that
/// is told the number that the process had, also when another has it by then.
#[derive(Clone, Debug)]
pub struct Named {
    process: ProcessId,
    /// None for a process of the first namespace.
    names: Option<Arc<Names>>,
}

impl PartialEq for Named {
    /// A `ProcessId` is given once in a boot.
    fn eq(&self, other: &Self) -> bool {
        self.process == other.process
    }
}

impl Eq for Named {}

impl Named {
    pub const NONE: Self = Self { process: ProcessId::new(0), names: None };

    pub fn new(process: ProcessId, names: Option<Arc<Names>>) -> Self {
        Self { process, names }
    }

    pub fn process(&self) -> ProcessId {
        self.process
    }

    /// The number that `reader` knows it by, or 0.
    pub fn number(&self, reader: &PidNs) -> u64 {
        if reader.is_first() {
            return self.process.as_u64();
        }
        self.names.as_ref().map_or(0, |names| {
            let levels = core::iter::successors(Some(&names.pids), |pids| pids.parent());
            levels.zip(&names.numbers).find(|(pids, _)| *pids == reader).map_or(0, |(_, &number)| number.into())
        })
    }
}

impl PartialEq for PidNs {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl Eq for PidNs {}

impl PidNs {
    pub const FIRST: Self = Self(None);

    /// Whether another than the first was ever made: until then no exit looks for the
    /// end of one.
    #[inline]
    pub fn any() -> bool {
        MADE.load(Ordering::Acquire)
    }

    pub fn new(parent: &Self, owner: UserNs, inode: u64, charge: Option<Box<dyn Send + Sync>>) -> Result<Self, i32> {
        let made = Made {
            parent: parent.clone(),
            level: parent.level() + 1,
            owner,
            inode,
            numbers: IrqSafeMutex::new(Numbers::default()),
            _charge: charge,
        };
        MADE.store(true, Ordering::Release);
        Arc::try_new(made).map(|made| Self(Some(made))).map_err(|_| ENOMEM)
    }

    #[inline]
    pub fn is_first(&self) -> bool {
        self.0.is_none()
    }

    pub fn level(&self) -> u32 {
        self.0.as_ref().map_or(0, |made| made.level)
    }

    pub fn inode(&self) -> u64 {
        self.0.as_ref().map_or(super::namespace::Kind::Pid.inode(), |made| made.inode)
    }

    pub fn parent(&self) -> Option<&Self> {
        self.0.as_ref().map(|made| &made.parent)
    }

    pub fn owner(&self) -> UserNs {
        self.0.as_ref().map_or(UserNs::FIRST, |made| made.owner.clone())
    }

    /// This one and those above it, without the first.
    fn levels(&self) -> impl Iterator<Item = &Made> {
        core::iter::successors(self.0.as_deref(), |made| made.parent.0.as_deref())
    }

    /// Whether this is `above`, or in it at any depth: whether its processes have
    /// numbers there.
    pub fn is_within(&self, above: &Self) -> bool {
        match &above.0 {
            None => true,
            Some(above) => self.levels().any(|made| core::ptr::eq(made, &**above)),
        }
    }

    /// The process, thread, process group, or session that a process of this
    /// namespace means by `number`.
    #[inline]
    pub fn find(&self, number: u64) -> Option<ProcessId> {
        match &self.0 {
            None => Some(ProcessId::new(number)),
            Some(made) => made.numbers.lock().find(u32::try_from(number).ok()?),
        }
    }

    /// `find`, for a caller that looks the process up next: `NOBODY`, which no process
    /// is, where there is none.
    #[inline]
    pub fn process(&self, number: u64) -> ProcessId {
        self.find(number).unwrap_or(NOBODY)
    }

    /// The number that a process of this namespace knows `process` by, if it is
    /// shown here.
    #[inline]
    pub fn shows(&self, process: ProcessId) -> Option<u64> {
        match &self.0 {
            None => Some(process.as_u64()),
            Some(made) => made.numbers.lock().number(process).map(u64::from),
        }
    }

    /// `shows`, or 0.
    #[inline]
    pub fn number(&self, process: ProcessId) -> u64 {
        self.shows(process).unwrap_or(0)
    }

    /// What names `process`, which is of this namespace and has its numbers, for good.
    pub fn names(&self, process: ProcessId) -> Result<Option<Arc<Names>>, i32> {
        if self.is_first() {
            return Ok(None);
        }
        let mut numbers = Vec::new();
        numbers.try_reserve_exact(self.level() as usize).map_err(|_| ENOMEM)?;
        numbers.extend(self.levels().map(|made| made.numbers.lock().number(process).unwrap_or(0)));
        Arc::try_new(Names { pids: self.clone(), numbers }).map(Some).map_err(|_| ENOMEM)
    }

    /// The numbers of `process`, which is of this namespace or of one above it, at each
    /// level from `reader`'s down to this one, each after a tab (proc_pid_status(5),
    /// NSpid). A process that is not in `reader`'s is 0.
    pub fn write_numbers(&self, process: ProcessId, reader: &Self, out: &mut dyn core::fmt::Write) -> core::fmt::Result {
        if !self.is_within(reader) {
            return out.write_str("\t0");
        }
        let mut numbers = [0u64; MAX_LEVEL as usize + 1];
        let mut levels = 0;
        let mut at = self;
        loop {
            numbers[levels] = at.number(process);
            levels += 1;
            match at.parent().filter(|_| at != reader) {
                Some(parent) => at = parent,
                None => break,
            }
        }
        numbers[..levels].iter().rev().try_for_each(|number| write!(out, "\t{number}"))
    }

    /// Give `process` a number at each level, `chosen` having those that set_tid asks
    /// for, the innermost level's first (clone(2)). The first namespace's is the
    /// `ProcessId` itself.
    pub fn enter(&self, process: ProcessId, chosen: &[u32], used: &dyn Fn(ProcessId) -> bool) -> Result<(), i32> {
        for (at, made) in self.levels().enumerate() {
            let given = made.numbers.lock().give(process, chosen.get(at).copied(), used);
            if let Err(errno) = given {
                self.levels().take(at).for_each(|made| made.numbers.lock().take_back(process));
                return Err(errno);
            }
        }
        Ok(())
    }

    /// `enter` had no process of it.
    pub fn leave(&self, process: ProcessId) {
        self.levels().for_each(|made| made.numbers.lock().take_back(process));
    }

    /// The first process of the namespace, if it has had one.
    pub fn init(&self) -> Option<ProcessId> {
        match &self.0 {
            None => Some(ProcessId::new(crate::process::RESERVED_INIT_PID)),
            Some(made) => made.numbers.lock().init,
        }
    }

    /// Whether its first process has ended.
    pub fn ended(&self) -> bool {
        self.0.as_ref().is_some_and(|made| made.numbers.lock().ended)
    }

    /// Whether a process can still be made here: neither the first process of this one
    /// nor that of one above it has ended.
    pub fn is_open(&self) -> bool {
        self.levels().all(|made| !made.numbers.lock().ended)
    }

    /// The first process is ending: no process is made here any more. Whether this is the
    /// first word of it.
    pub fn end(&self) -> bool {
        self.0.as_ref().is_some_and(|made| !core::mem::replace(&mut made.numbers.lock().ended, true))
    }

    /// proc_sys_kernel(5), ns_last_pid, of a created namespace.
    pub fn last(&self) -> Option<u32> {
        self.0.as_ref().map(|made| made.numbers.lock().last)
    }

    pub fn set_last(&self, last: u32) {
        if let Some(made) = &self.0 {
            made.numbers.lock().last = last;
        }
    }
}

impl core::fmt::Debug for PidNs {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "pid:[{}]", self.inode())
    }
}

#[cfg(test)]
#[path = "pid_ns_tests.rs"]
mod tests;
