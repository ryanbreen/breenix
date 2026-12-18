//! patch(1) --merge. Each hunk is a three-way merge between its old text,
//! its new text, and the local lines at the place it belongs. The option
//! ignores the fuzz setting, so a hunk either fits exactly or is merged.
use super::*;

/// What a merged hunk did to one group of changes, in one-based output lines.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    AlreadyApplied(usize),
    Merged(usize),
    Conflict(usize, usize),
}
#[derive(Debug)]
pub struct Merged {
    pub bytes: Vec<u8>,
    /// One entry per hunk. It is empty when the hunk fits as written.
    pub hunks: Vec<Vec<Outcome>>,
    pub moved: bool,
}

#[derive(Default)]
struct Output {
    bytes: Vec<u8>,
    lines: usize,
}
impl Output {
    fn push(&mut self, line: &[u8]) {
        self.bytes.extend(line);
        self.lines += usize::from(line.ends_with(b"\n"));
    }
    fn mark(&mut self, marker: &[u8]) {
        if self.bytes.last().is_some_and(|&c| c != b'\n') {
            self.push(b"\n");
        }
        self.push(marker);
    }
}

/// The local lines a hunk covers, and the line each old row matched.
struct Region {
    range: Range<usize>,
    pairs: Vec<Option<usize>>,
}

/// Find the local lines that need the fewest line edits to become the old
/// text. Prefer more matching lines, then the place nearest the guess.
fn align(
    old: &[(bool, &[u8])],
    src: &[&[u8]],
    cursor: usize,
    guess: usize,
    same: &dyn Fn(&[u8], &[u8]) -> bool,
) -> Region {
    let edit = old.len() as i64 + 1;
    let cost = |a: &[u8], b: &[u8]| if same(a, b) { -1 } else { edit };
    // Each cell holds the cost, the distance from the guess, and the start.
    let mut row: Vec<_> = (cursor..=src.len())
        .map(|at| (0, at.abs_diff(guess), at))
        .collect();
    for &(_, line) in old {
        let mut diagonal = row[0];
        row[0].0 += edit;
        for j in 1..row.len() {
            let above = row[j];
            row[j] = [
                (diagonal.0 + cost(line, src[cursor + j - 1]), diagonal),
                (above.0 + edit, above),
                (row[j - 1].0 + edit, row[j - 1]),
            ]
            .map(|(n, cell)| (n, cell.1, cell.2))
            .into_iter()
            .min()
            .unwrap_or(above);
            diagonal = above;
        }
    }
    // A change at the end of a hunk replaces a local line when it can.
    let longest = old.last().is_some_and(|r| !r.0);
    let (end, &(_, _, start)) = row
        .iter()
        .enumerate()
        .min_by_key(|&(j, cell)| (cell.0, cell.1, if longest { row.len() - j } else { j }))
        .unwrap_or((0, &(0, 0, cursor)));
    let range = start..cursor + end;
    // The region holds at most twice the hunk's rows, so keep its choices.
    let width = range.len() + 1;
    let mut costs: Vec<_> = (0..width as i64).map(|j| j * edit).collect();
    let mut steps = vec![2u8; width];
    for &(_, line) in old {
        let mut diagonal = costs[0];
        costs[0] += edit;
        steps.push(1);
        for j in 1..width {
            let above = costs[j];
            let (best, step) = [
                (diagonal + cost(line, src[start + j - 1]), 0),
                (above + edit, 1),
                (costs[j - 1] + edit, 2),
            ]
            .into_iter()
            .min()
            .unwrap_or((above, 1));
            costs[j] = best;
            steps.push(step);
            diagonal = above;
        }
    }
    let mut pairs = vec![None; old.len()];
    let (mut i, mut j) = (old.len(), range.len());
    while i > 0 {
        match steps[i * width + j] {
            0 => {
                (i, j) = (i - 1, j - 1);
                pairs[i] = same(old[i].1, src[start + j]).then_some(start + j);
            }
            1 => i -= 1,
            _ => j -= 1,
        }
    }
    Region { range, pairs }
}

