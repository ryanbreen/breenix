//! Paragraph filling following the GNU coreutils manual, section 4.1.
#![forbid(unsafe_code)]

use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::ffi::{OsStr, OsString};
use std::io::{self, BufRead, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::process::ExitCode;

const HELP: &str = "\
Usage: fmt [OPTION]... [FILE]...
Fill paragraphs from files or standard input (-). Blank lines separate paragraphs.
  -w, --width=N             Set the line limit (normally 75). -N also works.
  -g, --goal=N              Aim for N columns, allowing room for longer lines.
  -p, --prefix=TEXT         Reflow only lines with TEXT after their indentation.
  -u, --uniform-spacing     Use one space between words and two between sentences.
  -s, --split-only          Keep every input line break.
  -c, --crown-margin        Use the second line's margin for continuation lines.
  -t, --tagged-paragraph    Start with a separate line if the first margins match.
      --help                Show usage
      --version             Show release
";
const OPTIONS: &[Spec] = &[
    Spec::new("width", Some('w'), Arg::Required),
    Spec::new("goal", Some('g'), Arg::Required),
    Spec::new("prefix", Some('p'), Arg::Required),
    Spec::new("uniform-spacing", Some('u'), Arg::Flag),
    Spec::new("split-only", Some('s'), Arg::Flag),
    Spec::new("crown-margin", Some('c'), Arg::Flag),
    Spec::new("tagged-paragraph", Some('t'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

#[derive(Default)]
struct Options<'a> {
    width: usize,
    goal: usize,
    prefix: &'a [u8],
    uniform: bool,
    split: bool,
    crown: bool,
    tagged: bool,
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = Diagnostics("fmt");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let mut args: Vec<_> = argv.skip(1).collect();
    if let Some(first) = args.first_mut() {
        if first.as_bytes().first() == Some(&b'-')
            && first.as_bytes().get(1).is_some_and(u8::is_ascii_digit)
        {
            let mut arg = OsString::from("-w");
            arg.push(OsStr::from_bytes(&first.as_bytes()[1..]));
            *first = arg;
        }
    }
    let mut parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    let mut opts = Options::default();
    let (mut width, mut goal) = (None, None);
    for option in parsed.options {
        let value = option.value.unwrap_or_default();
        match option.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            "width" | "goal" => {
                let Some(n) = value.to_str().and_then(|s| s.parse::<u32>().ok()) else {
                    return diag.error(
                        format_args!("invalid width: {}", bu_quote::locale(value)),
                        1,
                    );
                };
                if option.name == "width" {
                    // The pinned coreutils oracle accepts widths through 2500.
                    if n > 2500 {
                        return diag.error(
                            format_args!(
                                "invalid width: {}: Numerical result out of range",
                                bu_quote::locale(value)
                            ),
                            1,
                        );
                    }
                    width = Some(n as usize);
                } else {
                    goal = Some(n as usize);
                }
            }
            "prefix" => opts.prefix = value.as_bytes(),
            "uniform-spacing" => opts.uniform = true,
            "split-only" => opts.split = true,
            "crown-margin" => opts.crown = true,
            "tagged-paragraph" => opts.tagged = true,
            _ => unreachable!(),
        }
    }
    opts.width = width.unwrap_or_else(|| goal.map_or(75, |g| g + 10));
    // The manual's "7% shorter" goal. Ties against the reference at widths
    // 20 to 100 place it at 93.5% of the width, rounded down.
    opts.goal = goal.unwrap_or(opts.width * 187 / 200);
    if opts.goal > width.unwrap_or(75) {
        return diag.error(
            format_args!(
                "invalid width: {}: Value too large for defined data type",
                bu_quote::locale(opts.goal.to_string())
            ),
            1,
        );
    }
    if parsed.operands.is_empty() {
        parsed.operands.push(OsStr::new("-"));
    }
    let mut failed = false;
    let result = bu_diag::stdout(|out| {
        for path in parsed.operands {
            let input = match bu_io::input(path) {
                Ok(input) => input,
                Err(e) => {
                    failed = true;
                    diag.error(
                        format_args!(
                            "cannot open {} for reading: {}",
                            bu_quote::diagnostic(path),
                            bu_diag::file_error(&e)
                        ),
                        1,
                    );
                    continue;
                }
            };
            let result = opts.fill(input, out);
            if result.as_ref().is_err_and(bu_diag::is_write_error) {
                return result;
            }
            if result.is_err() {
                failed = true;
                diag.error("read error", 1);
            }
        }
        Ok(())
    });
    diag.finish(result, u8::from(failed))
}

fn blank(b: &u8) -> bool {
    matches!(b, b' ' | b'\t')
}

fn column(mut col: usize, bytes: &[u8]) -> usize {
    for &b in bytes {
        col += if b == b'\t' { 8 - col % 8 } else { 1 };
    }
    col
}

/// Hand over the leading bytes that match, as they arrive. Stop before the
/// first byte that does not match, or at the end of input.
fn take_while(
    input: &mut impl BufRead,
    matches: impl Fn(&u8) -> bool,
    mut take: impl FnMut(&[u8]),
) -> io::Result<()> {
    loop {
        let bytes = input.fill_buf()?;
        let n = bytes.iter().position(|b| !matches(b));
        let found = n.is_some() || bytes.is_empty();
        let n = n.unwrap_or(bytes.len());
        take(&bytes[..n]);
        input.consume(n);
        if found {
            return Ok(());
        }
    }
}
fn line_end(input: &mut impl BufRead) -> io::Result<bool> {
    Ok(matches!(input.fill_buf()?.first(), None | Some(b'\n')))
}
/// Step past the end of a line, which the last line can lack.
fn next_line(input: &mut impl BufRead) -> io::Result<()> {
    let n = input.fill_buf()?.len().min(1);
    input.consume(n);
    Ok(())
}

/// A paragraph or a word longer than this many bytes is handled in parts. The
/// longest line has 2500 columns.
const LIMIT: usize = 64 * 1024;

/// The most indentation to keep while looking for a prefix. A line without
/// the prefix is copied byte for byte, so its blanks have to wait for the
/// answer.
const INDENT: usize = 8 * 1024 * 1024;

struct Word {
    text: Vec<u8>,
    gap: usize,
    final_word: bool,
    /// Ends in a period, question mark or exclamation mark that does not end
    /// a sentence, so a break after it would make one.
    abbreviation: bool,
    /// Ends in other ASCII punctuation.
    punctuation: bool,
}

#[derive(Default)]
struct Paragraph {
    words: Vec<Word>,
    /// Bytes of text in words, counting one more for each word.
    size: usize,
    /// Whether the last word already printed ended a sentence.
    printed: Option<bool>,
    first: usize,
    rest: usize,
    leading: usize,
    lines: usize,
    /// Whether this file has shown a tab, which output then uses for blanks.
    tabs: bool,
    /// The indentation of lines after the first in the paragraph before.
    rest_before: usize,
}

impl Paragraph {
    /// Add the rest of an input line, which starts at a word.
    fn add(
        &mut self,
        input: &mut impl BufRead,
        margin: usize,
        opts: &Options,
        out: &mut impl Write,
    ) -> io::Result<()> {
        self.lines += 1;
        self.rest = margin;
        if self.lines == 1 {
            self.first = margin;
            if opts.tagged {
                // A tagged paragraph of one line has no second line to set
                // the indentation of the rest. Measured: it keeps that of
                // the paragraph before in the file, unless that equals the
                // first line's, when it is 3 for a first line at column 0
                // and 0 otherwise.
                self.rest = if self.rest_before != margin {
                    self.rest_before
                } else if margin == 0 {
                    3
                } else {
                    0
                };
            }
        }
        let mut col = margin;
        let mut last = false;
        while !last {
            let mut text = Vec::new();
            let mut punctuation = None;
            let mut long = false;
            loop {
                let bytes = input.fill_buf()?;
                let n = bytes.iter().position(|b| blank(b) || *b == b'\n');
                let ended = n.is_some() || bytes.is_empty();
                let n = n.unwrap_or(bytes.len());
                text.extend_from_slice(&bytes[..n]);
                punctuation = bytes[..n]
                    .iter()
                    .rev()
                    .find(|b| !matches!(b, b')' | b']' | b'\'' | b'"'))
                    .copied()
                    .or(punctuation);
                input.consume(n);
                col += n;
                if ended {
                    break;
                }
                if text.len() > LIMIT {
                    if !long {
                        self.print(opts, out, true, usize::MAX)?;
                        self.start(opts, out, self.margin(0))?;
                        long = true;
                    }
                    out.write_all(&text)?;
                    text.clear();
                }
            }
            let mut next = col;
            let mut tabs = false;
            take_while(input, blank, |blanks| {
                next = column(next, blanks);
                tabs |= blanks.contains(&b'\t');
            })?;
            self.tabs |= tabs;
            last = line_end(input)?;
            let final_word =
                matches!(punctuation, Some(b'.' | b'?' | b'!')) && (next - col > 1 || last);
            let gap = if opts.uniform || last {
                1 + usize::from(final_word)
            } else {
                next - col
            };
            col = next;
            if long {
                out.write_all(&text)?;
                out.write_all(b"\n")?;
                self.printed = Some(final_word);
                continue;
            }
            self.size += text.len() + 1;
            let abbreviation = !final_word && matches!(punctuation, Some(b'.' | b'?' | b'!'));
            let punctuation =
                !final_word && !abbreviation && text.last().is_some_and(u8::is_ascii_punctuation);
            self.words.push(Word {
                text,
                gap,
                final_word,
                abbreviation,
                punctuation,
            });
            if self.size > LIMIT {
                self.print(opts, out, false, LIMIT / 2)?;
            }
        }
        next_line(input)
    }
    /// The state of the word before this one, unless it starts the paragraph.
    fn before(&self, i: usize) -> Option<bool> {
        match i.checked_sub(1) {
            Some(i) => Some(self.words[i].final_word),
            None => self.printed,
        }
    }
    fn margin(&self, start: usize) -> usize {
        if self.before(start).is_none() {
            self.first
        } else {
            self.rest
        }
    }

    /// Whether word i ends a sentence. The end of the paragraph ends one.
    fn ends_sentence(&self, i: usize, more: bool) -> bool {
        self.words[i].final_word || (!more && i + 1 == self.words.len())
    }

    // Choose the breaks working backwards, so each candidate line can use
    // the best cost of everything after it. The weights below were measured
    // against the reference as a black box (bcapture probes and random
    // corpora); costs are in squared columns:
    // - each line but the last costs its squared distance from the goal,
    //   plus LINE, plus half the squared difference from the length of the
    //   line that the best continuation starts with, unless that one is last;
    // - the last line is free;
    // - a break after a sentence end earns SENTENCE, after other ASCII
    //   punctuation PUNCTUATION; after a period that does not end a
    //   sentence it costs ABBREVIATION; after the first word of a sentence,
    //   FIRST / (length + 2);
    // - a break before a word that opens with a bracket or quote earns
    //   OPENING; otherwise, before the last word of a sentence it costs
    //   LAST / (length + 2);
    // - on equal cost the shorter line wins.
    // A single oversize word gets its own line. With more set, a line break
    // and another line follow the last word.
    fn breaks(&self, opts: &Options, more: bool) -> Vec<usize> {
        const LINE: f64 = 49.0;
        const SENTENCE: f64 = 25.0;
        const PUNCTUATION: f64 = 16.0;
        const OPENING: f64 = 16.0;
        const ABBREVIATION: f64 = 1000.0;
        const FIRST: f64 = 400.0;
        const LAST: f64 = 225.0;
        let n = self.words.len();
        let mut costs = vec![0f64; n + 1];
        let mut next = vec![n; n + 1];
        let mut lengths = vec![0usize; n + 1];
        for i in (0..n).rev() {
            let mut col = self.margin(i);
            let mut best = f64::INFINITY;
            for (j, w) in self.words.iter().enumerate().skip(i) {
                col += w.text.len();
                if j > i && col >= opts.width {
                    break;
                }
                let last = !more && j + 1 == n;
                let mut cost = costs[j + 1];
                if !last {
                    let deviation = col.abs_diff(opts.goal) as f64;
                    cost += deviation * deviation + LINE;
                    let starts = match j.checked_sub(1) {
                        Some(k) => self.ends_sentence(k, more),
                        None => self.printed == Some(true),
                    };
                    if self.ends_sentence(j, more) {
                        cost -= SENTENCE;
                    } else if w.abbreviation {
                        cost += ABBREVIATION;
                    } else if w.punctuation {
                        cost -= PUNCTUATION;
                    } else if starts {
                        cost += FIRST / (w.text.len() + 2) as f64;
                    }
                    if self.words.get(j + 1).is_some_and(|w| {
                        matches!(w.text.first(), Some(b'(' | b'[' | b'\'' | b'"' | b'`'))
                    }) {
                        cost -= OPENING;
                    } else if j + 1 < n && self.ends_sentence(j + 1, more) {
                        cost += LAST / (self.words[j + 1].text.len() + 2) as f64;
                    }
                    if next[j + 1] < n {
                        let step = col.abs_diff(lengths[j + 1]) as f64;
                        cost += 0.5 * step * step;
                    }
                }
                if cost < best {
                    best = cost;
                    next[i] = j + 1;
                    lengths[i] = col;
                }
                col += w.gap;
            }
            costs[i] = best;
        }
        next
    }

    fn spaces(&self, out: &mut impl Write, mut col: usize, end: usize) -> io::Result<()> {
        if self.tabs {
            // A tab that advances just one column saves no space.
            while col / 8 < end / 8 && col % 8 != 7 {
                out.write_all(b"\t")?;
                col += 8 - col % 8;
            }
        }
        // A tagged paragraph's other lines may start left of the prefix's
        // end; they then start right after it.
        bu_io::pad(out, b' ', end.saturating_sub(col))
    }

    /// Write what precedes the first word of a line.
    fn start(&self, opts: &Options, out: &mut impl Write, margin: usize) -> io::Result<()> {
        self.spaces(out, 0, self.leading)?;
        out.write_all(opts.prefix)?;
        self.spaces(out, column(self.leading, opts.prefix), margin)
    }
    /// Write lines until they hold this many bytes, and keep the other words.
    fn print(
        &mut self,
        opts: &Options,
        out: &mut impl Write,
        more: bool,
        size: usize,
    ) -> io::Result<()> {
        let next = self.breaks(opts, more);
        let mut i = 0;
        let mut printed = 0;
        while i < self.words.len() && printed < size {
            let mut col = self.margin(i);
            self.start(opts, out, col)?;
            let end = next[i];
            for w in &self.words[i..end] {
                out.write_all(&w.text)?;
                col += w.text.len();
                printed += w.text.len() + 1;
                i += 1;
                if i < end {
                    self.spaces(out, col, col + w.gap)?;
                    col += w.gap;
                }
            }
            out.write_all(b"\n")?;
        }
        self.printed = self.before(i);
        self.words.drain(..i);
        self.size -= printed;
        Ok(())
    }
    fn flush(&mut self, opts: &Options, out: &mut impl Write) -> io::Result<()> {
        self.print(opts, out, false, usize::MAX)?;
        // Once a file has shown a tab, later output in it uses tabs too.
        *self = Self {
            tabs: self.tabs,
            rest_before: if self.lines > 0 {
                self.rest
            } else {
                self.rest_before
            },
            ..Self::default()
        };
        Ok(())
    }
}

impl Options<'_> {
    fn fill(&self, mut input: impl BufRead, out: &mut impl Write) -> io::Result<()> {
        let mut p = Paragraph::default();
        while !input.fill_buf()?.is_empty() {
            let mut head = Vec::new();
            if let Some(pos) = self.find_prefix(&mut input, &mut head)? {
                let text = head.split_off(pos + self.prefix.len());
                let mut line = text.as_slice().chain(&mut input);
                self.line(&mut p, &mut line, &head, pos, out)?;
                continue;
            }
            p.flush(self, out)?;
            out.write_all(&head)?;
            while !line_end(&mut input)? {
                let bytes = input.fill_buf()?;
                let n = bytes.iter().position(|&b| b == b'\n');
                let n = n.unwrap_or(bytes.len());
                out.write_all(&bytes[..n])?;
                input.consume(n);
            }
            out.write_all(b"\n")?;
            next_line(&mut input)?;
        }
        p.flush(self, out)
    }
    /// Read the indentation and as many more bytes as the prefix has, and
    /// return the last position of the prefix among them.
    fn find_prefix(
        &self,
        input: &mut impl BufRead,
        head: &mut Vec<u8>,
    ) -> io::Result<Option<usize>> {
        if self.prefix.is_empty() {
            return Ok(Some(0));
        }
        take_while(&mut input.take(INDENT as u64 + 1), blank, |blanks| {
            head.extend_from_slice(blanks);
        })?;
        let indent = head.len();
        if indent > INDENT {
            return Ok(None);
        }
        while head.len() < indent + self.prefix.len() && !line_end(input)? {
            head.push(input.fill_buf()?[0]);
            input.consume(1);
        }
        Ok((0..=indent)
            .rev()
            .find(|&n| head[n..].starts_with(self.prefix)))
    }
    /// Read what follows the prefix. The head ends with it, at this position.
    fn line(
        &self,
        p: &mut Paragraph,
        input: &mut impl BufRead,
        head: &[u8],
        pos: usize,
        out: &mut impl Write,
    ) -> io::Result<()> {
        let leading = column(0, &head[..pos]);
        let mut margin = column(0, head);
        let mut tabs = head.contains(&b'\t');
        take_while(input, blank, |blanks| {
            margin = column(margin, blanks);
            tabs |= blanks.contains(&b'\t');
        })?;
        if line_end(input)? {
            p.flush(self, out)?;
            p.tabs |= tabs;
            let end = head.iter().rposition(|b| !blank(b)).map_or(0, |n| n + 1);
            out.write_all(&head[..end])?;
            out.write_all(b"\n")?;
            return next_line(input);
        }
        let new_margin = if p.lines == 1 && (self.crown || self.tagged) {
            self.tagged && margin == p.first
        } else {
            margin != p.rest
        };
        if p.lines > 0 && (self.split || new_margin || p.leading != leading) {
            p.flush(self, out)?;
        }
        p.leading = leading;
        p.tabs |= tabs;
        p.add(input, margin, self, out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_word_longer_than_the_buffer_has_its_own_line() {
        let long = "x".repeat(3 * LIMIT);
        let opts = Options {
            width: 75,
            goal: 69,
            prefix: b"> ",
            ..Options::default()
        };
        let mut out = Vec::new();
        let input = format!("> one two\n> three {long}. four\n> five\n{long}\n");
        opts.fill(input.as_bytes(), &mut out).unwrap();
        let expected = format!("> one two three\n> {long}.\n> four five\n{long}\n");
        assert!(out == expected.as_bytes());
    }
    // GNU fmt 9.7 writes these 131084 bytes.
    #[test]
    fn a_prefix_is_found_after_long_indentation() {
        let opts = Options {
            width: 75,
            goal: 69,
            prefix: b">",
            uniform: true,
            ..Options::default()
        };
        let indent = " ".repeat(LIMIT + 1);
        let mut out = Vec::new();
        opts.fill(format!("{indent}>  a   b\n").as_bytes(), &mut out)
            .unwrap();
        assert!(out == format!("{indent}>  a\n{indent}>  b\n").as_bytes());
    }
}
