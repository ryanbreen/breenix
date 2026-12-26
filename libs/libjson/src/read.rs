//! The reader.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::{Error, FromJson, Map, Number, Value};

/// How many arrays and objects can be around a value. Each takes stack to read.
const DEEPEST: usize = 128;

type Result<T, E = String> = core::result::Result<T, E>;

/// Read one value, with nothing but white space around it. An error says the line and the
/// column, both from 1.
pub fn from_str<T: FromJson>(text: &str) -> Result<T, Error> {
    let mut reader = Reader { text, at: 0 };
    let value = reader
        .value(0)
        .and_then(|value| {
            reader.space();
            match reader.peek() {
                None => Ok(value),
                Some(_) => Err("text after the end of the value".into()),
            }
        })
        .map_err(|reason| {
            let (line, column) = place(&text[..reader.at]);
            Error(format!("line {line}, column {column}: {reason}"))
        })?;
    T::from_json(value)
}

/// Read one value from UTF-8.
pub fn from_slice<T: FromJson>(bytes: &[u8]) -> Result<T, Error> {
    match core::str::from_utf8(bytes) {
        Ok(text) => from_str(text),
        Err(error) => {
            let good = core::str::from_utf8(&bytes[..error.valid_up_to()]).unwrap_or_default();
            let (line, column) = place(good);
            Err(Error(format!("line {line}, column {column}: a byte that is not UTF-8")))
        }
    }
}

/// The line and the column after `read`.
fn place(read: &str) -> (usize, usize) {
    let start = read.rfind('\n').map_or(0, |newline| newline + 1);
    (read.matches('\n').count() + 1, read[start..].chars().count() + 1)
}

struct Reader<'a> {
    text: &'a str,
    /// The byte to read next, or after an error the place of it.
    at: usize,
}

