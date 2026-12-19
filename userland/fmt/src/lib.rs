//! Paragraph filling following the GNU coreutils manual, section 4.1.
#![forbid(unsafe_code)]

use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::ffi::{OsStr, OsString};
use std::io::{self, BufRead, Write};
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
    opts.goal = goal.unwrap_or(opts.width * 93 / 100);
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
            if let Some(input) = diag.input_result(path, bu_io::input(path), &mut failed) {
                let result = opts.fill(input, out);
                if result.as_ref().is_err_and(bu_diag::is_write_error) {
                    return result;
                }
                diag.input_result(path, result, &mut failed);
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

struct Word {
    text: Vec<u8>,
    gap: usize,
    final_word: bool,
}

#[derive(Default)]
struct Paragraph {
    words: Vec<Word>,
    first: usize,
    rest: usize,
    leading: usize,
    lines: usize,
    tabs: bool,
}

impl Paragraph {
    fn add(&mut self, mut line: &[u8], margin: usize, uniform: bool) {
        self.lines += 1;
        if self.lines == 1 {
            self.first = margin;
        }
        self.rest = margin;
        let mut col = margin;
        while !line.is_empty() {
            let n = line.iter().position(blank).unwrap_or(line.len());
            let (text, tail) = line.split_at(n);
            let blanks = tail.iter().take_while(|b| blank(b)).count();
            line = &tail[blanks..];
            col += n;
            let next = column(col, &tail[..blanks]);
            let punctuation = text
                .iter()
                .rev()
                .find(|b| !matches!(b, b')' | b']' | b'\'' | b'"'));
            let final_word = matches!(punctuation, Some(b'.' | b'?' | b'!'))
                && (next - col > 1 || line.is_empty());
            let gap = if uniform || line.is_empty() {
                1 + usize::from(final_word)
            } else {
                next - col
            };
            self.words.push(Word {
                text: text.to_vec(),
                gap,
                final_word,
            });
            col = next;
        }
    }
    fn margin(&self, start: usize) -> usize {
        if start == 0 {
            self.first
        } else {
            self.rest
        }
    }

    // Work backwards so each candidate break can use the best cost of its
    // entire suffix. Leave the last line ragged and discourage isolated
    // sentence endings. A single oversize word always gets its own line.
    fn breaks(&self, opts: &Options) -> Vec<usize> {
        let n = self.words.len();
        let mut costs = vec![0u64; n + 1];
        let mut next = vec![0; n];
        for i in (0..n).rev() {
            let mut col = self.margin(i);
            let mut best = u64::MAX;
            for (j, w) in self.words.iter().enumerate().skip(i) {
                col += w.text.len();
                if j > i && col >= opts.width {
                    break;
                }
                let last = j + 1 == n;
                let mut cost = costs[j + 1];
                if !last {
                    let deviation = col.abs_diff(opts.goal).min(1_000_000) as u64;
                    // A sentence break is worth three columns of deviation.
                    let line_cost = if w.final_word { 91 } else { 100 };
                    cost = cost.saturating_add(deviation * deviation + line_cost);
                    if i == j && i != 0 && self.words[i - 1].final_word {
                        cost = cost.saturating_add(30);
                    }
                }
                if i == j && i != 0 && (last || w.final_word) && !self.words[i - 1].final_word {
                    cost = cost.saturating_add(160 / w.text.len() as u64);
                }
                if cost <= best {
                    best = cost;
                    next[i] = j + 1;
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
        bu_io::pad(out, b' ', end - col)
    }

    fn flush(&mut self, opts: &Options, out: &mut impl Write) -> io::Result<()> {
        let next = self.breaks(opts);
        let mut i = 0;
        while i < self.words.len() {
            let mut col = self.margin(i);
            self.spaces(out, 0, self.leading)?;
            out.write_all(opts.prefix)?;
            self.spaces(out, column(self.leading, opts.prefix), col)?;
            let end = next[i];
            for w in &self.words[i..end] {
                out.write_all(&w.text)?;
                col += w.text.len();
                i += 1;
                if i < end {
                    self.spaces(out, col, col + w.gap)?;
                    col += w.gap;
                }
            }
            out.write_all(b"\n")?;
        }
        *self = Self::default();
        Ok(())
    }
}

impl Options<'_> {
    fn fill(&self, input: impl BufRead, out: &mut impl Write) -> io::Result<()> {
        let mut p = Paragraph::default();
        for line in input.split(b'\n') {
            let line = line?;
            let indent = line.iter().take_while(|b| blank(b)).count();
            let matched = (0..=indent)
                .rev()
                .find(|&n| line[n..].starts_with(self.prefix));
            let Some(pos) = matched else {
                p.flush(self, out)?;
                out.write_all(&line)?;
                out.write_all(b"\n")?;
                continue;
            };
            let start = pos + self.prefix.len();
            let content = start + line[start..].iter().take_while(|b| blank(b)).count();
            if content == line.len() {
                p.flush(self, out)?;
                let end = line.iter().rposition(|b| !blank(b)).map_or(0, |n| n + 1);
                out.write_all(&line[..end])?;
                out.write_all(b"\n")?;
                continue;
            }
            let margin = column(0, &line[..content]);
            let leading = if self.prefix.is_empty() {
                0
            } else {
                column(0, &line[..pos])
            };
            let new_margin = if p.lines == 1 && (self.crown || self.tagged) {
                self.tagged && margin == p.first
            } else {
                margin != p.rest
            };
            if p.lines > 0 && (self.split || new_margin || p.leading != leading) {
                p.flush(self, out)?;
            }
            p.leading = leading;
            p.tabs |= line.contains(&b'\t');
            p.add(&line[content..], margin, self.uniform);
        }
        p.flush(self, out)
    }
}
