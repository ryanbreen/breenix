//! Replacing `.so` requests with the files they name (zsoelim(1)). A `.lf`
//! request before and after each file keeps a formatter's messages right.
use crate::{command, page};
use std::{
    ffi::{OsStr, OsString},
    io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

/// How deep files may include each other.
const DEPTH: usize = 10;

/// Too many files are open inside one another.
pub struct TooDeep;

pub struct Expander<'a> {
    pub command: &'a str,
    /// Where relative names are looked up; empty for the current directory.
    pub root: PathBuf,
}

fn control<'a>(line: &'a [u8], name: &[u8]) -> Option<&'a [u8]> {
    line.strip_prefix(b".")?.strip_prefix(name)
}

fn word(text: &[u8]) -> &[u8] {
    text.trim_ascii()
        .split(|b| b.is_ascii_whitespace())
        .next()
        .unwrap_or_default()
}

impl Expander<'_> {
    fn warn(&self, name: &[u8], line: usize, text: &str) {
        let place = format!(":{line}: {text}");
        command::report(self.command, &command::message(&[name, place.as_bytes()]));
    }

    /// Append `text`, the contents of `name`, to `out`.
    pub fn expand(&self, name: &OsStr, text: &[u8], out: &mut Vec<u8>) -> Result<(), TooDeep> {
        self.level(name, text, out, 1)
    }

    fn level(
        &self,
        name: &OsStr,
        text: &[u8],
        out: &mut Vec<u8>,
        depth: usize,
    ) -> Result<(), TooDeep> {
        let mut name: OsString = name.to_owned();
        let mut line = 1;
        let mark = |out: &mut Vec<u8>, line: usize, name: &OsStr| {
            out.extend_from_slice(format!(".lf {line} ").as_bytes());
            out.extend_from_slice(name.as_bytes());
            out.push(b'\n');
        };
        let mut lines = text.split(|&b| b == b'\n').peekable();
        // man(1) looks for a preprocessor or coding comment on the first
        // line, so one stays there.
        if depth == 1 && (text.starts_with(b"'\\\"") || text.starts_with(b".\\\"")) {
            let first = lines.next().unwrap_or_default();
            out.extend_from_slice(first);
            out.push(b'\n');
            line = 2;
        }
        mark(out, line, &name);
        let mut definition = false;
        while let Some(row) = lines.next() {
            if row.is_empty() && lines.peek().is_none() {
                break;
            }
            line += 1;
            let mut keep = true;
            if definition {
                definition = !row.starts_with(b"..");
            } else if let Some(rest) = control(row, b"de") {
                definition =
                    rest.first().is_some_and(u8::is_ascii_whitespace) && !word(rest).is_empty();
            } else if let Some(rest) = control(row, b"lf") {
                let mut words = rest.trim_ascii().splitn(2, u8::is_ascii_whitespace);
                let number = words
                    .next()
                    .and_then(|w| std::str::from_utf8(w).ok())
                    .and_then(|w| w.parse().ok());
                if let Some(number) = number {
                    line = number;
                    if let Some(new) = words.next().map(word).filter(|w| !w.is_empty()) {
                        name = OsStr::from_bytes(new).to_owned();
                    }
                }
            } else if let Some(rest) = control(row, b"so") {
                let target = word(rest);
                keep = false;
                if target.is_empty() {
                    self.warn(
                        name.as_bytes(),
                        line - 1,
                        "warning: newline in .so request, ignoring",
                    );
                    out.push(b'\n');
                } else if depth == DEPTH {
                    self.warn(
                        name.as_bytes(),
                        line - 1,
                        ".so requests nested too deeply or are recursive",
                    );
                    return Err(TooDeep);
                } else {
                    let target = OsStr::from_bytes(target);
                    match self.open(target) {
                        Ok(text) => {
                            self.level(target, &text, out, depth + 1)?;
                            mark(out, line, &name);
                        }
                        Err(e) => {
                            self.cannot_open(target, &e);
                            self.warn(name.as_bytes(), line - 1, "warning: failed .so request");
                            out.extend_from_slice(b".so ");
                            out.extend_from_slice(target.as_bytes());
                            out.push(b'\n');
                        }
                    }
                }
            }
            if keep {
                out.extend_from_slice(row);
                out.push(b'\n');
            }
        }
        Ok(())
    }

    pub fn open(&self, name: &OsStr) -> io::Result<Vec<u8>> {
        page::read(&page::find(&self.root.join(Path::new(name)))?)
    }

    pub fn cannot_open(&self, name: &OsStr, error: &io::Error) {
        let reason = bu_diag::file_error(error);
        command::report(
            self.command,
            &command::message(&[b"can't open ", name.as_bytes(), b": ", reason.as_bytes()]),
        );
    }
}
