//! POSIX ed Substitute. Byte ranges from bu-regex refer to the original
//! input, including malformed bytes.
use super::{
    address::{field, number, take},
    buffer::Text,
    read_line, Editor, Result,
};
use bu_bytes::{ByteSlice, ByteString, Unit::Scalar};
use bu_regex::{Captures, Regex};

#[derive(Clone, Default)]
pub(crate) struct Substitution {
    pattern: Vec<u8>,
    replacement: Vec<u8>,
    ex: bool,
    global: bool,
    which: usize,
    icase: bool,
    print: Option<u8>,
}
impl Substitution {
    fn expand(&self, data: &[u8], groups: &Captures, out: &mut ByteString) {
        let mut case = None;
        let mut once = None;
        let mut units = self.replacement.units();
        while let Some(mut literal) = units.next() {
            let mut group = None;
            if literal == Scalar('&') {
                group = Some(0);
            } else if literal == Scalar('\\') {
                match units.next() {
                    Some(Scalar(n @ '1'..='9')) => group = Some(n as usize - '0' as usize),
                    Some(Scalar(c @ ('l' | 'u'))) if self.ex => {
                        once = Some(c == 'u');
                        continue;
                    }
                    Some(Scalar(c @ ('L' | 'U' | 'e' | 'E'))) if self.ex => {
                        case = matches!(c, 'L' | 'U').then_some(c == 'U');
                        once = None;
                        continue;
                    }
                    Some(c) => literal = c,
                    None => {}
                }
            }
            let mut emit = |unit| match (unit, once.take().or(case)) {
                (Scalar(c), Some(true)) => c.to_uppercase().for_each(|x| out.push_unit(Scalar(x))),
                (Scalar(c), Some(false)) => c.to_lowercase().for_each(|x| out.push_unit(Scalar(x))),
                _ => out.push_unit(unit),
            };
            if let Some(index) = group {
                if let Some(Some(span)) = groups.get(index) {
                    data[span.clone()].units().for_each(emit)
                }
            } else {
                emit(literal)
            }
        }
    }
    fn apply(&self, re: &Regex, data: &[u8]) -> Result<Option<Vec<u8>>> {
        let (mut pos, mut copied, mut count) = (0, 0, 0);
        let mut previous = None;
        let mut out = ByteString::default();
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
        Ok(Some(out.0))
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
            // Resolve unescaped ~ once, before recording this substitution.
            // The previous template's captures refer to the new match.
            if self.options.ex && replacement.contains(&b'~') {
                let mut quoted = false;
                for b in std::mem::take(&mut replacement) {
                    if b == b'~' && !quoted {
                        let previous = self.last_sub.as_ref().ok_or("No previous substitution")?;
                        replacement.extend_from_slice(&previous.replacement);
                    } else {
                        replacement.push(b);
                    }
                    quoted = !quoted && b == b'\\';
                }
            }
            Substitution {
                ex: self.options.ex,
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
            self.checkpoint()?;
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
