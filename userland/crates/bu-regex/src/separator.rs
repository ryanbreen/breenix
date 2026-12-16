//! Forward Thompson scan for rightmost separators. At a shared PC the
//! latest start wins, since all continuations from there are identical.
use super::{compile, word, Context, Error, Inst, Options, Prog};
use std::ops::Range;

pub struct Separator {
    prog: Prog,
    live: Vec<(u32, usize)>,
    next: Vec<(u32, usize)>,
    stack: Vec<u32>,
    seen: Vec<usize>,
    stamp: usize,
    prev: Option<char>,
    best: Option<Range<usize>>,
    prefixes: Vec<(usize, Option<Range<usize>>)>,
}

impl Separator {
    /// tac syntax uses escaped groups and alternatives but bare + and ?.
    pub fn new(pattern: &str) -> Result<Self, Error> {
        let prog = compile::parse(
            pattern.as_bytes(),
            Options {
                extended: false,
                ..Options::default()
            },
            true,
        )?;
        if prog.backrefs {
            return Err(Error::Reference);
        }
        Ok(Self {
            seen: vec![0; prog.insts.len()],
            prog,
            live: Vec::new(),
            next: Vec::new(),
            stack: Vec::new(),
            stamp: 0,
            prev: None,
            best: None,
            prefixes: Vec::new(),
        })
    }

    /// Begin a window with the actual character on its left, if any.
    pub fn reset(&mut self, prev: Option<char>) {
        self.prev = prev;
        self.live.clear();
        self.best = None;
        self.prefixes.clear();
    }

    fn advance(&mut self, cx: Context, seed: Option<usize>) -> Option<usize> {
        self.stamp += 1;
        self.next.clear();
        let mut accepted = None;
        for (pc, start) in seed
            .map(|s| (0, s))
            .into_iter()
            .chain(self.live.iter().copied())
        {
            self.stack.push(pc);
            while let Some(i) = self.stack.pop() {
                let slot = &mut self.seen[i as usize];
                if *slot == self.stamp {
                    continue;
                }
                *slot = self.stamp;
                match self.prog.insts[i as usize] {
                    Inst::Split(a, b) => self.stack.extend([a, b]),
                    Inst::Jmp(a) => self.stack.push(a),
                    Inst::Clear(..) | Inst::Save(_) => self.stack.push(i + 1),
                    Inst::Assert(a) => {
                        if cx.holds(a, true, (true, true)) {
                            self.stack.push(i + 1);
                        }
                    }
                    Inst::Match => accepted = Some(start),
                    inst => {
                        if cx.next.is_some_and(|c| self.prog.takes(inst, c)) {
                            self.next.push((i + 1, start));
                        }
                    }
                }
            }
        }
        accepted
    }

    /// Feed one scalar at its byte offset, or None at the search limit.
    /// Outside the window only finish pending matches. Return whether
    /// another scalar could still affect the result.
    pub fn push(&mut self, pos: usize, ch: Option<char>, in_window: bool) -> bool {
        let cx = Context {
            start: self.prev.is_none(),
            after_lf: self.prev == Some('\n'),
            policy: self.prog.word_edges,
            after_invalid: false,
            after_word: self.prev.is_some_and(word),
            next: ch.map(bu_bytes::Unit::Scalar),
        };
        if in_window {
            // Each selected start becomes the next prefix's end. Test
            // assertions there without starting another empty match.
            let mut prefix = self.best.clone();
            if !self.live.is_empty() {
                choose(
                    &mut prefix,
                    self.advance(Context { next: None, ..cx }, None),
                    pos,
                );
            }
            self.prefixes.push((pos, prefix));
        }
        let start = self.advance(cx, in_window.then_some(pos));
        choose(&mut self.best, start, pos);
        std::mem::swap(&mut self.live, &mut self.next);
        self.prev = ch;
        !self.live.is_empty()
    }

    /// Return disjoint matches from right to left, longest at equal starts.
    pub fn pop(&mut self) -> Option<Range<usize>> {
        let found = self.best.take()?;
        while let Some((pos, prefix)) = self.prefixes.pop() {
            if pos == found.start {
                self.best = prefix;
                break;
            }
        }
        Some(found)
    }
}

fn choose(best: &mut Option<Range<usize>>, start: Option<usize>, end: usize) {
    if let Some(s) = start {
        if best.as_ref().is_none_or(|m| s >= m.start) {
            *best = Some(s..end);
        }
    }
}
