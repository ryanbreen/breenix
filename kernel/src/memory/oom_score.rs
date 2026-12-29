//! Whether the kernel ends a process when memory runs out, which one, and the
//! number that /proc/PID/oom_score shows for it (proc_pid_oom_score(5)).
//!
//! A process's points are the pages it has: in memory, in swap, and as page
//! tables. Its oom_score_adj (proc_pid_oom_score_adj(5)) adds or takes away
//! thousandths of all pages, and -1000 exempts it. The process with the most
//! points is ended, whichever of them asked for memory. The numbers are those
//! that a Linux 7.0 kernel showed for processes of known sizes.
//!
//! The module has no kernel dependency.

/// What one that insists had for its last try, which was not enough.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Tried {
    /// `Turn::endings` from before it.
    pub endings: u64,
    /// The free frames that it failed with. `u64::MAX` for a fault: what comes free
    /// goes to others, so free frames say nothing.
    pub free: u64,
    /// How often it has insisted since a process ended.
    pub insisted: u32,
}

/// How often in a row one that insists tries again with memory that came free, and
/// no process ends. It does so with one frame more, as only it knows what is enough.
/// Without a limit, frames that come and go, or its own that it gives back late,
/// could keep it from ever having a process ended.
pub const TRIES: u32 = 16;

impl Tried {
    /// What a request that insists for the first time or once more has tried with,
    /// after `before`.
    pub fn after(before: Option<Self>, endings: u64, free: u64) -> Self {
        let insisted = before.filter(|before| before.endings == endings).map_or(0, |before| before.insisted + 1);
        Self { endings, free, insisted }
    }

    /// Whether it is to try with `free` frames before a process ends for it.
    fn may_try(&self, free: u64) -> bool {
        free > self.free && self.insisted < TRIES
    }
}

/// What the faults that wait ask of the next turn of `oomd`.
pub struct Requests {
    next: u64,
    asker: Option<u64>,
    insist: Option<Tried>,
}

/// A turn that has begun, for a fault of the process `asker`, the last that
/// asked for it. `insist` is for `turn`.
pub struct Request {
    pub number: u64,
    pub asker: u64,
    pub insist: Option<Tried>,
}

impl Requests {
    pub const fn new() -> Self {
        Self { next: 0, asker: None, insist: None }
    }

    /// Ask for a turn. The number of the one that will see this: the next, as
    /// the one at work now does not.
    pub fn ask(&mut self, asker: u64, insist: Option<Tried>) -> u64 {
        self.asker = Some(asker);
        // The newest count of several. The fault that has it tried after every
        // ending that it counts, and did not get enough. If none came since, a
        // process has to end for it, and the others need no second one then. If
        // one did, it came after the last try of each of them.
        self.insist = self.insist.max(insist);
        self.next
    }

    pub fn waiting(&self) -> bool {
        self.asker.is_some()
    }

    /// Begin the next turn, if a fault asked for it.
    pub fn take(&mut self) -> Option<Request> {
        let request = Request { number: self.next, asker: self.asker.take()?, insist: self.insist.take() };
        self.next += 1;
        Some(request)
    }
}

/// What a turn of `oomd` needs from the kernel.
pub trait Turn {
    /// Whether a request for one frame finds one.
    fn finds_a_frame(&mut self) -> bool;
    /// How many frames are free now.
    fn free(&mut self) -> u64;
    /// How many of the processes that were ended have given their memory back.
    fn endings(&mut self) -> u64;
    /// Whether memory is on its way, from a process that is gone or from `swapd`.
    fn is_coming(&mut self) -> bool;
    /// Wait a short time for memory to come free. Whether it did.
    fn wait(&mut self) -> bool;
    /// End the process with the most points. False when nobody is left to end.
    fn end_one(&mut self) -> bool;
}

/// Find out whether memory came free, and otherwise end a process.
///
/// One free frame ends the turn of a fault that has just begun to ask. It can
/// need more than one, and then gives back what it got and asks again, until it
/// insists. One free frame says nothing then, as only the fault knows what is
/// enough. `insist` is what it tried with. The turn ends a process unless one gave
/// its memory back since, or more is free now, which it has yet to try with
/// (`TRIES`).
pub fn turn(kernel: &mut impl Turn, insist: Option<Tried>) {
    let try_again = match insist {
        Some(tried) => kernel.endings() != tried.endings || tried.may_try(kernel.free()),
        None => kernel.finds_a_frame() || (kernel.is_coming() && kernel.wait()),
    };
    if !try_again && !kernel.end_one() {
        // A process that is on its way out, or one that gives memory back by
        // itself, can still help.
        kernel.wait();
    }
}

/// The points of a process of `pages` pages, where memory and swap have `total`
/// pages. None for a process that `adj` exempts.
pub fn points(pages: u64, adj: i16, total: u64) -> Option<i64> {
    (adj > -1000).then(|| pages as i64 + i64::from(adj) * (total / 1000) as i64)
}

/// What /proc/PID/oom_score shows for `points`. A process of no size without an
/// adjustment has 666, and an exempt one 0.
pub fn shown(points: Option<i64>, total: u64) -> u64 {
    let Some(points) = points else { return 0 };
    let badness = points * 1000 / total.max(1) as i64;
    ((1000 + badness) * 2 / 3).max(0) as u64
}

/// A row of the process table that has memory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row<S> {
    pub id: u64,
    /// The process that the row is a thread of.
    pub process: u64,
    /// The memory, which other rows can share.
    pub space: S,
    /// None for a row that is not to be ended, and with it none that shares its
    /// memory: ending the others would free nothing.
    pub points: Option<i64>,
}

impl<S> Row<S> {
    /// More points first, and then the newer process.
    fn rank(&self) -> Option<(i64, u64, u64)> {
        self.points.map(|points| (points, self.process, self.id))
    }
}

/// The row to end. `next(id)` is the first row from `id` up. It is called again
/// for each look, as there is no memory for a list.
pub fn choose<S: PartialEq>(mut next: impl FnMut(u64) -> Option<Row<S>>) -> Option<Row<S>> {
    let mut below = None;
    loop {
        let mut best: Option<Row<S>> = None;
        let mut from = 0;
        while let Some(row) = next(from) {
            from = row.id + 1;
            let in_turn = row.points.is_some() && (below.is_none() || row.rank() < below);
            if in_turn && best.as_ref().is_none_or(|best| row.rank() > best.rank()) {
                best = Some(row);
            }
        }
        let best = best?;
        let mut from = 0;
        let exempt = core::iter::from_fn(|| {
            let row = next(from)?;
            from = row.id + 1;
            Some(row)
        })
        .any(|row| row.points.is_none() && row.space == best.space);
        if !exempt {
            return Some(best);
        }
        below = best.rank();
    }
}
