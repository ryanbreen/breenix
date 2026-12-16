use crate::options::Options;
use bu_bytes::ByteSlice;
use std::ops::Range;

enum Pattern {
    Posix(bu_regex::Union),
    Perl(bu_pcre::Regex),
}

fn diagnostic(e: bu_regex::Error) -> String {
    use bu_regex::Error::*;
    match e {
        Bracket => "Unmatched [, [^, [:, [., or [=",
        Parenthesis => r"Unmatched ( or \(",
        Escape => "Trailing backslash",
        Reference => "Invalid back reference",
        Range => "Invalid range end",
        Class => "Invalid character class name",
        Bounds => "Invalid content of \\{\\}",
        Repetition => "Invalid preceding regular expression",
        _ => return e.to_string(),
    }
    .into()
}

impl Pattern {
    fn find(
        &self,
        bytes: &[u8],
        text: Option<&str>,
        from: usize,
    ) -> Result<Option<Range<usize>>, String> {
        let find = |s: &str, mut pos, edges| {
            // A preceding byte literal can end inside a scalar.
            while !s.is_char_boundary(pos) {
                pos += 1;
            }
            match self {
                Self::Posix(re) => re.find_in_chunk(s, pos, edges).map_err(diagnostic),
                Self::Perl(re) => re.find_in_chunk(s, pos, edges).map_err(|e| e.to_string()),
            }
        };
        if let Some(s) = text {
            return find(s, from, (true, true));
        }
        if let Self::Posix(re) = self {
            let mut from = from;
            while !bytes.is_boundary(from) {
                from += 1;
            }
            return re.find_at_bytes(bytes, from).map_err(diagnostic);
        }
        let mut base = 0;
        // Keep the original chunk start for anchors and lookbehind.
        for chunk in bytes.utf8_chunks() {
            let s = chunk.valid();
            let end = base + s.len();
            if end >= from {
                let edges = (base == 0, end == bytes.len());
                let pos = from.saturating_sub(base);
                let hit = find(s, pos, edges)?;
                if let Some(r) = hit {
                    return Ok(Some(base + r.start..base + r.end));
                }
            }
            base = end + chunk.invalid().len();
        }
        Ok(None)
    }
}

pub struct Search {
    literals: crate::literals::Trie,
    regex: Vec<Pattern>,
    unfiltered: bool,
    word: bool,
    exact: bool,
}

fn word(c: char) -> bool {
    c == '_' || bu_locale::Class::Alnum.matches(c)
}

pub(super) fn starts_word(s: &[u8]) -> bool {
    bu_locale::units(&s[..s.len().min(4)])
        .next()
        .is_some_and(|(c, _)| word(c))
}
pub(super) fn ends_word(s: &[u8]) -> bool {
    bu_locale::units(&s[s.len().saturating_sub(4)..])
        .last()
        .is_some_and(|(c, _)| word(c))
}
fn advance(s: &[u8], pos: usize) -> Option<usize> {
    bu_locale::units(&s[pos..s.len().min(pos + 4)])
        .next()
        .map(|(_, b)| pos + b.len())
}

impl Search {
    pub fn new(o: &Options) -> Result<Self, String> {
        if o.mode == 'P' && o.patterns.len() > 1 {
            return Err("the -P option only supports a single pattern".into());
        }
        let mut literals = crate::literals::Trie::new(o.fold);
        let mut regex = Vec::new();
        let mut unfiltered = false;
        let mut arms = Vec::new();
        for raw in &o.patterns {
            if o.mode == 'F'
                || (o.mode != 'P' && !raw.iter().any(|b| br"\.^$[](){}*+?|".contains(b)))
            {
                literals.insert(raw, false);
                continue;
            }
            let p = std::str::from_utf8(raw).map_err(|_| "invalid UTF-8 in regular expression")?;
            if o.mode == 'P' {
                let mut expr = if o.exact {
                    format!(r"\A(?:{p})\z")
                } else if o.word {
                    format!(r"(?<!\w)(?:{p})(?!\w)")
                } else {
                    p.to_owned()
                };
                if o.fold {
                    expr.insert_str(0, "(?i)")
                }
                regex.push(Pattern::Perl(
                    bu_pcre::Regex::new(&expr).map_err(|e| e.to_string())?,
                ));
                unfiltered = true;
                continue;
            }
            let arm = bu_regex::Regex::new(
                p,
                bu_regex::Options {
                    extended: o.mode == 'E',
                    word_edges: bu_regex::WordEdges::Grep,
                    icase: o.fold,
                    ..Default::default()
                },
            )
            .map_err(diagnostic)?;
            let (key, literal) = arm.literal_prefix();
            if literal || !key.is_empty() {
                literals.insert(key.as_bytes(), !literal);
            } else {
                unfiltered = true;
            }
            if arm.has_backrefs() {
                // Keep the backtracking budget local to this pattern. A
                // singleton union applies the same -w/-x assertions.
                regex.push(Pattern::Posix(
                    bu_regex::Regex::union(vec![arm], o.word, o.exact).map_err(diagnostic)?,
                ));
            } else if !literal {
                arms.push(arm);
            }
        }
        literals.finish();
        if !arms.is_empty() {
            regex.push(Pattern::Posix(
                bu_regex::Regex::union(arms, o.word, o.exact).map_err(diagnostic)?,
            ));
        }
        Ok(Self {
            literals,
            regex,
            unfiltered,
            word: o.word && !o.exact,
            exact: o.exact,
        })
    }

    fn next(
        &self,
        s: &[u8],
        text: Option<&str>,
        pos: usize,
        ascii: bool,
    ) -> Result<Option<Range<usize>>, String> {
        let (literal, prefix) = self.literals.find(s, pos, self.word, self.exact, ascii);
        let from = if self.unfiltered { Some(pos) } else { prefix };
        let Some(from) = from else {
            return Ok(literal);
        };
        if literal.as_ref().is_some_and(|r| r.start < from) {
            return Ok(literal);
        }
        let mut best = literal;
        for re in &self.regex {
            let hit = re.find(s, text, from)?;
            best = best
                .into_iter()
                .chain(hit)
                .max_by_key(|r| (std::cmp::Reverse(r.start), r.end));
        }
        Ok(best)
    }

    // An empty vector inside Some can represent a
    // zero-width match. It counts but emits no -o row.
    pub fn spans(&self, bytes: &[u8], all: bool) -> Result<Option<Vec<Range<usize>>>, String> {
        let mut spans = None;
        let mut pos = 0;
        let text = std::str::from_utf8(bytes).ok();
        let ascii = bytes.is_ascii();
        while let Some(r) = self.next(bytes, text, pos, ascii)? {
            let hits = spans.get_or_insert_with(Vec::new);
            if !all {
                break;
            }
            if !r.is_empty() {
                pos = r.end;
                hits.push(r);
            } else if let Some(next) = advance(bytes, r.end) {
                pos = next;
            } else {
                break;
            }
        }
        Ok(spans)
    }
}
