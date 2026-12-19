//! vi-mode editing of one command line, POSIX.1-2024 XCU sh, Command Line
//! Editing. The caller reads the terminal, and `display` draws the line.
use crate::buffer::{Buffer, Text};
use bu_locale::{units, Class};
use bu_screen::{Decoder, Key};
use std::{borrow::Cow, collections::VecDeque, ops::Range};

/// What the editor needs from the shell.
pub trait Host {
    /// Whether a command in the history matches a search pattern.
    fn matches(&mut self, pattern: &[u8], command: &[u8]) -> bool;
    /// The paths a word expands to, sorted, with true for a directory.
    fn paths(&mut self, word: &[u8]) -> Vec<(Vec<u8>, bool)>;
    /// A path as the shell reads it back.
    fn quote(&self, path: &[u8]) -> Vec<u8>;
    fn alias(&mut self, name: &[u8]) -> Option<Vec<u8>>;
}

/// What the caller does next.
#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    /// Draw the line and read another byte.
    More,
    /// Run the line.
    Execute,
    /// The end of the input.
    End,
    /// Draw the whole line again.
    Redraw,
    /// Show these, and then the line again.
    List(Vec<Vec<u8>>),
    /// Edit a command with the vi editor, and run the result.
    Visual(Vec<u8>),
}

/// The special characters of the terminal, if it has them.
#[derive(Clone, Copy, Default)]
pub struct Specials {
    pub erase: Option<u8>,
    pub kill: Option<u8>,
    pub eof: Option<u8>,
}

/// An error, which alerts the terminal and leaves the line as it was.
struct Alert;
type Outcome = Result<Done, Alert>;

enum Done {
    /// The command needs more characters.
    Waiting,
    /// It is not a change that `.` repeats.
    Moved,
    Changed,
    /// It went on to insert mode.
    Inserting,
    Ask(Step),
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Mode {
    #[default]
    Insert,
    Replace,
    Command,
}

#[derive(Clone)]
enum Token {
    /// A character.
    Text(Vec<u8>),
    /// One that Control-V protects.
    Literal(u8),
    Key(Key),
}

/// The keys of a command that `.` repeats, with its count.
#[derive(Clone)]
struct Repeat {
    count: Option<usize>,
    keys: Vec<Token>,
}

/// Aliases that run in a row without a key from the user. One that names
/// itself would go on without end.
const MOST_ALIASES: usize = 64;
/// The longest text that a count can put.
const MOST_PUT: usize = 1 << 20;
const SAVE: u8 = b'"';
const CONTROL_L: u8 = 12;
const CONTROL_V: u8 = 22;
const CONTROL_W: u8 = 23;

/// The edit line, the command history, and what the commands remember from
/// one line to the next.
#[derive(Default)]
pub struct CommandLine {
    history: VecDeque<Text>,
    /// How many commands the limit has pushed out.
    dropped: usize,
    /// The edit line as of the last command, for undo, and the save buffer.
    buffer: Buffer,
    /// The line that shows, with its place in the history. The edit line is
    /// after the newest command.
    line: Vec<u8>,
    place: usize,
    cursor: usize,
    mode: Mode,
    /// The characters that replace mode wrote over, or an empty string where
    /// it added one.
    replaced: Vec<Vec<u8>>,
    /// The counts before the operator and after it.
    counts: [Option<usize>; 2],
    operator: Option<u8>,
    /// A command that takes a character.
    pending: Option<u8>,
    /// A search whose pattern is being typed.
    search: Option<(bool, Vec<u8>)>,
    /// The last search: whether it goes back, and its pattern.
    searched: Option<(bool, Vec<u8>)>,
    /// The last `f`, `F`, `t`, or `T`, and its character.
    found: Option<(u8, Vec<u8>)>,
    last: Option<Repeat>,
    /// The keys of the command that runs now.
    typed: Option<Repeat>,
    replaying: bool,
    decoder: Decoder,
    expired: bool,
    /// The start of a character.
    partial: Vec<u8>,
    literal: bool,
    /// Bytes from the user or an alias.
    queue: VecDeque<u8>,
    aliases: usize,
    specials: Specials,
    /// Whether each byte is a character, as in the POSIX locale.
    bytewise: bool,
    bell: bool,
}

/// How an unknown or malformed character takes part in words.
fn class(c: char) -> u8 {
    match c {
        c if Class::Space.matches(c) => 0,
        '_' => 1,
        c if Class::Alnum.matches(c) => 1,
        _ => 2,
    }
}

impl CommandLine {
    /// Begin an empty edit line.
    pub fn start(&mut self, specials: Specials, bytewise: bool) {
        (self.specials, self.bytewise) = (specials, bytewise);
        self.mode = Mode::Insert;
        self.decoder = Decoder::default();
        self.partial.clear();
        self.queue.clear();
        (self.literal, self.expired, self.bell) = (false, false, false);
        (self.counts, self.operator, self.pending) = ([None; 2], None, None);
        (self.search, self.typed) = (None, None);
        self.set(&[]);
    }

    /// Put text in the edit line. Undo stops there.
    pub fn set(&mut self, text: &[u8]) {
        self.place = self.history.len();
        self.line = text.to_vec();
        self.cursor = 0;
        self.reset();
    }

    fn reset(&mut self) {
        self.buffer.load(b"", false);
        self.buffer.lines = self.buffer.fresh(vec![self.line.as_slice().into()]);
    }

    /// The line and the cursor's offset, or the search that is being typed.
    pub fn view(&self) -> (Cow<'_, [u8]>, usize) {
        match &self.search {
            Some((back, pattern)) => {
                let mark = if *back { b'/' } else { b'?' };
                let text = [&[mark][..], pattern].concat();
                let end = text.len();
                (text.into(), end)
            }
            None => (self.line.as_slice().into(), self.cursor),
        }
    }

    pub fn line(&self) -> &[u8] {
        &self.line
    }

    /// Whether the terminal has to sound since the last call.
    pub fn take_bell(&mut self) -> bool {
        std::mem::take(&mut self.bell)
    }

    /// Add a command to the history, which keeps at most `limit`.
    pub fn remember(&mut self, command: &[u8], limit: usize) {
        let edits = self.place == self.history.len();
        self.history.push_back(command.into());
        self.place += usize::from(edits);
        self.shorten(limit);
    }

