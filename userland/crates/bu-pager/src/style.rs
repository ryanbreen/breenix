//! less(1) -D color grammar and ECMA-48 SGR. Default palette from the
//! status capture. Only numeric SGR parameters reach the terminal.
use super::Options;
use std::{
    borrow::Cow,
    io::{self, Write},
};

pub fn color(mut spec: &[u8]) -> io::Result<Vec<u8>> {
    let mut sgr = Vec::new();
    let invalid = || io::Error::other("invalid color");
    if let Some(s) = spec.strip_prefix(b"+") {
        sgr.push(b'+');
        spec = s
    }
    let numeric = spec.iter().any(|b| b.is_ascii_digit() || *b == b'.');
    for bg in [false, true] {
        let Some((&c, rest)) = spec.split_first() else {
            break;
        };
        if numeric {
            let count = spec
                .iter()
                .take_while(|b| b.is_ascii_digit() || **b == b'-')
                .count();
            let num = &spec[..count];
            spec = &spec[count..];
            if !num.is_empty() && num != b"-" {
                let code = std::str::from_utf8(num)
                    .ok()
                    .and_then(|s| s.parse::<u8>().ok())
                    .ok_or_else(invalid)?;
                write!(sgr, "\x1b[{};5;{code}m", if bg { 48 } else { 38 })?;
            }
            if let Some(s) = spec.strip_prefix(b".") {
                spec = s
            } else {
                break;
            }
        } else if c == b'-' {
            spec = rest
        } else if let Some(n) = b"krgybmcw"
            .iter()
            .position(|&x| x == c.to_ascii_lowercase())
        {
            let code = n + if bg { 40 } else { 30 } + if c.is_ascii_uppercase() { 60 } else { 0 };
            write!(sgr, "\x1b[{code}m")?;
            spec = rest;
        } else {
            break;
        }
    }
    for c in spec {
        let n = match c {
            b's' | b'~' => 7,
            b'u' | b'_' => 4,
            b'd' | b'*' => 1,
            b'l' | b'&' => 5,
            _ => return Err(invalid()),
        };
        write!(sgr, "\x1b[{n}m")?;
    }
    Ok(sgr)
}

impl Options {
    pub fn style(&self, kind: u8) -> Cow<'_, [u8]> {
        let (class, normal): (u8, &[u8]) = match kind {
            b'N' | b'd' => (b'd', b"\x1b[1m"),
            b'u' => (b'u', b"\x1b[4m"),
            _ => (b's', b"\x1b[7m"),
        };
        if self.use_color {
            if let Some(s) = self.colors.get(&kind) {
                return Cow::Owned(
                    [if class == b'd' { normal } else { b"" }, s.as_slice()].concat(),
                );
            }
            // less 668 --use-color, xterm (status and search).
            let palette: &[u8] = match kind {
                b'P' => b"\x1b[30;106m",
                b'S' => b"\x1b[30;102m",
                b'W' => b"\x1b[30;103m",
                b'E' => b"\x1b[97;41m",
                b'C' => b"\x1b[30;101m",
                b'H' => b"\x1b[97;44m",
                _ => b"",
            };
            if !palette.is_empty() {
                return Cow::Borrowed(palette);
            }
        }
        if let Some(s) = self.colors.get(&class) {
            return if let Some(extra) = s.strip_prefix(b"+") {
                Cow::Owned([normal, extra].concat())
            } else {
                Cow::Borrowed(s)
            };
        }
        Cow::Borrowed(normal)
    }
}
