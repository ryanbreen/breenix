//! Regular expressions for Breenix's UTF-8 locale. Pass one record at a
//! time. NUL is an ordinary scalar, including in the pattern. All spans
//! are byte offsets in the original string, even after case folding.
#![forbid(unsafe_code)]
mod ascii;
mod candidates;
mod capture;
mod compile;
mod dfa;
mod prefix;
mod separator;
mod union;
pub use separator::Separator;
pub use union::Union;

use bu_bytes::{ByteSlice, Unit};
use bu_locale::Class;
use compile::{Assert, Inst, Item, Prog};
use std::{ops::Range, sync::Mutex};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WordEdges {
    /// Malformed bytes count as their Latin-1 letters for assertions only.
    Sed,
    /// Malformed bytes separate words.
    Gawk,
    /// Each byte is projected to a scalar, but only ASCII forms words.
    GawkBytes,
    /// Like sed for explicit assertions, like gawk for -w.
    Grep,
}

#[derive(Debug, Clone, Copy)]
pub struct Options {
    pub word_edges: WordEdges,
    /// Fold malformed Latin-1 byte literals against other malformed bytes.
    pub latin1_icase: bool,
    /// ERE when true, BRE otherwise. Both recognize GNU escapes.
    pub extended: bool,
    pub icase: bool,
    /// REG_NEWLINE: line anchors also see internal line breaks, and
    /// dot and negated brackets exclude them. Text anchors never move.
    pub newline: bool,
    /// Reject malformed ERE intervals as GNU sed does. Default to grep.
    pub sed: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            extended: true,
            word_edges: WordEdges::Grep,
            latin1_icase: false,
            icase: false,
            newline: false,
            sed: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Pattern,
    Parenthesis,
    Escape,
    Reference,
    Repetition,
    Brace,
    Bounds,
    Bracket,
    Class,
    Collation,
    Range,
    Offset,
    Limit,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Pattern => "invalid expression",
            Self::Parenthesis => "unmatched parenthesis",
            Self::Escape => "unfinished escape",
            Self::Reference => "invalid back-reference",
            Self::Repetition => "invalid repetition",
            Self::Brace => "unclosed interval",
            Self::Bounds => "invalid repetition bounds",
            Self::Bracket => "unclosed bracket expression",
            Self::Class => "unknown character class",
            Self::Collation => "invalid collating element",
            Self::Range => "invalid bracket range",
            Self::Offset => "search offset outside text or inside a character",
            Self::Limit => "regular expression resource limit exceeded",
        })
    }
}
impl std::error::Error for Error {}

/// Group zero spans the match. An absent group differs from an empty one.
pub type Captures = Vec<Option<Range<usize>>>;

pub struct Regex(Prog, Box<Search>);

struct Search {
    cache: Mutex<dfa::Cache>,
    prefix: Option<prefix::Prefix>,
    ascii: Option<ascii::Scan>,
}

#[test]
fn separator_retains_only_live_prefixes() {
    for (pattern, text, live) in [
        ("^$", "abc", 3),
        ("Z+", "éé", 4),
        ("abcde|b", "éabc", 2),
        (r"(ab)\1", "éaba", 2),
        ("a*", "xyzaa", 3),
    ] {
        let re = Regex::new(pattern, Options::default()).unwrap();
        assert_eq!(re.separator_at(text, 0).unwrap().1, live, "{pattern}");
    }
}

impl Regex {
    pub fn new(pattern: &str, options: Options) -> Result<Self, Error> {
        Self::new_bytes(pattern.as_bytes(), options)
    }
    pub fn new_bytes(pattern: &[u8], options: Options) -> Result<Self, Error> {
        compile::parse(pattern, options, false).map(Self::from_prog)
    }

    fn from_prog(p: Prog) -> Self {
        let prefix = prefix::Prefix::new(&p);
        let ascii = ascii::Scan::new(&p);
        Self(
            p,
            Box::new(Search {
                cache: Mutex::default(),
                prefix,
                ascii,
            }),
        )
    }

    // Record edges affect anchor transitions. Only whole records share
    // this cache. Concurrent searches can still run independently.
    fn scan_record(
        &self,
        text: &[u8],
        from: usize,
        nonempty: bool,
    ) -> (Option<Range<usize>>, usize) {
        match self.1.cache.try_lock() {
            Ok(mut cache) => dfa::cached(&self.0, text, from, nonempty, (true, true), &mut cache),
            Err(_) => dfa::scan(&self.0, text, from, nonempty, (true, true)),
        }
    }

    pub fn group_count(&self) -> usize {
        self.0.nsub
    }

    pub fn is_match(&self, text: &str) -> Result<bool, Error> {
        self.is_match_bytes(text.as_bytes())
    }
    pub fn is_match_bytes(&self, text: &[u8]) -> Result<bool, Error> {
        if let Some(scan) = &self.1.ascii {
            return Ok(scan.find(text).is_some());
        }
        if !self.0.backrefs && self.0.minimal == 0 {
            if let Some(prefix) = &self.1.prefix {
                let Some(hit) = prefix.find(text, self.0.icase) else {
                    return Ok(false);
                };
                return Ok(prefix.complete || self.scan_record(text, hit.start, false).0.is_some());
            }
        }
        Ok(self.find_bytes(text)?.is_some())
    }