    /// Drop the oldest commands over a limit.
    pub fn shorten(&mut self, limit: usize) {
        let extra = self.history.len().saturating_sub(limit);
        self.history.drain(..extra);
        self.dropped += extra;
        self.place = self.place.saturating_sub(extra);
    }

    /// Take back the newest command.
    pub fn forget(&mut self) -> Option<Text> {
        let command = self.history.pop_back();
        self.place = self.place.min(self.history.len());
        command
    }

    /// The numbers of the commands in the history. They do not change while
    /// older commands go.
    pub fn numbers(&self) -> Range<usize> {
        self.dropped + 1..self.dropped + 1 + self.history.len()
    }

    pub fn command_at(&self, number: usize) -> Option<&[u8]> {
        let place = number.checked_sub(self.dropped + 1)?;
        self.history.get(place).map(|command| &command[..])
    }

    /// Take a byte that the user typed.
    pub fn push(&mut self, byte: u8) {
        self.queue.push_back(byte);
        self.aliases = 0;
    }

    /// Whether the last byte can be Escape or the start of another key.
    pub fn waits(&self) -> bool {
        self.decoder.is_waiting()
    }

    /// The rest of a key did not come in time, so it was Escape.
    pub fn expire(&mut self) {
        self.expired = true;
    }

    /// Act on the keys typed so far, until one of them needs the caller.
    pub fn step(&mut self, host: &mut dyn Host) -> Step {
        loop {
            let expired = std::mem::take(&mut self.expired);
            let step = if let Some(key) = self.decoder.take(expired) {
                self.key(key, host)
            } else if let Some(byte) = self.queue.pop_front() {
                if std::mem::take(&mut self.literal) {
                    self.token(Token::Literal(byte), host)
                } else {
                    self.decoder.push(&[byte]);
                    Step::More
                }
            } else {
                return Step::More;
            };
            if step != Step::More {
                return step;
            }
        }
    }

    /// Put the bytes of a character together.
    fn key(&mut self, key: Key, host: &mut dyn Host) -> Step {
        let token = match key {
            Key::Byte(b) if b >= 0x80 && !self.bytewise => {
                self.partial.push(b);
                match std::str::from_utf8(&self.partial) {
                    Ok(_) => return self.flush(host),
                    Err(error) if error.error_len().is_none() => return Step::More,
                    Err(_) if self.partial.len() == 1 => return self.flush(host),
                    Err(_) => {
                        // The last byte can start a character itself.
                        self.partial.pop();
                        self.flush(host);
                        return self.key(Key::Byte(b), host);
                    }
                }
            }
            Key::Byte(b) if Some(b) == self.specials.erase => Token::Key(Key::Backspace),
            Key::Byte(b) => Token::Text(vec![b]),
            Key::Paste(text) => Token::Text(text),
            key => Token::Key(key),
        };
        self.flush(host);
        self.token(token, host)
    }

    /// Use the bytes so far as one character, or as one each if they are not.
    fn flush(&mut self, host: &mut dyn Host) -> Step {
        let bytes = std::mem::take(&mut self.partial);
        let texts: Vec<_> = units(&bytes).map(|(_, text)| text.to_vec()).collect();
        for text in texts {
            // A character that is not ASCII can only be text or an error.
            self.token(Token::Text(text), host);
        }
        Step::More
    }

    fn token(&mut self, token: Token, host: &mut dyn Host) -> Step {
        let result = if self.search.is_some() {
            self.search_key(token, host)
        } else if self.mode == Mode::Command {
            return self.command_key(token, host);
        } else {
            self.insert_key(token)
        };
        match result {
            Ok(Done::Ask(step)) => return step,
            Ok(_) => {}
            Err(Alert) => self.bell = true,
        }
        Step::More
    }

    // Characters and positions.

    /// Each character with the offset where it starts.
    fn cells(&self) -> Vec<(usize, char)> {
        if self.bytewise {
            let shown = |b: u8| if b < 0x80 { b.into() } else { '\u{fffd}' };
            let cells = self.line.iter().enumerate();
            return cells.map(|(i, &b)| (i, shown(b))).collect();
        }
        let mut offset = 0;
        let place = |(c, text): (char, &[u8])| {
            offset += text.len();
            (offset - text.len(), c)
        };
        units(&self.line).map(place).collect()
    }

    /// The length of the character before the cursor.
    fn before(&self) -> usize {
        if self.bytewise {
            return self.cursor.min(1);
        }
        // No character is longer than 4 bytes.
        let near = &self.line[self.cursor.saturating_sub(16)..self.cursor];
        let start = near.iter().position(|b| b & 0xc0 != 0x80).unwrap_or(0);
        units(&near[start..]).last().map_or(0, |(_, b)| b.len())
    }

    /// The length of the character at the cursor.
    fn after(&self) -> usize {
        let rest = &self.line[self.cursor..];
        if self.bytewise {
            return rest.len().min(1);
        }
        let near = &rest[..rest.len().min(4)];
        units(near).next().map_or(0, |(_, text)| text.len())
    }

    /// Put the cursor on a character, as command mode needs it.
    fn settle(&mut self) {
        let cells = self.cells();
        let index = cells.partition_point(|&(offset, _)| offset <= self.cursor);
        self.cursor = index.checked_sub(1).map_or(0, |i| cells[i].0);
    }

    // Changes to the line.

    /// Make the line that shows the edit line.
    fn own(&mut self) {
        if self.place != self.history.len() {
            self.place = self.history.len();
            self.reset();
        }
    }

    fn splice(&mut self, range: Range<usize>, text: &[u8]) {
        self.own();
        self.line.splice(range, text.iter().copied());
    }

    /// Record the edit line as one change to undo.
    fn commit(&mut self) {
        if self.place == self.history.len() && self.buffer.line(1) != Some(&self.line) {
            let text = vec![self.line.as_slice().into()];
            // `reset` gave the buffer this one line.
            let _ = self.buffer.edit(0, 1, text);
            self.buffer.finish();
        }
    }

    fn save(&mut self, range: Range<usize>) {
        let text = vec![self.line[range].into()];
        self.buffer.store(SAVE, text, true, false);
    }

    fn insert(&mut self, text: &[u8]) {
        if self.mode != Mode::Replace {
            self.splice(self.cursor..self.cursor, text);
            self.cursor += text.len();
            return;
        }
        let texts: Vec<_> = if self.bytewise {
            text.chunks(1).map(<[u8]>::to_vec).collect()
        } else {
            units(text).map(|(_, text)| text.to_vec()).collect()
        };
        for text in texts {
            let end = self.cursor + self.after();
            self.replaced.push(self.line[self.cursor..end].to_vec());
            self.splice(self.cursor..end, &text);
            self.cursor += text.len();
        }
    }

