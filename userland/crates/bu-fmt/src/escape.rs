//! The same byte escapes occur in three contexts. Only printf interprets
//! Unicode, and its format counts the leading zero as an octal digit.
use std::io::{self, Write};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Echo,
    Format,
    Argument,
}

fn digits(input: &mut &[u8], base: u32, limit: usize) -> (u32, usize) {
    let mut value = 0;
    for count in 0..limit {
        let Some(digit) = input.first().and_then(|b| char::from(*b).to_digit(base)) else {
            return (value, count);
        };
        value = value * base + digit;
        *input = &input[1..];
    }
    (value, limit)
}

/// Decode one escape after a backslash. False means \c ended all output.
pub fn one(out: &mut impl Write, input: &mut &[u8], mode: Mode) -> io::Result<bool> {
    let Some((&code, rest)) = input.split_first() else {
        out.write_all(b"\\")?;
        return Ok(true);
    };
    *input = rest;
    let byte = match code {
        b'c' => return Ok(false),
        b'a' => 7,
        b'b' => 8,
        b'e' => 27,
        b'f' => 12,
        b'n' => 10,
        b'r' => 13,
        b't' => 9,
        b'v' => 11,
        b'\\' => code,
        b'"' if mode != Mode::Echo => code,
        b'0' if mode != Mode::Format => digits(input, 8, 3).0 as u8,
        b'0'..=b'7' if mode != Mode::Echo => {
            let (tail, count) = digits(input, 8, 2);
            ((u32::from(code - b'0') << (count * 3)) + tail) as u8
        }
        b'x' => match digits(input, 16, 2) {
            (_, 0) if mode == Mode::Echo => {
                out.write_all(b"\\")?;
                code
            }
            (_, 0) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "missing hexadecimal number in escape",
                ))
            }
            (value, _) => value as u8,
        },
        b'u' | b'U' if mode != Mode::Echo => {
            let len = if code == b'u' { 4 } else { 8 };
            let (value, count) = digits(input, 16, len);
            if count != len {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "missing hexadecimal number in escape '\\{}'",
                        char::from(code)
                    ),
                ));
            }
            let ch = char::from_u32(value)
                .filter(|_| value >= 0xa0 || matches!(value, 0x24 | 0x40 | 0x60))
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!(
                            "invalid universal character name \\{}{value:0len$x}",
                            char::from(code)
                        ),
                    )
                })?;
            write!(out, "{ch}")?;
            return Ok(true);
        }
        _ => {
            out.write_all(b"\\")?;
            code
        }
    };
    out.write_all(&[byte])?;
    Ok(true)
}

/// Expand one echo operand or printf %b argument.
pub fn expand(out: &mut impl Write, mut bytes: &[u8], mode: Mode) -> io::Result<bool> {
    while let Some(n) = bytes.iter().position(|b| *b == b'\\') {
        out.write_all(&bytes[..n])?;
        bytes = &bytes[n + 1..];
        if !one(out, &mut bytes, mode)? {
            return Ok(false);
        }
    }
    out.write_all(bytes)?;
    Ok(true)
}
