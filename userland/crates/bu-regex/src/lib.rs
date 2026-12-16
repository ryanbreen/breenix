//! Regular expressions for Breenix's UTF-8 locale. Pass one record at a
//! time. NUL is an ordinary scalar, including in the pattern. All spans
//! are byte offsets in the original string, even after case folding.
mod candidates;
mod capture;
mod compile;
mod dfa;
mod separator;
mod union;
pub use separator::Separator;
pub use union::Union;

use bu_locale::Class;
use compile::{Assert, Inst, Item, Prog};
use std::ops::Range;

#[derive(Debug, Clone, Copy)]
pub struct Options {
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

pub struct Regex(Prog);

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
        compile::compile(pattern, options).map(Self)
    }

    pub fn group_count(&self) -> usize {
        self.0.nsub
    }

    pub fn is_match(&self, text: &str) -> Result<bool, Error> {
        Ok(self.find(text)?.is_some())
    }

    pub fn find(&self, text: &str) -> Result<Option<Range<usize>>, Error> {
        self.find_at(text, 0)
    }

    /// Leftmost nonempty separator and earliest start still live at the
    /// buffer boundary (text.len() if none). A match starting at or after
    /// that offset is provisional until more input arrives or EOF is known.
    pub fn separator_at(
        &self,
        text: &str,
        from: usize,
    ) -> Result<(Option<Range<usize>>, usize), Error> {
        if !text.is_char_boundary(from) {
            return Err(Error::Offset);
        }
        if self.0.backrefs || self.0.minimal != 0 {
            return capture::separator(&self.0, text, from);
        }
        Ok(dfa::scan(&self.0, text, from, true, (true, true)))
    }

    /// Skip earlier starts without creating a new anchor or word boundary.
    pub fn find_at(&self, text: &str, from: usize) -> Result<Option<Range<usize>>, Error> {
        self.find_in_chunk(text, from, (true, true))
    }

    /// Search valid UTF-8 within a record. Only real record edges admit anchors.
    /// The pair indicates whether the chunk includes the start and end respectively.
    pub fn find_in_chunk(
        &self,
        text: &str,
        from: usize,
        edges: (bool, bool),
    ) -> Result<Option<Range<usize>>, Error> {
        if !text.is_char_boundary(from) {
            return Err(Error::Offset);
        }
        if !self.0.backrefs && self.0.minimal == 0 {
            return Ok(dfa::find(&self.0, text, from, edges));
        }
        Ok(capture::search(&self.0, text, from, false, edges)?.and_then(|mut v| v[0].take()))
    }

    pub fn captures(&self, text: &str) -> Result<Option<Captures>, Error> {
        self.captures_at(text, 0)
    }

    /// Break equal whole-match ties by subexpression length in group order.
    pub fn captures_at(&self, text: &str, from: usize) -> Result<Option<Captures>, Error> {
        capture::search(&self.0, text, from, false, (true, true))
    }

    /// For sed replacements, prefer the first successful alternative on
    /// a whole-match tie, as observed with GNU sed.
    pub fn gnu_captures_at(&self, text: &str, from: usize) -> Result<Option<Captures>, Error> {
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
    next: Option<char>,
}

impl Context {
    fn at(text: &str, pos: usize) -> Self {
        let prev = text[..pos].chars().next_back();
        Self {
            start: pos == 0,
            after_lf: prev == Some('\n'),
            after_word: prev.is_some_and(word),
            next: text[pos..].chars().next(),
        }
    }

    fn holds(self, a: Assert, newline: bool, edges: (bool, bool)) -> bool {
        let right = self.next.is_some_and(word);
        match a {
            Assert::LineStart => edges.0 && self.start || newline && self.after_lf,
            Assert::LineEnd => edges.1 && self.next.is_none() || newline && self.next == Some('\n'),
            Assert::WordBoundary => self.after_word != right,
            Assert::NotWordBoundary => self.after_word == right,
            Assert::WordStart => !self.after_word && right,
            Assert::WordEnd => self.after_word && !right,
            Assert::TextStart => edges.0 && self.start,
            Assert::TextEnd => edges.1 && self.next.is_none(),
            Assert::AfterNonWord => !self.after_word,
            Assert::BeforeNonWord => !right,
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

    fn takes(&self, inst: Inst, c: char) -> bool {
        match inst {
            Inst::Rune(r) => self.same(r, c),
            Inst::Word(negate) => word(c) != negate,
            Inst::Space(negate) => Class::Space.matches(c) != negate,
            Inst::Any => true,
            Inst::AnyButNewline => c != '\n',
            Inst::Bracket(i) => {
                let b = &self.brackets[i as usize];
                if b.negate && self.newline && c == '\n' {
                    return false;
                }
                let hit = b.items.iter().any(|item| {
                    let test = |ch| match *item {
                        Item::Class(class) => class.matches(ch),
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