    /// Remove the character before the cursor, or put back the one that
    /// replace mode wrote over.
    fn erase(&mut self) -> Outcome {
        let start = self.cursor - self.before();
        let old = match self.mode {
            Mode::Replace => self.replaced.pop().ok_or(Alert)?,
            _ if start == self.cursor => return Err(Alert),
            _ => Vec::new(),
        };
        self.splice(start..self.cursor, &old);
        self.cursor = start;
        Ok(Done::Moved)
    }

    /// Remove the word before the cursor and the blanks after it.
    fn erase_word(&mut self) -> Outcome {
        let cells = self.cells();
        let here = cells.partition_point(|&(offset, _)| offset < self.cursor);
        let before = &cells[..here];
        let blanks = before.iter().rev().take_while(|cell| class(cell.1) == 0);
        let end = here - blanks.count();
        let kind = class(end.checked_sub(1).ok_or(Alert).map(|i| cells[i].1)?);
        let word = before[..end].iter().rev();
        let start = end - word.take_while(|cell| class(cell.1) == kind).count();
        self.replaced.clear();
        self.splice(cells[start].0..self.cursor, &[]);
        self.cursor = cells[start].0;
        Ok(Done::Moved)
    }

    // Insert mode.

    fn insert_key(&mut self, token: Token) -> Outcome {
        if !self.replaying {
            if let Some(typed) = &mut self.typed {
                typed.keys.push(token.clone());
            }
        }
        match token {
            Token::Literal(byte) => self.insert(&[byte]),
            Token::Text(text) => match text[..] {
                [b] if Some(b) == self.specials.kill => {
                    self.splice(0..self.line.len(), &[]);
                    self.cursor = 0;
                    self.replaced.clear();
                }
                [b] if Some(b) == self.specials.eof => {
                    return match self.line[..] {
                        [] => Ok(Done::Ask(Step::End)),
                        _ => Err(Alert),
                    };
                }
                [CONTROL_V] => self.literal = true,
                [CONTROL_W] => return self.erase_word(),
                _ => self.insert(&text),
            },
            Token::Key(key) => return self.insert_special(key),
        }
        Ok(Done::Moved)
    }

    fn insert_special(&mut self, key: Key) -> Outcome {
        match key {
            Key::Enter => {
                self.end_insert();
                return Ok(Done::Ask(Step::Execute));
            }
            Key::Escape => {
                self.end_insert();
                self.commit();
                self.mode = Mode::Command;
                self.cursor -= self.before();
                self.settle();
            }
            Key::Backspace => return self.erase(),
            Key::Delete if self.after() > 0 => {
                self.splice(self.cursor..self.cursor + self.after(), &[]);
            }
            Key::Left if self.cursor > 0 => self.cursor -= self.before(),
            Key::Right if self.after() > 0 => self.cursor += self.after(),
            Key::Home => self.cursor = 0,
            Key::End => self.cursor = self.line.len(),
            Key::Up | Key::Down => {
                let moved = self.move_by(1, key == Key::Up);
                self.cursor = self.line.len();
                return moved;
            }
            _ => return Err(Alert),
        }
        // Erasing does not go back over a move.
        self.replaced.clear();
        Ok(Done::Moved)
    }

    /// Keep the keys of an insertion for `.`, also when the line runs.
    fn end_insert(&mut self) {
        if self.replaying {
            return;
        }
        if let Some(mut typed) = self.typed.take() {
            typed.keys.pop();
            typed.keys.push(Token::Key(Key::Escape));
            self.last = Some(typed);
        }
    }

    // Command mode.

    fn command_key(&mut self, token: Token, host: &mut dyn Host) -> Step {
        let text: &[u8] = match &token {
            Token::Text(text) => text,
            Token::Literal(byte) => std::slice::from_ref(byte),
            // With a command that takes a character, these are no character.
            Token::Key(key) => match key {
                Key::Escape => b"\x1b",
                Key::Enter => b"\n",
                _ if self.pending.is_some() => b"",
                Key::Backspace | Key::Left => b"h",
                Key::Right => b"l",
                Key::Up => b"k",
                Key::Down => b"j",
                Key::Home => b"|",
                Key::End => b"$",
                Key::Delete => b"x",
                _ => b"",
            },
        };
        let place = self.operator.is_some() as usize;
        if let ([digit @ b'0'..=b'9'], None) = (text, self.pending) {
            let count = self.counts[place];
            if *digit != b'0' || count.is_some() {
                let count = count.unwrap_or(0).saturating_mul(10);
                self.counts[place] = Some(count.saturating_add((digit - b'0').into()));
                return Step::More;
            }
        }
        let done = self.command(text, host);
        if !self.replaying {
            let typed = self.typed.get_or_insert(Repeat {
                count: None,
                keys: Vec::new(),
            });
            typed.keys.push(token);
            typed.count = count(self.counts);
        }
        if let Ok(Done::Waiting) = done {
            return Step::More;
        }
        (self.counts, self.operator, self.pending) = ([None; 2], None, None);
        let inserts = matches!(done, Ok(Done::Inserting));
        let typed = self.typed.take_if(|_| !inserts && !self.replaying);
        let step = match done {
            Ok(Done::Ask(step)) => return step,
            Ok(Done::Changed) => {
                self.last = typed.or(self.last.take());
                self.commit();
                Step::More
            }
            Ok(_) => Step::More,
            Err(Alert) => {
                self.bell = true;
                Step::More
            }
        };
        if self.mode == Mode::Command {
            self.settle();
        }
        step
    }

