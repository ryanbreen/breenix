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

use core::sync::atomic::{AtomicU64, Ordering};

/// Pages that a thread has taken off a list or out of a process to give their
/// memory back, and that are not free yet. No list shows them, and the thread can
/// lose its CPU while it has them.
///
/// An allocation can come here, with any lock held, so nobody is woken: whoever
/// waits for these looks again after each short sleep.
pub struct Leaving {
    pages: AtomicU64,
}

/// Those of reclaim (`file_map::hold_isolated`) and of swap (`paging::Counted`).
pub static LEAVING: Leaving = Leaving::new();

impl Leaving {
    pub const fn new() -> Self {
        Self { pages: AtomicU64::new(0) }
    }

    /// `pages` more are taken. Called while the lock is held that they are taken under.
    pub fn take(&self, pages: usize) {
        self.pages.fetch_add(pages as u64, Ordering::SeqCst);
    }

    /// `pages` of them are settled: each is free by now, or back where it was.
    pub fn settle(&self, pages: usize) {
        self.pages.fetch_sub(pages as u64, Ordering::SeqCst);
    }

    /// Whether there are any. If not, those there were are free to be found.
    pub fn any(&self) -> bool {
        self.pages.load(Ordering::SeqCst) != 0
    }
}

/// What one that insists had for its tries, which was not enough.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tried {
    /// `Turn::endings` from before the last one.
    pub endings: u64,
    /// The free frames that the last one failed with.
    pub free: u64,
    /// The most that one failed with since a process ended.
    pub most: u64,
    /// How often it has insisted since then.
    pub insisted: u32,
}

/// How often in a row one that insists tries again with memory that came free, but
/// is no more than it was let try with before (`Requests::let_try`), and no process
/// ends. Without a limit, frames that come and go, or its own that it gives back
/// late, could keep it from ever having a process ended. Nothing limits its tries
/// with more than that, one frame or many, as only it knows what is enough: a process
/// ends only when a try has failed for which as many frames were free as are now.
pub const TRIES: u32 = 16;

impl Tried {
    /// What a request that insists for the first time or once more has tried with,
    /// after `before`.
    pub fn after(before: Option<Self>, endings: u64, free: u64) -> Self {
        match before.filter(|before| before.endings == endings) {
            Some(before) => {
                Self { endings, free, most: before.most.max(free), insisted: before.insisted.saturating_add(1) }
            }
            None => Self { endings, free, most: free, insisted: 0 },
        }
    }

    /// Whether it is to try with `free` frames before a process ends for it.
    fn may_try(&self, free: u64) -> bool {
        free > self.most || (free > self.free && self.insisted < TRIES)
    }

    /// For two that insist on the same turn. The one with the newest count of
    /// endings tried after each of them, and did not get enough. If none came since,
    /// a process has to end for it, and the other needs no second one then. If one
    /// did, it came after the last try of both. With the same count, whatever is
    /// news to one of them is to be tried first.
    fn and(self, other: Self) -> Self {
        match self.endings.cmp(&other.endings) {
            core::cmp::Ordering::Greater => self,
            core::cmp::Ordering::Less => other,
            core::cmp::Ordering::Equal => Self {
                endings: self.endings,
                free: self.free.min(other.free),
                most: self.most.min(other.most),
                insisted: self.insisted.min(other.insisted),
            },
        }
    }
}

/// What the faults that wait ask of the next turn of `oomd`.
pub struct Requests {
    next: u64,
    asker: Option<u64>,
    insist: Option<Tried>,
    /// `let_try`: since the count of endings, the most frames.
    let_try: (u64, u64),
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
        Self { next: 0, asker: None, insist: None, let_try: (0, 0) }
    }

    /// What `turn` returned. The one that insisted has tried with those frames when it
    /// insists again, although others can have taken them by the time it is refused.
    pub fn let_try(&mut self, tried: Option<(u64, u64)>) {
        let Some((endings, free)) = tried else { return };
        let most = if self.let_try.0 == endings { self.let_try.1.max(free) } else { free };
        self.let_try = (endings, most);
    }

    /// Ask for a turn. The number of the one that will see this: the next, as
    /// the one at work now does not.
    pub fn ask(&mut self, asker: u64, insist: Option<Tried>) -> u64 {
        self.asker = Some(asker);
        self.insist = match (self.insist, insist) {
            (Some(one), Some(other)) => Some(one.and(other)),
            (one, other) => one.or(other),
        };
        self.next
    }

    pub fn waiting(&self) -> bool {
        self.asker.is_some()
    }

    /// Begin the next turn, if a fault asked for it.
    pub fn take(&mut self) -> Option<Request> {
        let mut request = Request { number: self.next, asker: self.asker.take()?, insist: self.insist.take() };
        if let Some(tried) = request.insist.as_mut().filter(|tried| tried.insisted != 0 && tried.endings == self.let_try.0) {
            tried.most = tried.most.max(self.let_try.1);
        }
        self.next += 1;
        Some(request)
    }
}

/// How long memory that is on its way has to come free.
pub const SOON_NS: u64 = 200_000_000;

/// What a turn of `oomd` needs from the kernel.
pub trait Turn {
    fn now(&mut self) -> u64;
    /// Whether a request for one frame finds one.
    fn finds_a_frame(&mut self) -> bool;
    /// How many frames are free now.
    fn free(&mut self) -> u64;
    /// How many of the processes that were ended have given their memory back.
    fn endings(&mut self) -> u64;
    /// Whether memory is on its way, from a process that is gone, from reclaim, or
    /// from `swapd`.
    fn is_coming(&mut self) -> bool;
    /// Whether memory was said to have come free since the turn began. Not all that
    /// comes free is (`Leaving`).
    fn came_free(&mut self) -> bool;
    /// Sleep for a moment.
    fn pause(&mut self);
    /// End the process with the most points. False when nobody is left to end.
    fn end_one(&mut self) -> bool;
}

/// Find out whether memory came free, and otherwise end a process. Every process
/// that is ended for its memory is ended here, and only once none is on its way, or
/// what is has not come within `SOON_NS`.
///
/// One free frame ends the turn of a fault that has just begun to ask. It can
/// need more than one, and then gives back what it got and asks again, until it
/// insists. One free frame says nothing then, as only the fault knows what is
/// enough. `insist` is what it tried with. The turn ends a process unless one gave
/// its memory back since, or more is free now, which it has yet to try with
/// (`Tried::may_try`). For that it returns the count of endings, and what is free
/// (`Requests::let_try`).
pub fn turn(kernel: &mut impl Turn, insist: Option<Tried>) -> Option<(u64, u64)> {
    let until = kernel.now() + SOON_NS;
    loop {
        let coming = kernel.is_coming();
        match insist {
            Some(tried) if kernel.endings() == tried.endings => {
                let free = kernel.free();
                if tried.may_try(free) {
                    return Some((tried.endings, free));
                }
            }
            Some(_) => return None,
            None if kernel.finds_a_frame() || kernel.came_free() => return None,
            None => {}
        }
        // What was on its way before the look can be free since, and what is now can
        // have been taken during it.
        if kernel.now() >= until || !(coming || kernel.is_coming()) {
            break;
        }
        kernel.pause();
    }
    if !kernel.end_one() {
        // A process that is on its way out, or one that gives memory back by
        // itself, can still help.
        let until = kernel.now() + SOON_NS;
        while !kernel.came_free() && kernel.now() < until {
            kernel.pause();
        }
    }
    None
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
