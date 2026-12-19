//! Shell patterns, POSIX.1-2024 XCU 2.14. Text matches by character, and a
//! byte that is not valid UTF-8 is a character of its own.
use crate::expand::Text;
use bu_bytes::{ByteSlice, Unit};
use bu_locale::Class;
use std::{fs, os::unix::ffi::OsStrExt, path::Path};

/// The characters of the locale.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Charset {
    Utf8,
    Bytes,
}

impl Charset {
    pub fn units(self, text: &[u8]) -> impl DoubleEndedIterator<Item = Unit> + '_ {
        let (text, bytes) = match self {
            Self::Utf8 => (text, &text[..0]),
            Self::Bytes => (&text[..0], text),
        };
        text.units().chain(bytes.iter().map(|&b| {
            if b.is_ascii() {
                Unit::Scalar(b.into())
            } else {
                Unit::Invalid(b)
            }
        }))
    }

    pub fn unit_indices(self, text: &[u8]) -> impl Iterator<Item = (usize, Unit)> + '_ {
        self.units(text).scan(0, |next, unit| {
            let start = *next;
            *next += unit.width();
            Some((start, unit))
        })
    }

    /// The width of the first character, or 0 without one.
    pub fn first(self, text: &[u8]) -> usize {
        self.units(text).next().map_or(0, Unit::width)
    }
}

enum Token {
    One(Unit),
    Any,
    Many,
    Set { negated: bool, items: Vec<Element> },
}

enum Element {
    Range(Unit, Unit),
    Class(Class),
}

impl Token {
    fn matches(&self, unit: Unit) -> bool {
        match self {
            Self::One(own) => *own == unit,
            Self::Any | Self::Many => true,
            Self::Set { negated, items } => {
                let found = items.iter().any(|item| match (item, unit) {
                    (Element::Range(Unit::Scalar(a), Unit::Scalar(b)), Unit::Scalar(c)) => {
                        (a..=b).contains(&&c)
                    }
                    (Element::Range(a, _), _) => *a == unit,
                    (Element::Class(class), Unit::Scalar(c)) => class.matches(c),
                    (Element::Class(_), Unit::Invalid(_)) => false,
                });
                found != *negated
            }
        }
    }
}

pub struct Pattern(Vec<Token>, Charset);

/// A character and whether quoting makes it literal.
type Char = (Unit, bool);

fn class(name: &str) -> Option<Class> {
    Some(match name {
        "alnum" => Class::Alnum,
        "alpha" => Class::Alpha,
        "blank" => Class::Blank,
        "cntrl" => Class::Cntrl,
        "digit" => Class::Digit,
        "graph" => Class::Graph,
        "lower" => Class::Lower,
        "print" => Class::Print,
        "punct" => Class::Punct,
        "space" => Class::Space,
        "upper" => Class::Upper,
        "xdigit" => Class::Xdigit,
        _ => return None,
    })
}

/// Read `[:name:]`, `[.x.]`, or `[=x=]` at the start of the text.
fn bracketed(chars: &[Char]) -> Option<(char, String, usize)> {
    let plain = |i: usize| match chars.get(i) {
        Some((Unit::Scalar(c), false)) => Some(*c),
        _ => None,
    };
    let kind = plain(1).filter(|c| plain(0) == Some('[') && ":.=".contains(*c))?;
    let mut name = String::new();
    let mut i = 2;
    loop {
        if plain(i) == Some(kind) && plain(i + 1) == Some(']') && !name.is_empty() {
            return Some((kind, name, i + 2));
        }
        name.push(chars.get(i)?.0.scalar()?);
        i += 1;
    }
}

/// Read a bracket expression after its `[`, if it is closed.
fn set(chars: &[Char]) -> Option<(Token, usize)> {
    let is = |i: usize, c: char| chars.get(i) == Some(&(Unit::Scalar(c), false));
    let mut i = 0;
    let negated = is(0, '!') || is(0, '^');
    i += usize::from(negated);
    let first = i;
    let mut items = Vec::new();
    loop {
        if is(i, ']') && i > first {
            return Some((Token::Set { negated, items }, i + 1));
        }
        let mut low = chars.get(i)?.0;
        if let Some((kind, name, len)) = bracketed(&chars[i..]) {
            i += len;
            if kind == ':' {
                items.push(Element::Class(class(&name)?));
                continue;
            }
            let mut name = name.chars();
            low = Unit::Scalar(name.next().filter(|_| name.next().is_none())?);
        } else {
            if is(i, '\\') {
                i += 1;
                low = chars.get(i)?.0;
            }
            i += 1;
        }
        let mut high = low;
        if is(i, '-') && !is(i + 1, ']') && i + 1 < chars.len() {
            i += 1;
            if let Some((_, name, len)) = bracketed(&chars[i..]) {
                high = Unit::Scalar(name.chars().next()?);
                i += len;
            } else {
                i += usize::from(is(i, '\\'));
                high = chars.get(i)?.0;
                i += 1;
            }
        }
        items.push(Element::Range(low, high));
    }
}

impl Pattern {
    pub fn new(text: &Text, charset: Charset) -> Self {
        let mut chars = Vec::new();
        for (start, unit) in charset.unit_indices(text.bytes()) {
            chars.push((unit, text.is_quoted(start)));
        }
        Self::from_chars(&chars, charset)
    }

    fn from_chars(chars: &[Char], charset: Charset) -> Self {
        let mut tokens = Vec::new();
        let mut i = 0;
        while let Some(&(unit, quoted)) = chars.get(i) {
            i += 1;
            let special = unit.scalar().filter(|_| !quoted);
            tokens.push(match special {
                Some('*') => {
                    if matches!(tokens.last(), Some(Token::Many)) {
                        continue;
                    }
                    Token::Many
                }
                Some('?') => Token::Any,
                Some('[') => match set(&chars[i..]) {
                    Some((token, len)) => {
                        i += len;
                        token
                    }
                    None => Token::One(unit),
                },
                Some('\\') if i < chars.len() => {
                    i += 1;
                    Token::One(chars[i - 1].0)
                }
                _ => Token::One(unit),
            });
        }
        Self(tokens, charset)
    }