    fn command(&mut self, text: &[u8], host: &mut dyn Host) -> Outcome {
        let given = count(self.counts);
        let count = given.unwrap_or(1).max(1);
        if let Some(command) = self.pending.take() {
            return match (command, text) {
                (_, b"\x1b") => Ok(Done::Moved),
                (_, b"" | b"\n") => Err(Alert),
                (b'r', _) => self.replace(text, count),
                (b'@', _) => self.run_alias(text, host),
                _ => {
                    self.found = Some((command, text.to_vec()));
                    self.go(command, count, given)
                }
            };
        }
        let &[command] = text else {
            return Err(Alert);
        };
        if b"fFtT".contains(&command) {
            self.pending = Some(command);
            return Ok(Done::Waiting);
        }
        if b" 0bBeE^$;,hlwW|".contains(&command) {
            return self.go(command, count, given);
        }
        if let Some(operator) = self.operator {
            if command == operator {
                return self.operate(operator, 0..self.line.len());
            }
            // Escape cancels the operator.
            return (command == 27).then_some(Done::Moved).ok_or(Alert);
        }
        let end = self.line.len();
        match command {
            b'c' | b'd' | b'y' => {
                self.operator = Some(command);
                Ok(Done::Waiting)
            }
            b'r' if end == 0 => Err(Alert),
            b'r' | b'@' => {
                self.pending = Some(command);
                Ok(Done::Waiting)
            }
            b'C' => self.operate(b'c', self.cursor..end),
            b'S' => self.operate(b'c', 0..end),
            b'D' | b'Y' if end == 0 => Err(Alert),
            b'D' => self.operate(b'd', self.cursor..end),
            b'Y' => self.operate(b'y', self.cursor..end),
            b'a' => self.begin(self.cursor + self.after()),
            b'A' => self.begin(end),
            b'i' => self.begin(self.cursor),
            b'I' => self.begin(0),
            b'R' => {
                self.begin(self.cursor)?;
                self.mode = Mode::Replace;
                Ok(Done::Inserting)
            }
            b'x' | b'X' => self.delete(command == b'X', count),
            b'~' => self.change_case(count),
            b'_' => self.append_word(given),
            b'p' | b'P' => self.put(command == b'p', count),
            b'u' => self.undo(false),
            b'U' => self.undo(true),
            b'.' => self.repeat(given, host),
            b'k' | b'-' => self.move_by(count, true),
            b'j' | b'+' => self.move_by(count, false),
            b'G' => {
                let place = given.map_or(Some(0), |n| n.checked_sub(self.dropped + 1));
                self.show(place.ok_or(Alert)?)
            }
            b'/' | b'?' => {
                self.search = Some((command == b'/', Vec::new()));
                Ok(Done::Moved)
            }
            b'n' | b'N' => {
                let (back, pattern) = self.searched.clone().ok_or(Alert)?;
                self.find_command(back == (command == b'n'), &pattern, host)
            }
            b'=' => self.list_paths(host),
            b'\\' => self.complete(host),
            b'*' => self.expand_all(host),
            b'#' => {
                // Each line of a longer command becomes a comment.
                let lines = self.line.split_inclusive(|&b| b == b'\n');
                let text: Vec<u8> = lines.flat_map(|line| [b"#", line].concat()).collect();
                let text = if text.is_empty() { b"#".into() } else { text };
                self.splice(0..end, &text);
                Ok(Done::Ask(Step::Execute))
            }
            b'v' => {
                let text = match given {
                    Some(n) => {
                        let place = n.checked_sub(self.dropped + 1).ok_or(Alert)?;
                        self.history.get(place).ok_or(Alert)?.to_vec()
                    }
                    None => self.line.clone(),
                };
                Ok(Done::Ask(Step::Visual(text)))
            }
            CONTROL_L => Ok(Done::Ask(Step::Redraw)),
            b'\n' => Ok(Done::Ask(Step::Execute)),
            b if Some(b) == self.specials.eof && end == 0 => Ok(Done::Ask(Step::End)),
            _ => Err(Alert),
        }
    }

    fn begin(&mut self, cursor: usize) -> Outcome {
        self.mode = Mode::Insert;
        self.replaced.clear();
        self.cursor = cursor;
        Ok(Done::Inserting)
    }

    /// Run a motion, or the operator over the text that it covers.
    fn go(&mut self, command: u8, count: usize, given: Option<usize>) -> Outcome {
        let cells = self.cells();
        let here = cells.partition_point(|&(offset, _)| offset < self.cursor);
        let operator = self.operator;
        let (to, inclusive) = match (operator, command) {
            // As in vi, this changes a word and not the blanks after it.
            (Some(b'c'), b'w' | b'W') if cells.get(here).is_some_and(|c| class(c.1) != 0) => (
                end_of_word(&cells, here, count, command == b'W', true),
                true,
            ),
            _ => self.motion(&cells, here, command, count, given)?,
        };
        let offset = |i: usize| cells.get(i).map_or(self.line.len(), |cell| cell.0);
        match operator {
            None => {
                self.cursor = offset(to);
                Ok(Done::Moved)
            }
            Some(operator) => {
                let end = here.max(to) + inclusive as usize;
                self.operate(operator, offset(here.min(to))..offset(end))
            }
        }
    }

    /// The character that a motion reaches, and whether an operator takes it
    /// too.
    fn motion(
        &self,
        cells: &[(usize, char)],
        here: usize,
        command: u8,
        count: usize,
        given: Option<usize>,
    ) -> Result<(usize, bool), Alert> {
        let last = cells.len().checked_sub(1).ok_or(Alert)?;
        let operates = self.operator.is_some();
        let forward = |to: usize| {
            if here == last && !operates {
                return Err(Alert);
            }
            // An operator can reach past the last character.
            Ok((to.min(last + operates as usize), false))
        };
        let back = |to: usize| {
            if here == 0 {
                Err(Alert)
            } else {
                Ok((to, false))
            }
        };
        let big = command.is_ascii_uppercase();
        match command {
            b' ' | b'l' => forward(here.saturating_add(count)),
            b'h' => back(here.saturating_sub(count)),
            b'w' | b'W' => forward(next_word(cells, here, count, big)),
            b'e' | b'E' => {
                let (to, _) = forward(end_of_word(cells, here, count, big, false))?;
                Ok((to.min(last), true))
            }
            b'b' | b'B' => back(word_before(cells, here, count, big)),
            b'^' => {
                let blank = |cell: &(usize, char)| class(cell.1) == 0;
                Ok((cells.iter().position(|c| !blank(c)).unwrap_or(last), false))
            }
            b'$' => Ok((last, true)),
            b'0' => Ok((0, false)),
            b'|' => Ok(((given.unwrap_or(1).max(1) - 1).min(last), false)),
            b';' | b',' => {
                let (old, _) = self.found.as_ref().ok_or(Alert)?;
                // `,` goes the other way.
                let command = if command == b';' { *old } else { old ^ 0x20 };
                self.find_char(cells, here, command, count, true)
            }
            _ => self.find_char(cells, here, command, count, false),
        }
    }

