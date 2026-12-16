//! POSIX ed Substitute. Byte ranges from bu-regex refer to the original
//! input, including malformed bytes.
use super::{
    address::{field, number, take},
    buffer::Text,
    read_line, Editor, Result,
};
use bu_bytes::ByteSlice;
use bu_regex::{Captures, Regex};

#[derive(Clone, Default)]
pub(crate) struct Substitution {
    pattern: Vec<u8>,
    replacement: Vec<u8>,
    global: bool,
    which: usize,
    icase: bool,
    print: Option<u8>,
}
impl Substitution {
    fn expand(&self, data: &[u8], groups: &Captures, out: &mut Vec<u8>) {
        let mut iter = self.replacement.iter().copied();
        while let Some(c) = iter.next() {
            let index = match c {
                b'&' => 0,
                b'\\' => match iter.next() {
                    Some(n @ b'1'..=b'9') => usize::from(n - b'0'),
                    Some(literal) => {
                        out.push(literal);
                        continue;
                    }
                    None => {
                        out.push(c);
                        break;
                    }
                },
                _ => {
                    out.push(c);
                    continue;
                }
            };
            if let Some(Some(span)) = groups.get(index) {
                out.extend_from_slice(&data[span.clone()])
            }
        }
    }
    fn apply(&self, re: &Regex, data: &[u8]) -> Result<Option<Vec<u8>>> {
        let (mut pos, mut copied, mut count) = (0, 0, 0);
        let mut previous = None;
        let mut out = Vec::new();
        let mut changed = false;
        while let Some(groups) = re
            .captures_at_bytes(data, pos)
            .map_err(|_| "Invalid pattern")?
        {
            let span = groups[0].as_ref().ok_or("Missing match")?;
            if !span.is_empty() || previous != Some(span.start) {
                count += 1;
                if count == self.which || self.global && count >= self.which {
                    out.extend_from_slice(&data[copied..span.start]);
                    self.expand(data, &groups, &mut out);
                    copied = span.end;
                    changed = true;
                    if !self.global {
                        break;
                    }
                }
            }
            previous = Some(span.end);
            pos = span.end;
            if span.is_empty() {
                let Some(unit) = data[pos..].units().next() else {
                    break;
                };
                pos += unit.width()
            }
        }
        if !changed {
            return Ok(None);
        }
        out.extend_from_slice(&data[copied..]);
        Ok(Some(out))
    }
}
impl Editor {
    pub(crate) fn substitute(
        &mut self,
        lo: usize,
        hi: usize,
        args: &[u8],
        input: &mut dyn std::io::BufRead,
    ) -> Result<Option<u8>> {
        self.buffer.check(lo, hi)?;
        let mut s = args;
        let mut continuation;
        let mut sub = if s.is_empty() || s.first().is_some_and(u8::is_ascii_alphanumeric) {
            self.last_sub.clone().ok_or("No previous substitution")?
        } else {
            let delim = take(&mut s)?;
            let (pattern, closed) = field(&mut s, delim, true)?;
            if !closed {
                return Err("Missing pattern delimiter");
            }
            let (mut replacement, mut closed) = field(&mut s, delim, false)?;
            // The outer global list already removed the continuation
            // backslash. Inside an open replacement its newline is text.
            while self.in_global && !closed {
                let Some(line) = read_line(input)? else { break };
                continuation = line;
                s = &continuation;
                let (part, end) = field(&mut s, delim, false)?;
                replacement.push(b'\n');
                replacement.extend(part);
                closed = end;
            }
            if replacement == b"%" && !self.options.traditional {
                replacement = self
                    .last_sub
                    .as_ref()
                    .ok_or("No previous substitution")?
                    .replacement
                    .clone()
            }
            Substitution {
                pattern,
                replacement,
                which: 1,
                print: (!closed && !self.options.ex).then_some(b'p'),
                ..Default::default()
            }
        };
        while !s.is_empty() {
            match s[0] {
                b'0'..=b'9' => {
                    sub.which = number(&mut s)?.ok_or("Invalid suffix")?;
                    continue;
                }
                b'g' => sub.global = !sub.global,
                b'i' | b'I' => sub.icase = true,
                b'p' | b'n' | b'l' | b'#' => sub.print = Some(s[0]),
                b'r' => sub.pattern.clear(),
                b'e' if self.options.ex => {}
                _ => return Err("Invalid command suffix"),
            }
            s = &s[1..];
        }
        let re = self.regex(&sub.pattern, sub.icase)?;
        sub.pattern.clone_from(&self.last_pattern);
        self.last_sub = Some(sub.clone());
        let mut changes = Vec::new();
        for i in lo - 1..hi {
            if let Some(text) = sub.apply(&re, &self.buffer.lines[i].text)? {
                changes.push((i, text));
            }
        }
        if changes.is_empty() {
            return if self.in_global {
                Ok(None)
            } else {
                Err("No match")
            };
        }
        let mut offset = 0;
        for (i, text) in changes {
            let lines: Vec<_> = text.split(|&b| b == b'\n').map(Text::from).collect();
            let at = i + offset;
            offset += lines.len() - 1;
            self.buffer.replace(at, 1, lines);
        }
        Ok(sub.print)
    }
}