    pub fn find(&self, text: &str) -> Result<Option<Range<usize>>, Error> {
        self.find_bytes(text.as_bytes())
    }
    pub fn find_bytes(&self, text: &[u8]) -> Result<Option<Range<usize>>, Error> {
        self.find_at_bytes(text, 0)
    }

    /// Leftmost nonempty separator and earliest start still live at the
    /// buffer boundary (text.len() if none). A match starting at or after
    /// that offset is provisional until more input arrives or EOF is known.
    pub fn separator_at(
        &self,
        text: &str,
        from: usize,
    ) -> Result<(Option<Range<usize>>, usize), Error> {
        self.separator_at_bytes(text.as_bytes(), from)
    }

    /// As in separator_at, with byte offsets and malformed units preserved.
    pub fn separator_at_bytes(
        &self,
        text: &[u8],
        from: usize,
    ) -> Result<(Option<Range<usize>>, usize), Error> {
        if !text.is_boundary(from) {
            return Err(Error::Offset);
        }
        if self.0.backrefs || self.0.minimal != 0 {
            return capture::separator(&self.0, text, from);
        }
        Ok(self.scan_record(text, from, true))
    }

    /// Skip earlier starts without creating a new anchor or word boundary.
    pub fn find_at(&self, text: &str, from: usize) -> Result<Option<Range<usize>>, Error> {
        self.find_at_bytes(text.as_bytes(), from)
    }
    pub fn find_at_bytes(&self, text: &[u8], from: usize) -> Result<Option<Range<usize>>, Error> {
        self.find_chunk_bytes(text, from, (true, true))
    }
    /// Search valid UTF-8 within a record. Only real record edges admit anchors.
    /// The pair indicates whether the chunk includes the start and end respectively.
    pub fn find_in_chunk(
        &self,
        text: &str,
        from: usize,
        edges: (bool, bool),
    ) -> Result<Option<Range<usize>>, Error> {
        self.find_chunk_bytes(text.as_bytes(), from, edges)
    }
    fn find_chunk_bytes(
        &self,
        text: &[u8],
        from: usize,
        edges: (bool, bool),
    ) -> Result<Option<Range<usize>>, Error> {
        if from != 0 && !text.is_boundary(from) {
            return Err(Error::Offset);
        }
        if !self.0.backrefs && self.0.minimal == 0 {
            if let Some(scan) = &self.1.ascii {
                return Ok(scan
                    .find(&text[from..])
                    .map(|m| from + m.start..from + m.end));
            }
            // Keep the original text for assertions.
            let mut from = from;
            if let Some(prefix) = &self.1.prefix {
                let Some(hit) = prefix.find(&text[from..], self.0.icase) else {
                    return Ok(None);
                };
                if prefix.complete {
                    return Ok(Some(from + hit.start..from + hit.end));
                }
                from += hit.start;
            }
            if edges == (true, true) {
                return Ok(self.scan_record(text, from, false).0);
            }
            return Ok(dfa::find(&self.0, text, from, edges));
        }
        Ok(capture::search(&self.0, text, from, false, edges)?.and_then(|mut v| v[0].take()))
    }

    pub fn captures(&self, text: &str) -> Result<Option<Captures>, Error> {
        self.captures_bytes(text.as_bytes())
    }
    pub fn captures_bytes(&self, text: &[u8]) -> Result<Option<Captures>, Error> {
        self.captures_at_bytes(text, 0)
    }

    /// Break equal whole-match ties by subexpression length in group order.
    pub fn captures_at(&self, text: &str, from: usize) -> Result<Option<Captures>, Error> {
        self.captures_at_bytes(text.as_bytes(), from)
    }
    pub fn captures_at_bytes(&self, text: &[u8], from: usize) -> Result<Option<Captures>, Error> {
        capture::search(&self.0, text, from, false, (true, true))
    }

    /// For sed replacements, prefer the first successful alternative on
    /// a whole-match tie, as observed with GNU sed.
    pub fn gnu_captures_at(&self, text: &str, from: usize) -> Result<Option<Captures>, Error> {
        self.gnu_captures_at_bytes(text.as_bytes(), from)
    }
    pub fn gnu_captures_at_bytes(
        &self,
        text: &[u8],
        from: usize,
    ) -> Result<Option<Captures>, Error> {
        capture::search(&self.0, text, from, true, (true, true))
    }
}

fn word(c: char) -> bool {
    c == '_' || Class::Alnum.matches(c)
}

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
struct Context {
    start: bool,
    after_lf: bool,
    after_word: bool,
    after_invalid: bool,
    policy: WordEdges,
    next: Option<Unit>,
}

