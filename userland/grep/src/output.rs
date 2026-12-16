use crate::options::{Binary, Options};
use std::{
    collections::HashMap,
    ffi::OsStr,
    io::{self, Write},
    ops::Range,
    os::unix::ffi::OsStrExt,
};

pub struct Row {
    pub bytes: Vec<u8>,
    pub line: usize,
    pub offset: u64,
    pub hits: Vec<Range<usize>>,
}

#[derive(Default)]
pub struct Palette {
    codes: HashMap<String, String>,
    erase: bool,
    reverse: bool,
}
impl Palette {
    pub fn new(enabled: bool) -> Self {
        let mut p = Self::default();
        if enabled {
            p.erase = true;
            let colors = std::env::var_os("GREP_COLORS").unwrap_or_default();
            let legacy = std::env::var_os("GREP_COLOR");
            let old = legacy
                .as_ref()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty() && s.bytes().all(|b| b == b';' || b.is_ascii_digit()))
                .map(|s| format!("mt={s}"));
            if let Some(mt) = &old {
                if colors.is_empty() {
                    eprintln!(
                        "grep: warning: GREP_COLOR='{}' is deprecated; use GREP_COLORS='{mt}'",
                        &mt[3..]
                    );
                }
            }
            for item in "mt=01;31:fn=35:ln=32:bn=32:se=36"
                .split(':')
                .chain(old.as_deref())
                .chain(
                    colors
                        .as_bytes()
                        .split(|&b| b == b':')
                        .filter_map(|s| std::str::from_utf8(s).ok()),
                )
            {
                match item {
                    "ne" => p.erase = false,
                    "rv" => p.reverse = true,
                    _ => {
                        if let Some((key, code)) = item.split_once('=') {
                            if code.bytes().all(|b| b == b';' || b.is_ascii_digit()) {
                                if key == "mt" {
                                    p.codes.insert("ms".into(), code.into());
                                    p.codes.insert("mc".into(), code.into());
                                } else {
                                    p.codes.insert(key.into(), code.into());
                                }
                            }
                        }
                    }
                }
            }
        }
        p
    }

    pub fn paint(&self, out: &mut impl Write, kind: &str, data: &[u8]) -> io::Result<()> {
        if let Some(code) = self
            .codes
            .get(kind)
            .filter(|s| !s.is_empty() && !data.is_empty())
        {
            let erase = if self.erase { "\x1b[K" } else { "" };
            write!(out, "\x1b[{code}m{erase}")?;
            out.write_all(data)?;
            write!(out, "\x1b[m{erase}")
        } else {
            out.write_all(data)
        }
    }
}

pub struct Output<'a, W> {
    pub out: &'a mut W,
    pub opts: &'a Options,
    pub palette: &'a Palette,
    pub name: &'a OsStr,
    pub show: bool,
    pub width: usize,
    pub suppressed: bool,
    pub previous: usize,
    pub printed: &'a mut bool,
}

impl<W: Write> Output<'_, W> {
    fn field(&mut self, key: &str, data: &[u8], sep: &[u8]) -> io::Result<()> {
        self.palette.paint(self.out, key, data)?;
        if key == "fn" && self.opts.null {
            self.out.write_all(&[0])
        } else {
            self.palette.paint(self.out, "se", sep)
        }
    }

    pub fn summary(&mut self, count: usize) -> io::Result<()> {
        let o = self.opts;
        if o.quiet {
            return Ok(());
        }
        if let Some(want) = o.list {
            if want == (count != 0) {
                self.palette.paint(self.out, "fn", self.name.as_bytes())?;
                self.out.write_all(if o.null { b"\0" } else { b"\n" })?;
            }
        } else if o.count {
            if self.show {
                self.field("fn", self.name.as_bytes(), b":")?
            }
            writeln!(self.out, "{count}")?;
        }
        Ok(())
    }

    fn prefix(&mut self, row: &Row, selected: bool, start: usize) -> io::Result<()> {
        let o = self.opts;
        let sep = if selected { b":" } else { b"-" };
        if self.show {
            self.field("fn", self.name.as_bytes(), sep)?
        }
        let width = self.width;
        if o.number {
            self.field("ln", format!("{:width$}", row.line).as_bytes(), sep)?
        }
        if o.byte {
            self.field(
                "bn",
                format!("{:width$}", row.offset + start as u64).as_bytes(),
                sep,
            )?
        }
        if o.tab && (self.show || o.number || o.byte) {
            self.out.write_all(b"\t")?
        }
        Ok(())
    }
    fn end(&mut self) -> io::Result<()> {
        self.out.write_all(&[self.opts.delim])?;
        if self.opts.flush {
            self.out.flush()?
        }
        Ok(())
    }

    pub fn row(&mut self, row: &Row, selected: bool) -> io::Result<()> {
        let o = self.opts;
        if o.only && (!selected || o.invert || row.hits.is_empty()) {
            self.previous = row.line;
            return Ok(());
        }
        // For -o only the emitted spans need to be valid text.
        if !o.only && o.binary != Binary::Text && std::str::from_utf8(&row.bytes).is_err() {
            self.suppressed = true;
            self.previous = row.line;
            return Ok(());
        }
        if o.context && *self.printed && (self.previous == 0 || self.previous + 1 < row.line) {
            if let Some(s) = &o.separator {
                self.palette.paint(self.out, "se", s.as_bytes())?;
                self.out.write_all(b"\n")?;
            }
        }
        *self.printed = true;
        self.previous = row.line;
        let kind = if selected { "ms" } else { "mc" };
        if o.only {
            for r in &row.hits {
                if o.binary != Binary::Text && std::str::from_utf8(&row.bytes[r.clone()]).is_err() {
                    self.suppressed = true;
                    break;
                }
                self.prefix(row, true, r.start)?;
                self.palette.paint(self.out, kind, &row.bytes[r.clone()])?;
                self.end()?;
            }
            return Ok(());
        }
        self.prefix(row, selected, 0)?;
        let base = if selected ^ (self.palette.reverse && o.invert) {
            "sl"
        } else {
            "cx"
        };
        let mut at = 0;
        if row.hits.first().is_some_and(|r| r.start == 0) {
            if let Some(code) = self.palette.codes.get(base).filter(|s| !s.is_empty()) {
                write!(
                    self.out,
                    "\x1b[{code}m{}",
                    if self.palette.erase { "\x1b[K" } else { "" }
                )?;
            }
        }
        for r in &row.hits {
            self.palette
                .paint(self.out, base, &row.bytes[at..r.start])?;
            self.palette.paint(self.out, kind, &row.bytes[r.clone()])?;
            at = r.end;
        }
        self.palette.paint(self.out, base, &row.bytes[at..])?;
        self.end()
    }
}
