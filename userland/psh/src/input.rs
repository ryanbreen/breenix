//! Script text, read one line at a time so that a command runs before the
//! shell reads the next one.
use crate::ast::Bytes;
use std::{
    collections::{HashMap, VecDeque},
    io,
};

/// What the parser needs from the shell.
pub trait Host {
    fn alias(&self, name: &[u8]) -> Option<Bytes>;
    /// Read the next line of standard input. `first` is false inside a
    /// command, for the secondary prompt. An editor can give several lines.
    fn read_line(&mut self, first: bool) -> io::Result<Option<Bytes>>;
    /// Read the next line of the script file that is running.
    fn read_script(&mut self) -> io::Result<Option<Bytes>>;
    /// Show each line of input for `set -v`.
    fn line_read(&mut self, line: &[u8]);
    /// Whether these lines are one command of the history.
    fn is_saved(&self, lines: &[u8]) -> bool;
    fn warn(&mut self, line: usize, message: &[u8]);
    /// Whether another level of nesting fits on the stack.
    fn deep(&self) -> bool;
}

enum Source {
    Text {
        data: Bytes,
        next: usize,
    },
    /// Text that is not lines, as a prompt.
    Fragment(Option<Bytes>),
    Stdin,
    Script,
}

/// An alias whose replacement the parser is still reading.
#[derive(Clone)]
struct Active {
    name: Bytes,
    end: usize,
}

/// A place to read again from.
pub struct Mark {
    pos: usize,
    line: usize,
    aliases: Vec<Active>,
    next_alias: Option<usize>,
    /// The length of `splices` then.
    splices: usize,
}

/// A replacement in the text, to undo.
struct Splice {
    at: usize,
    len: usize,
    old: Bytes,
}

pub struct Input {
    source: Source,
    buf: Bytes,
    pub pos: usize,
    pub line: usize,
    eof: bool,
    /// Why the input ended, if that was not its end.
    pub failed: Option<io::Error>,
    /// Whether a command from here has run or failed, and so set the status.
    pub ran: bool,
    /// Text that the shell has shown for `set -v` already.
    seen: bool,
    /// Commands from `fc`, which go in the history like typed ones.
    pub again: bool,
    /// The commands of several lines that this text had before an edit.
    saved: Vec<Bytes>,
    /// Lines that came with the last one, which the parser has not read. In
    /// text from `fc` they are the rest of a saved command.
    ahead: VecDeque<Bytes>,
    /// Whether the command that is being read starts with a saved one. It is
    /// one command again or an error, since the rest of its lines can be the
    /// text of a here-document.
    whole: bool,
    /// The lines of the command that is being read, for the history. An alias
    /// can make several commands of them.
    pub entry: Bytes,
    aliases: Vec<Active>,
    /// Where an alias value ending in a blank ends. The word there can be an
    /// alias too.
    next_alias: Option<usize>,
    /// Marks that can still be returned to, and the replacements since the
    /// first of them.
    marks: usize,
    splices: Vec<Splice>,
    /// How much text this command has taken from the source.
    taken: usize,
    /// Whether each `$((` of this command, by its place in the source, starts
    /// an arithmetic expansion.
    pub arithmetic: HashMap<usize, bool>,
}

impl Input {
    fn new(source: Source, line: usize) -> Self {
        Self {
            source,
            buf: Vec::new(),
            pos: 0,
            line,
            eof: false,
            failed: None,
            ran: false,
            seen: false,
            again: false,
            saved: Vec::new(),
            ahead: VecDeque::new(),
            whole: false,
            entry: Vec::new(),
            aliases: Vec::new(),
            next_alias: None,
            marks: 0,
            splices: Vec::new(),
            taken: 0,
            arithmetic: HashMap::new(),
        }
    }
    pub fn text(data: Bytes, line: usize) -> Self {
        Self::new(Source::Text { data, next: 0 }, line)
    }
    /// Part of other input, such as a here-document.
    pub fn inner(data: Bytes, line: usize) -> Self {
        Self {
            seen: true,
            ..Self::text(data, line)
        }
    }
    /// Commands from the history, for `fc`. Each of `saved` is one command
    /// where it still stands in the text.
    pub fn again(data: Bytes, saved: Vec<Bytes>) -> Self {
        Self {
            again: true,
            saved,
            ..Self::text(data, 1)
        }
    }
    pub fn fragment(data: Bytes, line: usize) -> Self {
        Self::new(Source::Fragment(Some(data)), line)
    }
    pub fn stdin() -> Self {
        Self::new(Source::Stdin, 1)
    }
    pub fn script() -> Self {
        Self::new(Source::Script, 1)
    }
    pub fn is_stdin(&self) -> bool {
        matches!(self.source, Source::Stdin)
    }