fn region(
    h: &Hunk,
    src: &[&[u8]],
    cursor: usize,
    guess: usize,
    same: &dyn Fn(&[u8], &[u8]) -> bool,
) -> Region {
    let (old, new) = (&h.old.rows, &h.new.rows);
    // Without context, the hunk does not say which local lines it replaces.
    if !old.iter().any(|r| r.0) {
        return Region {
            range: guess..guess,
            pairs: vec![None; old.len()],
        };
    }
    let mut found = align(old, src, cursor, guess, same);
    if found.pairs.iter().all(Option::is_none) {
        found.range = guess..(guess + old.len()).min(src.len());
    }
    let placed = |pairs: &[Option<usize>]| old.iter().zip(pairs).all(|(r, p)| !r.0 || p.is_some());
    if !placed(&found.pairs) {
        // A large change that is already in place resembles its new text.
        let here = |at: &usize| {
            new.iter()
                .zip(&src[*at..*at + new.len()])
                .all(|(a, b)| same(a.1, b))
        };
        let last = (src.len() + 1).saturating_sub(new.len());
        if let Some(at) = (cursor..last)
            .filter(here)
            .min_by_key(|at| at.abs_diff(guess))
        {
            let mut kept = (at..).zip(new).filter_map(|(n, r)| r.0.then_some(n));
            return Region {
                range: at..at + new.len(),
                pairs: old
                    .iter()
                    .map(|r| if r.0 { kept.next() } else { None })
                    .collect(),
            };
        }
    }
    // Text added at either end of a file belongs at that end. Compare it
    // with the local lines already there.
    let lead = new.iter().take_while(|r| !r.0).count();
    if old[0].0 && found.pairs[0] == Some(found.range.start) {
        found.range.start = found.range.start.saturating_sub(lead).max(cursor);
    }
    let tail = new.iter().rev().take_while(|r| !r.0).count();
    let end = old.len() - 1;
    if old[end].0 && found.pairs[end].is_some_and(|at| at + 1 == found.range.end) {
        found.range.end = (found.range.end + tail).min(src.len());
    }
    found
}

/// Merge normal, unified, or context text for one file. `base` adds the old
/// text to each conflict, as the diff3 style does.
pub fn merge(
    source: &[u8],
    delta: &[u8],
    reverse: bool,
    loose: bool,
    base: bool,
) -> Result<Merged> {
    let delta = transport(delta);
    let src = split(source);
    let same = |a: &[u8], b: &[u8]| a == b || loose && loose_match(a, b);
    let equal =
        |a: &[&[u8]], b: &[&[u8]]| a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b));
    let mut out = Output::default();
    let mut hunks = Vec::new();
    let mut moved = false;
    let mut cursor = 0;
    let mut offset = 0;
    for mut h in parse(&delta)? {
        if reverse {
            std::mem::swap(&mut h.old, &mut h.new);
        }
        let exact = locate(&src, &h, cursor, offset, 0, loose);
        let found = if let Some(p) = &exact {
            moved |= p.offset != 0;
            Region {
                range: p.start..p.start + h.old.rows.len(),
                pairs: (p.start..).map(Some).take(h.old.rows.len()).collect(),
            }
        } else {
            let guess = h
                .old
                .range
                .start
                .saturating_add_signed(offset)
                .clamp(cursor, src.len());
            region(&h, &src, cursor, guess, &same)
        };
        offset = found.range.end as isize - h.old.range.end as isize;
        let old: Vec<_> = h.old.rows.iter().map(|r| r.1).collect();
        let new: Vec<_> = h.new.rows.iter().map(|r| r.1).collect();
        // Context the local text still has separates the groups to merge.
        let kept = |rows: &[(bool, &[u8])]| -> Vec<usize> {
            (0..)
                .zip(rows)
                .filter_map(|(n, r)| r.0.then_some(n))
                .collect()
        };
        let anchors = kept(&h.old.rows)
            .into_iter()
            .zip(kept(&h.new.rows))
            .filter_map(|(i, j)| found.pairs[i].map(|at| (i, j, at)))
            .chain([(old.len(), new.len(), found.range.end)]);
        let mut outcomes = Vec::new();
        let (mut i, mut j, mut at) = (0, 0, found.range.start);
        for (next_i, next_j, next_at) in anchors {
            let (was, now) = (&old[i..next_i], &new[j..next_j]);
            let local = &src[at..next_at];
            let begin = at;
            (i, j, at) = (next_i + 1, next_j + 1, next_at + 1);
            if was == now {
                continue;
            }
            for line in &src[cursor..begin] {
                out.push(line);
            }
            cursor = next_at;
            let line = out.lines + 1;
            if exact.is_none() && equal(local, now) {
                outcomes.push(Outcome::AlreadyApplied(line));
                local.iter().for_each(|s| out.push(s));
            } else if equal(local, was) {
                if exact.is_none() {
                    outcomes.push(Outcome::Merged(line));
                }
                now.iter().for_each(|s| out.push(s));
            } else {
                out.mark(b"<<<<<<<\n");
                local.iter().for_each(|s| out.push(s));
                if base {
                    out.mark(b"|||||||\n");
                    was.iter().for_each(|s| out.push(s));
                }
                out.mark(b"=======\n");
                now.iter().for_each(|s| out.push(s));
                out.mark(b">>>>>>>\n");
                outcomes.push(Outcome::Conflict(line, out.lines));
            }
        }
        hunks.push(outcomes);
    }
    for line in &src[cursor..] {
        out.push(line);
    }
    Ok(Merged {
        bytes: out.bytes,
        hunks,
        moved,
    })
}
