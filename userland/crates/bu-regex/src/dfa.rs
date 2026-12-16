//! Lazy subset construction. A state lists instruction pointers in order
//! of starting position. Transition registers say which earlier start to
//! carry forward. Two paths at the same PC have identical futures without
//! back-references, so the earliest start wins and each PC is visited once.
//! Cache eviction costs at most another closure per input scalar.
use super::{Context, Inst, Prog};
use bu_bytes::ByteSlice;
use std::{collections::HashMap, ops::Range, rc::Rc};

// Instructions reached from the same start share a single register.
type State = Rc<[(u32, usize)]>;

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

fn transition(
    p: &Prog,
    state: &[(u32, usize)],
    cx: Context,
    seen: &mut [usize],
    stamp: usize,
    edges: (bool, bool),
) -> (State, Vec<usize>, Option<usize>) {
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
            self.intern(Rc::from([]));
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
        memo.intern(Rc::from([]));
    }
    let mut state = 0;
    let mut starts = Vec::new();
    let mut next_starts = Vec::new();
    let mut best: Option<Range<usize>> = None;
    let mut pos = from;
    loop {
        let cx = Context::at(text, pos, p.word_edges);
        let edge = memo.edge(p, state, cx, edges);
        starts.push(pos);
        if let Some(i) = edge.accept {
            if (!nonempty || starts[i] < pos) && best.as_ref().is_none_or(|m| starts[i] <= m.start)
            {
                best = Some(starts[i]..pos);
            }
        }
        // Before the end assertion, the ordered registers still contain
        // paths which could consume the first character of the next chunk.
        let Some(c) = cx.next else {
            return (best, starts[0]);
        };
        if let Some(m) = &best {
            if edge.origins.first().is_none_or(|&i| starts[i] > m.start) {
                break;
            }
        }
        next_starts.clear();
        next_starts.extend(edge.origins.iter().map(|&i| starts[i]));
        std::mem::swap(&mut starts, &mut next_starts);
        state = edge.next;
        pos += c.width();
    }
    (best, text.len())
}