    /// Forget the previous command's text.
    pub fn start_command(&mut self) {
        self.buf.drain(..self.pos);
        self.pos = 0;
        if self.buf.is_empty() {
            self.entry.clear();
            self.whole = false;
        }
        self.aliases.clear();
        self.next_alias = None;
        self.taken = self.buf.len();
        self.arithmetic.clear();
    }

    /// Remember this place. `keep` or `rewind` must follow.
    pub fn mark(&mut self) -> Mark {
        self.marks += 1;
        Mark {
            pos: self.pos,
            line: self.line,
            aliases: self.aliases.clone(),
            next_alias: self.next_alias,
            splices: self.splices.len(),
        }
    }

    /// Go on from here, so the mark is not needed.
    pub fn keep(&mut self, _: Mark) {
        self.marks -= 1;
        if self.marks == 0 {
            self.splices.clear();
        }
    }

    /// Go back to a mark, with the text as it was there.
    pub fn rewind(&mut self, mark: Mark) {
        for splice in self.splices.drain(mark.splices..).rev() {
            let end = splice.at + splice.len;
            self.buf.splice(splice.at..end, splice.old);
        }
        self.pos = mark.pos;
        self.line = mark.line;
        self.aliases.clone_from(&mark.aliases);
        self.next_alias = mark.next_alias;
        self.keep(mark);
    }

    /// Where this is in the source, which an alias has no place in.
    pub fn place(&self) -> Option<usize> {
        let aliased = self.aliases.iter().any(|alias| alias.end > self.pos);
        (!aliased).then(|| self.taken - (self.buf.len() - self.pos))
    }

    /// Whether the text read so far is the last.
    pub fn ended(&self) -> bool {
        self.pos == self.buf.len()
            && match &self.source {
                Source::Text { data, next } => *next == data.len(),
                Source::Fragment(_) | Source::Stdin | Source::Script => self.eof,
            }
    }

    /// Whether the next command starts with a line of its own, and not in the
    /// rest of an alias.
    pub fn at_line(&self) -> bool {
        self.pos == self.buf.len()
    }

    /// Whether the command that was read ends inside a saved one.
    pub fn is_split(&self) -> bool {
        let saved = self.again || self.whole;
        saved && self.at_line() && !self.ahead.is_empty()
    }

    /// Drop the rest of the current line after an error, and the lines that
    /// came with it.
    pub fn discard_line(&mut self) {
        self.pos = self.buf.len();
        self.entry.extend(self.ahead.drain(..).flatten());
    }

    /// Go on after a signal interrupted a command that was being read.
    pub fn resume(&mut self) {
        self.failed = None;
        self.eof = false;
        self.discard_line();
    }

    /// The next line of the source.
    fn next_line(&mut self, host: &mut dyn Host) -> io::Result<Option<Bytes>> {
        if let Some(line) = self.ahead.pop_front() {
            return Ok(Some(line));
        }
        let starts = self.entry.is_empty();
        let lines = match &mut self.source {
            Source::Text { data, next } => {
                let rest = &data[*next..];
                let stands = |command: &&Bytes| {
                    let after = rest.strip_prefix(&command[..]);
                    after.is_some_and(|after| after.is_empty() || after[0] == b'\n')
                };
                let saved = self.saved.iter().filter(stands).map(Vec::len).max();
                self.whole = starts && saved.is_some();
                let newline = saved.or_else(|| rest.iter().position(|&b| b == b'\n'));
                let len = newline.map_or(rest.len(), |i| rest.len().min(i + 1));
                *next += len;
                (len > 0).then(|| rest[..len].to_vec())
            }
            Source::Stdin => {
                let lines = host.read_line(self.buf.is_empty())?;
                self.whole = starts && lines.as_ref().is_some_and(|lines| host.is_saved(lines));
                lines
            }
            Source::Script => host.read_script()?,
            Source::Fragment(_) => None,
        };
        let mut lines = lines
            .iter()
            .flat_map(|lines| lines.split_inclusive(|&b| b == b'\n'));
        let line = lines.next().map(<[u8]>::to_vec);
        self.ahead.extend(lines.map(<[u8]>::to_vec));
        Ok(line)
    }

