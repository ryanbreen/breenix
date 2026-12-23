//! Plain terminal layout for Breenix manual pages. Macro semantics from
//! man(7), input syntax and escapes from groff(7) and groff_char(7).
//! Requests outside this subset are inert (in particular .so and .sy).
#![forbid(unsafe_code)]
mod glyphs;
mod hyphen;
mod troff;

use bu_bytes::ByteSlice;
pub use troff::{nroff, Device, Settings};

// man(7) terminal paragraph indent, also measured by the section capture.
const INDENT: usize = 7;

pub fn columns(text: &[u8]) -> usize {
    text.units()
        .map(|unit| {
            unit.scalar()
                .map_or(1, |c| bu_locale::wcwidth(c).max(0) as usize)
        })
        .sum()
}

fn args(mut text: &[u8]) -> Vec<&[u8]> {
    let mut words = vec![];
    while !text.is_empty() {
        if text.starts_with(br#"\""#) {
            break;
        }
        let quoted = text.starts_with(b"\"");
        if quoted {
            text = &text[1..];
        }
        let end = text
            .iter()
            .position(|&c| {
                if quoted {
                    c == b'"'
                } else {
                    c.is_ascii_whitespace()
                }
            })
            .unwrap_or(text.len());
        words.push(&text[..end]);
        text = text.get(end + 1..).unwrap_or_default().trim_ascii_start();
    }
    words
}

fn glyph(name: &[u8], ascii: bool) -> &[u8] {
    let (plain, unicode) = match name {
        b"em" => ("--", "—"),
        b"en" => ("-", "–"),
        b"hy" => ("-", "‐"),
        b"mi" => ("-", "−"),
        b"bu" => ("*", "•"),
        b"co" => ("(C)", "©"),
        b"lq" => ("\"", "“"),
        b"rq" => ("\"", "”"),
        b"oq" => ("'", "‘"),
        b"cq" => ("'", "’"),
        b"aq" => return b"'",
        b"dq" => return b"\"",
        b"rs" => return b"\\",
        b"->" => ("->", "→"),
        b"<-" => ("<-", "←"),
        _ => return name,
    };
    if ascii {
        plain.as_bytes()
    } else {
        unicode.as_bytes()
    }
}

fn expand(mut text: &[u8], ascii: bool) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(i) = text.iter().position(|&b| b == b'\\') {
        out.extend_from_slice(&text[..i]);
        let Some((&code, tail)) = text[i + 1..].split_first() else {
            return out;
        };
        text = tail;
        match code {
            b'"' => return out,
            b'&' | b'c' | b'%' => (),
            b'e' | b'\\' => out.push(b'\\'),
            b'~' | b' ' => out.push(b' '),
            b'f' | b'(' | b'[' => {
                let mode = if code == b'f' {
                    let Some((&mode, tail)) = text.split_first() else {
                        break;
                    };
                    text = tail;
                    mode
                } else {
                    code
                };
                let (n, skip) = match mode {
                    b'(' => (2, 2),
                    b'[' => {
                        let Some(n) = text.iter().position(|&c| c == b']') else {
                            break;
                        };
                        (n, n + 1)
                    }
                    _ => continue,
                };
                if text.len() < skip {
                    break;
                }
                if code != b'f' {
                    out.extend_from_slice(glyph(&text[..n], ascii));
                }
                text = &text[skip..];
            }
            _ => out.push(code),
        }
    }
    out.extend_from_slice(text);
    out
}

struct Layout {
    out: Vec<u8>,
    width: usize,
    indent: usize,
    col: usize,
    fill: bool,
    after_heading: bool,
}

impl Layout {
    fn end(&mut self) {
        if self.col != 0 {
            self.out.push(b'\n');
            self.col = 0;
        }
    }
    fn space(&mut self) {
        self.end();
        if !self.after_heading && !self.out.is_empty() && !self.out.ends_with(b"\n\n") {
            self.out.push(b'\n');
        }
    }
    fn put(&mut self, word: &[u8], start: usize) {
        self.after_heading = false;
        self.out
            .extend(std::iter::repeat_n(b' ', start.saturating_sub(self.col)));
        self.out.extend_from_slice(word);
        self.col = start + columns(word);
    }
    fn line(&mut self, text: &[u8]) {
        if !self.fill || text.starts_with(b" ") {
            self.end();
            self.put(text, self.indent);
            self.end();
            return;
        }
        // A sentence ending at an input line boundary gets an extra space.
        // A short tag still to the left of the indent is not body text.
        let mut gap =
            if self.col > self.indent && matches!(self.out.last(), Some(b'.' | b'?' | b'!')) {
                2
            } else {
                1
            };
        for word in text
            .split(u8::is_ascii_whitespace)
            .filter(|w| !w.is_empty())
        {
            let mut start = self.indent;
            if self.col != 0 {
                let next = self.indent.max(self.col + gap);
                if next + columns(word) > self.width {
                    self.end();
                } else {
                    start = next;
                }
            }
            self.put(word, start);
            gap = 1;
        }
    }
    fn title(&mut self, left: &[u8], center: &[u8], right: &[u8]) {
        self.space();
        self.put(left, 0);
        let mid = self.width.saturating_sub(columns(center)).div_ceil(2);
        let last = self.width.saturating_sub(columns(right));
        if mid > self.col && mid + columns(center) < last && !center.is_empty() {
            self.put(center, mid);
        }
        if last > self.col {
            self.put(right, last);
        }
        self.end();
    }
}

