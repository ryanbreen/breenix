//! Byte-preserving line comparisons. Pass complete header labels (including
//! any timestamps) and the resolved color policy to Diff::render.
mod patch;
mod render;
pub use patch::{apply, apply_ed, Applied, PatchError, PatchOptions, Placement};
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
    pub space: Space,
    pub ignore_blank: bool,
    /// Match any compiled -I expression on the original line without LF.
    /// Suppression requires every changed line on both sides to qualify.
    pub ignore: Option<&'a LinePredicate<'a>>,
    pub strip_trailing_cr: bool,
    /// Require a shortest script. The default search is also exact.
    pub minimal: bool,
    /// Intern lines before searching to make repeated scans cheap.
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
    if o.space == Space::Exact && !o.ignore_case {
        return Cow::Borrowed(line);
    }
    let mut out = Vec::with_capacity(line.len());
    let mut gap = false;
    for &c in content(line) {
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
        if let Ok(s) = std::str::from_utf8(&out) {
            out = s.to_lowercase().into_bytes();
        } else {
            out.make_ascii_lowercase();
        }
    }
    Cow::Owned(out)
}

pub fn compare<'a>(left: &'a [u8], right: &'a [u8], options: &Options) -> Diff<'a> {
    let a = lines(left, options.strip_trailing_cr);
    let b = lines(right, options.strip_trailing_cr);
    let mut changes = Vec::new();
    let keys = a.iter().chain(&b).map(|l| key(l, options));
    if options.speed_large_files {
        let mut table = HashMap::new();
        let ids: Vec<_> = keys
            .map(|k| {
                let id = table.len();
                *table.entry(k).or_insert(id)
            })
            .collect();
        search(&ids[..a.len()], &ids[a.len()..], 0, 0, &mut changes);
    } else {
        let v: Vec<_> = keys.collect();
        search(&v[..a.len()], &v[a.len()..], 0, 0, &mut changes);
    }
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

// Myers, Algorithmica 1 (1986), section 4. Each frontier stores the
// furthest x reached on diagonal k=x-y. Reverse coordinates count from
// the opposite corner. The first overlap bisects a shortest edit path.
fn bisect<T: Eq>(a: &[T], b: &[T]) -> (usize, usize) {
    let (n, m) = (a.len() as isize, b.len() as isize);
    let delta = n - m;
    let limit = (n + m + 1) / 2;
    let idx = |k: isize| (limit + 1 + k) as usize;
    let mut front = vec![-1isize; 2 * limit as usize + 3];
    front[idx(1)] = 0;
    let mut back = front.clone();
    for d in 0..=limit {
        for reverse in [false, true] {
            let (v, other) = if reverse {
                (&mut back, &front)
            } else {
                (&mut front, &back)
            };
            let previous = if reverse { d } else { d - 1 };
            for k in (-d..=d).step_by(2) {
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
    unreachable!("edit paths must intersect")
}

fn search<T: Eq>(mut a: &[T], mut b: &[T], mut i: usize, mut j: usize, out: &mut Vec<Change>) {
    while !a.is_empty() && a.first() == b.first() {
        a = &a[1..];
        b = &b[1..];
        i += 1;
        j += 1;
    }
    while !a.is_empty() && a.last() == b.last() {
        a = &a[..a.len() - 1];
        b = &b[..b.len() - 1];
    }
    if a.is_empty() && b.is_empty() {
        return;
    }
    if !a.is_empty() && !b.is_empty() {
        let (x, y) = bisect(a, b);
        search(&a[..x], &b[..y], i, j, out);
        search(&a[x..], &b[y..], i + x, j + y, out);
    } else if let Some(last) = out.last_mut().filter(|c| c.old.end == i && c.new.end == j) {
        last.old.end += a.len();
        last.new.end += b.len();
    } else {
        out.push(Change {
            old: i..i + a.len(),
            new: j..j + b.len(),
            ignored: false,
        });
    }
}
