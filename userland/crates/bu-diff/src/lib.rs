//! Byte-preserving line comparisons. Pass complete header labels (including
//! any timestamps) and the resolved color policy to Diff::render.
#![forbid(unsafe_code)]
mod patch;
mod render;
pub use patch::{
    apply, apply_ed, apply_partial, merge, Applied, Merged, Outcome, Partial, PatchError,
    PatchOptions, Placement,
};
pub use render::{Format, IncompleteEd};
use std::{borrow::Cow, collections::HashMap, ops::Range};

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub enum Space {
    #[default]
    Exact,
    Changes,
    All,
}

pub type LinePredicate<'a> = dyn Fn(&[u8]) -> bool + 'a;

#[derive(Default)]
pub struct Options<'a> {
    pub ignore_case: bool,
    pub tab_width: Option<usize>,
    pub trim_end: bool,
    pub horizon: Option<usize>,
    pub space: Space,
    pub ignore_blank: bool,
    /// Match any compiled -I expression on the original line without LF.
    /// Suppression requires every changed line on both sides to qualify.
    pub ignore: Option<&'a LinePredicate<'a>>,
    pub strip_trailing_cr: bool,
    /// Require a shortest script, even in large-file mode.
    pub minimal: bool,
    /// Use a smaller search budget on difficult comparisons.
    pub speed_large_files: bool,
}

type Line<'a> = Cow<'a, [u8]>;
struct Change {
    old: Range<usize>,
    new: Range<usize>,
    ignored: bool,
}
pub struct Diff<'a> {
    a: Vec<Line<'a>>,
    b: Vec<Line<'a>>,
    changes: Vec<Change>,
}

impl Diff<'_> {
    pub fn edits(&self) -> impl Iterator<Item = (Range<usize>, Range<usize>)> + '_ {
        self.changes
            .iter()
            .filter(|c| !c.ignored)
            .map(|c| (c.old.clone(), c.new.clone()))
    }
    pub fn lines(&self, old: bool) -> &[Cow<'_, [u8]>] {
        if old {
            &self.a
        } else {
            &self.b
        }
    }
    pub fn different(&self) -> bool {
        self.changes.iter().any(|c| !c.ignored)
    }
    /// Number of insertions plus deletions before hunk suppression.
    pub fn distance(&self) -> usize {
        self.changes.iter().map(|c| c.old.len() + c.new.len()).sum()
    }
}

fn lines(input: &[u8], strip: bool) -> Vec<Line<'_>> {
    input
        .split_inclusive(|&c| c == b'\n')
        .map(|line| {
            if strip {
                if let Some(s) = line.strip_suffix(b"\r\n") {
                    let mut v = s.to_vec();
                    v.push(b'\n');
                    return Cow::Owned(v);
                }
            }
            Cow::Borrowed(line)
        })
        .collect()
}

fn content(s: &[u8]) -> &[u8] {
    s.strip_suffix(b"\n").unwrap_or(s)
}
fn key<'a>(line: &'a [u8], o: &Options) -> Line<'a> {
    if o.space == Space::Exact && !o.ignore_case && !o.trim_end && o.tab_width.is_none() {
        return Cow::Borrowed(line);
    }
    let mut out = Vec::with_capacity(line.len());
    let mut gap = false;
    let mut data = content(line);
    if o.trim_end {
        while data.last().is_some_and(u8::is_ascii_whitespace) {
            data = &data[..data.len() - 1];
        }
    }
    for &c in data {
        if c == b'\t' && o.space == Space::Exact {
            if let Some(w) = o.tab_width.filter(|&n| n > 0) {
                out.resize(out.len() + w - out.len() % w, b' ');
                continue;
            }
        }
        if o.space != Space::Exact && (c.is_ascii_whitespace() || c == 11) {
            gap = o.space == Space::Changes;
        } else {
            if gap {
                out.push(b' ');
                gap = false;
            }
            out.push(c);
        }
    }
    if o.space == Space::Exact && line.ends_with(b"\n") {
        out.push(b'\n');
    }
    if o.ignore_case {
        out.make_ascii_lowercase();
    }
    Cow::Owned(out)
}