    fn find_char(
        &self,
        cells: &[(usize, char)],
        here: usize,
        command: u8,
        count: usize,
        again: bool,
    ) -> Result<(usize, bool), Alert> {
        let (_, text) = self.found.as_ref().ok_or(Alert)?;
        let next = |i: usize| cells.get(i + 1).map_or(self.line.len(), |cell| cell.0);
        let here_is = |i: &usize| self.line[cells[*i].0..next(*i)] == text[..];
        let near = command.eq_ignore_ascii_case(&b't');
        // Repeating `t` next to its character goes on to the one after it.
        let skip = usize::from(again && near);
        if command.is_ascii_lowercase() {
            let mut places = (here + 1 + skip..cells.len()).filter(here_is);
            let found = places.nth(count - 1).ok_or(Alert)?;
            Ok((found - near as usize, true))
        } else {
            let mut places = (0..here.saturating_sub(skip)).rev().filter(here_is);
            let found = places.nth(count - 1).ok_or(Alert)?;
            Ok((found + near as usize, false))
        }
    }

    fn operate(&mut self, operator: u8, range: Range<usize>) -> Outcome {
        if !range.is_empty() {
            self.save(range.clone());
        }
        if operator == b'y' {
            return Ok(Done::Moved);
        }
        self.splice(range.clone(), &[]);
        self.cursor = range.start;
        match operator {
            b'c' => self.begin(range.start),
            _ => Ok(Done::Changed),
        }
    }

    fn delete(&mut self, back: bool, count: usize) -> Outcome {
        let cells = self.cells();
        let here = cells.partition_point(|&(offset, _)| offset < self.cursor);
        let (from, to) = match back {
            true => (here.saturating_sub(count), here),
            false => (here, here.saturating_add(count).min(cells.len())),
        };
        if from == to {
            return Err(Alert);
        }
        let end = cells.get(to).map_or(self.line.len(), |cell| cell.0);
        self.operate(b'd', cells[from].0..end)
    }

    fn replace(&mut self, text: &[u8], count: usize) -> Outcome {
        let cells = self.cells();
        let here = cells.partition_point(|&(offset, _)| offset < self.cursor);
        let count = count.min(cells.len() - here);
        let end = cells.get(here + count).map_or(self.line.len(), |c| c.0);
        self.splice(self.cursor..end, &text.repeat(count));
        self.cursor += text.len() * (count - 1);
        Ok(Done::Changed)
    }

    fn change_case(&mut self, count: usize) -> Outcome {
        let cells = self.cells();
        let here = cells.partition_point(|&(offset, _)| offset < self.cursor);
        let to = here.saturating_add(count).min(cells.len());
        if here == to {
            return Err(Alert);
        }
        let offset = |i: usize| cells.get(i).map_or(self.line.len(), |cell| cell.0);
        let mut text = Vec::new();
        for (i, &(start, c)) in cells.iter().enumerate().take(to).skip(here) {
            let old = &self.line[start..offset(i + 1)];
            let other: Vec<char> = if c.is_lowercase() {
                c.to_uppercase().collect()
            } else {
                c.to_lowercase().collect()
            };
            match other[..] {
                // As with towupper(3), one character stays one.
                [new] if new != c => text.extend(new.encode_utf8(&mut [0; 4]).bytes()),
                _ => text.extend(old),
            }
        }
        let end = offset(to);
        let start = self.cursor;
        self.splice(start..end, &text);
        self.cursor = start + text.len();
        Ok(Done::Changed)
    }

    /// Add a word of the command before this one.
    fn append_word(&mut self, given: Option<usize>) -> Outcome {
        let command = self.history.back().ok_or(Alert)?;
        let mut words: Vec<Vec<u8>> = vec![Vec::new()];
        for (c, text) in units(command) {
            match (class(c) == 0, words.last_mut()) {
                (false, Some(word)) => word.extend(text),
                (true, Some(word)) if !word.is_empty() => words.push(Vec::new()),
                _ => {}
            }
        }
        words.retain(|word| !word.is_empty());
        let word = match given {
            Some(n) => n.checked_sub(1).and_then(|i| words.get(i)),
            None => words.last(),
        };
        let text = [b" ", &word.ok_or(Alert)?[..]].concat();
        let at = self.cursor + self.after();
        self.splice(at..at, &text);
        self.begin(at + text.len())
    }

    fn put(&mut self, after: bool, count: usize) -> Outcome {
        let (saved, _) = self.buffer.register(SAVE).ok_or(Alert)?;
        let text = saved.concat();
        if text.is_empty() || text.len().saturating_mul(count) > MOST_PUT {
            return Err(Alert);
        }
        let at = self.cursor + if after { self.after() } else { 0 };
        self.splice(at..at, &text.repeat(count));
        self.cursor = at + text.len() * count;
        self.cursor -= self.before();
        Ok(Done::Changed)
    }

    fn undo(&mut self, all: bool) -> Outcome {
        if self.place != self.history.len() {
            return Err(Alert);
        }
        self.buffer.undo().map_err(|_| Alert)?;
        while all && self.buffer.undo().is_ok() {}
        let old = self.buffer.line(1).unwrap_or_default().to_vec();
        let new = std::mem::replace(&mut self.line, old);
        let pairs = self.line.iter().zip(&new);
        self.cursor = pairs.take_while(|(a, b)| a == b).count();
        Ok(Done::Moved)
    }

    fn repeat(&mut self, given: Option<usize>, host: &mut dyn Host) -> Outcome {
        let Repeat { count, keys } = self.last.clone().ok_or(Alert)?;
        let count = given.or(count);
        self.replaying = true;
        self.counts = [count, None];
        self.bell = false;
        for key in &keys {
            self.token(key.clone(), host);
            // The rest is text only after a change that worked.
            if self.bell && self.mode == Mode::Command {
                break;
            }
        }
        self.replaying = false;
        self.last = Some(Repeat { count, keys });
        Ok(Done::Moved)
    }

    fn run_alias(&mut self, text: &[u8], host: &mut dyn Host) -> Outcome {
        let &[letter] = text else {
            return Err(Alert);
        };
        self.aliases += 1;
        if self.aliases > MOST_ALIASES {
            self.queue.clear();
            return Err(Alert);
        }
        for byte in host.alias(&[b'_', letter]).iter().flatten().rev() {
            self.queue.push_front(*byte);
        }
        Ok(Done::Moved)
    }

    // The history.