fn distance(arg: Option<&&[u8]>, default: usize, width: usize) -> usize {
    arg.and_then(|s| std::str::from_utf8(s).ok())
        .and_then(|s| s.trim_end_matches('n').parse::<usize>().ok())
        .unwrap_or(default)
        .min(width.saturating_sub(1))
}

/// Render at the given line length. Preformatted lines and indivisible
/// words keep their bytes even when wider than the available space.
pub fn render(page: &[u8], width: usize, ascii: bool) -> Vec<u8> {
    let width = width.clamp(1, u16::MAX.into()); // TIOCGWINSZ(2const) column field
    let margin = INDENT.min(width / 2);
    let mut layout = Layout {
        out: vec![],
        width,
        indent: margin,
        col: 0,
        fill: true,
        after_heading: false,
    };
    let mut insets = vec![margin];
    let mut tag_width = margin;
    let mut tag = false;
    let mut heading = false;
    let mut footer = None;
    for line in page.split(|&c| c == b'\n') {
        let base = *insets.last().unwrap();
        let mut text = if let Some(request) = line.strip_prefix(b".") {
            let split = request
                .iter()
                .position(u8::is_ascii_whitespace)
                .unwrap_or(request.len());
            let name = &request[..split];
            let words = args(request[split..].trim_ascii_start());
            match name {
                b"TH" if words.len() >= 2 => {
                    let label = [words[0], b"(", words[1], b")"].concat();
                    let field = |n: usize| expand(words.get(n).copied().unwrap_or_default(), ascii);
                    layout.title(&label, &field(4), &label);
                    footer = Some((field(3), field(2), label));
                    continue;
                }
                b"SH" | b"SS" => {
                    layout.space();
                    insets.truncate(1);
                    layout.indent = if name == b"SH" { 0 } else { margin / 2 };
                    layout.fill = true;
                    tag_width = margin;
                    heading = true;
                    if words.is_empty() {
                        continue;
                    }
                    words.join(&b' ')
                }
                b"PP" | b"P" | b"LP" => {
                    layout.space();
                    layout.indent = base;
                    tag_width = margin;
                    continue;
                }
                b"TP" | b"TQ" | b"IP" | b"HP" => {
                    if name == b"TQ" {
                        layout.end()
                    } else {
                        layout.space()
                    }
                    layout.indent = base;
                    tag_width = distance(words.get(usize::from(name == b"IP")), tag_width, width);
                    tag = true;
                    match name {
                        b"TP" | b"TQ" => continue,
                        b"IP" => words.first().copied().unwrap_or_default().to_vec(),
                        _ => vec![],
                    }
                }
                b"RS" => {
                    layout.end();
                    layout.indent =
                        (layout.indent + distance(words.first(), margin, width)).min(width - 1);
                    insets.push(layout.indent);
                    continue;
                }
                b"RE" => {
                    layout.end();
                    if insets.len() > 1 {
                        insets.pop();
                    }
                    layout.indent = *insets.last().unwrap();
                    continue;
                }
                b"EX" | b"nf" | b"EE" | b"fi" => {
                    layout.end();
                    layout.fill = matches!(name, b"EE" | b"fi");
                    continue;
                }
                b"sp" => {
                    layout.space();
                    continue;
                }
                b"br" | b"YS" => {
                    layout.end();
                    continue;
                }
                b"SY" => {
                    layout.end();
                    layout.indent = base;
                    words.join(&b' ')
                }
                b"OP" => [b"[".as_slice(), &words.join(&b' '), b"]"].concat(),
                b"MR" if words.len() >= 2 => [
                    words[0],
                    b"(",
                    words[1],
                    b")",
                    words.get(2).copied().unwrap_or_default(),
                ]
                .concat(),
                b"B" | b"I" | b"SM" | b"SB" | b"UR" | b"MT" | b"UE" | b"ME" => words.join(&b' '),
                b"BR" | b"BI" | b"IB" | b"IR" | b"RB" | b"RI" => words.concat(),
                _ => continue,
            }
        } else if line.is_empty() {
            layout.space();
            continue;
        } else {
            line.to_vec()
        };
        text = expand(&text, ascii);
        layout.line(&text);
        if heading {
            layout.end();
            layout.after_heading = true;
            layout.indent = margin;
            heading = false;
        } else if tag {
            layout.indent = (base + tag_width).min(width - 1);
            if layout.col >= layout.indent {
                layout.end()
            }
            tag = false;
        }
    }
    if let Some((left, center, right)) = footer {
        layout.title(&left, &center, &right);
    }
    layout.end();
    if layout.out.ends_with(b"\n\n") {
        layout.out.pop();
    }
    layout.out
}