impl WordEdges {
    fn boundary_word(self, unit: Unit) -> bool {
        match unit {
            Unit::Scalar(c) => (self != Self::GawkBytes || c.is_ascii()) && word(c),
            Unit::Invalid(b) => matches!(self, Self::Sed | Self::Grep) && word(char::from(b)),
        }
    }
}

impl Context {
    fn at(text: &[u8], pos: usize, policy: WordEdges) -> Self {
        let prev = text[..pos].units().next_back();
        Self {
            start: pos == 0,
            after_lf: prev == Some(Unit::Scalar('\n')),
            policy,
            after_invalid: matches!(prev, Some(Unit::Invalid(_))),
            after_word: prev.is_some_and(|u| policy.boundary_word(u)),
            next: text[pos..].units().next(),
        }
    }

    fn holds(self, a: Assert, newline: bool, edges: (bool, bool)) -> bool {
        let right = self.next.is_some_and(|u| self.policy.boundary_word(u));
        match a {
            Assert::LineStart => edges.0 && self.start || newline && self.after_lf,
            Assert::LineEnd => {
                edges.1 && self.next.is_none() || newline && self.next == Some(Unit::Scalar('\n'))
            }
            Assert::WordBoundary => self.after_word != right,
            Assert::NotWordBoundary => self.after_word == right,
            Assert::WordStart => !self.after_word && right,
            Assert::WordEnd => self.after_word && !right,
            Assert::TextStart => edges.0 && self.start,
            Assert::TextEnd => edges.1 && self.next.is_none(),
            Assert::AfterNonWord => {
                !self.after_word || self.policy == WordEdges::Grep && self.after_invalid
            }
            Assert::BeforeNonWord => {
                !right
                    || self.policy == WordEdges::Grep && matches!(self.next, Some(Unit::Invalid(_)))
            }
        }
    }
}

// Keep one input scalar per transition. Expanding mappings such as ß
// to two letters would change both dot width and back-reference lengths.
fn single(mut chars: impl Iterator<Item = char>, original: char) -> char {
    let first = chars.next().unwrap_or(original);
    if chars.next().is_some() {
        original
    } else {
        first
    }
}

/// One-scalar case mapping used by case-insensitive literal transitions.
pub fn fold(c: char) -> char {
    if c.is_ascii() {
        return c.to_ascii_lowercase();
    }
    let lower = single(c.to_lowercase(), c);
    let upper = single(lower.to_uppercase(), lower);
    single(upper.to_lowercase(), lower)
}

impl Prog {
    fn same(&self, a: char, b: char) -> bool {
        a == b || self.icase && fold(a) == fold(b)
    }

    fn takes(&self, inst: Inst, unit: Unit) -> bool {
        let c = match unit {
            Unit::Scalar(c) => c,
            Unit::Invalid(b) => {
                return matches!(inst, Inst::Rune(Unit::Invalid(a))
                if a == b || self.latin1_icase && self.same(a.into(), b.into()))
            }
        };
        match inst {
            Inst::Rune(r) => r.scalar().is_some_and(|a| self.same(a, c)),
            Inst::Word(negate) => self.word_edges.boundary_word(unit) != negate,
            Inst::Space(negate) => {
                let space = (self.word_edges != WordEdges::GawkBytes || c.is_ascii())
                    && Class::Space.matches(c);
                space != negate
            }
            Inst::Any => true,
            Inst::AnyButNewline => c != '\n',
            Inst::Bracket(i) => {
                let b = &self.brackets[i as usize];
                if b.negate && self.newline && c == '\n' {
                    return false;
                }
                let hit = b.items.iter().any(|item| {
                    let test = |ch: char| match *item {
                        Item::Invalid(_) => false,
                        Item::Class(class) => {
                            (self.word_edges != WordEdges::GawkBytes || ch.is_ascii())
                                && class.matches(ch)
                        }
                        Item::Scalar(s) | Item::Equivalent(s) => self.same(s, ch),
                        // bu-locale collation is scalar order.
                        Item::Range(lo, hi) => (lo..=hi).contains(&ch),
                    };
                    test(c) || self.icase && (test(fold(c)) || test(single(c.to_uppercase(), c)))
                });
                hit != b.negate
            }
            _ => false,
        }
    }
}

/// Translate locate and updatedb patterns to basic regex syntax. Grouping and alternation use
/// BRE escapes, but + and ? repeat unless quoted or in a bracket set.
pub fn emacs(pattern: &[u8]) -> Vec<u8> {
    let mut result = Vec::new();
    let mut input = pattern.iter().copied();
    let mut set = false;
    while let Some(c) = input.next() {
        if !set && c == b'\\' {
            if let Some(next) = input.next() {
                if !matches!(next, b'+' | b'?') {
                    result.push(c)
                }
                result.push(next);
                continue;
            }
        }
        match c {
            b'[' => set = true,
            b']' => set = false,
            b'+' | b'?' if !set => result.push(b'\\'),
            _ => (),
        }
        result.push(c)
    }
    result
}
