//! POSIX.1-2024 ed and ex Substitute. Byte ranges from bu-regex refer to the original
//! input, including malformed bytes.
use super::{
    address::{number, take},
    buffer::Text,
    read_line, Editor, Result, WRITE,
};
use bu_bytes::{ByteSlice, ByteString, Unit::Scalar};
use bu_regex::{Captures, Regex};
use std::io::{BufRead, Write};

#[derive(Clone, Default)]
pub(crate) struct Substitution {
    pattern: Vec<u8>,
    pub(crate) replacement: Vec<u8>,
    ex: bool,
    global: bool,
    confirm: bool,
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
    fn apply(
        &self,
        re: &Regex,
        data: &[u8],
        prompt: &mut Confirmation<'_>,
    ) -> Result<Option<Vec<u8>>> {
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
                    copied = span.start;
                    if !self.confirm || prompt.accept(&out.0, &data[copied..], span.len()) {
                        self.expand(data, &groups, &mut out);
                        copied = span.end;
                        changed = true;
                    }
                    if !self.global || prompt.error.is_some() {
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

struct Confirmation<'a> {
    input: &'a mut dyn BufRead,
    out: &'a mut dyn Write,
    tabstop: usize,
    error: Option<&'static str>,
}

impl Confirmation<'_> {
    fn accept(&mut self, prefix: &[u8], rest: &[u8], matched: usize) -> bool {
        // Defer the error until confirmed edits (even on this line) are saved.
        match self.ask(prefix, rest, matched) {
            Ok(answer) => answer,
            Err(error) => {
                self.error = Some(error);
                false
            }
        }
    }

    fn ask(&mut self, prefix: &[u8], rest: &[u8], matched: usize) -> Result<bool> {
        let columns = |bytes: &[u8], mut col: usize| -> Result<usize> {
            for (i, part) in bytes.split(|&b| b == b'\t').enumerate() {
                if i != 0 {
                    col = col
                        .checked_add(self.tabstop - col % self.tabstop)
                        .ok_or(WRITE)?;
                }
                col = col.checked_add(bu_screen::columns(part)).ok_or(WRITE)?;
            }
            Ok(col)
        };
        let tail = prefix.rsplit(|&b| b == b'\n').next().unwrap_or_default();
        let start = columns(tail, 0)?;
        let end = columns(&rest[..matched], start)?;
        let mut indicator = Vec::new();
        indicator.try_reserve(end).map_err(|_| WRITE)?;
        indicator.resize(start, b' ');
        indicator.resize(end, b'^');
        self.out.write_all(prefix).map_err(|_| WRITE)?;
        self.out.write_all(rest).map_err(|_| WRITE)?;
        writeln!(self.out).map_err(|_| WRITE)?;
        self.out.write_all(&indicator).map_err(|_| WRITE)?;
        writeln!(self.out).map_err(|_| WRITE)?;
        self.out.flush().map_err(|_| WRITE)?;
        // Affirmative initial in the POSIX locale.
        Ok(read_line(self.input)?.is_some_and(|line| matches!(line.first(), Some(b'y' | b'Y'))))
    }
}

impl Editor {
    // Normalize to the template consumed by expand, resolving ~ just once
    // so repeated substitutions retain their original replacement.
    fn template(&self, mut raw: &[u8], delim: u8) -> Result<Vec<u8>> {
        let magic = self.flag("magic");
        let mut result = Vec::new();
        while !raw.is_empty() {
            let quoted = raw[0] == b'\\' && raw.len() > 1;
            if quoted {
                take(&mut raw)?;
            }
            let c = take(&mut raw)?;
            let special = if quoted { !magic && c != delim } else { magic };
            match c {
                b'~' if special => result.extend_from_slice(
                    &self
                        .last_sub
                        .as_ref()
                        .ok_or("No previous substitution")?
                        .replacement,
                ),
                b'&' if !special => result.extend_from_slice(b"\\&"),
                b'&' | b'~' => result.push(c),
                b'\r' if quoted => result.push(b'\n'),
                _ => {
                    if quoted {
                        result.push(b'\\');
                    }
                    result.push(c);
                }
            }
        }
        Ok(result)
    }

