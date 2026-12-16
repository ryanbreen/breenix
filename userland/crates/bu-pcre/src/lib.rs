//! UTF-8 pattern matching for grep -P. Syntax follows pcre2pattern and
//! pcre2syntax, with grep's ASCII \d and Unicode word boundaries.
//! Match offsets are bytes. Reuse a compiled pattern across records.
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
impl Regex {
    pub fn new(pattern: &str) -> Result<Self> {
        parse::compile(pattern)
    }
    pub fn find(&self, text: &str) -> Result<Option<Range<usize>>> {
        self.find_at(text, 0)
    }
    /// Preserve anchors and lookbehind context when resuming a search.
    pub fn find_at(&self, text: &str, offset: usize) -> Result<Option<Range<usize>>> {
        self.search(text, offset, DEFAULT_LIMIT)
    }
    pub fn find_with_limit(&self, text: &str, steps: usize) -> Result<Option<Range<usize>>> {
        self.search(text, 0, steps)
    }
    /// One budget spans all starting positions and nested assertions.
    pub fn search(&self, text: &str, offset: usize, steps: usize) -> Result<Option<Range<usize>>> {
        if !text.is_char_boundary(offset) {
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
        run::search(self, text, offset, DEFAULT_LIMIT, edges)
    }
}
