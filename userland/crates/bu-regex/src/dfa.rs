//! Lazy subset construction. A state lists instruction pointers in order
//! of starting position. Transition registers say which earlier start to
//! carry forward. Two paths at the same PC have identical futures without
//! back-references, so the earliest start wins and each PC is visited once.
//! Cache eviction costs at most another closure per input scalar.
use super::{Context, Inst, Prog};
use bu_bytes::ByteSlice;
use std::{collections::HashMap, ops::Range, sync::Arc};

// Instructions reached from the same start share a single register.
type State = Arc<[(u32, usize)]>;

// A raw literal and a scalar can leave the same position at different
// widths. Queue each continuation at its actual byte offset. Four buckets
// suffice because we drain the current one before scheduling new work.
pub(super) fn fragments(p: &Prog, text: &[u8], from: usize) -> Option<Range<usize>> {
    let mut pending: [Vec<(usize, u32)>; 4] = Default::default();
    let mut seen = vec![usize::MAX; p.insts.len()];
    let mut stack = Vec::new();
    let mut best: Option<Range<usize>> = None;
    for pos in from..=text.len() {
        let cx = Context::at(text, pos, p.word_edges);
        stack.append(&mut pending[pos % 4]);
        // Earliest start reaches each PC first, including when a one-byte
        // path rejoins a multi-byte path. Later starts cannot improve it.
        // Folding constrains only the start. A pending raw path can
        // still consume or finish partway through a scalar.
        if best.is_none() && (!p.icase || text.is_boundary(pos)) {
            stack.push((pos, 0));
        }
        stack.sort_unstable_by_key(|&(start, _)| std::cmp::Reverse(start));
        while let Some((start, pc)) = stack.pop() {
            if seen[pc as usize] == pos || best.as_ref().is_some_and(|m| start > m.start) {
                continue;
            }
            seen[pc as usize] = pos;
            match p.insts[pc as usize] {
                Inst::Split(a, b) => stack.extend([(start, a), (start, b)]),
                Inst::Jmp(a) => stack.push((start, a)),
                Inst::Clear(..) | Inst::Save(_) | Inst::Mark(_) => stack.push((start, pc + 1)),
                Inst::Assert(a) => {
                    if cx.holds(a, p.newline, (true, true)) {
                        stack.push((start, pc + 1));
                    }
                }
                Inst::Match => best = Some(start..pos),
                inst => {
                    let width = match inst {
                        Inst::Rune(bu_bytes::Unit::Invalid(b)) if text.get(pos) == Some(&b) => 1,
                        _ => match cx.next {
                            Some(c) if p.takes(inst, c) => c.width(),
                            _ => continue,
                        },
                    };
                    pending[(pos + width) % 4].push((start, pc + 1));
                }
            }
        }
        if best.is_some() && pending.iter().all(Vec::is_empty) {
            break;
        }
    }
    best
}

struct Edge {
    key: (usize, Context),
    next: usize,
    origins: Vec<usize>,
    accept: Option<usize>,
}

