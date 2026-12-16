use super::{Format, Job, Result};
use bu_diff::Diff;
use std::{io::Write, ops::Range, os::unix::fs::MetadataExt};

use std::{os::unix::ffi::OsStrExt, path::Path};
fn label(file: &Path) -> String {
    let m = std::fs::metadata(file).ok();
    let stdin = file == Path::new("-");
    let file = file.to_str().map(str::to_owned).unwrap_or_else(|| {
        let mut quoted = String::from("\"");
        for &c in file.as_os_str().as_encoded_bytes() {
            if c.is_ascii_graphic() && !matches!(c, b'"' | b'\\') {
                quoted.push(c as char)
            } else {
                quoted.push_str(&format!("\\{c:03o}"))
            }
        }
        quoted.push('"');
        quoted
    });
    let now = if stdin {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
    } else {
        None
    };
    let stamp = bu_time::Timestamp::new(
        now.map_or_else(
            || m.as_ref().map_or(0, |s| s.mtime()),
            |t| t.as_secs() as i64,
        ),
        now.map_or_else(
            || m.as_ref().map_or(0, |s| s.mtime_nsec() as u32),
            |t| t.subsec_nanos(),
        ),
    );
    let zone = bu_time::Zone::load(std::env::var("TZ").ok().as_deref())
        .unwrap_or_else(|_| bu_time::Zone::utc());
    match stamp.and_then(|t| zone.format(t, "%Y-%m-%d %H:%M:%S.%N %z")) {
        Ok(s) => format!("{file}\t{s}"),
        Err(_) => file,
    }
}
fn color_prefix(line: &[u8]) -> Option<(&[u8], &[u8])> {
    let rest = line.strip_prefix(b"\x1b[")?;
    let end = rest.iter().position(|&b| b == b'm')?;
    Some((&rest[..end], &rest[end + 1..]))
}
impl Job<'_> {
    pub(super) fn render(&self, d: &Diff, a: &Path, b: &Path) -> Result<Vec<u8>> {
        let mut out = vec![];
        if self.has("forward-ed") {
            for (l, r) in d.edits() {
                let op = if l.is_empty() {
                    'a'
                } else if r.is_empty() {
                    'd'
                } else {
                    'c'
                };
                write!(out, "{op}{}", l.start + usize::from(!l.is_empty())).unwrap();
                if l.len() > 1 {
                    write!(out, " {}", l.end).unwrap();
                }
                out.push(b'\n');
                if !r.is_empty() {
                    for row in &d.lines(false)[r] {
                        out.extend_from_slice(row);
                    }
                    out.extend(b".\n");
                }
            }
            return Ok(out);
        }
        if self.has("rcs") {
            for (l, r) in d.edits() {
                if !l.is_empty() {
                    writeln!(out, "d{} {}", l.start + 1, l.len()).unwrap()
                }
                if !r.is_empty() {
                    writeln!(out, "a{} {}", l.end, r.len()).unwrap();
                    for s in &d.lines(false)[r] {
                        out.extend_from_slice(s)
                    }
                }
            }
            return Ok(out);
        }
        if self.has("ifdef") || self.p.options.iter().any(|o| o.name.ends_with("-format")) {
            let (mut i, mut j) = (0, 0);
            for (l, r) in d.edits() {
                self.group(d, i..l.start, j..r.start, true, &mut out)?;
                i = l.end;
                j = r.end;
                self.group(d, l, r, false, &mut out)?;
            }
            self.group(
                d,
                i..d.lines(true).len(),
                j..d.lines(false).len(),
                true,
                &mut out,
            )?;
            return Ok(out);
        }
        let mut labels = self
            .p
            .options
            .iter()
            .filter(|o| o.name == "label")
            .filter_map(|o| o.value)
            .map(|s| s.as_bytes().to_vec());
        let x = labels.next().unwrap_or_else(|| label(a).into_bytes());
        let y = labels.next().unwrap_or_else(|| label(b).into_bytes());
        if labels.next().is_some() {
            return Err("too many file labels".into());
        }
        let raw = if let Format::SideBySide(w) = self.format {
            let columns = if self.has("expand-tabs") {
                Diff::expanded_columns
            } else {
                Diff::columns
            };
            columns(
                d,
                w,
                self.has("left-column"),
                self.has("suppress-common-lines"),
                self.color,
            )
        } else {
            d.render(self.format, [&x, &y], self.color)
                .map_err(|_| "No newline at end of file")?
        };
        let mut edits = d.edits().peekable();
        for line in raw.split_inclusive(|&c| c == b'\n') {
            let line = if self.color {
                if let Some((code, body)) = color_prefix(line) {
                    let key = match code {
                        b"31" => b"de",
                        b"32" => b"ad",
                        b"36" => b"ln",
                        b"1" => b"hd",
                        _ => b"  ",
                    };
                    let palette = self.raw("palette").and_then(|p| {
                        p.as_bytes().split(|&b| b == b':').rev().find_map(|entry| {
                            entry.strip_prefix(key.as_slice())?.strip_prefix(b"=")
                        })
                    });
                    out.extend(b"\x1b[");
                    out.extend_from_slice(palette.unwrap_or(code));
                    out.push(b'm');
                    body
                } else {
                    line
                }
            } else {
                line
            };
            let hunk = line.starts_with(b"@@ ") || line.starts_with(b"***************");
            if hunk && !self.functions.is_empty() {
                let n = match self.format {
                    Format::Context(n) | Format::Unified(n) => n,
                    _ => 0,
                };
                if let Some((l, _)) = edits.next() {
                    let mut end = l.end;
                    while let Some((next, _)) =
                        edits.next_if(|(x, _)| x.start.saturating_sub(end) <= n.saturating_mul(2))
                    {
                        end = next.end;
                    }
                    if let Some(s) = d.lines(true)[..l.start.saturating_sub(n)]
                        .iter()
                        .rev()
                        .find(|s| {
                            self.functions.iter().any(|re| {
                                re.is_match_bytes(s.strip_suffix(b"\n").unwrap_or(s))
                                    .unwrap_or(false)
                            })
                        })
                    {
                        out.extend_from_slice(line.strip_suffix(b"\n").unwrap_or(line));
                        out.push(b' ');
                        out.extend(s.iter().copied().take_while(|&c| c != b'\n').take(40));
                        out.push(b'\n');
                        continue;
                    }
                }
            }
            let prefix = match self.format {
                Format::Normal if line.starts_with(b"< ") || line.starts_with(b"> ") => 2,
                Format::Unified(_)
                    if !line.starts_with(b"--- ")
                        && !line.starts_with(b"+++ ")
                        && b"+- ".contains(&line[0]) =>
                {
                    1
                }
                Format::Context(_) if line.get(1) == Some(&b' ') && b" +-!".contains(&line[0]) => 2,
                _ => 0,
            };
            let data = &line[prefix..];
            if prefix > 0 && self.has("suppress-blank-empty") && data == b"\n" && line[0] == b' ' {
                out.push(b'\n');
                continue;
            }
            if prefix > 0 && self.has("initial-tab") {
                out.push(line[0]);
                out.push(b'\t')
            } else {
                out.extend_from_slice(&line[..prefix])
            }
            if self.has("expand-tabs")
                && (prefix > 0 || matches!(self.format, Format::SideBySide(_) | Format::Ed))
            {
                let mut col = 0;
                for &c in data {
                    if c == b'\t' {
                        let pad = self.tab - col % self.tab;
                        out.resize(out.len() + pad, b' ');
                        col += pad;
                    } else {
                        out.push(c);
                        col += usize::from(c.is_ascii_graphic() || c == b' ');
                    }
                }
            } else {
                out.extend_from_slice(data)
            }
        }
        Ok(out)
    }
    pub(super) fn paginate(&self, bytes: &[u8], a: &[u8], b: &[u8]) -> Result<Vec<u8>> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| "clock before epoch")?;
        let zone = bu_time::Zone::load(std::env::var("TZ").ok().as_deref())
            .unwrap_or_else(|_| bu_time::Zone::utc());
        let date = bu_time::Timestamp::new(now.as_secs() as i64, 0)
            .and_then(|t| zone.format(t, "%Y-%m-%d %H:%M"))
            .map_err(|_| "invalid page date")?;
        let title = [self.header.as_slice(), b" ", a, b" ", b].concat();
        let lines: Vec<_> = bytes.split_inclusive(|&c| c == b'\n').collect();
        let mut out = Vec::new();
        for (i, page) in lines.chunks(56).enumerate() {
            let label = format!("Page {}", i + 1);
            let gap = 72usize.saturating_sub(date.len() + title.len() + label.len());
            write!(out, "\n\n{date}").unwrap();
            out.resize(out.len() + gap / 2, b' ');
            out.extend(&title);
            out.resize(out.len() + gap - gap / 2, b' ');
            writeln!(out, "{label}\n\n").unwrap();
            for line in page {
                out.extend_from_slice(line);
            }
            out.resize(out.len() + 61 - page.len(), b'\n');
        }
        Ok(out)
    }
    fn group(
        &self,
        d: &Diff,
        l: Range<usize>,
        r: Range<usize>,
        common: bool,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        if l.is_empty() && r.is_empty() {
            return Ok(());
        }
        let (key, default) = if common {
            ("unchanged", "%=")
        } else if l.is_empty() {
            ("new", "%>")
        } else if r.is_empty() {
            ("old", "%<")
        } else {
            ("changed", "%<%>")
        };
        let group = |kind: &str| {
            self.raw(&format!("{kind}-group-format"))
                .map(OsStrExt::as_bytes)
        };
        let conditional;
        let fmt = if let Some(name) = self.raw("ifdef").filter(|_| !common) {
            let name = name.as_bytes();
            conditional = match key {
                "new" => [
                    b"#ifdef ".as_slice(),
                    name,
                    b"\n%>#endif /* ",
                    name,
                    b" */\n",
                ]
                .concat(),
                "old" => [
                    b"#ifndef ".as_slice(),
                    name,
                    b"\n%<#endif /* ! ",
                    name,
                    b" */\n",
                ]
                .concat(),
                _ => [
                    b"#ifndef ".as_slice(),
                    name,
                    b"\n%<#else /* ",
                    name,
                    b" */\n%>#endif /* ",
                    name,
                    b" */\n",
                ]
                .concat(),
            };
            conditional.as_slice()
        } else if key == "changed" && group(key).is_none() {
            conditional = [group("old").unwrap_or(b"%<"), group("new").unwrap_or(b"%>")].concat();
            &conditional
        } else {
            group(key).unwrap_or(default.as_bytes())
        };
        expand(fmt, out, |c, out| {
            if matches!(c, b'<' | b'>' | b'=') {
                let old = c != b'>';
                let kind = match c {
                    b'<' => "old",
                    b'>' => "new",
                    _ => "unchanged",
                };
                let line = self
                    .p
                    .options
                    .iter()
                    .rev()
                    .find(|o| o.name == "line-format" || o.name == format!("{kind}-line-format"))
                    .and_then(|o| o.value.map(OsStrExt::as_bytes))
                    .unwrap_or(b"%L");
                for i in if old { l.clone() } else { r.clone() } {
                    let s = &d.lines(old)[i];
                    expand(line, out, |k, out| {
                        match k {
                            b'L' => out.extend_from_slice(s),
                            b'l' => out.extend_from_slice(s.strip_suffix(b"\n").unwrap_or(s)),
                            b'n' => return Ok(Some(i + 1)),
                            _ => return Err("invalid line format".into()),
                        }
                        Ok(None)
                    })?;
                }
                return Ok(None);
            }
            let side = if c.is_ascii_uppercase() { &r } else { &l };
            Ok(Some(match c.to_ascii_lowercase() {
                b'f' => side.start + 1,
                b'l' => side.end,
                b'n' => side.len(),
                b'e' => side.start,
                b'm' => side.end + 1,
                _ => return Err("invalid group format".into()),
            }))
        })
    }
}
fn expand(
    fmt: &[u8],
    out: &mut Vec<u8>,
    mut field: impl FnMut(u8, &mut Vec<u8>) -> Result<Option<usize>>,
) -> Result<()> {
    let mut it = fmt.iter().copied().peekable();
    let mut branches: Vec<(bool, bool)> = Vec::new();
    let mut enabled = true;
    while let Some(c) = it.next() {
        if let Some(&(parent, yes)) = branches.last() {
            if c == b':' {
                enabled = parent && !yes;
                continue;
            }
            if c == b')' {
                enabled = parent;
                branches.pop();
                continue;
            }
        }
        if c == b'%' && it.next_if_eq(&b'(').is_some() {
            let mut operand = |end| -> Result<usize> {
                let mut n = 0usize;
                loop {
                    let ch = it.next().ok_or("unterminated conditional")?;
                    if ch == end {
                        return Ok(n);
                    }
                    if ch.is_ascii_digit() {
                        n = n
                            .checked_mul(10)
                            .and_then(|v| v.checked_add((ch - b'0') as usize))
                            .ok_or("number too large")?;
                    } else {
                        n = field(ch, &mut Vec::new())?.ok_or("expected group number")?;
                    }
                }
            };
            let yes = operand(b'=')? == operand(b'?')?;
            branches.push((enabled, yes));
            enabled &= yes;
            continue;
        }
        if !enabled {
            continue;
        }
        if c != b'%' {
            out.push(c);
            continue;
        }
        if it.next_if_eq(&b'%').is_some() {
            out.push(b'%');
            continue;
        }
        if it.next_if_eq(&b'c').is_some() {
            if it.next() != Some(b'\'') {
                return Err("invalid character format".into());
            }
            let mut c = it.next().ok_or("missing character")?;
            if c == b'\\' {
                c = 0;
                for _ in 0..3 {
                    if let Some(n) = it.next_if(|n| matches!(n, b'0'..=b'7')) {
                        c = c.wrapping_mul(8) + (n - b'0');
                    }
                }
            }
            if it.next() != Some(b'\'') {
                return Err("unterminated character".into());
            }
            out.push(c);
            continue;
        }
        let zero = it.peek() == Some(&b'0');
        let mut width = 0;
        while let Some(n) = it.next_if(u8::is_ascii_digit) {
            width = width * 10 + usize::from(n - b'0');
            if width > 65535 {
                return Err("field too wide".into());
            }
        }
        let mut precision = None;
        if it.next_if_eq(&b'.').is_some() {
            let mut p = 0usize;
            while let Some(n) = it.next_if(u8::is_ascii_digit) {
                p = p * 10 + usize::from(n - b'0');
                if p > 65535 {
                    return Err("precision too large".into());
                }
            }
            precision = Some(p);
        }
        let radix = it.next_if(|c| b"doxX".contains(c));
        let k = it.next().ok_or("incomplete format")?;
        if let Some(n) = field(k, out)? {
            let mut s = match radix {
                Some(b'o') => format!("{n:o}"),
                Some(b'x') => format!("{n:x}"),
                Some(b'X') => format!("{n:X}"),
                _ => n.to_string(),
            };
            if precision == Some(0) && n == 0 {
                s.clear();
            }
            let zeros = precision.unwrap_or(0).saturating_sub(s.len());
            out.resize(
                out.len() + width.saturating_sub(s.len() + zeros),
                if zero && precision.is_none() {
                    b'0'
                } else {
                    b' '
                },
            );
            out.resize(out.len() + zeros, b'0');
            out.extend(s.as_bytes());
        }
    }
    Ok(())
}
