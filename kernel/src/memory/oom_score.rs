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

/// More frames than one fault takes at once: its page, the page tables above
/// it, and what the heap needs to record them.
pub const ENOUGH_FRAMES: u64 = 256;

/// What a turn of `oomd` needs from the kernel.
pub trait Turn {
    /// Whether a request for one frame finds one.
    fn finds_a_frame(&mut self) -> bool;
    /// The free frames above the zones' low watermarks.
    fn headroom(&mut self) -> u64;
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
/// need more than one, and then gives back what it got and asks again. So for a
/// fault that `insist`s, only `ENOUGH_FRAMES` end the turn.
pub fn turn(kernel: &mut impl Turn, insist: bool) {
    let free = if insist { kernel.headroom() >= ENOUGH_FRAMES } else { kernel.finds_a_frame() };
    if free {
        return;
    }
    let coming = kernel.is_coming();
    if coming && !insist && kernel.wait() {
        return;
    }
    if !kernel.end_one() {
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
