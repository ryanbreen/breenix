//! UTF-8 pattern matching for grep -P. Syntax follows pcre2pattern and
//! pcre2syntax, with grep's ASCII \d and Unicode word boundaries.
//! Match offsets are bytes. Reuse a compiled pattern across records.
#![forbid(unsafe_code)]
use bu_bytes::ByteSlice;
use std::{fmt, ops::Range};

mod categories;
mod class;
mod parse;
mod run;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Syntax(&'static str),
    InvalidOffset,
    Limit,
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Syntax(s) => s,
            Self::InvalidOffset => "invalid UTF-8 start offset",
            Self::Limit => "backtracking limit exceeded",
        })
    }
}
impl std::error::Error for Error {}

type Result<T> = std::result::Result<T, Error>;
#[derive(Clone, Copy)]
enum Category {
    L,
    N,
    Digit,
    Mark,
    Connector,
    Punct,
}
#[derive(Clone, Copy, Default)]
struct Flags {
    i: bool,
    m: bool,
    s: bool,
    x: bool,
}

type Branches = Vec<Vec<Piece>>;
struct Piece {
    atom: Atom,
    min: usize,
    max: usize,
    lazy: bool,
    memo: Option<usize>,
}
enum Atom {
    Char(class::Set),
    Invalid(u8),
    Newline,
    Anchor(char, bool),
    Reset,
    Ref(usize, bool),
    Group(Branches, Option<usize>),
    Atomic(Branches),
    Look {
        positive: bool,
        branches: Branches,
        behind: Option<Vec<usize>>,
    },
}

/// A compiled pattern. Matching uses a bounded backtracking stack.
pub struct Regex {
    branches: Branches,
    groups: usize,
    // Mandatory literal, case folding, and maximum bytes before it.
    required: Option<(char, bool, usize)>,
}
pub const DEFAULT_LIMIT: usize = 10_000_000;
pub type Captures = Vec<Option<Range<usize>>>;
impl Regex {
    pub fn new(pattern: &str) -> Result<Self> {
        Self::new_bytes(pattern.as_bytes())
    }
    pub fn new_bytes(pattern: &[u8]) -> Result<Self> {
        parse::compile(pattern)
    }
    pub fn group_count(&self) -> usize {
        self.groups
    }
    pub fn find(&self, text: &str) -> Result<Option<Range<usize>>> {
        self.find_bytes(text.as_bytes())
    }
    pub fn find_bytes(&self, text: &[u8]) -> Result<Option<Range<usize>>> {
        self.find_at_bytes(text, 0)
    }
    pub fn find_at(&self, text: &str, offset: usize) -> Result<Option<Range<usize>>> {
        self.find_at_bytes(text.as_bytes(), offset)
    }
    pub fn find_at_bytes(&self, text: &[u8], offset: usize) -> Result<Option<Range<usize>>> {
        self.search_bytes(text, offset, DEFAULT_LIMIT)
    }
    pub fn find_with_limit(&self, text: &str, steps: usize) -> Result<Option<Range<usize>>> {
        self.find_with_limit_bytes(text.as_bytes(), steps)
    }
    pub fn find_with_limit_bytes(&self, text: &[u8], steps: usize) -> Result<Option<Range<usize>>> {
        self.search_bytes(text, 0, steps)
    }
    pub fn search(&self, text: &str, offset: usize, steps: usize) -> Result<Option<Range<usize>>> {
        self.search_bytes(text.as_bytes(), offset, steps)
    }
    pub fn search_bytes(
        &self,
        text: &[u8],
        offset: usize,
        steps: usize,
    ) -> Result<Option<Range<usize>>> {
        Ok(self
            .execute(text, offset, steps)?
            .and_then(|mut v| v[0].take()))
    }
    pub fn is_match(&self, text: &str) -> Result<bool> {
        self.is_match_bytes(text.as_bytes())
    }
    pub fn is_match_bytes(&self, text: &[u8]) -> Result<bool> {
        Ok(self.find_bytes(text)?.is_some())
    }
    pub fn captures(&self, text: &str) -> Result<Option<Captures>> {
        self.captures_bytes(text.as_bytes())
    }
    pub fn captures_bytes(&self, text: &[u8]) -> Result<Option<Captures>> {
        self.captures_at_bytes(text, 0)
    }
    pub fn captures_at(&self, text: &str, offset: usize) -> Result<Option<Captures>> {
        self.captures_at_bytes(text.as_bytes(), offset)
    }
    pub fn captures_at_bytes(&self, text: &[u8], offset: usize) -> Result<Option<Captures>> {
        self.execute(text, offset, DEFAULT_LIMIT)
    }
    fn execute(&self, text: &[u8], offset: usize, steps: usize) -> Result<Option<Captures>> {
        if !text.is_boundary(offset) {
            return Err(Error::InvalidOffset);
        }
        run::search(self, text, offset, steps, (true, true))
    }
    /// The pair indicates whether this UTF-8 chunk includes the record start and end.
    pub fn find_in_chunk(
        &self,
        text: &str,
        offset: usize,
        edges: (bool, bool),
    ) -> Result<Option<Range<usize>>> {
        if !text.is_char_boundary(offset) {
            return Err(Error::InvalidOffset);
        }
        Ok(
            run::search(self, text.as_bytes(), offset, DEFAULT_LIMIT, edges)?
                .and_then(|mut v| v[0].take()),
        )
    }
}
