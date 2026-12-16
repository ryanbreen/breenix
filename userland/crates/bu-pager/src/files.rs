//! less(1) -t, -T, :e and :t. Read traditional ctags(1) records as
//! bytes. A tag address is a decimal line or a delimited search.
//! Skip other address forms.
use super::{Options, Source};
use std::{
    ffi::OsString,
    io::{self, BufRead},
    os::unix::ffi::OsStringExt,
};

pub enum Address {
    Line(usize),
    Pattern(bu_regex::Regex, bool),
}
impl Address {
    pub fn locate(&self, src: &mut Source) -> io::Result<usize> {
        match self {
            Self::Line(n) => src.line(0, n.saturating_sub(1)),
            Self::Pattern(re, back) => {
                let mut at = if *back { src.len } else { 0 };
                while if *back { at > 0 } else { at < src.len } {
                    let (start, end) = if *back {
                        (src.prev(at, false)?, at)
                    } else {
                        (at, src.next(at, false)?)
                    };
                    if re
                        .is_match_bytes(&src.text(start, end)?)
                        .map_err(io::Error::other)?
                    {
                        return Ok(start);
                    }
                    at = if *back { start } else { end };
                }
                Err(io::Error::other("tag pattern not found"))
            }
        }
    }
}
impl Options {
    pub fn tags(&mut self, tag: &[u8]) -> io::Result<Vec<Address>> {
        let mut files = Vec::new();
        let mut addresses = Vec::new();
        let reader = io::BufReader::new(std::fs::File::open(&self.tags)?);
        for line in reader.split(b'\n') {
            let line = line?;
            let mut parts = line.split(|c| *c == b'\t');
            if parts.next() != Some(tag) {
                continue;
            }
            let (Some(path), Some(address)) = (parts.next(), parts.next()) else {
                continue;
            };
            let address = address.trim_ascii_end();
            let address = address.strip_suffix(b";\"").unwrap_or(address);
            let dest = if let Some((&sep @ (b'/' | b'?'), s)) = address.split_first() {
                let s = s.strip_suffix(&[sep]).unwrap_or(s);
                Address::Pattern(
                    bu_regex::Regex::new_bytes(
                        s,
                        bu_regex::Options {
                            extended: false,
                            ..Default::default()
                        },
                    )
                    .map_err(io::Error::other)?,
                    sep == b'?',
                )
            } else {
                let Some(n) = std::str::from_utf8(address)
                    .ok()
                    .and_then(|s| s.parse().ok())
                else {
                    continue;
                };
                Address::Line(n)
            };
            files.push(OsString::from_vec(path.to_vec()));
            addresses.push(dest)
        }
        if files.is_empty() {
            return Err(io::Error::other("tag not found"));
        }
        self.files = files;
        self.tag = Some(tag.to_vec());
        Ok(addresses)
    }

    pub fn examine(&self, bytes: &[u8]) -> Vec<OsString> {
        let mut words = Vec::new();
        let mut word = Vec::new();
        let mut quoted = false;
        let mut iter = bytes.iter().copied();
        while let Some(b) = iter.next() {
            if b == b'\\' {
                word.push(iter.next().unwrap_or(b))
            } else if b == if quoted { self.quotes.1 } else { self.quotes.0 } {
                quoted = !quoted
            } else if !quoted && b.is_ascii_whitespace() {
                if !word.is_empty() {
                    words.push(OsString::from_vec(std::mem::take(&mut word)))
                }
            } else {
                word.push(b)
            }
        }
        if !word.is_empty() {
            words.push(OsString::from_vec(word))
        }
        words
    }
}

pub fn modeline(text: &[u8]) -> Option<Vec<usize>> {
    for name in [b"vim:".as_slice(), b"vi:", b"ex:", b"less:"] {
        let Some(at) = text.windows(name.len()).position(|s| s == name) else {
            continue;
        };
        let mut body = text[at + name.len()..].trim_ascii_start();
        if let Some(set) = body.strip_prefix(b"set ") {
            body = set.split(|&c| c == b':').next()?
        } else if name == b"less:" {
            continue;
        }
        for field in body.split(|c| c.is_ascii_whitespace() || *c == b':') {
            if let Some(stops) = field
                .strip_prefix(b"ts=")
                .or_else(|| field.strip_prefix(b"tabstop="))
            {
                return super::options::tabs(stops).ok();
            }
        }
    }
    None
}
