//! Lazy subset construction. A state lists instruction pointers in order
//! of starting position. Transition registers say which earlier start to
//! carry forward. Two paths at the same PC have identical futures without
//! back-references, so the earliest start wins and each PC is visited once.
//! Cache eviction costs at most another closure per input scalar.
use super::{Context, Inst, Prog};
use std::{collections::HashMap, ops::Range, rc::Rc};

struct Edge {
    next: Rc<[u32]>,
    origins: Vec<usize>,
    accept: Option<usize>,
}

fn transition(
    p: &Prog,
    state: &[u32],
    cx: Context,
    seen: &mut [usize],
    stamp: usize,
    edges: (bool, bool),
) -> Edge {
    let mut next = Vec::new();
    let mut origins = Vec::new();
    let mut accept = None;
    let mut stack = Vec::new();
    // The final seed starts a new match here, including at end of text.
    for (origin, seed) in state.iter().copied().chain([0]).enumerate() {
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
                        next.push(pc + 1);
                        origins.push(origin);
                    }
                }
            }
        }
    }
    Edge {
        next: next.into(),
        origins,
        accept,
    }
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
    transitions: HashMap<(Rc<[u32]>, Context), Edge>,
    weight: usize,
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
    let Cache {
        transitions: cache,
        weight,
    } = memo;
    let mut state: Rc<[u32]> = Rc::from([]);
    let mut seen = vec![usize::MAX; p.insts.len()];
    let mut starts = Vec::new();
    let mut next_starts = Vec::new();
    let mut best: Option<Range<usize>> = None;
    let mut pos = from;
    loop {
        let cx = Context::at(text, pos, p.word_edges);
        // Bound both the number and total width of cached subsets.
        if *weight >= 65536 || cache.len() >= 2048 {
            cache.clear();
            *weight = 0;
        }
        let edge = cache.entry((state.clone(), cx)).or_insert_with(|| {
            let edge = transition(p, &state, cx, &mut seen, pos, edges);
            *weight += state.len() + edge.next.len();
            edge
        });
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
        state = edge.next.clone();
        pos += c.width();
    }
    (best, text.len())
}