    fn refill(&mut self, host: &mut dyn Host) -> bool {
        // A here-document does not go on after its saved command.
        if self.eof || self.again && self.whole && self.ahead.is_empty() {
            return false;
        }
        if let Source::Fragment(data) = &mut self.source {
            self.eof = true;
            self.buf = data.take().unwrap_or_default();
            self.taken = self.buf.len();
            return !self.buf.is_empty();
        }
        let line = self.next_line(host).unwrap_or_else(|error| {
            self.failed = Some(error);
            None
        });
        let Some(mut line) = line else {
            self.eof = true;
            return false;
        };
        // The last line can lack its newline, unless that would continue it.
        if !line.ends_with(b"\n") && !line.ends_with(b"\\") {
            line.push(b'\n');
        }
        if !self.seen {
            host.line_read(&line);
        }
        line.retain(|&b| b != 0);
        self.entry.extend_from_slice(&line);
        self.buf.extend_from_slice(&line);
        self.taken += line.len();
        true
    }

    /// The byte `n` past the current one, taken as it is.
    pub fn raw(&mut self, host: &mut dyn Host, n: usize) -> Option<u8> {
        while self.buf.len() <= self.pos + n {
            if !self.refill(host) {
                return None;
            }
        }
        Some(self.buf[self.pos + n])
    }

    /// The byte `n` past the current one, with line continuations removed.
    /// No byte before it may be a backslash.
    pub fn at(&mut self, host: &mut dyn Host, n: usize) -> Option<u8> {
        for i in 0..=n {
            while self.raw(host, i) == Some(b'\\') && self.raw(host, i + 1) == Some(b'\n') {
                let at = self.pos + i;
                self.splice(at, at + 2, &[]);
                self.line += 1;
            }
        }
        self.raw(host, n)
    }

    pub fn advance(&mut self, count: usize) {
        let end = self.pos + count;
        // A newline in an alias is not one of the script's.
        let own = self.aliases.iter().map(|alias| alias.end).max();
        let start = own.unwrap_or(0).clamp(self.pos, end);
        let passed = &self.buf[start..end];
        self.line += passed.iter().filter(|&&b| b == b'\n').count();
        self.pos = end;
    }

    /// Take the rest of the current line, with its newline.
    pub fn take_line(&mut self, host: &mut dyn Host) -> Option<Bytes> {
        self.raw(host, 0)?;
        let rest = &self.buf[self.pos..];
        let len = rest
            .iter()
            .position(|&b| b == b'\n')
            .map_or(rest.len(), |i| i + 1);
        let line = rest[..len].to_vec();
        self.advance(len);
        Some(line)
    }

    pub fn slice(&self, start: usize) -> &[u8] {
        &self.buf[start..self.pos]
    }

    /// The line that holds an offset, for a syntax error.
    pub fn line_around(&self, pos: usize) -> &[u8] {
        let start = self.buf[..pos]
            .iter()
            .rposition(|&b| b == b'\n')
            .map_or(0, |i| i + 1);
        let rest = &self.buf[start..];
        &rest[..rest.iter().position(|&b| b == b'\n').unwrap_or(rest.len())]
    }

    fn splice(&mut self, start: usize, end: usize, text: &[u8]) {
        let old = self.buf.splice(start..end, text.iter().copied());
        if self.marks > 0 {
            self.splices.push(Splice {
                at: start,
                len: text.len(),
                old: old.collect(),
            });
        } else {
            drop(old);
        }
        let moved = |mark: usize| {
            if mark >= end {
                mark - (end - start) + text.len()
            } else {
                mark
            }
        };
        for alias in &mut self.aliases {
            alias.end = moved(alias.end);
        }
        self.next_alias = self.next_alias.map(moved);
    }

    /// Replace a name at the current position with its alias.
    pub fn expand_alias(&mut self, host: &mut dyn Host, len: usize) -> bool {
        let name = self.buf[self.pos..self.pos + len].to_vec();
        let pos = self.pos;
        if self.aliases.iter().any(|a| a.end > pos && a.name == name) {
            return false;
        }
        let Some(value) = host.alias(&name) else {
            return false;
        };
        self.splice(pos, pos + len, &value);
        let end = pos + value.len();
        self.aliases.push(Active { name, end });
        if matches!(value.last(), Some(b' ' | b'\t')) {
            self.next_alias = Some(end);
        }
        true
    }

    /// Whether this word follows an alias value that ends in a blank.
    pub fn after_alias(&mut self) -> bool {
        let pos = self.pos;
        self.next_alias.take_if(|end| pos >= *end).is_some()
    }
}
