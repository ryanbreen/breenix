//! The sudoers(5) grammar.
use super::{
    defaults::Operator,
    load::Directive,
    rules::{Args, Command, Item, Runas, Spec, What, Who},
    Defaults, Error,
};
use std::{path::Path, rc::Rc};

type Parsed<T> = Result<T, String>;
/// Reads the files of an include directive into the same policy.
type Include<'a> =
    &'a mut dyn FnMut(Directive, &mut Defaults, &mut Vec<Spec>, &mut Vec<Error>) -> Parsed<()>;

pub struct Parser<'a> {
    bytes: &'a [u8],
    at: usize,
}

const ALIASES: [&str; 5] = [
    "User_Alias",
    "Runas_Alias",
    "Host_Alias",
    "Cmnd_Alias",
    "Cmd_Alias",
];

/// Read the entries of one file. After an error, go on behind the entry, so
/// that one look shows the other bad lines too. `include` gets each include directive
/// at its place among the rules.
pub fn parse(
    file: &Path,
    bytes: &[u8],
    defaults: &mut Defaults,
    specs: &mut Vec<Spec>,
    errors: &mut Vec<Error>,
    include: Include<'_>,
) {
    let mut parser = Parser { bytes, at: 0 };
    while parser.at < bytes.len() {
        let start = parser.at;
        let parsed = parser.entry(defaults).and_then(|entry| match entry {
            Entry::Nothing => Ok(()),
            Entry::Rule(users, commands) => {
                specs.push(Spec {
                    users,
                    commands,
                    file: file.to_owned(),
                    line: parser.position(start).0,
                });
                Ok(())
            }
            Entry::Include(directive) => {
                let next = std::mem::replace(&mut parser.at, start);
                let included = include(directive, defaults, specs, errors);
                if included.is_ok() {
                    parser.at = next;
                }
                included
            }
        });
        if let Err(why) = parsed {
            errors.push(Error {
                file: file.to_owned(),
                at: Some(parser.position(parser.at)),
                why,
            });
            parser.skip_entry();
        }
    }
}

enum Entry {
    Nothing,
    Rule(Vec<Item<Who>>, Vec<Command>),
    Include(Directive),
}

impl<'a> Parser<'a> {
    /// The line and column of an offset.
    fn position(&self, at: usize) -> (usize, usize) {
        let before = &self.bytes[..at.min(self.bytes.len())];
        let line = before.iter().filter(|&&b| b == b'\n').count();
        let start = before
            .iter()
            .rposition(|&b| b == b'\n')
            .map_or(0, |i| i + 1);
        (line + 1, before.len() - start + 1)
    }

