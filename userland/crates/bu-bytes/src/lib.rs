//! Lossless UTF-8 locale text. A malformed byte occupies one position
//! and is distinct from every Unicode scalar, including U+FFFD.
#![forbid(unsafe_code)]
use std::{
    env,
    ffi::{OsStr, OsString},
    fmt,
    ops::{Deref, DerefMut},
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::Path,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Unit {
    Scalar(char),
    Invalid(u8),
}
impl Unit {
    pub fn width(self) -> usize {
        match self {
            Self::Scalar(c) => c.len_utf8(),
            Self::Invalid(_) => 1,
        }
    }
    pub fn scalar(self) -> Option<char> {
        match self {
            Self::Scalar(c) => Some(c),
            Self::Invalid(_) => None,
        }
    }
    pub fn equal(self, other: Self, compare: impl FnOnce(char, char) -> bool) -> bool {
        match (self, other) {
            (Self::Scalar(a), Self::Scalar(b)) => compare(a, b),
            _ => self == other,
        }
    }
}

// Validate only the prospective scalar. Validating the remaining suffix
// on every step would make repeated searches quadratic.
fn first(s: &[u8]) -> Unit {
    let n = match s[0] {
        0..=127 => return Unit::Scalar(s[0] as char),
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        b => return Unit::Invalid(b),
    };
    s.get(..n)
        .and_then(|b| std::str::from_utf8(b).ok())
        .and_then(|v| v.chars().next())
        .map_or(Unit::Invalid(s[0]), Unit::Scalar)
}

pub struct Units<'a>(&'a [u8]);
impl Iterator for Units<'_> {
    type Item = Unit;
    fn next(&mut self) -> Option<Unit> {
        if self.0.is_empty() {
            return None;
        }
        let u = first(self.0);
        self.0 = &self.0[u.width()..];
        Some(u)
    }
}
impl DoubleEndedIterator for Units<'_> {
    fn next_back(&mut self) -> Option<Unit> {
        let b = *self.0.last()?;
        let end = self.0.len();
        let mut start = end - 1;
        while start > 0 && end - start < 4 && self.0[start] & 0xc0 == 0x80 {
            start -= 1
        }
        let u = first(&self.0[start..]);
        let u = if start + u.width() == end {
            u
        } else {
            Unit::Invalid(b)
        };
        self.0 = &self.0[..end - u.width()];
        Some(u)
    }
}

pub trait ByteSlice {
    fn units(&self) -> Units<'_>;
    fn unit_indices(&self) -> impl Iterator<Item = (usize, Unit)> {
        self.units().scan(0, |i, u| {
            let pos = *i;
            *i += u.width();
            Some((pos, u))
        })
    }
    fn is_boundary(&self, pos: usize) -> bool;
    fn diagnostic(&self) -> DisplayBytes<'_>;
}
impl ByteSlice for [u8] {
    fn units(&self) -> Units<'_> {
        Units(self)
    }
    fn is_boundary(&self, pos: usize) -> bool {
        if pos > self.len() {
            return false;
        }
        if self.get(pos).is_none_or(|b| b & 0xc0 != 0x80) {
            return true;
        }
        !(pos.saturating_sub(3)..pos).any(|i| i + first(&self[i..]).width() > pos)
    }
    fn diagnostic(&self) -> DisplayBytes<'_> {
        DisplayBytes(self)
    }
}

pub struct DisplayBytes<'a>(&'a [u8]);
impl fmt::Display for DisplayBytes<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for chunk in self.0.utf8_chunks() {
            f.write_str(chunk.valid())?;
            for b in chunk.invalid() {
                write!(f, "\\{b:03o}")?
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ByteString(pub Vec<u8>);
impl ByteString {
    pub fn as_os_str(&self) -> &OsStr {
        OsStr::from_bytes(self)
    }
    pub fn push_unit(&mut self, u: Unit) {
        match u {
            Unit::Scalar(c) => self.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
            Unit::Invalid(b) => self.push(b),
        }
    }
}
impl FromIterator<Unit> for ByteString {
    fn from_iter<I: IntoIterator<Item = Unit>>(iter: I) -> Self {
        let mut s = Self::default();
        for u in iter {
            s.push_unit(u)
        }
        s
    }
}
impl From<&OsStr> for ByteString {
    fn from(s: &OsStr) -> Self {
        Self(s.as_bytes().to_vec())
    }
}
impl From<OsString> for ByteString {
    fn from(s: OsString) -> Self {
        Self(s.into_vec())
    }
}
impl AsRef<Path> for ByteString {
    fn as_ref(&self) -> &Path {
        Path::new(self.as_os_str())
    }
}
impl Deref for ByteString {
    type Target = Vec<u8>;
    fn deref(&self) -> &Vec<u8> {
        &self.0
    }
}
impl DerefMut for ByteString {
    fn deref_mut(&mut self) -> &mut Vec<u8> {
        &mut self.0
    }
}
impl fmt::Display for ByteString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.diagnostic().fmt(f)
    }
}
pub fn args() -> impl Iterator<Item = ByteString> {
    env::args_os().map(ByteString::from)
}
pub fn var(key: impl AsRef<OsStr>) -> Option<ByteString> {
    env::var_os(key).map(ByteString::from)
}

/// The first line a Wonderland command prints for its version option,
/// without the newline. Commands whose reference prints more lines (license,
/// features) print them after this one. It lives here, below bu-diag, so the
/// toolchain's bar can share it without bu-diag's system dependencies.
pub fn version_line(name: &str, version: &str) -> String {
    format!("{name} (Breenix Wonderland) {version}")
}

#[test]
fn malformed_sequences_have_symmetric_boundaries() {
    let bytes = b"\xe2\x82\xf0\x9f\x90\x88\x80\xed\xa0\x80\xff\xef\xbf\xbd";
    let forward: Vec<_> = bytes.units().collect();
    assert!(forward.iter().copied().rev().eq(bytes.units().rev()));
    assert_eq!(
        (0..=bytes.len())
            .filter(|&i| bytes.is_boundary(i))
            .collect::<Vec<_>>(),
        [0, 1, 2, 6, 7, 8, 9, 10, 11, 14]
    );
    assert_eq!(forward.into_iter().collect::<ByteString>().0, bytes);
    assert_eq!(bytes[..2].diagnostic().to_string(), "\\342\\202");
}