    /// Show a command of the history, or the edit line.
    fn show(&mut self, place: usize) -> Outcome {
        self.commit();
        self.line = match self.history.get(place) {
            Some(command) => command.to_vec(),
            None if place == self.history.len() => self.buffer.line(1).unwrap_or_default().to_vec(),
            None => return Err(Alert),
        };
        self.place = place;
        self.cursor = 0;
        self.replaced.clear();
        Ok(Done::Moved)
    }

    fn move_by(&mut self, count: usize, back: bool) -> Outcome {
        if back {
            return self.show(self.place.checked_sub(count).ok_or(Alert)?);
        }
        if self.place == self.history.len() {
            return Err(Alert);
        }
        let place = self.place.saturating_add(count);
        self.show(place.min(self.history.len()))?;
        (place <= self.history.len())
            .then_some(Done::Moved)
            .ok_or(Alert)
    }

    fn search_key(&mut self, token: Token, host: &mut dyn Host) -> Outcome {
        let Some((back, pattern)) = &mut self.search else {
            return Err(Alert);
        };
        let erased = match token {
            Token::Key(Key::Enter) => {
                let (back, mut pattern) = (*back, std::mem::take(pattern));
                self.search = None;
                if pattern.is_empty() {
                    pattern = self.searched.take().ok_or(Alert)?.1;
                }
                self.searched = Some((back, pattern.clone()));
                return self.find_command(back, &pattern, host);
            }
            Token::Key(Key::Backspace) => {
                let last = units(pattern).last().map(|(_, text)| text.len());
                last.map(|len| pattern.truncate(pattern.len() - len))
            }
            Token::Key(_) => None,
            Token::Literal(byte) => {
                pattern.push(byte);
                Some(())
            }
            Token::Text(text) => {
                match text[..] {
                    [b] if Some(b) == self.specials.kill => pattern.clear(),
                    [CONTROL_V] => self.literal = true,
                    _ => pattern.extend(text),
                }
                Some(())
            }
        };
        // Escape, or erasing the `/` itself, ends the search.
        if erased.is_none() {
            self.search = None;
        }
        Ok(Done::Moved)
    }

    fn find_command(&mut self, back: bool, pattern: &[u8], host: &mut dyn Host) -> Outcome {
        let mut matches = |place: &usize| host.matches(pattern, &self.history[*place]);
        let found = if back {
            (0..self.place).rev().find(&mut matches)
        } else {
            (self.place + 1..self.history.len()).find(&mut matches)
        };
        self.show(found.ok_or(Alert)?)
    }

    // Pathname expansion.

    /// The word at the cursor, or the one right after a blank there, which
    /// can be empty.
    fn word(&self) -> Range<usize> {
        let cells = self.cells();
        let mut here = cells.partition_point(|&(offset, _)| offset < self.cursor);
        let offset = |i: usize| cells.get(i).map_or(self.line.len(), |cell| cell.0);
        if cells.get(here).is_some_and(|cell| class(cell.1) == 0) {
            here += 1;
        }
        let text = |cell: &&(usize, char)| class(cell.1) != 0;
        let start = here - cells[..here].iter().rev().take_while(text).count();
        let end = here + cells[here..].iter().take_while(text).count();
        offset(start)..offset(end)
    }

    fn word_paths(&mut self, host: &mut dyn Host) -> Result<(Range<usize>, Paths), Alert> {
        let range = self.word();
        let mut word = self.line[range.clone()].to_vec();
        if !word.iter().any(|b| b"*?[".contains(b)) {
            word.push(b'*');
        }
        let paths = host.paths(&word);
        (!paths.is_empty()).then_some((range, paths)).ok_or(Alert)
    }

    fn list_paths(&mut self, host: &mut dyn Host) -> Outcome {
        let (_, paths) = self.word_paths(host)?;
        let name = |(mut path, directory): (Vec<u8>, bool)| {
            path.extend(directory.then_some(b'/'));
            path
        };
        Ok(Done::Ask(Step::List(paths.into_iter().map(name).collect())))
    }

    fn complete(&mut self, host: &mut dyn Host) -> Outcome {
        let (range, paths) = self.word_paths(host)?;
        let (first, directory) = &paths[0];
        let text = if paths.len() == 1 {
            let end = if *directory { b'/' } else { b' ' };
            [host.quote(first), vec![end]].concat()
        } else {
            let common = |len: usize, (path, _): &(Vec<u8>, bool)| {
                let pairs = first[..len].iter().zip(path);
                pairs.take_while(|(a, b)| a == b).count()
            };
            let mut len = paths.iter().fold(first.len(), common);
            while !self.bytewise && len > 0 && first.get(len).is_some_and(|b| b & 0xc0 == 0x80) {
                len -= 1;
            }
            // Without a common start, this would remove what the user typed.
            if len == 0 {
                return Err(Alert);
            }
            self.bell = true;
            host.quote(&first[..len])
        };
        self.splice(range.clone(), &text);
        self.commit();
        self.begin(range.start + text.len())?;
        Ok(Done::Moved)
    }