impl Reader<'_> {
    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    /// Go over the byte if it is next.
    fn take(&mut self, byte: u8) -> bool {
        let found = self.peek() == Some(byte);
        self.at += usize::from(found);
        found
    }

    fn space(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
    }

    /// The value that comes next, inside `depth` arrays and objects.
    fn value(&mut self, depth: usize) -> Result<Value> {
        self.space();
        if depth > DEEPEST {
            return Err(format!("more than {DEEPEST} arrays and objects in one another"));
        }
        match self.peek() {
            Some(b'"') => self.string().map(Value::String),
            Some(b'-' | b'0'..=b'9') => self.number().map(Value::Number),
            Some(b'[') => {
                let mut items = Vec::new();
                self.list(b']', |reader| {
                    items.push(reader.value(depth + 1)?);
                    Ok(())
                })?;
                Ok(Value::Array(items))
            }
            Some(b'{') => {
                let mut members = Map::new();
                self.list(b'}', |reader| {
                    let start = reader.at;
                    if reader.peek() != Some(b'"') {
                        return Err("expected a name in quotes".into());
                    }
                    let name = reader.string()?;
                    if members.contains_key(&name) {
                        reader.at = start;
                        return Err(format!("the name {name:?} is twice in one object"));
                    }
                    reader.space();
                    if !reader.take(b':') {
                        return Err(format!("expected a colon after {name:?}"));
                    }
                    members.insert(name, reader.value(depth + 1)?);
                    Ok(())
                })?;
                Ok(Value::Object(members))
            }
            _ => {
                let words = [("null", Value::Null), ("true", Value::Bool(true)), ("false", Value::Bool(false))];
                for (word, value) in words {
                    if self.text[self.at..].starts_with(word) {
                        self.at += word.len();
                        return Ok(value);
                    }
                }
                Err("expected a value".into())
            }
        }
    }

    /// The items of an array or an object, from its first bracket to its last.
    fn list(&mut self, end: u8, mut item: impl FnMut(&mut Self) -> Result<()>) -> Result<()> {
        self.at += 1;
        self.space();
        if self.take(end) {
            return Ok(());
        }
        loop {
            self.space();
            item(self)?;
            self.space();
            if self.take(end) {
                return Ok(());
            }
            if !self.take(b',') {
                return Err(format!("expected a comma or {:?}", char::from(end)));
            }
        }
    }

    fn digits(&mut self) -> Result<()> {
        let start = self.at;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.at += 1;
        }
        if self.at == start {
            return Err("expected a digit".into());
        }
        Ok(())
    }

    fn number(&mut self) -> Result<Number> {
        let start = self.at;
        let negative = self.take(b'-');
        // A zero ends the whole part, so that 012 is an error at the 1.
        if !self.take(b'0') {
            self.digits()?;
        } else if matches!(self.peek(), Some(b'0'..=b'9')) {
            return Err("a number cannot begin with 0".into());
        }
        let whole = self.at;
        if self.take(b'.') {
            self.digits()?;
        }
        if self.take(b'e') || self.take(b'E') {
            if !self.take(b'+') {
                self.take(b'-');
            }
            self.digits()?;
        }
        let text = &self.text[start..self.at];
        // No integer is a zero below zero, so -0 is a number with a fraction.
        let number = if self.at > whole || text == "-0" {
            text.parse().ok().and_then(Number::from_f64)
        } else if negative {
            text.parse::<i64>().ok().map(Number::from)
        } else {
            text.parse::<u64>().ok().map(Number::from)
        };
        number.ok_or_else(|| {
            self.at = start;
            "a number that does not fit in 64 bits".into()
        })
    }

    fn string(&mut self) -> Result<String> {
        self.at += 1;
        let mut out = String::new();
        loop {
            // Quotes, backslashes, and control characters are one byte in UTF-8, and no
            // part of another character, so the text can be cut at them.
            let rest = &self.text[self.at..];
            let plain = rest
                .bytes()
                .position(|b| matches!(b, b'"' | b'\\' | 0..=0x1f))
                .unwrap_or(rest.len());
            out.push_str(&rest[..plain]);
            self.at += plain;
            if self.take(b'"') {
                return Ok(out);
            }
            match self.peek() {
                None => return Err("a string without its last quote".into()),
                Some(b'\\') => {
                    let start = self.at;
                    match self.escape() {
                        Ok(c) => out.push(c),
                        Err(reason) => {
                            self.at = start;
                            return Err(reason);
                        }
                    }
                }
                Some(_) => return Err("a control character in a string needs an escape".into()),
            }
        }
    }

    fn escape(&mut self) -> Result<char> {
        self.at += 1;
        if self.take(b'/') {
            return Ok('/');
        }
        for (letter, meaning) in crate::write::LETTERS {
            if self.take(letter) {
                return Ok(char::from(meaning));
            }
        }
        if !self.take(b'u') {
            return Err("no such escape".into());
        }
        let first = self.unit()?;
        // A character past U+FFFF is a pair of UTF-16 units, each with its own escape.
        let pair = (0xd800..0xdc00).contains(&first) && self.take(b'\\') && self.take(b'u');
        let second = if pair { Some(self.unit()?) } else { None };
        let mut decoded = char::decode_utf16([Some(first), second].into_iter().flatten());
        match (decoded.next(), decoded.next()) {
            (Some(Ok(c)), None) => Ok(c),
            _ => Err("half of a surrogate pair".into()),
        }
    }

    fn unit(&mut self) -> Result<u16> {
        let digits = self.text.as_bytes().get(self.at..self.at + 4);
        let digits = digits.filter(|digits| digits.iter().all(u8::is_ascii_hexdigit));
        let digits = digits.ok_or("expected 4 hexadecimal digits after \\u")?;
        self.at += 4;
        Ok(digits.iter().fold(0, |unit, &digit| {
            unit << 4 | char::from(digit).to_digit(16).unwrap_or(0) as u16
        }))
    }
}
