//! Time zone compilation and inspection from zic(8), zdump(8), and RFC 8536.
#![forbid(unsafe_code)]
mod binary;
mod calendar;
mod compiler;
mod dump;
mod posix;
mod source;
use calendar::*;
pub use compiler::zic;
pub use dump::zdump;
use source::*;
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{self, Read, Write},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::ExitCode,
};

type Result<T> = std::result::Result<T, &'static str>;
const BAD: &str = "invalid time zone data";
#[derive(Clone, PartialEq, Eq)]
struct Kind {
    offset: i64,
    dst: bool,
    name: Vec<u8>,
}
impl Kind {
    fn unknown() -> Self {
        Self {
            offset: 0,
            dst: false,
            name: b"-00".to_vec(),
        }
    }
}
struct Zone {
    initial: Kind,
    changes: Vec<(i64, Kind)>,
    // Last explicit transition before the recurring footer takes over.
    footer_start: Option<i64>,
    tail: String,
    leaps: Vec<(i64, i32)>,
}
impl Zone {
    fn new(initial: Kind) -> Self {
        Self {
            initial,
            changes: vec![],
            footer_start: None,
            tail: String::new(),
            leaps: vec![],
        }
    }
    fn at(&self, t: i64) -> &Kind {
        let i = self.changes.partition_point(|(s, _)| *s <= t);
        if i == 0 {
            &self.initial
        } else {
            &self.changes[i - 1].1
        }
    }
    fn change(&mut self, t: i64, k: Kind) {
        if self.changes.last().is_some_and(|(s, _)| *s == t) {
            self.changes.pop();
        }
        if t == i64::MIN {
            self.initial = k
        } else if self.at(t) != &k {
            self.changes.push((t, k))
        }
    }
}
/// Validate both transport framing and referenced local time types.
pub fn valid(bytes: &[u8]) -> bool {
    Zone::decode(bytes, 1970).is_ok()
}
fn input(path: &OsStr) -> io::Result<Vec<u8>> {
    if path != "-" {
        return bounded(fs::File::open(path)?);
    }
    bounded(io::stdin().lock())
}

fn bounded(reader: impl Read) -> io::Result<Vec<u8>> {
    const MAX: u64 = 16 * 1024 * 1024;
    let mut data = vec![];
    reader.take(MAX + 1).read_to_end(&mut data)?;
    if data.len() as u64 > MAX {
        return Err(io::Error::other("time zone input too large"));
    }
    Ok(data)
}
fn fail(cmd: &str, arg: &OsStr, message: impl std::fmt::Display) -> ExitCode {
    let mut err = io::stderr().lock();
    let _ = write!(err, "{cmd}: ");
    if !arg.is_empty() {
        let _ = err.write_all(arg.as_bytes());
        let _ = err.write_all(b": ");
    }
    let _ = writeln!(err, "{message}");
    ExitCode::FAILURE
}
#[cfg(test)]
mod tests;
