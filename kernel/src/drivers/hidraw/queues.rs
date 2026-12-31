//! Who reads an interface, which reports wait for it, and which one is on its way.
//! Pure: `tests/hidraw_shape.rs` runs it.

use alloc::collections::{TryReserveError, VecDeque};
use alloc::vec::Vec;

/// The reports that wait for one interface.
pub const MOST_OUTGOING: usize = 32;
/// How long after a report that the device did not take the next one is tried.
pub const PAUSE_NS: u64 = 10_000_000_000;

/// The open files of an interface, each with a number that none had before it, in the
/// order of their numbers.
pub struct Readers<T> {
    list: Vec<(u64, T)>,
    last: u64,
}

impl<T: Clone> Readers<T> {
    pub const fn new() -> Self {
        Self { list: Vec::new(), last: 0 }
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// Returns its number, which is not 0.
    pub fn add(&mut self, reader: T) -> Result<u64, TryReserveError> {
        self.list.try_reserve(1)?;
        self.last += 1;
        self.list.push((self.last, reader));
        Ok(self.last)
    }

    pub fn remove(&mut self, number: u64) -> Option<T> {
        let at = self.list.iter().position(|(other, _)| *other == number)?;
        Some(self.list.remove(at).1)
    }

    /// The first after `number`. A walk by the numbers meets each one once that is there
    /// all the while, whoever comes and goes between two steps.
    pub fn after(&self, number: u64) -> Option<(u64, T)> {
        self.list.get(self.list.partition_point(|(other, _)| *other <= number)).cloned()
    }
}

/// Why a report was not taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// As many wait as may.
    Full,
    /// The device did not take one in time, has said nothing since, and gets no other yet.
    Silent,
}

/// The reports that wait for an interface.
pub struct Outgoing<T> {
    waiting: VecDeque<T>,
    /// Until when a device that did not take one gets no other.
    silent: Option<u64>,
}

impl<T> Outgoing<T> {
    /// With room for all that may wait.
    pub fn new() -> Result<Self, TryReserveError> {
        let mut waiting = VecDeque::new();
        waiting.try_reserve_exact(MOST_OUTGOING)?;
        Ok(Self { waiting, silent: None })
    }

    /// Why the next one would be refused at `now`.
    pub fn refuses(&self, now: u64) -> Option<Refusal> {
        if self.silent.is_some_and(|until| now < until) {
            Some(Refusal::Silent)
        } else if self.waiting.len() >= MOST_OUTGOING {
            Some(Refusal::Full)
        } else {
            None
        }
    }

    /// Of a device that was silent one is taken, and the others only after its end.
    pub fn add(&mut self, report: T, now: u64) -> Result<(), Refusal> {
        match self.refuses(now) {
            Some(refusal) => Err(refusal),
            None => {
                self.silent = self.silent.map(|_| now.saturating_add(PAUSE_NS));
                self.waiting.push_back(report);
                Ok(())
            }
        }
    }

    pub fn next(&mut self) -> Option<T> {
        self.waiting.pop_front()
    }

    /// Take one back that still waits.
    pub fn take(&mut self, is: impl Fn(&T) -> bool) -> Option<T> {
        let at = self.waiting.iter().position(is)?;
        self.waiting.remove(at)
    }

    /// The device did not take one in time. Those that wait fail too, which is the caller's,
    /// and until it `answered` no more are taken but one after each pause.
    pub fn unanswered(&mut self, now: u64) {
        self.silent = Some(now.saturating_add(PAUSE_NS));
    }

    /// The device sent something, or took a report.
    pub fn answered(&mut self) {
        self.silent = None;
    }
}

/// The way out by one endpoint, which has one report at a time, of all the interfaces that
/// use it. EP0 is every interface's that has no endpoint of its own.
pub struct Line<T> {
    sent: Option<Sent<T>>,
    /// The interface that had it last.
    last: usize,
}

struct Sent<T> {
    report: T,
    /// Its TRBs, any of which can end it, and when it is taken back.
    trbs: [u64; 3],
    due: u64,
}

impl<T> Line<T> {
    pub const fn new() -> Self {
        Self { sent: None, last: 0 }
    }

    /// Whose turn it is, of `interfaces` of them: first the one behind the last. Nobody's
    /// while a report is on its way.
    pub fn turns(&self, interfaces: usize) -> impl Iterator<Item = usize> + use<T> {
        let (last, free) = (self.last, self.sent.is_none());
        (1..=interfaces).filter(move |_| free).map(move |step| (last + step) % interfaces)
    }

    pub fn send(&mut self, interface: usize, report: T, trbs: [u64; 3], due: u64) {
        self.last = interface;
        self.sent = Some(Sent { report, trbs, due });
    }

    /// The TRBs of the one on its way.
    pub fn trbs(&self) -> Option<[u64; 3]> {
        self.sent.as_ref().map(|sent| sent.trbs)
    }

    pub fn due(&self) -> Option<u64> {
        self.sent.as_ref().map(|sent| sent.due)
    }

    /// The report that ended at `trb`, if it is the one on its way.
    pub fn ended(&mut self, trb: u64) -> Option<T> {
        self.sent.take_if(|sent| sent.trbs.contains(&trb)).map(|sent| sent.report)
    }

    /// The report that the device did not take by `now`, and its TRBs.
    pub fn overdue(&mut self, now: u64) -> Option<(T, [u64; 3])> {
        self.sent.take_if(|sent| sent.due <= now).map(|sent| (sent.report, sent.trbs))
    }
}