    /// The whole pattern as text, when it has no special characters.
    fn literal(&self) -> Option<Vec<u8>> {
        let mut text = bu_bytes::ByteString::default();
        for token in &self.0 {
            let Token::One(unit) = token else { return None };
            text.push_unit(*unit);
        }
        Some(text.0)
    }

    /// Follow the ways to match side by side, so the time is the product of the
    /// lengths. `accept` gets the length of each prefix that matches, in
    /// order, and stops the scan by returning true.
    fn scan(
        &self,
        units: impl Iterator<Item = Unit>,
        reversed: bool,
        mut accept: impl FnMut(usize) -> bool,
    ) {
        let count = self.0.len();
        let token = |i: usize| &self.0[if reversed { count - 1 - i } else { i }];
        // A position stands for the tokens before it. `*` also matches an empty string, so reaching it reaches the next one.
        let reach = |states: &mut [bool]| {
            for i in 0..count {
                if states[i] && matches!(token(i), Token::Many) {
                    states[i + 1] = true;
                }
            }
        };
        let mut states = vec![false; count + 1];
        states[0] = true;
        reach(&mut states);
        let mut len = 0;
        if states[count] && accept(0) {
            return;
        }
        let mut next = vec![false; count + 1];
        for unit in units {
            len += unit.width();
            next.fill(false);
            let mut alive = false;
            for i in 0..count {
                if states[i] && token(i).matches(unit) {
                    let stays = matches!(token(i), Token::Many);
                    next[if stays { i } else { i + 1 }] = true;
                    alive = true;
                }
            }
            if !alive {
                return;
            }
            reach(&mut next);
            std::mem::swap(&mut states, &mut next);
            if states[count] && accept(len) {
                return;
            }
        }
    }

    /// A pattern in which only a backslash quotes.
    pub fn plain(text: &[u8], charset: Charset) -> Self {
        let mut chars: Vec<Char> = Vec::new();
        let mut quoted = false;
        for unit in charset.units(text) {
            if !quoted && unit.scalar() == Some('\\') {
                quoted = true;
            } else {
                chars.push((unit, quoted));
                quoted = false;
            }
        }
        Self::from_chars(&chars, charset)
    }

    pub fn matches(&self, text: &[u8]) -> bool {
        if let Some(own) = self.literal() {
            return own == text;
        }
        let mut whole = false;
        self.scan(self.1.units(text), false, |len| {
            whole = len == text.len();
            false
        });
        whole
    }

    /// Remove the shortest or longest part that matches at one end.
    pub fn trim<'a>(&self, text: &'a [u8], suffix: bool, longest: bool) -> &'a [u8] {
        let mut found = 0;
        let accept = |len| {
            found = len;
            !longest
        };
        if suffix {
            self.scan(self.1.units(text).rev(), true, accept);
            &text[..text.len() - found]
        } else {
            self.scan(self.1.units(text), false, accept);
            &text[found..]
        }
    }
}

/// Whether a field can name more than itself.
pub fn is_active(text: &Text) -> bool {
    text.bytes()
        .iter()
        .enumerate()
        .any(|(i, b)| b"*?[".contains(b) && !text.is_quoted(i))
}

/// The existing paths that match, sorted. The list can be empty.
pub fn glob(text: &Text, charset: Charset) -> Vec<Vec<u8>> {
    let mut found = Vec::new();
    // Paths still to extend, with the place in the text each has reached.
    let mut paths = vec![(Vec::new(), 0)];
    while let Some((prefix, start)) = paths.pop() {
        walk(prefix, text, start, charset, &mut paths, &mut found);
    }
    found.sort_unstable();
    found
}

/// Extend a path by one component.
fn walk(
    mut prefix: Vec<u8>,
    text: &Text,
    mut start: usize,
    charset: Charset,
    paths: &mut Vec<(Vec<u8>, usize)>,
    found: &mut Vec<Vec<u8>>,
) {
    let bytes = text.bytes();
    while bytes.get(start) == Some(&b'/') {
        prefix.push(b'/');
        start += 1;
    }
    let path = |name: &[u8]| Path::new(std::ffi::OsStr::from_bytes(name)).to_owned();
    if start == bytes.len() {
        if fs::symlink_metadata(path(&prefix)).is_ok() {
            found.push(prefix);
        }
        return;
    }
    let end = bytes[start..]
        .iter()
        .position(|&b| b == b'/')
        .map_or(bytes.len(), |i| start + i);
    let chars: Vec<Char> = charset
        .unit_indices(&bytes[start..end])
        .map(|(i, unit)| (unit, text.is_quoted(start + i)))
        .collect();
    let pattern = Pattern::from_chars(&chars, charset);
    if let Some(name) = pattern.literal() {
        prefix.extend(name);
        paths.push((prefix, end));
        return;
    }
    let dot = matches!(pattern.0.first(), Some(Token::One(Unit::Scalar('.'))));
    let directory = if prefix.is_empty() { b"." } else { &prefix[..] };
    let Ok(entries) = fs::read_dir(path(directory)) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.as_bytes();
        if name.starts_with(b".") && !dot || !pattern.matches(name) {
            continue;
        }
        let mut next = prefix.clone();
        next.extend(name);
        if end == bytes.len() {
            found.push(next);
        } else if fs::metadata(path(&next)).is_ok_and(|m| m.is_dir()) {
            paths.push((next, end));
        }
    }
}