pub fn compare<'a>(left: &'a [u8], right: &'a [u8], options: &Options) -> Diff<'a> {
    let a = lines(left, options.strip_trailing_cr);
    let b = lines(right, options.strip_trailing_cr);
    let mut changes = edits(&a, &b, options);
    if options.ignore_blank || options.ignore.is_some() {
        for c in &mut changes {
            c.ignored = a[c.old.clone()]
                .iter()
                .chain(&b[c.new.clone()])
                .all(|line| {
                    let s = content(line);
                    (options.ignore_blank
                        && (s.is_empty()
                            || (options.space != Space::Exact
                                && s.iter().all(|&x| x.is_ascii_whitespace() || x == 11))))
                        || options.ignore.is_some_and(|matches| matches(s))
                });
        }
    }
    Diff { a, b, changes }
}

fn edits(a: &[Line], b: &[Line], options: &Options) -> Vec<Change> {
    let mut table = HashMap::new();
    let ids: Vec<_> = a
        .iter()
        .chain(b)
        .map(|line| {
            let next = table.len();
            *table.entry(key(line, options)).or_insert(next)
        })
        .collect();
    let mut counts = vec![[0usize; 2]; table.len()];
    drop(table);
    let (a, b) = ids.split_at(a.len());
    // Keep one context window for sliding edits. tests/history.py checks
    // the maximum leading context in the captured GNU -u hunks.
    const UNIFIED_CONTEXT: usize = 3;
    let horizon = options.horizon.unwrap_or(UNIFIED_CONTEXT);
    let start = a
        .iter()
        .zip(b)
        .take_while(|(x, y)| x == y)
        .count()
        .saturating_sub(horizon);
    let tail = a[start..]
        .iter()
        .rev()
        .zip(b[start..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count()
        .saturating_sub(horizon);
    let (a, b) = (&a[start..a.len() - tail], &b[start..b.len() - tail]);

    for &id in a {
        counts[id][0] += 1;
    }
    for &id in b {
        counts[id][1] += 1;
    }
    // A single shared symbol is the only possible alignment. Even if
    // frequent, every occurrence up to the shorter count can be retained.
    let exact = options.minimal || counts.iter().filter(|c| !c.contains(&0)).take(2).count() < 2;
    let (x, ix) = candidates(a, &counts, 1, exact);
    let (y, iy) = candidates(b, &counts, 0, exact);
    drop(counts);
    let mut deleted = vec![true; a.len()];
    let mut inserted = vec![true; b.len()];
    // Start with every original row changed. Only matched pairs survive.
    let mut retain = |i: usize, j: usize| {
        deleted[ix[i]] = false;
        inserted[iy[j]] = false;
    };
    search(&x, &y, options, &mut retain);
    slide(a, &mut deleted, &inserted);
    slide(b, &mut inserted, &deleted);
    let mut changes = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < a.len() || j < b.len() {
        let (u, v) = (i, j);
        while i < a.len() && deleted[i] {
            i += 1;
        }
        while j < b.len() && inserted[j] {
            j += 1;
        }
        if i != u || j != v {
            changes.push(Change {
                old: start + u..start + i,
                new: start + v..start + j,
                ignored: false,
            });
        }
        i += 1;
        j += 1;
    }
    changes
}

// Return the keys that can anchor a match and their original line numbers.
// Absent keys never match. In heuristic modes, also ignore isolated common
// rows (e.g. blank lines) inside a mostly unrelated replacement. Scale the
// frequency threshold by roughly the square root of the number of lines.
fn candidates(
    rows: &[usize],
    counts: &[[usize; 2]],
    side: usize,
    minimal: bool,
) -> (Vec<usize>, Vec<usize>) {
    let freq = |i: usize| counts[rows[i]][side];
    // The #3815 frequency filter scored 598/600 on the fixed
    // revision corpus, versus 590 without it. See tests/history.py.
    let threshold = 5 << ((rows.len() / 64).max(1).ilog2() / 2);
    let mut keep: Vec<_> = (0..rows.len()).map(|i| freq(i) > 0).collect();
    if !minimal {
        let mut i = 0;
        while i < rows.len() {
            if keep[i] {
                i += 1;
                continue;
            }
            let start = i;
            let mut end = i;
            while i < rows.len() && (freq(i) == 0 || freq(i) > threshold) {
                if !keep[i] {
                    end = i + 1;
                }
                i += 1;
            }
            // Require at least three absent lines on either side, and
            // at most one shared row per four lines in the run.
            if end - start >= 7
                && keep[start..end].iter().filter(|&&k| k).count() * 4 <= end - start
            {
                let solid = |j: &usize| !keep[*j..*j + 3].contains(&true);
                let mut blocks = (start..=end - 3).filter(solid);
                if let (Some(left), Some(right)) = (blocks.next(), blocks.next_back()) {
                    keep[left..right].fill(false);
                }
            }
        }
    }
    rows.iter()
        .enumerate()
        .filter(|(i, _)| keep[*i])
        .map(|(i, &id)| (id, i))
        .unzip::<_, _, Vec<_>, Vec<_>>()
}

// A depth d explores O(d²) diagonal positions per split.
fn search(x: &[usize], y: &[usize], options: &Options, retain: &mut impl FnMut(usize, usize)) {
    let mut pending = vec![(0..x.len(), 0..y.len())];
    while let Some((mut l, mut r)) = pending.pop() {
        while !l.is_empty() && !r.is_empty() && x[l.start] == y[r.start] {
            retain(l.start, r.start);
            l.start += 1;
            r.start += 1;
        }
        while !l.is_empty() && !r.is_empty() && x[l.end - 1] == y[r.end - 1] {
            l.end -= 1;
            r.end -= 1;
            retain(l.end, r.end);
        }
        if !l.is_empty() && !r.is_empty() {
            let (i, j) = bisect(&x[l.clone()], &y[r.clone()], options);
            let (i, j) = (l.start + i, r.start + j);
            pending.push((l.start..i, r.start..j));
            pending.push((i..l.end, j..r.end));
        }
    }
}

// Index each gap by the number of unchanged rows before it. Prefer to
// join neighboring runs, then align deletions with insertions in that gap.
fn slide(rows: &[usize], changed: &mut [bool], other: &[bool]) {
    let mut gaps = vec![false; other.len() + 1];
    let mut rank = 0;
    for &edit in other {
        if edit {
            gaps[rank] = true;
        } else {
            rank += 1;
        }
    }
    let mut i = 0;
    rank = 0;
    while i < rows.len() {
        if !changed[i] {
            i += 1;
            rank += 1;
            continue;
        }
        let mut first = i;
        while i < rows.len() && changed[i] {
            i += 1;
        }
        loop {
            let len = i - first;
            while first > 0 && rows[first - 1] == rows[i - 1] {
                first -= 1;
                i -= 1;
                rank -= 1;
                changed[first] = true;
                changed[i] = false;
                while first > 0 && changed[first - 1] {
                    first -= 1;
                }
            }
            let mut aligned = None;
            loop {
                if gaps[rank] {
                    aligned = Some(i);
                }
                if i == rows.len() || rows[first] != rows[i] {
                    break;
                }
                changed[first] = false;
                changed[i] = true;
                first += 1;
                i += 1;
                rank += 1;
                if i < rows.len() && changed[i] {
                    aligned = None;
                }
                while i < rows.len() && changed[i] {
                    i += 1;
                }
            }
            if len == i - first {
                if let Some(end) = aligned {
                    while i > end {
                        first -= 1;
                        i -= 1;
                        rank -= 1;
                        changed[first] = true;
                        changed[i] = false;
                    }
                }
                break;
            }
        }
    }
}

// Myers, Algorithmica 1 (1986), section 4. Each frontier stores the
// furthest x reached on diagonal k=x-y. Reverse coordinates count from
// the opposite corner. The first overlap bisects a shortest edit path.
fn bisect(a: &[usize], b: &[usize], options: &Options) -> (usize, usize) {
    let (n, m) = (a.len() as isize, b.len() as isize);
    let delta = n - m;
    let limit = (n + m + 1) / 2;
    // tests/history.py calibrate measures ceil(shortest edit distance / 2)
    // for 600 revisions ending at 758cc80290de. Budget for the 99th
    // percentile before filtering, leaving room for harder comparisons
    // without letting the largest rewrites determine the quadratic cost.
    const DEFAULT_DEPTH: isize = 155;
    // For --speed-large-files cover the largest measured search after
    // removing absent rows, without the default's extra headroom.
    const FAST_DEPTH: isize = 51;
    let depth = if options.minimal {
        limit
    } else if options.speed_large_files {
        limit.min(FAST_DEPTH)
    } else {
        limit.min(DEFAULT_DEPTH)
    };
    let idx = |k: isize| (depth + 1 + k) as usize;
    let mut front = vec![-1isize; 2 * depth as usize + 3];
    front[idx(1)] = 0;
    let mut back = front.clone();
    let mut best = (0, (0, 0));
    for d in 0..=depth {
        for reverse in [false, true] {
            let (v, other) = if reverse {
                (&mut back, &front)
            } else {
                (&mut front, &back)
            };
            let previous = if reverse { d } else { d - 1 };
            for offset in (-d..=d).step_by(2) {
                let k = if reverse { offset } else { -offset };
                let mut x = if k == -d || (k != d && v[idx(k - 1)] < v[idx(k + 1)]) {
                    v[idx(k + 1)]
                } else {
                    v[idx(k - 1)] + 1
                };
                let mut y = x - k;
                while x < n && y < m {
                    let (i, j) = if reverse {
                        (n - 1 - x, m - 1 - y)
                    } else {
                        (x, y)
                    };
                    if a[i as usize] != b[j as usize] {
                        break;
                    }
                    x += 1;
                    y += 1;
                }
                // Each edit consumes one row and each match consumes two.
                // Keep the earliest path on ties so extra edits cannot
                // move the split past the last match or outside the grid.
                let matches = (x + y - d) / 2;
                if matches > best.0 {
                    best = (matches, if reverse { (n - x, m - y) } else { (x, y) });
                }
                v[idx(k)] = x;
                let opposite = delta - k;
                if (delta & 1) == isize::from(!reverse)
                    && opposite.abs() <= previous
                    && x + other[idx(opposite)] >= n
                {
                    if reverse {
                        return ((n - x) as usize, (m - y) as usize);
                    }
                    return (x as usize, y as usize);
                }
            }
        }
    }
    // The measured anchor offset below leaves at least a quarter of
    // the combined rows on each side (up to rounding). Require the same
    // fraction of progress on the shorter input for a frontier split:
    // an insertion can make the longer input arbitrarily large.
    const SPLIT_DIVISOR: usize = 4;
    if best.0 as usize >= a.len().min(b.len()).div_ceil(SPLIT_DIVISOR) {
        let (_, (i, j)) = best;
        return (i as usize, j as usize);
    }
    // Avoid arbitrary matches inside repeated blocks. Use a unique pair
    // near the center or bisect both ranges if none gives a balanced cut.
    let mut positions = HashMap::new();
    for (i, &id) in a.iter().enumerate() {
        positions
            .entry(id)
            .and_modify(|p| *p = None)
            .or_insert(Some((i, None)));
    }
    for (j, id) in b.iter().enumerate() {
        if let Some(pair) = positions.get_mut(id) {
            *pair = match *pair {
                Some((i, None)) => Some((i, Some(j))),
                _ => None,
            };
        }
    }
    let mid = (a.len() / 2, b.len() / 2);
    positions
        .into_values()
        .filter_map(|pair| pair.and_then(|(i, j)| Some((i, j?))))
        .min_by_key(|&(i, j)| (i.abs_diff(mid.0) + j.abs_diff(mid.1), i))
        // tests/history.py calibrate rotates historical files. The largest
        // nearest unique-pair offset was 1/4 of the combined row count.
        .filter(|&(i, j)| {
            i.abs_diff(mid.0) + j.abs_diff(mid.1) <= (a.len() + b.len()) / SPLIT_DIVISOR
        })
        .unwrap_or(mid)
}
