//! Text, hex, and Base64 fields in getfattr dumps.
use std::io::{self, Write};

#[derive(Clone, Copy, Default)]
pub enum Encoding {
    #[default]
    Auto,
    Text,
    Hex,
    Base64,
}

pub fn name(bytes: &[u8], out: &mut impl Write) -> io::Result<()> {
    for &b in bytes {
        match b {
            b'\n' | b'\r' | b'\\' | b'=' => write!(out, "\\{b:03o}")?,
            _ => out.write_all(&[b])?,
        }
    }
    Ok(())
}

pub fn encode(value: &[u8], encoding: Encoding, out: &mut impl Write) -> io::Result<()> {
    if value.is_empty() {
        return Ok(());
    }
    let encoding = if matches!(encoding, Encoding::Auto)
        && value.iter().filter(|&&b| !(32..127).contains(&b)).count() * 8 > value.len()
    {
        Encoding::Base64
    } else {
        encoding
    };
    match encoding {
        Encoding::Base64 => {
            out.write_all(b"0s")?;
            basenc::write_base64(value, out)
        }
        Encoding::Hex => {
            out.write_all(b"0x")?;
            for b in value {
                write!(out, "{b:02x}")?;
            }
            Ok(())
        }
        _ => {
            out.write_all(b"\"")?;
            for &b in value {
                match b {
                    b'\\' | b'"' => out.write_all(&[b'\\', b])?,
                    0 | b'\n' | b'\r' => write!(out, "\\{b:03o}")?,
                    _ => out.write_all(&[b])?,
                }
            }
            out.write_all(b"\"")
        }
    }
}

pub fn unescape(mut s: &[u8]) -> Vec<u8> {
    let mut result = Vec::with_capacity(s.len());
    while let Some((&b, tail)) = s.split_first() {
        s = tail;
        if b == b'\\' {
            match s {
                [x @ (b'\\' | b'"'), rest @ ..] => {
                    result.push(*x);
                    s = rest;
                    continue;
                }
                [a @ b'0'..=b'3', b @ b'0'..=b'7', c @ b'0'..=b'7', rest @ ..] => {
                    result.push((a - b'0') * 64 + (b - b'0') * 8 + (c - b'0'));
                    s = rest;
                    continue;
                }
                _ => (),
            }
        }
        result.push(b)
    }
    result
}

pub fn decode(s: &[u8]) -> io::Result<Vec<u8>> {
    match s {
        [b'0', b'x' | b'X', hex @ ..] => {
            let invalid = || io::Error::other("bad input encoding");
            hex.chunks(2)
                .map(|pair| {
                    let [a, b] = pair else { return Err(invalid()) };
                    let high = char::from(*a).to_digit(16).ok_or_else(invalid)?;
                    let low = char::from(*b).to_digit(16).ok_or_else(invalid)?;
                    Ok((high * 16 + low) as u8)
                })
                .collect()
        }
        [b'0', b's' | b'S', data @ ..] => {
            basenc::decode_base64(data).ok_or_else(|| io::Error::other("bad input encoding"))
        }
        [b'"', text @ .., b'"'] => Ok(unescape(text)),
        _ => Ok(unescape(s)),
    }
}
