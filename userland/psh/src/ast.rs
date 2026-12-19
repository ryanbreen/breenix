//! The parsed form of a script, following POSIX.1-2024 XCU 2.10.
use std::{cell::OnceCell, rc::Rc};

pub type Bytes = Vec<u8>;

#[derive(Debug, Default)]
pub struct Word(pub Vec<Part>);

#[derive(Debug)]
pub enum Part {
    /// Text whose quoting is that of its surroundings.
    Lit(Bytes),
    /// Text from single quotes or a backslash, possibly empty.
    Quoted(Bytes),
    /// A tilde prefix with the user name, which is usually empty.
    Tilde(Bytes),
    Param(Box<Param>),
    Command(Rc<List>),
    Arith(Vec<Part>),
    Double(Vec<Part>),
}

#[derive(Debug)]
pub struct Param {
    pub name: Name,
    pub op: Op,
}

#[derive(Debug)]
pub enum Name {
    Var(Bytes),
    Positional(usize),
    Special(u8),
    /// `BASH_REMATCH` with a subscript, which is an arithmetic expression.
    Element(Vec<Part>),
    /// `BASH_REMATCH` with `@` or `*` as its subscript.
    Elements(u8),
}

#[derive(Debug)]
pub enum Op {
    Value,
    Length,
    /// `-`, `=`, `?`, or `+`. A colon also selects a null value.
    Test {
        colon: bool,
        action: u8,
        word: Word,
    },
    Trim {
        suffix: bool,
        longest: bool,
        pattern: Word,
    },
    /// The text between the braces, reported when it is expanded.
    Bad(Bytes),
}

#[derive(Debug, Default)]
pub struct List(pub Vec<Item>);

impl List {
    /// Whether it is a function definition.
    pub fn defines(&self) -> bool {
        let first = self
            .0
            .first()
            .and_then(|item| item.and_or.first.commands.first());
        first.is_some_and(|command| matches!(command.kind, Kind::Function { .. }))
    }
}

#[derive(Debug)]
pub struct Item {
    pub and_or: AndOr,
    pub background: bool,
    /// The first line of the source, which names a background job.
    pub text: Rc<[u8]>,
}

#[derive(Debug)]
pub struct AndOr {
    pub first: Pipeline,
    /// Each later pipeline, with true after `&&` and false after `||`.
    pub rest: Vec<(bool, Pipeline)>,
}

#[derive(Debug)]
pub struct Pipeline {
    pub bang: bool,
    pub commands: Vec<Command>,
    /// The first line of the source, which names a job.
    pub text: Rc<[u8]>,
}

#[derive(Debug)]
pub struct Command {
    pub line: usize,
    pub kind: Kind,
    pub redirects: Vec<Redirect>,
}

#[derive(Debug)]
pub enum Kind {
    Simple(Simple),
    Brace(List),
    Subshell(List),
    For {
        name: Bytes,
        /// Without words it runs over the positional parameters.
        words: Option<Vec<Word>>,
        body: List,
    },
    Case {
        word: Word,
        arms: Vec<Arm>,
    },
    If {
        arms: Vec<(List, List)>,
        otherwise: Option<List>,
    },
    Loop {
        until: bool,
        condition: List,
        body: List,
    },
    Function {
        name: Bytes,
        body: Rc<Command>,
    },
    Test(Condition),
}

/// What `[[ ... ]]` decides.
#[derive(Debug)]
pub enum Condition {
    Not(Box<Condition>),
    /// The operands of `&&`.
    All(Vec<Condition>),
    /// The operands of `||`.
    Any(Vec<Condition>),
    /// An operator such as `-f`, by its letter. A lone word has `-n`.
    Unary {
        operator: u8,
        word: Word,
    },
    Binary {
        operator: &'static str,
        left: Word,
        right: Word,
    },
}

#[derive(Debug, Default)]
pub struct Simple {
    pub assignments: Vec<Assignment>,
    pub words: Vec<Argument>,
}

#[derive(Debug)]
pub struct Assignment {
    pub name: Bytes,
    pub value: Word,
}

#[derive(Debug)]
pub struct Argument {
    pub word: Word,
    /// An assignment operand of `export` or `readonly`, which is one field.
    pub assignment: bool,
}

#[derive(Debug)]
pub struct Arm {
    pub patterns: Vec<Word>,
    pub body: List,
    /// `;&` continues with the next arm's commands.
    pub fall_through: bool,
}

#[derive(Debug)]
pub struct Redirect {
    pub fd: Option<i32>,
    pub target: Target,
}

impl Redirect {
    /// Whether expanding the target cannot fail or change the shell.
    pub fn is_plain(&self) -> bool {
        fn plain(parts: &[Part]) -> bool {
            parts.iter().all(|part| match part {
                Part::Lit(_) | Part::Quoted(_) | Part::Tilde(_) => true,
                Part::Double(parts) => plain(parts),
                Part::Param(_) | Part::Command(_) | Part::Arith(_) => false,
            })
        }
        match &self.target {
            Target::Read(word)
            | Target::Write { word, .. }
            | Target::Append(word)
            | Target::ReadWrite(word)
            | Target::Duplicate { word, .. } => plain(&word.0),
            Target::Here(body) => body.get().is_none_or(|word| plain(&word.0)),
        }
    }
}

#[derive(Debug)]
pub enum Target {
    Read(Word),
    /// `>` and `>|`.
    Write {
        word: Word,
        clobber: bool,
    },
    Append(Word),
    ReadWrite(Word),
    /// `<&` and `>&`.
    Duplicate {
        word: Word,
        output: bool,
    },
    /// The body follows the next newline, after the redirection is parsed.
    Here(Rc<OnceCell<Word>>),
}
