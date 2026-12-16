use super::{class, Atom, Error, Piece, Regex, Result};
use std::{collections::HashSet, ops::Range};

// The pending work is a linked stack in an arena. A choice keeps a pointer
// to its continuation, not a copy of the entire stack or capture array.
#[derive(Clone, Copy)]
enum Task<'a> {
    Seq(&'a [Piece]),
    Repeat(&'a Piece, usize, usize),
    Take(&'a Piece, usize),
    Close(usize, usize),
}
struct Choice<'a> {
    next: Task<'a>,
    tail: usize,
    len: usize,
    pos: usize,
    mark: usize,
}
#[derive(Default)]
struct Stack<'a> {
    frames: Vec<(Task<'a>, usize)>,
    top: usize,
    choices: Vec<Choice<'a>>,
}
const MAX_SAVED: usize = 500_000;
impl<'a> Stack<'a> {
    fn push(&mut self, task: Task<'a>) {
        self.frames.push((task, self.top));
        self.top = self.frames.len();
    }
    fn pop(&mut self) -> Option<Task<'a>> {
        let i = self.top.checked_sub(1)?;
        let (task, tail) = self.frames[i];
        self.top = tail;
        let kept = self.choices.last().map_or(0, |c| c.len);
        self.frames.truncate(self.top.max(kept));
        Some(task)
    }
    fn save(&mut self, next: Task<'a>, pos: usize, mark: usize) {
        self.choices.push(Choice {
            next,
            tail: self.top,
            len: self.frames.len(),
            pos,
            mark,
        });
    }
}
struct State<'t> {
    text: &'t str,
    edges: (bool, bool),
    origin: usize,
    steps: usize,
    seen: HashSet<(usize, usize)>,
    // Slot zero records the current reported start (\K).
    slots: Vec<Option<Range<usize>>>,
    undo: Vec<(usize, Option<Range<usize>>)>,
}
pub fn search(
    re: &Regex,
    text: &str,
    offset: usize,
    steps: usize,
    edges: (bool, bool),
) -> Result<Option<Range<usize>>> {
    let mut state = State {
        text,
        edges,
        origin: offset,
        steps,
        seen: HashSet::new(),
        slots: vec![None; re.groups + 1],
        undo: Vec::new(),
    };
    let mut stack = Stack::default();
    let mut earliest = offset;
    if let Some((literal, fold, bound)) = re.required {
        let mut chars = text[offset..].char_indices();
        loop {
            let Some((i, c)) = chars.next() else {
                return Ok(None);
            };
            state.tick()?;
            if class::equal(literal, c, fold) {
                earliest += i.saturating_sub(bound);
                while !text.is_char_boundary(earliest) {
                    earliest += 1;
                }
                break;
            }
        }
    }
    let leading = match re.branches.as_slice() {
        [seq] => seq.first(),
        _ => None,
    };
    let mut first = None;
    let mut dot_star = None;
    if let Some(Piece {
        atom: Atom::Char(set),
        min,
        max,
        lazy,
        ..
    }) = leading
    {
        if *min > 0 && (2..usize::MAX).contains(max) {
            return state.counted_prefix(set, *min, *max, *lazy, &re.branches[0][1..]);
        }
        if *min > 0 {
            first = Some(set);
        } else if *max == usize::MAX && !set.inverted {
            if let [class::Part::Kind(k @ ('.' | 'n'))] = set.parts.as_slice() {
                dot_star = Some(*k);
            }
        }
    }
    for start in text[earliest..]
        .char_indices()
        .map(|(i, _)| earliest + i)
        .chain([text.len()])
    {
        // A leading .* already tried the suffix at each reachable
        // position. Without dotall, resume just after each newline.
        if start != offset && dot_star.is_some() {
            if dot_star == Some('.') {
                break;
            }
            state.tick()?;
            if text.as_bytes()[start - 1] != b'\n' {
                continue;
            }
        }
        if let Some(set) = first {
            let Some(c) = text[start..].chars().next() else {
                break;
            };
            if !state.matches(set, c)? {
                continue;
            }
        }
        for branch in &re.branches {
            if let Some(end) = state.run(branch, start, &mut stack)? {
                return Ok(Some(
                    state.slots[0].as_ref().map_or(start, |r| r.start)..end,
                ));
            }
        }
    }
    Ok(None)
}
impl State<'_> {
    // For the first start in a run, try exits in quantifier order. Once
    // the window is full, shifting it one scalar exposes just one new exit.
    // A leading character set cannot capture or reset the match start,
    // so even a suffix with backreferences sees identical state at an
    // already failed exit. A failed run restores its own capture changes.
    fn counted_prefix(
        &mut self,
        set: &class::Set,
        min: usize,
        max: usize,
        lazy: bool,
        tail: &[Piece],
    ) -> Result<Option<Range<usize>>> {
        let mut stack = Stack::default();
        let mut start = self.origin;
        let mut count = 0;
        let mut pos = start;
        loop {
            self.tick()?;
            let next = self.text[pos..].chars().next();
            let matched = match next {
                Some(c) if self.matches(set, c)? => {
                    pos += c.len_utf8();
                    count += 1;
                    true
                }
                _ => false,
            };
            if matched && count > max {
                start += self.text[start..].chars().next().unwrap().len_utf8();
            }
            let try_exit = if matched {
                count >= max || (lazy && count >= min)
            } else {
                !lazy && (min..max).contains(&count)
            };
            if try_exit {
                // Lazy exits were visited as the window grew. Greedy
                // exits below max are due only at the first full window
                // or at the end of a shorter run.
                let mut exit = pos;
                let retries = if !lazy && count <= max {
                    count - min
                } else {
                    0
                };
                for i in 0..=retries {
                    if let Some(end) = self.run(tail, exit, &mut stack)? {
                        return Ok(Some(self.slots[0].as_ref().map_or(start, |r| r.start)..end));
                    }
                    if i < retries {
                        exit -= self.text[..exit].chars().next_back().unwrap().len_utf8();
                    }
                }
            }
            if !matched {
                let Some(c) = next else { return Ok(None) };
                pos += c.len_utf8();
                start = pos;
                count = 0;
            }
        }
    }

    fn matches(&mut self, set: &class::Set, c: char) -> Result<bool> {
        self.steps = self
            .steps
            .checked_sub(set.parts.len())
            .ok_or(Error::Limit)?;
        Ok(set.matches(c))
    }
    fn tick(&mut self) -> Result<()> {
        self.steps = self.steps.checked_sub(1).ok_or(Error::Limit)?;
        Ok(())
    }
    fn set(&mut self, id: usize, span: Range<usize>) {
        self.undo.push((id, self.slots[id].replace(span)));
    }
    fn restore(&mut self, mark: usize) {
        while self.undo.len() > mark {
            let (id, old) = self.undo.pop().unwrap();
            self.slots[id] = old;
        }
    }

    // Only syntactically nested assertions and atomic groups enter another
    // run. Ordinary groups, alternatives and all loop counts are iterative.
    fn run<'a>(
        &mut self,
        seq: &'a [Piece],
        mut pos: usize,
        stack: &mut Stack<'a>,
    ) -> Result<Option<usize>> {
        use Task::*;
        let base = self.undo.len();
        stack.push(Seq(seq));
        while let Some(task) = stack.pop() {
            self.tick()?;
            if stack.frames.len() + stack.choices.len() + self.undo.len() > MAX_SAVED {
                return Err(Error::Limit);
            }
            let failed = match task {
                Seq(seq) => {
                    if let Some((piece, tail)) = seq.split_first() {
                        if !tail.is_empty() {
                            stack.push(Seq(tail))
                        }
                        stack.push(Repeat(piece, 0, pos));
                    }
                    false
                }
                // Once an unbounded loop can exit, its count no longer
                // matters. DFS can revisit this key only after failure:
                // another iteration advances or hits the empty guard.
                Repeat(p, n, prev)
                    if n >= p.min
                        && (n == 0 || prev != pos)
                        && p.memo.is_some_and(|id| self.revisited(id, pos)) =>
                {
                    true
                }
                Repeat(p, n, prev) => {
                    if n < p.min {
                        stack.push(Take(p, n))
                    } else if n < p.max && (n == 0 || prev != pos) {
                        let (first, second) = if p.lazy {
                            (Seq(&[]), Take(p, n))
                        } else {
                            (Take(p, n), Seq(&[]))
                        };
                        stack.save(second, pos, self.undo.len());
                        stack.push(first);
                    }
                    false
                }
                Close(id, start) => {
                    self.set(id, start..pos);
                    false
                }
                Take(p, n) => {
                    if n + 1 < p.max {
                        stack.push(Repeat(p, n + 1, pos))
                    }
                    if let Atom::Group(branches, id) = &p.atom {
                        if let Some(id) = id {
                            stack.push(Close(*id, pos))
                        }
                        for branch in branches[1..].iter().rev() {
                            self.tick()?;
                            stack.save(Seq(branch), pos, self.undo.len());
                        }
                        stack.push(Seq(&branches[0]));
                        false
                    } else if let Some(end) = self.consume(&p.atom, pos)? {
                        pos = end;
                        false
                    } else {
                        true
                    }
                }
            };
            if failed {
                if let Some(c) = stack.choices.pop() {
                    self.restore(c.mark);
                    stack.frames.truncate(c.len);
                    stack.top = c.tail;
                    stack.push(c.next);
                    pos = c.pos;
                } else {
                    // The next unanchored attempt reuses the allocation
                    // but must not inherit this failed branch's suffix.
                    stack.frames.clear();
                    stack.top = 0;
                    self.restore(base);
                    return Ok(None);
                }
            }
        }
        Ok(Some(pos))
    }

    fn revisited(&mut self, id: usize, pos: usize) -> bool {
        if self.seen.len() < MAX_SAVED {
            !self.seen.insert((id, pos))
        } else {
            self.seen.contains(&(id, pos))
        }
    }

    fn consume(&mut self, atom: &Atom, pos: usize) -> Result<Option<usize>> {
        let rest = &self.text[pos..];
        let next = rest.chars().next();
        let prev = || self.text[..pos].chars().next_back();
        let mut end = pos;
        let ok = match atom {
            Atom::Char(set) => {
                let Some(c) = next else { return Ok(None) };
                end += c.len_utf8();
                self.matches(set, c)?
            }
            Atom::Newline => next.is_some_and(|c| {
                end += if rest.starts_with("\r\n") {
                    2
                } else {
                    c.len_utf8()
                };
                class::vertical(c)
            }),
            Atom::Anchor(k, m) => match k {
                'A' => self.edges.0 && pos == 0,
                'G' => pos == self.origin,
                'z' => self.edges.1 && rest.is_empty(),
                '^' => self.edges.0 && pos == 0 || *m && !rest.is_empty() && prev() == Some('\n'),
                '$' | 'Z' => {
                    self.edges.1 && (rest.is_empty() || rest == "\n") || *m && next == Some('\n')
                }
                'b' | 'B' => {
                    (prev().is_some_and(class::word) != next.is_some_and(class::word))
                        == (*k == 'b')
                }
                _ => unreachable!(),
            },
            Atom::Reset => {
                self.set(0, pos..pos);
                true
            }
            Atom::Ref(id, fold) => {
                let Some(span) = self.slots[*id].clone() else {
                    return Ok(None);
                };
                let mut input = rest.chars();
                for c in self.text[span].chars() {
                    self.tick()?;
                    let Some(d) = input.next() else {
                        return Ok(None);
                    };
                    if !class::equal(c, d, *fold) {
                        return Ok(None);
                    }
                    end += d.len_utf8();
                }
                true
            }
            Atom::Atomic(branches) => {
                for branch in branches {
                    if let Some(end) = self.run(branch, pos, &mut Stack::default())? {
                        return Ok(Some(end));
                    }
                }
                false
            }
            Atom::Look {
                positive,
                branches,
                behind,
            } => {
                let mark = self.undo.len();
                'branch: for (i, branch) in branches.iter().enumerate() {
                    self.tick()?;
                    let mut start = pos;
                    if let Some(widths) = behind {
                        for _ in 0..widths[i] {
                            self.tick()?;
                            let Some(c) = self.text[..start].chars().next_back() else {
                                continue 'branch;
                            };
                            start -= c.len_utf8();
                        }
                    }
                    if self.run(branch, start, &mut Stack::default())?.is_some() {
                        if !positive {
                            self.restore(mark)
                        }
                        return Ok(positive.then_some(pos));
                    }
                }
                !positive
            }
            Atom::Group(..) => unreachable!(),
        };
        Ok(ok.then_some(end))
    }
}
