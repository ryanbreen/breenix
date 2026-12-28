//! The writer. Equal values have equal text, but for a zero, which keeps its sign, and reading the
//! text gives the value again.

use alloc::format;
use alloc::string::String;
use core::fmt::{self, Display, Formatter, Write};

use crate::{Number, ToJson, Value, N};

/// The escapes of one letter (RFC 8259, section 7), without `\/`, which only a reader needs.
pub(crate) const LETTERS: [(u8, u8); 7] =
    [(b'"', b'"'), (b'\\', b'\\'), (b'b', 8), (b'f', 12), (b'n', b'\n'), (b'r', b'\r'), (b't', b'\t')];

/// The text on one line, without spaces.
pub fn to_string(value: &(impl ToJson + ?Sized)) -> String {
    let mut out = String::new();
    // Nothing fails to be added to a String.
    let _ = write(&value.to_json(), &mut out, None);
    out
}

/// The text with a line for each item and member, two spaces further in at each depth.
pub fn to_string_pretty(value: &(impl ToJson + ?Sized)) -> String {
    let mut out = String::new();
    let _ = write(&value.to_json(), &mut out, Some(0));
    out
}

/// `{}` is `to_string`, and `{:#}` is `to_string_pretty`.
impl Display for Value {
    fn fmt(&self, out: &mut Formatter<'_>) -> fmt::Result {
        write(self, out, out.alternate().then_some(0))
    }
}

impl Display for Number {
    fn fmt(&self, out: &mut Formatter<'_>) -> fmt::Result {
        number(*self, out)
    }
}

/// Write a value that begins `depth` levels in, or on one line.
fn write(value: &Value, out: &mut impl Write, depth: Option<usize>) -> fmt::Result {
    let inside = depth.map(|depth| depth + 1);
    match value {
        Value::Null => out.write_str("null"),
        Value::Bool(true) => out.write_str("true"),
        Value::Bool(false) => out.write_str("false"),
        Value::Number(n) => number(*n, out),
        Value::String(text) => quote(text, out),
        Value::Array(items) if items.is_empty() => out.write_str("[]"),
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                out.write_str(if index == 0 { "[" } else { "," })?;
                line(out, inside)?;
                write(item, out, inside)?;
            }
            line(out, depth)?;
            out.write_str("]")
        }
        Value::Object(members) if members.is_empty() => out.write_str("{}"),
        Value::Object(members) => {
            for (index, (name, value)) in members.iter().enumerate() {
                out.write_str(if index == 0 { "{" } else { "," })?;
                line(out, inside)?;
                quote(name, out)?;
                out.write_str(if depth.is_some() { ": " } else { ":" })?;
                write(value, out, inside)?;
            }
            line(out, depth)?;
            out.write_str("}")
        }
    }
}

/// Go to a new line, `depth` levels in, if the text has lines.
fn line(out: &mut impl Write, depth: Option<usize>) -> fmt::Result {
    let Some(depth) = depth else { return Ok(()) };
    out.write_str("\n")?;
    (0..depth).try_for_each(|_| out.write_str("  "))
}

fn quote(text: &str, out: &mut impl Write) -> fmt::Result {
    out.write_str("\"")?;
    // What is written already. An escaped character is one byte, and no part of another.
    let mut done = 0;
    for (at, byte) in text.bytes().enumerate() {
        if byte >= b' ' && byte != b'"' && byte != b'\\' {
            continue;
        }
        out.write_str(&text[done..at])?;
        done = at + 1;
        match LETTERS.iter().find(|(_, meaning)| *meaning == byte) {
            Some((letter, _)) => write!(out, "\\{}", char::from(*letter))?,
            None => write!(out, "\\u{byte:04x}")?,
        }
    }
    out.write_str(&text[done..])?;
    out.write_str("\"")
}

/// A float has the fewest digits that read back as it, and always a fraction or an exponent.
fn number(number: Number, out: &mut impl Write) -> fmt::Result {
    match number.0 {
        N::Natural(n) => write!(out, "{n}"),
        N::Negative(n) => write!(out, "{n}"),
        N::Float(n) if n.abs() >= 1e16 => {
            let text = format!("{n:e}");
            let (digits, exponent) = text.split_once('e').unwrap_or((&text, "0"));
            write!(out, "{digits}e+{exponent}")
        }
        N::Float(n) if n != 0.0 && n.abs() < 1e-5 => write!(out, "{n:e}"),
        N::Float(n) if n % 1.0 == 0.0 => write!(out, "{n}.0"),
        N::Float(n) => write!(out, "{n}"),
    }
}
