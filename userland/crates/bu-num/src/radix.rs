use super::{Error, Nat, Number};
use std::{
    fmt::{self, Write},
    str::FromStr,
};

/// Strict decimal input for callers that do not use bc's digit clamping.
impl FromStr for Number {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self, Error> {
        let (neg, body) = sign(s);
        let scale = places(body)?;
        let mut digits = Vec::new();
        for c in body.bytes().rev() {
            match c {
                b'.' => (),
                b'0'..=b'9' => digits.push(c - b'0'),
                _ => return Err(Error::InvalidNumber),
            }
        }
        Ok(Self::new(neg, Nat::new(digits), scale))
    }
}

fn sign(s: &str) -> (bool, &str) {
    (s.starts_with('-'), s.strip_prefix(['-', '+']).unwrap_or(s))
}
fn places(body: &str) -> Result<usize, Error> {
    if body.is_empty() || body == "." {
        return Err(Error::InvalidNumber);
    }
    match body.split_once('.') {
        Some((_, f)) if f.contains('.') => Err(Error::InvalidNumber),
        Some((_, f)) => Ok(f.len()),
        None => Ok(0),
    }
}

/// Unwrapped bc decimal form, e.g. -.25 for negative one quarter.
impl fmt::Display for Number {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_zero() {
            return f.write_str("0");
        }
        if self.negative {
            f.write_char('-')?;
        }
        for i in (0..self.mag.0.len().max(self.scale)).rev() {
            if i + 1 == self.scale {
                f.write_char('.')?;
            }
            f.write_char(char::from(b'0' + self.mag.0.get(i).unwrap_or(&0)))?;
        }
        Ok(())
    }
}

impl Number {
    /// GNU bc accepts uppercase digits through Z. A standalone digit
    /// bypasses clamping, even in base two.
    pub fn from_bc(s: &str, base: u32) -> Result<Self, Error> {
        if !(2..=36).contains(&base) {
            return Err(Error::InvalidBase);
        }
        let (neg, body) = sign(s);
        let scale = places(body)?;
        if base == 10 && body.bytes().all(|c| c.is_ascii_digit() || c == b'.') {
            return s.parse();
        }
        let mut mag = Nat::default();
        for c in body.bytes() {
            let d = match c {
                b'.' => continue,
                b'0'..=b'9' => c - b'0',
                b'A'..=b'Z' => c - b'A' + 10,
                _ => return Err(Error::InvalidNumber),
            };
            let d = u32::from(d);
            mag.step(base, if body.len() == 1 { d } else { d.min(base - 1) });
        }
        if scale != 0 {
            mag = mag.shift(scale).div_rem(&Nat::small(base).pow(scale)).0;
        }
        Ok(Self::new(neg, mag, scale))
    }

    /// Format one number starting at column 0. BC_LINE_LENGTH counts
    /// both continuation bytes. Use 70 for the default or 0 to disable it.
    pub fn bc(&self, base: u32, line_length: usize) -> Result<String, Error> {
        if base < 2 {
            return Err(Error::InvalidBase);
        }
        let raw = if base == 10 || self.is_zero() {
            self.to_string()
        } else {
            self.convert(base)
        };
        let width = match line_length {
            0 => return Ok(raw),
            1 | 2 => 68,
            n => n - 2,
        };
        if raw.len() <= width {
            return Ok(raw);
        }
        let mut out = String::new();
        for (i, c) in raw.chars().enumerate() {
            if i != 0 && i % width == 0 {
                out.push_str("\\\n");
            }
            out.push(c);
        }
        Ok(out)
    }
    fn convert(&self, base: u32) -> String {
        let mut out = String::new();
        if self.negative {
            out.push('-');
        }
        let width = (base - 1).ilog10() as usize + 1;
        let digit = |out: &mut String, d: u32| {
            if base <= 16 {
                out.push(char::from(b"0123456789ABCDEF"[d as usize]));
            } else {
                if !out.ends_with('.') {
                    out.push(' ');
                }
                write!(out, "{d:0width$}").unwrap();
            }
        };
        let mut whole = self.mag.drop_digits(self.scale);
        let mut digits = Vec::new();
        while !whole.zero() {
            digits.push(whole.div_small(base));
        }
        for d in digits.into_iter().rev() {
            digit(&mut out, d);
        }
        if self.scale != 0 {
            out.push('.');
            let mut fraction = Nat::new(self.mag.0[..self.scale.min(self.mag.0.len())].to_vec());
            // Emit the smallest k with base^k >= 10^scale. Keep this
            // comparison integral even near exact powers of ten.
            let mut precision = Nat::small(1);
            while precision.0.len() <= self.scale {
                fraction.step(base, 0);
                let d = fraction
                    .0
                    .iter()
                    .skip(self.scale)
                    .rev()
                    .fold(0u32, |v, &x| 10 * v + u32::from(x));
                digit(&mut out, d);
                fraction.0.truncate(self.scale);
                fraction = Nat::new(fraction.0);
                precision.step(base, 0);
            }
        }
        out
    }
}
