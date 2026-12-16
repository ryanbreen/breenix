//! Reverse Thompson search. Each reference can consume any string,
//! including empty and newlines. A reachable PC at a byte boundary means
//! its suffix could match there, independent of earlier capture choices.
use super::{Context, Error, Inst, Prog};
use bu_bytes::{ByteSlice, Unit};
use std::ops::Range;

pub(super) struct Candidates {
    pub starts: Vec<usize>,
    // Longest valid span ending at each viable dot-star exit, descending.
    pub exits: Vec<Option<Vec<Range<usize>>>>,
}

pub(super) fn search(
    p: &Prog,
    text: &[u8],
    from: usize,
    steps: &mut usize,
    edges: (bool, bool),
) -> Result<Candidates, Error> {
    let n = p.insts.len();
    let mut incoming = vec![Vec::new(); n];
    let mut exits = vec![None; n];
    for (pc, &inst) in p.insts.iter().enumerate() {
        match inst {
            Inst::Split(a, b) => {
                incoming[a as usize].push(pc);
                incoming[b as usize].push(pc);
                // Dot reaches every boundary up to the next malformed byte.
                // Index just the viable exits so verification can jump
                // across a long run without expanding it at every start.
                if a as usize == pc + 1
                    && b as usize == pc + 3
                    && matches!(p.insts[pc + 1], Inst::Any)
                    && matches!(p.insts[pc + 2], Inst::Jmp(j) if j as usize == pc)
                {
                    exits[b as usize] = Some(Vec::new());
                }
            }
            Inst::Jmp(a) => incoming[a as usize].push(pc),
            Inst::Match => {}
            _ => incoming[pc + 1].push(pc),
        }
    }

    let mut starts = Vec::new();
    let mut indexed = 0;
    let mut run_start = usize::MAX;
    let mut seen = vec![usize::MAX; n];
    let mut current = Vec::new();
    let mut next = Vec::new();
    let mut pos = text.len();
    loop {
        let prev = text[from..pos].units().next_back();
        current.push(n - 1); // Seed Match at every possible end.
        while let Some(pc) = current.pop() {
            if seen[pc] == pos {
                continue;
            }
            seen[pc] = pos;
            super::capture::charge(steps)?;
            if pc == 0 {
                starts.push(pos);
            }
            if let Some(list) = &mut exits[pc] {
                // A dense index is optional. Fall back to walking this
                // loop normally rather than allocating per PC per byte.
                if indexed == 1 << 20 {
                    exits[pc] = None;
                } else {
                    indexed += 1;
                    // Exits arrive right to left across all PCs, so each
                    // valid run is scanned at most once for its left edge.
                    if pos < run_start {
                        run_start = pos;
                        for unit in text[from..pos].units().rev() {
                            if matches!(unit, Unit::Invalid(_)) {
                                break;
                            }
                            run_start -= unit.width();
                        }
                    }
                    list.push(run_start..pos);
                }
            }
            if matches!(p.insts[pc], Inst::Backref(_)) && prev.is_some() {
                next.push(pc);
            }
            for &src in &incoming[pc] {
                match p.insts[src] {
                    Inst::Split(..)
                    | Inst::Jmp(_)
                    | Inst::Save(_)
                    | Inst::Clear(..)
                    | Inst::Mark(_)
                    | Inst::Backref(_) => current.push(src),
                    Inst::Assert(a) => {
                        if Context::at(text, pos, p.word_edges).holds(a, p.newline, edges) {
                            current.push(src);
                        }
                    }
                    inst => {
                        if prev.is_some_and(|c| p.takes(inst, c)) {
                            next.push(src);
                        }
                    }
                }
            }
        }
        let Some(c) = prev else { break };
        pos -= c.width();
        std::mem::swap(&mut current, &mut next);
    }
    Ok(Candidates { starts, exits })
}