    /// The next byte, behind any continued line end.
    fn peek(&mut self) -> Option<u8> {
        while self.bytes[self.at..].starts_with(b"\\\n") {
            self.at += 2;
        }
        self.bytes.get(self.at).copied()
    }
    fn next_is(&mut self, byte: u8) -> bool {
        let found = self.peek() == Some(byte);
        self.at += usize::from(found);
        found
    }
    fn blank(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t')) {
            self.at += 1;
        }
    }
    /// Take `word` if a blank, or the end, follows it.
    fn keyword(&mut self, word: &str) -> bool {
        let rest = self.bytes[self.at..].strip_prefix(word.as_bytes());
        let found = rest.is_some_and(|rest| {
            matches!(rest.first(), None | Some(b' ' | b'\t' | b'\n')) || rest.starts_with(b"\\\n")
        });
        self.at += if found { word.len() } else { 0 };
        found
    }
    /// An entry ends with its line. A comment ends there too, continued or not.
    fn end(&mut self) -> Parsed<()> {
        self.blank();
        match self.peek() {
            None => Ok(()),
            Some(b'\n') => {
                self.at += 1;
                Ok(())
            }
            Some(b'#') => {
                let rest = &self.bytes[self.at..];
                let end = rest.iter().position(|&b| b == b'\n');
                self.at += end.map_or(rest.len(), |i| i + 1);
                Ok(())
            }
            Some(_) => Err("syntax error: unexpected text".into()),
        }
    }
    fn skip_entry(&mut self) {
        while let Some(byte) = self.peek() {
            self.at += 1;
            match byte {
                b'\n' => return,
                b'\\' => self.at = (self.at + 1).min(self.bytes.len()),
                _ => {}
            }
        }
    }

    fn entry(&mut self, defaults: &mut Defaults) -> Parsed<Entry> {
        self.blank();
        match self.peek() {
            None | Some(b'\n') => return self.end().map(|()| Entry::Nothing),
            Some(mark @ (b'#' | b'@')) => {
                self.at += 1;
                let directory = self.keyword("includedir");
                if directory || self.keyword("include") {
                    let path = self.include_path()?;
                    self.end()?;
                    return Ok(Entry::Include(Directive { path, directory }));
                }
                self.at -= 1;
                if mark == b'@' {
                    return Err("syntax error: unknown directive".into());
                }
                if !self.bytes.get(self.at + 1).is_some_and(u8::is_ascii_digit) {
                    return self.end().map(|()| Entry::Nothing);
                }
            }
            Some(_) => {}
        }
        if self.keyword("Defaults") {
            self.defaults(defaults)?;
            return self.end().map(|()| Entry::Nothing);
        }
        let rest = &self.bytes[self.at..];
        if let Some(scope) = rest.strip_prefix(b"Defaults") {
            if matches!(scope.first(), Some(b'@' | b':' | b'!' | b'>')) {
                return Err(
                    "Defaults for one host, user, command, or runas user are not supported".into(),
                );
            }
        }
        if ALIASES.iter().any(|alias| self.keyword(alias)) {
            return Err("aliases are not supported".into());
        }
        let users = self.list(|p| p.who("user"))?;
        let mut commands = Vec::new();
        loop {
            self.hosts()?;
            self.commands(&mut commands)?;
            if !self.next_is(b':') {
                break;
            }
        }
        self.end()?;
        Ok(Entry::Rule(users, commands))
    }

    fn include_path(&mut self) -> Parsed<Vec<u8>> {
        self.blank();
        let path = if self.next_is(b'"') {
            self.quoted()?
        } else {
            let mut path = Vec::new();
            while let Some(byte) = self.peek() {
                match byte {
                    b' ' | b'\t' | b'\n' => break,
                    b'\\' => path.push(self.escaped()?),
                    _ => {
                        path.push(byte);
                        self.at += 1;
                    }
                }
            }
            path
        };
        if path.is_empty() {
            return Err("syntax error: an include needs a path".into());
        }
        Ok(path)
    }

    /// The byte behind a backslash.
    fn escaped(&mut self) -> Parsed<u8> {
        let byte = self.bytes.get(self.at + 1).copied();
        let byte = byte.ok_or("syntax error: nothing follows the backslash")?;
        self.at += 2;
        Ok(byte)
    }
    /// The same in a name, where `\xHH` is the byte with that number.
    fn escaped_in_name(&mut self) -> Parsed<u8> {
        let hex = |byte: u8| char::from(byte).to_digit(16).map(|digit| digit as u8);
        if let Some(&[b'x', high, low]) = self.bytes.get(self.at + 1..self.at + 4) {
            if let (Some(high), Some(low)) = (hex(high), hex(low)) {
                self.at += 4;
                return Ok(high << 4 | low);
            }
        }
        self.escaped()
    }
    /// The rest of a quoted string.
    fn quoted(&mut self) -> Parsed<Vec<u8>> {
        self.quoted_with(Self::escaped)
    }
    fn quoted_with(&mut self, escaped: fn(&mut Self) -> Parsed<u8>) -> Parsed<Vec<u8>> {
        let mut text = Vec::new();
        loop {
            match self.peek() {
                None | Some(b'\n') => return Err("syntax error: unclosed quote".into()),
                Some(b'"') => {
                    self.at += 1;
                    return Ok(text);
                }
                Some(b'\\') => text.push(escaped(self)?),
                Some(byte) => {
                    text.push(byte);
                    self.at += 1;
                }
            }
        }
    }

    fn defaults(&mut self, defaults: &mut Defaults) -> Parsed<()> {
        loop {
            self.blank();
            let mut on = true;
            while self.next_is(b'!') {
                on = !on;
                self.blank();
            }
            let start = self.at;
            let mut name = String::new();
            while let Some(byte) = self
                .peek()
                .filter(|b| b.is_ascii_alphanumeric() || *b == b'_')
            {
                name.push(byte.into());
                self.at += 1;
            }
            if name.is_empty() {
                return Err("syntax error: a Defaults setting was expected".into());
            }
            self.blank();
            let operator = match self.peek() {
                Some(b'=') => Some(Operator::Set),
                Some(b'+') => Some(Operator::Add),
                Some(b'-') => Some(Operator::Remove),
                _ => None,
            };
            let mut value = None;
            if let Some(operator) = operator {
                self.at += usize::from(operator != Operator::Set);
                if !self.next_is(b'=') {
                    return Err("syntax error: '=' was expected".into());
                }
                self.blank();
                value = Some((operator, self.value()?));
            }
            let end = self.at;
            if let Err(why) = defaults.apply(&name, on, value) {
                self.at = start;
                return Err(why);
            }
            self.at = end;
            self.blank();
            if !self.next_is(b',') {
                return Ok(());
            }
        }
    }
    fn value(&mut self) -> Parsed<Vec<u8>> {
        if self.next_is(b'"') {
            return self.quoted();
        }
        let mut value = Vec::new();
        while let Some(byte) = self.peek() {
            match byte {
                b' ' | b'\t' | b'\n' | b',' | b'#' => break,
                b'\\' => value.push(self.escaped()?),
                _ => {
                    value.push(byte);
                    self.at += 1;
                }
            }
        }
        if value.is_empty() {
            return Err("syntax error: a value was expected".into());
        }
        Ok(value)
    }

    /// One or more members, separated by commas.
    fn list<T>(&mut self, mut member: impl FnMut(&mut Self) -> Parsed<T>) -> Parsed<Vec<Item<T>>> {
        let mut items = Vec::new();
        loop {
            let negated = self.negation();
            let value = member(self)?;
            items.push(Item { negated, value });
            self.blank();
            if !self.next_is(b',') {
                return Ok(items);
            }
        }
    }
    fn negation(&mut self) -> bool {
        let mut negated = false;
        self.blank();
        while self.next_is(b'!') {
            negated = !negated;
            self.blank();
        }
        negated
    }

    /// A name, up to a byte with a meaning of its own.
    fn name(&mut self) -> Parsed<Vec<u8>> {
        let mut name = Vec::new();
        while let Some(byte) = self.peek() {
            match byte {
                b' ' | b'\t' | b'\n' | b',' | b':' | b'=' | b'(' | b')' | b'!' | b'"' | b'#' => {
                    break
                }
                b'\\' => name.push(self.escaped_in_name()?),
                _ => {
                    name.push(byte);
                    self.at += 1;
                }
            }
        }
        if name.is_empty() {
            return Err("syntax error: a name was expected".into());
        }
        Ok(name)
    }
    fn id(&mut self) -> Parsed<u32> {
        let name = self.name()?;
        let text = std::str::from_utf8(&name).ok();
        // The highest number means "no ID" to the system calls.
        text.filter(|text| text.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|text| text.parse().ok())
            .filter(|&id| id != u32::MAX)
            .ok_or_else(|| "syntax error: a numeric ID was expected".into())
    }
    fn who(&mut self, kind: &str) -> Parsed<Who> {
        let start = self.at;
        let who = if self.next_is(b'"') {
            self.quoted_with(Self::escaped_in_name).and_then(|text| {
                // Quotes hold the prefix too.
                let mut inner = Parser {
                    bytes: &text,
                    at: 0,
                };
                let who = inner.who_text(kind, true)?;
                if inner.at < text.len() {
                    return Err("syntax error: a name was expected".into());
                }
                Ok(who)
            })
        } else {
            self.who_text(kind, false)
        };
        if who.is_err() {
            self.at = start;
        }
        who
    }
    fn who_text(&mut self, kind: &str, quoted: bool) -> Parsed<Who> {
        let rest = |p: &mut Self| {
            if !quoted {
                return p.name();
            }
            let name = p.bytes[p.at..].to_vec();
            p.at = p.bytes.len();
            Some(name)
                .filter(|name| !name.is_empty())
                .ok_or_else(|| "syntax error: a name was expected".into())
        };
        let group = kind != "group" && self.next_is(b'%');
        if self.next_is(b'#') {
            let id = self.id()?;
            return Ok(if group { Who::GroupId(id) } else { Who::Id(id) });
        }
        match self.peek() {
            Some(b'+') => return Err("netgroups are not supported".into()),
            Some(b':') if group => return Err("groups of other databases are not supported".into()),
            Some(b'%') if kind == "group" => {
                return Err("syntax error: a runas group has no '%'".into())
            }
            _ => {}
        }
        let name = rest(self)?;
        if group {
            return Ok(Who::Group(name));
        }
        if name == b"ALL" && !quoted {
            return Ok(Who::All);
        }
        if !quoted && alias(&name) {
            return Err(format!(
                "{} is an undefined alias: aliases are not supported",
                String::from_utf8_lossy(&name)
            ));
        }
        Ok(Who::Name(name))
    }

    /// The host list, which can only name the reserved word, and the `=` behind it.
    fn hosts(&mut self) -> Parsed<()> {
        self.blank();
        let start = self.at;
        let all = self.peek() != Some(b'!') && self.name()? == b"ALL";
        self.blank();
        if !all || self.peek() == Some(b',') {
            self.at = start;
            return Err("the only host that is supported is ALL".into());
        }
        if !self.next_is(b'=') {
            return Err("syntax error: '=' was expected".into());
        }
        Ok(())
    }

    fn commands(&mut self, commands: &mut Vec<Command>) -> Parsed<()> {
        let mut runas = None;
        let (mut passwd, mut setenv) = (None, None);
        loop {
            self.blank();
            if self.next_is(b'(') {
                runas = Some(Rc::new(self.runas()?));
            }
            loop {
                self.blank();
                let start = self.at;
                let word = self.word();
                self.blank();
                match self.peek() {
                    Some(b':') if !word.is_empty() && word != "ALL" => {
                        match &word[..] {
                            "PASSWD" => passwd = Some(true),
                            "NOPASSWD" => passwd = Some(false),
                            "SETENV" => setenv = Some(true),
                            "NOSETENV" => setenv = Some(false),
                            _ => {
                                self.at = start;
                                return Err(format!("the tag or digest {word} is not supported"));
                            }
                        }
                        self.at += 1;
                    }
                    Some(b'=') if !word.is_empty() => {
                        self.at = start;
                        return Err(format!("the option {word} is not supported"));
                    }
                    _ => {
                        self.at = start;
                        break;
                    }
                }
            }
            let negated = self.negation();
            let what = self.command()?;
            commands.push(Command {
                runas: runas.clone(),
                passwd,
                setenv,
                negated,
                what,
            });
            self.blank();
            if !self.next_is(b',') {
                return Ok(());
            }
        }
    }
    /// A tag, an option, a digest, or a reserved word.
    fn word(&mut self) -> String {
        let mut word = String::new();
        while let Some(byte) = self
            .peek()
            .filter(|b| b.is_ascii_alphanumeric() || *b == b'_')
        {
            word.push(byte.into());
            self.at += 1;
        }
        word
    }
    fn runas(&mut self) -> Parsed<Runas> {
        let mut runas = Runas::default();
        self.blank();
        if !matches!(self.peek(), Some(b':' | b')')) {
            runas.users = self.list(|p| p.who("runas user"))?;
        }
        self.blank();
        if self.next_is(b':') {
            self.blank();
            if self.peek() != Some(b')') {
                runas.groups = self.list(|p| p.who("group"))?;
            }
        }
        self.blank();
        if !self.next_is(b')') {
            return Err("syntax error: ')' was expected".into());
        }
        Ok(runas)
    }

    fn command(&mut self) -> Parsed<What> {
        let start = self.at;
        if self.peek() != Some(b'/') {
            let word = self.word();
            self.at = if word == "ALL" { self.at } else { start };
            return match &word[..] {
                "ALL" => Ok(What::All),
                "sudoedit" | "list" => Err(format!("the command {word} is not supported")),
                _ if alias(word.as_bytes()) => Err(format!(
                    "{word} is an undefined alias: aliases are not supported"
                )),
                _ if self.peek() == Some(b'^') => {
                    Err("regular expressions are not supported".into())
                }
                _ => Err("syntax error: an absolute path or ALL was expected".into()),
            };
        }
        let path = self.pattern()?;
        let mut args: Option<Vec<u8>> = None;
        // Escaped quotes are an argument.
        let mut quotes = false;
        loop {
            self.blank();
            if matches!(self.peek(), None | Some(b'\n' | b'#' | b',' | b':')) {
                break;
            }
            if args.is_none() && self.peek() == Some(b'^') {
                return Err("regular expressions are not supported".into());
            }
            let start = self.at;
            let word = self.pattern()?;
            quotes = args.is_none() && self.bytes[start..self.at] == *b"\"\"";
            let args = args.get_or_insert_with(Vec::new);
            if !args.is_empty() {
                args.push(b' ');
            }
            args.extend(word);
        }
        if path.ends_with(b"/") && args.is_some() {
            return Err("a directory takes no arguments".into());
        }
        Ok(What::Path(
            path,
            match args {
                None => Args::Any,
                Some(_) if quotes => Args::None,
                Some(args) => Args::Like(args),
            },
        ))
    }
    /// One word of a command. Only the escapes that this grammar needs end
    /// here. The matcher gets the others.
    fn pattern(&mut self) -> Parsed<Vec<u8>> {
        let start = self.at;
        let mut word = Vec::new();
        while let Some(byte) = self.peek() {
            match byte {
                b' ' | b'\t' | b'\n' | b',' | b':' | b'#' => break,
                b'=' => return Err("syntax error: '=' in a command needs a backslash".into()),
                b'\\' => {
                    let byte = self.escaped()?;
                    if !b",:=#\\ \t\"".contains(&byte) {
                        word.push(b'\\');
                    }
                    word.push(byte);
                }
                _ => {
                    word.push(byte);
                    self.at += 1;
                }
            }
        }
        if self.at == start {
            return Err("syntax error: a command was expected".into());
        }
        Ok(word)
    }
}

/// Whether a name has the form of an alias.
fn alias(name: &[u8]) -> bool {
    name.first().is_some_and(u8::is_ascii_uppercase)
        && name
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
}