#[cfg(test)]
thread_local! {
    static BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[test]
fn ascii_runs_cross_word_boundaries_without_building_transitions() {
    let warm = BUILDS.get();
    for width in 2..=8 {
        let re = super::Regex::new(&format!("[0-9]{{{width}}}"), Default::default()).unwrap();
        for pad in 0..16 {
            let mut text = vec![b'/'; pad];
            text.extend(vec![b'1'; width - 1]);
            text.extend(b"\xb0:\xff");
            let start = text.len();
            text.extend(vec![b'9'; width + 1]);
            assert_eq!(re.find_bytes(&text), Ok(Some(start..start + width)));
            assert_eq!(
                re.find_at_bytes(&text, start + 1),
                Ok(Some(start + 1..text.len()))
            );
            assert_eq!(re.is_match_bytes(&text[..start]), Ok(false));
        }
    }
    assert_eq!(BUILDS.get(), warm);
}

#[test]
fn delimited_suffix_checks_late_candidates_at_record_end() {
    for tail in ["!a", "!abcd", "!abcdefg", "!abcdefgh", "!abcdefghi"] {
        let re = super::Regex::new(&format!(":[a-z]+{tail}"), Default::default()).unwrap();
        for pad in 0..16 {
            let mut text = vec![0xff; pad];
            text.extend_from_slice(b":a!bx\xff");
            // A matching suffix with no preceding class must be skipped.
            text.extend_from_slice(tail.as_bytes());
            text.extend_from_slice(b":z");
            text.extend_from_slice(tail.as_bytes());
            for end in [text.len() - 1, text.len()] {
                let record = &text[..end];
                let expected = find(&re.0, record, 0, (true, true));
                assert_eq!(re.is_match_bytes(record), Ok(expected.is_some()));
                assert_eq!(re.find_bytes(record), Ok(expected));
            }
        }
    }
}

#[test]
fn literal_delimited_class_and_alternatives_match_the_dfa() {
    for (pattern, text) in [
        ("a:[a-z_]+!", &b"a:!a:abc\xffa:__d!a:z!"[..]),
        ("(ab|abc|b)[!c]", &b"\xffab?abc!abcb!"[..]),
    ] {
        let re = super::Regex::new(pattern, Default::default()).unwrap();
        for from in 0..=text.len() {
            let expected = find(&re.0, text, from, (true, true));
            let before = BUILDS.get();
            assert_eq!(re.find_at_bytes(text, from), Ok(expected));
            assert_eq!(BUILDS.get(), before, "{pattern}");
        }
    }
}

#[test]
fn reuse_whole_record_transitions() {
    fn shared<T: Send + Sync>() {}
    shared::<super::Regex>();
    let re = super::Regex::new("^a+$", Default::default()).unwrap();
    assert_eq!(re.find_at_bytes(b"aaa", 0), Ok(Some(0..3)));
    let warm = BUILDS.get();
    assert_eq!(re.is_match_bytes(b"aaaa"), Ok(true));
    assert_eq!(BUILDS.get(), warm);
    assert_eq!(re.find_in_chunk("aaa", 0, (false, true)), Ok(None));
    assert_eq!(re.find_in_chunk("aaa", 0, (true, false)), Ok(None));
    assert_eq!(re.find_at_bytes(b"a", 0), Ok(Some(0..1)));
}

fn transition(
    p: &Prog,
    state: &[(u32, usize)],
    cx: Context,
    seen: &mut [usize],
    stamp: usize,
    edges: (bool, bool),
) -> (State, Vec<usize>, Option<usize>) {
    #[cfg(test)]
    BUILDS.set(BUILDS.get() + 1);
    let mut next = Vec::new();
    let mut origins = Vec::new();
    let mut accept = None;
    let mut stack = Vec::new();
    // The final seed starts a new match here, including at end of text.
    let fresh = state.last().map_or(0, |&(_, group)| group + 1);
    for (seed, origin) in state.iter().copied().chain([(0, fresh)]) {
        stack.push(seed);
        while let Some(pc) = stack.pop() {
            let slot = &mut seen[pc as usize];
            if *slot == stamp {
                continue;
            }
            *slot = stamp;
            match p.insts[pc as usize] {
                Inst::Split(a, b) => stack.extend([b, a]),
                Inst::Jmp(a) => stack.push(a),
                Inst::Clear(..) | Inst::Save(_) | Inst::Mark(_) => stack.push(pc + 1),
                Inst::Assert(a) => {
                    if cx.holds(a, p.newline, edges) {
                        stack.push(pc + 1);
                    }
                }
                Inst::Match => accept = Some(origin),
                inst => {
                    if cx.next.is_some_and(|c| p.takes(inst, c)) {
                        if origins.last() != Some(&origin) {
                            origins.push(origin);
                        }
                        next.push((pc + 1, origins.len() - 1));
                    }
                }
            }
        }
    }
    (next.into(), origins, accept)
}

pub(super) fn find(
    p: &Prog,
    text: &[u8],
    from: usize,
    edges: (bool, bool),
) -> Option<Range<usize>> {
    scan(p, text, from, false, edges).0
}

pub(super) fn scan(
    p: &Prog,
    text: &[u8],
    from: usize,
    nonempty: bool,
    edges: (bool, bool),
) -> (Option<Range<usize>>, usize) {
    cached(p, text, from, nonempty, edges, &mut Cache::default())
}

#[derive(Default)]
pub(super) struct Cache {
    transitions: HashMap<(usize, Context), usize>,
    edges: Vec<Edge>,
    // One direct slot per ASCII input for each small subset ID. The
    // complete key still checks assertions on the left of the cursor.
    ascii: Vec<[u16; 128]>,
    assertions: bool,
    ids: HashMap<State, usize>,
    states: Vec<State>,
    seen: Vec<usize>,
    stamp: usize,
    weight: usize,
}

impl Cache {
    fn intern(&mut self, state: State) -> usize {
        *self.ids.entry(state.clone()).or_insert_with(|| {
            self.weight += state.len();
            self.states.push(state);
            self.states.len() - 1
        })
    }

    fn edge(&mut self, p: &Prog, mut id: usize, cx: Context, edges: (bool, bool)) -> &Edge {
        // Preserve the live subset and its register numbering across eviction.
        if self.weight >= 262144 || self.transitions.len() >= 4096 {
            let live = self.states[id].clone();
            self.transitions.clear();
            self.edges.clear();
            self.ascii.clear();
            self.ids.clear();
            self.states.clear();
            self.weight = 0;
            self.intern(Arc::from([]));
            id = self.intern(live);
        }
        let key = (id, cx);
        let slot = match cx.next {
            Some(bu_bytes::Unit::Scalar(c)) if c.is_ascii() && id < 128 => {
                if self.ascii.len() <= id {
                    self.ascii.resize(id + 1, [0; 128]);
                }
                let slot = &mut self.ascii[id][c as usize];
                if *slot != 0 {
                    let index = usize::from(*slot) - 1;
                    if self.edges[index].key == key {
                        return &self.edges[index];
                    }
                }
                Some(c as usize)
            }
            _ => None,
        };
        let index = if let Some(&index) = self.transitions.get(&key) {
            index
        } else {
            self.seen.resize(p.insts.len(), 0);
            self.stamp = self.stamp.wrapping_add(1);
            if self.stamp == 0 {
                self.seen.fill(0);
                self.stamp = 1;
            }
            let (next, origins, accept) =
                transition(p, &self.states[id], cx, &mut self.seen, self.stamp, edges);
            self.weight += origins.len();
            let next = self.intern(next);
            let index = self.edges.len();
            self.edges.push(Edge {
                key,
                next,
                origins,
                accept,
            });
            self.transitions.insert(key, index);
            index
        };
        if let Some(c) = slot {
            self.ascii[id][c] = (index + 1) as u16;
        }
        &self.edges[index]
    }
}

// Cached edges carry origin indices. Byte offsets live in the local starts vector.
// The caller binds a cache to one program and one pair of record edges.
pub(super) fn cached(
    p: &Prog,
    text: &[u8],
    from: usize,
    nonempty: bool,
    edges: (bool, bool),
    memo: &mut Cache,
) -> (Option<Range<usize>>, usize) {
    if memo.states.is_empty() {
        memo.intern(Arc::from([]));
        memo.assertions = p.insts.iter().any(|inst| matches!(inst, Inst::Assert(_)));
    }
    let mut state = 0;
    let mut starts = Vec::new();
    let mut best: Option<Range<usize>> = None;
    let mut pos = from;
    loop {
        // Without assertions the prior unit cannot affect a transition.
        // The dense slot alone identifies a cached ASCII edge.
        let slot = if !memo.assertions && pos < text.len() {
            memo.ascii
                .get(state)
                .and_then(|row| row.get(text[pos] as usize))
                .copied()
                .unwrap_or(0)
        } else {
            0
        };
        let edge = if slot != 0 {
            &memo.edges[usize::from(slot) - 1]
        } else {
            memo.edge(p, state, Context::at(text, pos, p.word_edges), edges)
        };
        let next = edge.key.1.next;
        if edge.next == 0 && edge.accept.is_none() && best.is_none() {
            let Some(c) = next else {
                return (None, starts.first().copied().unwrap_or(pos));
            };
            starts.clear();
            state = 0;
            pos += c.width();
            continue;
        }
        starts.push(pos);
        if let Some(i) = edge.accept {
            if (!nonempty || starts[i] < pos) && best.as_ref().is_none_or(|m| starts[i] <= m.start)
            {
                best = Some(starts[i]..pos);
            }
        }
        // Before the end assertion, the ordered registers still contain
        // paths which could consume the first character of the next chunk.
        let Some(c) = next else {
            return (best, starts[0]);
        };
        if let Some(m) = &best {
            if edge.origins.first().is_none_or(|&i| starts[i] > m.start) {
                break;
            }
        }
        // Seeds are visited in register order and adjacent duplicates
        // collapse, so each source lies at or beyond its destination.
        for (dst, &src) in edge.origins.iter().enumerate() {
            starts[dst] = starts[src];
        }
        starts.truncate(edge.origins.len());
        state = edge.next;
        pos += c.width();
    }
    (best, text.len())
}

#[test]
fn plain_edges_ignore_left_context() {
    let re = crate::Regex::new("[0-9]{2}", Default::default()).unwrap();
    assert_eq!(re.find("x!x"), Ok(None));
    let warm = BUILDS.get();
    assert_eq!(re.find("xx!x"), Ok(None));
    assert_eq!(BUILDS.get(), warm);
    assert_eq!(re.find("α1x23"), Ok(Some(4..6)));
}

#[test]
fn required_prefix_keeps_context_and_folding() {
    let re = crate::Regex::new(r"\<abc[0-9]", Default::default()).unwrap();
    let before = BUILDS.get();
    assert_eq!(re.find_bytes(b"\xffabx"), Ok(None));
    assert_eq!(BUILDS.get(), before);
    for n in 0..17 {
        let mut bytes = vec![b'x'; n + 1];
        bytes.extend_from_slice(b"abc1 abc2");
        assert_eq!(re.is_match_bytes(&bytes[..n + 5]), Ok(false));
        assert_eq!(re.is_match_bytes(&bytes), Ok(true));
        assert_eq!(re.find_bytes(&bytes), Ok(Some(n + 6..n + 10)));
    }
    let folded = crate::Regex::new(
        "k@",
        crate::Options {
            icase: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(folded.find("k`xxxxxxK@"), Ok(Some(8..10)));
    let warm = BUILDS.get();
    assert_eq!(folded.find("K@"), Ok(Some(0..4)));
    let inside = crate::Regex::new(
        "aka",
        crate::Options {
            icase: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(inside.find("......aKa....."), Ok(Some(6..11)));
    assert_eq!(
        folded.find_bytes(b"\xff......\xe2\x84\xaa@"),
        Ok(Some(7..11))
    );
    assert_eq!(BUILDS.get(), warm);
}
