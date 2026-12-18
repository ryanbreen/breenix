use super::{compile, dfa, Assert, Error, Inst, Regex};
use std::ops::Range;

/// One search program and a bounded transition cache for whole records.
pub struct Union {
    regex: Regex,
}

impl Union {
    /// Whether searching a block of LF-terminated lines gives the same
    /// nonempty matches as searching each line separately.
    pub fn can_scan_lines(&self) -> bool {
        let p = &self.regex.0;
        !p.fragments
            && !p.backrefs
            && p.minimal == 0
            && p.insts.iter().all(|&inst| match inst {
                // LF is a non-word neighbor on either side. Both tests
                // also hold on empty input, so the nullable check suffices.
                Inst::Assert(a) => matches!(a, Assert::AfterNonWord | Assert::BeforeNonWord),
                _ => !p.takes(inst, bu_bytes::Unit::Scalar('\n')),
            })
            && self.regex.is_match_bytes(b"") == Ok(false)
    }

    /// Search the original record so assertions can inspect malformed neighbors.
    pub fn find_at_bytes(&self, text: &[u8], from: usize) -> Result<Option<Range<usize>>, Error> {
        let p = &self.regex.0;
        if from > text.len() {
            return Err(Error::Offset);
        }
        if p.fragments {
            if p.backrefs {
                return Ok(super::capture::search(p, text, from, false, (true, true))?
                    .and_then(|mut slots| slots[0].take()));
            }
            return Ok(dfa::fragments(p, text, from));
        }
        self.regex.find_at_bytes(text, from)
    }

    pub fn find_in_chunk(
        &self,
        text: &str,
        from: usize,
        edges: (bool, bool),
    ) -> Result<Option<Range<usize>>, Error> {
        if edges != (true, true) {
            return self.regex.find_in_chunk(text, from, edges);
        }
        self.find_at_bytes(text.as_bytes(), from)
    }
}

impl Regex {
    pub fn has_backrefs(&self) -> bool {
        self.0.backrefs
    }

    /// Mandatory initial run of literals, and whether it is the entire language.
    /// Stop at the first branch, even if both arms might share more text.
    pub fn literal_prefix(&self) -> (String, bool) {
        let mut prefix = String::new();
        let mut literal = true;
        for inst in &self.0.insts {
            match inst {
                Inst::Save(_) | Inst::Clear(..) => {}
                Inst::Assert(_) => literal = false,
                Inst::Rune(bu_bytes::Unit::Scalar(c)) => prefix.push(*c),
                Inst::Match => return (prefix, literal),
                _ => break,
            }
        }
        (prefix, false)
    }

    /// Combine separately parsed alternatives for a leftmost-longest search.
    /// Capture slots are local to an arm (including backreference numbers).
    /// Save/restore on Split isolates them, so storage is the maximum, not sum.
    pub fn union(parts: Vec<Self>, word: bool, exact: bool) -> Result<Union, Error> {
        let first = parts.first().ok_or(Error::Pattern)?;
        let mut p = compile::parse(
            b"",
            super::Options {
                icase: first.0.icase,
                word_edges: first.0.word_edges,
                latin1_icase: first.0.latin1_icase,
                newline: first.0.newline,
                ..Default::default()
            },
            false,
        )?;
        p.insts.clear();
        let bounds = if exact {
            Some((Assert::TextStart, Assert::TextEnd))
        } else if word {
            Some((Assert::AfterNonWord, Assert::BeforeNonWord))
        } else {
            None
        };
        if let Some((start, _)) = bounds {
            p.insts.push(Inst::Assert(start));
        }
        let mut exits = Vec::new();
        let count = parts.len();
        for (i, Regex(mut arm, _)) in parts.into_iter().enumerate() {
            if arm.word_edges != p.word_edges
                || arm.latin1_icase != p.latin1_icase
                || arm.icase != p.icase
                || arm.newline != p.newline
            {
                return Err(Error::Pattern);
            }
            if p.insts.len() + arm.insts.len() + 3 > u32::MAX as usize {
                return Err(Error::Limit);
            }
            let pc = p.insts.len() as u32;
            if i + 1 < count {
                p.insts
                    .push(Inst::Split(pc + 1, pc + 1 + arm.insts.len() as u32));
            }
            let offset = p.insts.len() as u32;
            for inst in &mut arm.insts {
                if p.word_edges == super::WordEdges::Grep
                    && matches!(inst, Inst::Rune(bu_bytes::Unit::Invalid(_)))
                {
                    p.fragments = true;
                }
                compile::targets(inst, |j| j + offset);
                if let Inst::Bracket(index) = inst {
                    *index += p.brackets.len() as u32;
                }
            }
            p.brackets.append(&mut arm.brackets);
            p.backrefs |= arm.backrefs;
            p.nsub = p.nsub.max(arm.nsub);
            p.minimal = p.minimal.max(arm.minimal);
            p.insts.append(&mut arm.insts);
            exits.push(p.insts.len() - 1);
        }
        // Both the DFA and the reverse candidate search need a single Match.
        for exit in exits {
            p.insts[exit] = Inst::Jmp(p.insts.len() as u32);
        }
        if let Some((_, end)) = bounds {
            p.insts.push(Inst::Assert(end));
        }
        p.insts.push(Inst::Match);
        Ok(Union {
            regex: Self::from_prog(p),
        })
    }
}