    fn expand_all(&mut self, host: &mut dyn Host) -> Outcome {
        let (range, paths) = self.word_paths(host)?;
        let texts: Vec<_> = paths.iter().map(|(path, _)| host.quote(path)).collect();
        let text = texts.join(&b' ');
        self.splice(range.clone(), &text);
        self.commit();
        self.begin(range.start + text.len())?;
        Ok(Done::Moved)
    }
}

type Paths = Vec<(Vec<u8>, bool)>;

/// The product of the counts before and after an operator.
fn count(counts: [Option<usize>; 2]) -> Option<usize> {
    match counts {
        [None, None] => None,
        [a, b] => Some(a.unwrap_or(1).saturating_mul(b.unwrap_or(1))),
    }
}

/// A word is a run of one class. A bigword is anything but blanks.
fn kind(cell: (usize, char), big: bool) -> u8 {
    let class = class(cell.1);
    if big {
        class.min(1)
    } else {
        class
    }
}

fn next_word(cells: &[(usize, char)], mut i: usize, count: usize, big: bool) -> usize {
    for _ in 0..count {
        let Some(&here) = cells.get(i) else { break };
        let same = |cell: &&(usize, char)| kind(**cell, big) == kind(here, big);
        if kind(here, big) != 0 {
            i += cells[i..].iter().take_while(same).count();
        }
        let blank = |cell: &&(usize, char)| class(cell.1) == 0;
        i += cells[i..].iter().take_while(blank).count();
    }
    i
}

/// The end of a word. With `stay`, the first one is the word at `i`, even at
/// its end.
fn end_of_word(
    cells: &[(usize, char)],
    mut i: usize,
    count: usize,
    big: bool,
    stay: bool,
) -> usize {
    let last = cells.len().saturating_sub(1);
    for n in 0..count {
        if n > 0 || !stay {
            i += 1;
        }
        let blank = |cell: &&(usize, char)| class(cell.1) == 0;
        i += cells
            .get(i..)
            .map_or(0, |rest| rest.iter().take_while(blank).count());
        if i >= last {
            return last;
        }
        let same = |cell: &&(usize, char)| kind(**cell, big) == kind(cells[i], big);
        i += cells[i..].iter().take_while(same).count() - 1;
    }
    i
}

fn word_before(cells: &[(usize, char)], mut i: usize, count: usize, big: bool) -> usize {
    for _ in 0..count {
        let blank = |cell: &&(usize, char)| class(cell.1) == 0;
        i -= cells[..i].iter().rev().take_while(blank).count();
        let Some(&end) = i.checked_sub(1).and_then(|i| cells.get(i)) else {
            break;
        };
        let same = |cell: &&(usize, char)| kind(**cell, big) == kind(end, big);
        i -= cells[..i].iter().rev().take_while(same).count();
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Shell;
    impl Host for Shell {
        fn matches(&mut self, pattern: &[u8], command: &[u8]) -> bool {
            command.windows(pattern.len()).any(|part| part == pattern)
        }
        fn paths(&mut self, word: &[u8]) -> Vec<(Vec<u8>, bool)> {
            let names: &[(&str, bool)] = match word {
                b"do*" => &[("docs", true), ("done now", false)],
                b"doc*" => &[("docs", true)],
                b"don*" => &[("done now", false)],
                _ => &[],
            };
            let own = |&(name, directory): &(&str, bool)| (name.into(), directory);
            names.iter().map(own).collect()
        }
        fn quote(&self, path: &[u8]) -> Vec<u8> {
            path.replace_blank()
        }
        fn alias(&mut self, name: &[u8]) -> Option<Vec<u8>> {
            match name {
                b"_a" => Some(b"Aend\x1b0".into()),
                b"_l" => Some(b"@l".into()),
                _ => None,
            }
        }
    }
    trait Blank {
        fn replace_blank(&self) -> Vec<u8>;
    }
    impl Blank for [u8] {
        fn replace_blank(&self) -> Vec<u8> {
            let quoted = |&b: &u8| if b == b' ' { vec![b'\\', b] } else { vec![b] };
            self.iter().flat_map(quoted).collect()
        }
    }

    fn editor() -> CommandLine {
        let mut editor = CommandLine::default();
        for command in ["echo one", "cat two three", "ls"] {
            editor.remember(command.as_bytes(), 10);
        }
        begin(&mut editor);
        editor
    }
    fn begin(editor: &mut CommandLine) {
        let specials = Specials {
            erase: Some(127),
            kill: Some(21),
            eof: Some(4),
        };
        editor.start(specials, false);
    }
    fn typed(editor: &mut CommandLine, keys: &[u8]) -> Step {
        let mut step = Step::More;
        for &byte in keys {
            editor.push(byte);
            step = editor.step(&mut Shell);
        }
        if editor.waits() {
            editor.expire();
            step = editor.step(&mut Shell);
        }
        step
    }
    fn shown(editor: &mut CommandLine) -> String {
        let (line, cursor) = editor.view();
        let parts = [&line[..cursor], b"^", &line[cursor..]].concat();
        let bell = if editor.take_bell() { "!" } else { "" };
        parts.escape_ascii().to_string() + bell
    }
    fn check(cases: &[(&str, &str)]) {
        for (keys, result) in cases {
            let mut editor = editor();
            typed(&mut editor, keys.as_bytes());
            assert_eq!(shown(&mut editor), *result, "{keys:?}");
        }
    }

    // The cursor is at the `^` in each result, and `!` is the bell.

    #[test]
    fn insert_mode() {
        check(&[
            ("abc", "abc^"),
            ("abc\x7f", "ab^"),
            ("\x7f", "^!"),
            ("ab\x15c", "c^"),
            ("\x16\x1b\x16\x7fx", "\\x1b\\x7fx^"),
            ("one two  \x17", "one ^"),
            ("one/two\x17", "one/^"),
            ("a\x04", "a^!"),
            ("a\x1b[Db", "b^a"),
            ("\x1b[A", "ls^"),
        ]);
        assert_eq!(typed(&mut editor(), b"\x04"), Step::End);
        assert_eq!(typed(&mut editor(), b"ls\n"), Step::Execute);
    }

    #[test]
    fn motions() {
        let line = "one two.x  end\x1b";
        let cases = [
            ("0", "^one two.x  end"),
            ("0l", "o^ne two.x  end"),
            ("l", "one two.x  en^d!"),
            ("099l", "one two.x  en^d"),
            ("0w", "one ^two.x  end"),
            ("02w", "one two^.x  end"),
            ("02W", "one two.x  ^end"),
            ("0e", "on^e two.x  end"),
            ("03e", "one two^.x  end"),
            ("02E", "one two.^x  end"),
            ("b", "one two.x  ^end"),
            ("03|", "on^e two.x  end"),
            ("2b", "one two.^x  end"),
            ("2B", "one ^two.x  end"),
            ("0h", "^one two.x  end!"),
            ("0fe", "on^e two.x  end"),
            ("0te", "o^ne two.x  end"),
            ("02fe", "one two.x  ^end"),
            ("0fe;", "one two.x  ^end"),
            ("0te;", "one two.x ^ end"),
            ("0fe;,", "on^e two.x  end"),
            ("Fo", "one tw^o.x  end"),
            ("To", "one two^.x  end"),
            ("0fq", "^one two.x  end!"),
            ("0$", "one two.x  en^d"),
        ];
        for (keys, result) in cases {
            check(&[(&[line, keys].concat(), result)]);
        }
        check(&[("  ab\x1b^", "  ^ab"), ("\x1bw", "^!")]);
    }

    #[test]
    fn operators_and_the_save_buffer() {
        let line = "one two  end\x1b0";
        let cases = [
            ("dw", "^two  end"),
            ("d2w", "^end"),
            ("2dw", "^end"),
            ("de", "^ two  end"),
            ("$db", "one two  ^d"),
            ("d$", "^"),
            ("dfw", "^o  end"),
            ("dtw", "^wo  end"),
            ("dd", "^"),
            ("dq", "^one two  end!"),
            ("cwX", "X^ two  end"),
            ("c2wX", "X^  end"),
            ("ccX", "X^"),
            ("wCX", "one X^"),
            ("SX", "X^"),
            ("wD", "one^ "),
            ("ywP", "one^ one two  end"),
            ("yw$p", "one two  endone^ "),
            ("wyyp", "one tone two  en^dwo  end"),
            ("wY0P", "two  en^done two  end"),
            ("2x", "^e two  end"),
            ("x3p", "noo^oe two  end"),
            ("$X", "one two  e^d"),
            ("X", "^one two  end!"),
            ("rX", "^Xne two  end"),
            ("99r-", "-----------^-"),
            ("3~", "ONE^ two  end"),
            ("RXYZW\x7f", "XYZ^ two  end"),
            ("w99999999p", "one ^two  end!"),
        ];
        for (keys, result) in cases {
            check(&[(&[line, keys].concat(), result)]);
        }
        check(&[("a\x1bx", "^"), ("\x1bp", "^!"), ("ab\x1bxp", "a^b")]);
    }

    #[test]
    fn repeat_and_undo() {
        check(&[
            ("a b c\x1b0x.", "^b c"),
            ("a b c d\x1b0cwX\x1bw.", "X ^X c d"),
            ("abcdef\x1b02x.", "^ef"),
            ("abcdef\x1b0x3.", "^ef"),
            ("abcdefgh\x1b0x2..", "^fgh"),
            ("abc\x1b.", "ab^c!"),
            // A change that fails does not run its text as commands.
            ("xa dd\x1b0cfaZ\x1b$.", "Z d^d!"),
            ("abc\x1bxxu", "a^b"),
            ("abc\x1bxxuu", "ab^c"),
            ("abc\x1bxxU", "^"),
            ("\x1bu", "^!"),
        ]);
        // The last change is still there on the next line.
        let mut editor = editor();
        typed(&mut editor, b"a b\x1b0cwnew\n");
        begin(&mut editor);
        typed(&mut editor, b"one two\x1b0.");
        assert_eq!(shown(&mut editor), "ne^w two");
    }

    #[test]
    fn history_commands() {
        check(&[
            ("ab\x1bk", "^ls"),
            ("\x1b2k", "^cat two three"),
            ("\x1b4k", "^!"),
            ("ab\x1b2kj", "^ls"),
            ("ab\x1bkj", "^ab"),
            ("ab\x1bk2j", "^ab!"),
            ("\x1bG", "^echo one"),
            ("\x1b2G", "^cat two three"),
            ("\x1b9G", "^!"),
            ("\x1b/o\n", "^cat two three"),
            ("\x1b/o\nn", "^echo one"),
            ("\x1b/o\nnN", "^cat two three"),
            ("\x1b/o\nnn", "^echo one!"),
            ("\x1bG?ls\n", "^ls"),
            ("\x1b/one\x7f\x7f\x7f\x7fG", "^echo one"),
            ("\x1b/on", "/on^"),
            ("x\x1b_", "x ls^"),
            ("x\x1b2_", "^x!"),
            // A change goes to the edit line, where undo stops at the copy.
            ("ab\x1bkxu", "^ls"),
            ("ab\x1bkxuu", "^ls!"),
            ("ab\x1bkxk", "^ls"),
        ]);
        let mut editor = editor();
        editor.remember(b"cat two three", 10);
        typed(&mut editor, b"x\x1b2_");
        assert_eq!(shown(&mut editor), "x two^");
        editor.remember(b"new", 3);
        begin(&mut editor);
        typed(&mut editor, b"\x1bG");
        assert_eq!(shown(&mut editor), "^ls");
        assert_eq!(typed(&mut editor, b"5v"), Step::Visual(b"new".into()));
    }

    #[test]
    fn numbers_stay_while_commands_go() {
        let mut editor = editor();
        assert_eq!(editor.numbers(), 1..4);
        assert_eq!(editor.command_at(3), Some(&b"ls"[..]));
        assert_eq!(editor.forget(), Some(b"ls"[..].into()));
        typed(&mut editor, b"\x1bk");
        assert_eq!(shown(&mut editor), "^cat two three");
        begin(&mut editor);
        editor.remember(b"pwd", 2);
        assert_eq!(editor.numbers(), 2..4);
        assert_eq!(editor.command_at(1), None);
        assert_eq!(editor.command_at(2), Some(&b"cat two three"[..]));
        assert_eq!(editor.command_at(4), None);
        typed(&mut editor, b"\x1bk");
        assert_eq!(shown(&mut editor), "^pwd");
    }

    #[test]
    fn paths_and_aliases() {
        check(&[
            ("ls doc\x1b\\", "ls docs/^"),
            ("ls don\x1b\\", "ls done\\\\ now ^"),
            ("ls do x\x1bbh\\", "ls do^ x!"),
            ("ls do\x1b*", "ls docs done\\\\ now^"),
            ("ls q\x1b*", "ls ^q!"),
            ("x\x1b@a", "^xend"),
            ("x\x1b@z", "^x"),
            ("x\x1b@l", "^x!"),
        ]);
        let names = vec![b"docs/".to_vec(), b"done now".to_vec()];
        assert_eq!(typed(&mut editor(), b"do\x1b="), Step::List(names));
        let mut commented = editor();
        assert_eq!(typed(&mut commented, b"a\x16\nb\x1b#"), Step::Execute);
        assert_eq!(commented.line(), b"#a\n#b");
    }

    #[test]
    fn characters_of_several_bytes() {
        check(&[
            ("\u{e9}\u{4e00}\x7f", "\\xc3\\xa9^"),
            ("\u{e9}a\x1bh~", "\\xc3\\x89^a"),
            ("a\u{e9}b\x1b0f\u{e9}x", "a^b"),
            ("ab\x1b0r\u{e9}", "^\\xc3\\xa9b"),
        ]);
        let mut editor = editor();
        typed(&mut editor, b"a\xff\xc3(\x1bhx");
        assert_eq!(shown(&mut editor), "a\\xff^(");
        editor.start(Specials::default(), true);
        typed(&mut editor, b"\xc3\xa9\x1bx");
        assert_eq!(shown(&mut editor), "^\\xc3");
    }
}