    pub(crate) fn substitute(
        &mut self,
        lo: usize,
        hi: usize,
        args: &[u8],
        input: &mut dyn BufRead,
        out: &mut dyn Write,
    ) -> Result<Option<u8>> {
        self.buffer.check(lo, hi)?;
        let ex = self.options.ex;
        let mut s = if ex { args.trim_ascii_start() } else { args };
        let mut continuation;
        let mut repeat = s.is_empty() || s.first().is_some_and(u8::is_ascii_alphanumeric);
        let mut sub = if repeat {
            self.last_sub.clone().ok_or("No previous substitution")?
        } else {
            let delim = take(&mut s)?;
            let (pattern, closed) = self.pattern_field(&mut s, delim)?;
            if !closed && !ex {
                return Err("Missing pattern delimiter");
            }
            let (mut replacement, mut closed) = self.replacement_field(&mut s, delim)?;
            // The outer global list already removed the continuation
            // backslash. Inside an open replacement its newline is text.
            while self.in_global && !closed {
                let Some(line) = read_line(input)? else { break };
                continuation = line;
                s = &continuation;
                let (part, end) = self.replacement_field(&mut s, delim)?;
                replacement.push(b'\n');
                replacement.extend(part);
                closed = end;
            }
            if ex && pattern.is_empty() && replacement.is_empty() {
                repeat = true;
                self.last_sub.clone().ok_or("No previous substitution")?
            } else {
                if replacement == b"%" && !self.options.traditional {
                    replacement = self
                        .last_sub
                        .as_ref()
                        .ok_or("No previous substitution")?
                        .replacement
                        .clone()
                } else if ex {
                    replacement = self.template(&replacement, delim)?;
                }
                Substitution {
                    ex: self.options.ex,
                    pattern,
                    replacement,
                    which: 1,
                    print: (!closed && !self.options.ex).then_some(b'p'),
                    ..Default::default()
                }
            }
        };
        if ex {
            let remembered = self.last_sub.as_ref().filter(|_| self.flag("edcompatible"));
            sub.global = remembered.is_some_and(|prev| prev.global);
            sub.confirm = remembered.is_some_and(|prev| prev.confirm);
            sub.print = None;
            sub.icase = false;
        }
        let (mut lo, mut hi) = (lo, hi);
        while !s.is_empty() {
            match s[0] {
                b'0'..=b'9' => {
                    let n = number(&mut s)?.ok_or("Invalid suffix")?;
                    if ex {
                        lo = hi;
                        hi = lo
                            .checked_add(n.checked_sub(1).ok_or("Invalid count")?)
                            .ok_or("Invalid count")?;
                        self.buffer.check(lo, hi)?;
                    } else {
                        sub.which = n;
                    }
                    continue;
                }
                b' ' | b'\t' if ex => {}
                b'c' if ex => sub.confirm = !sub.confirm,
                b'g' => sub.global = !sub.global,
                b'i' | b'I' => sub.icase = true,
                b'p' | b'n' | b'l' | b'#' => sub.print = Some(s[0]),
                b'r' => sub.pattern.clear(),
                b'e' if self.options.ex => {}
                _ => return Err("Invalid command suffix"),
            }
            s = &s[1..];
        }
        let re = if repeat {
            self.compile_pattern(&sub.pattern, sub.icase)?
        } else {
            self.regex(&sub.pattern, sub.icase)?
        };
        sub.pattern.clone_from(&self.last_pattern);
        self.last_sub = Some(sub.clone());
        let mut changes = Vec::new();
        let mut prompt = Confirmation {
            input,
            out,
            tabstop: self.num("tabstop"),
            error: None,
        };
        for i in lo - 1..hi {
            if let Err(error) = self.checkpoint() {
                if !sub.confirm {
                    return Err(error);
                }
                prompt.error = Some(error);
                break;
            }
            if let Some(text) = sub.apply(&re, &self.buffer.lines[i].text, &mut prompt)? {
                changes.push((i, text));
            }
            if prompt.error.is_some() {
                break;
            }
        }
        if changes.is_empty() && prompt.error.is_none() {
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
        prompt.error.map_or(Ok(sub.print), Err)
    }
}
