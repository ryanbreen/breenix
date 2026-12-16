use super::{Format, Job, Result};
use bu_diff::Diff;
use std::{io::Write, ops::Range, os::unix::fs::MetadataExt};

use std::path::Path;
fn label(file: &Path) -> String {
    let m = std::fs::metadata(file).ok();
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
    let stamp = bu_time::Timestamp::new(
        m.as_ref().map_or(0, |s| s.mtime()),
        m.as_ref().map_or(0, |s| s.mtime_nsec() as u32),
    );
    let zone = bu_time::Zone::load(std::env::var("TZ").ok().as_deref())
        .unwrap_or_else(|_| bu_time::Zone::utc());
    match stamp.and_then(|t| zone.format(t, "%Y-%m-%d %H:%M:%S.%N %z")) {
        Ok(s) => format!("{file}\t{s}"),
        Err(_) => file,
    }
}
impl Job<'_> {
    pub(super) fn render(&self, d: &Diff, a: &Path, b: &Path) -> Result<Vec<u8>> {
        let mut out = vec![];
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
            .map(|s| s.to_string_lossy().into_owned());
        let x = labels.next().unwrap_or_else(|| label(a));
        let y = labels.next().unwrap_or_else(|| label(b));
        if labels.next().is_some() {
            return Err("too many file labels".into());
        }
        let raw = if let Format::SideBySide(w) = self.format {
            d.columns(
                w,
                self.has("left-column"),
                self.has("suppress-common-lines"),
                self.color,
            )
        } else {
            d.render(self.format, [x.as_bytes(), y.as_bytes()], self.color)
                .map_err(|_| "No newline at end of file")?
        };
        let mut edits = d.edits().peekable();
        for line in raw.split_inclusive(|&c| c == b'\n') {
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
                                re.is_match(String::from_utf8_lossy(s).trim_end())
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
                && (prefix > 0
                    || matches!(
                        self.format,
                        Format::SideBySide(_) | Format::Ed | Format::ForwardEd
                    ))
            {
                let mut col = 0;
                for &c in data {
                    if c == b'\t' {
                        let pad = self.tab - col % self.tab;
                        out.resize(out.len() + pad, b' ');
                        col += pad;
                    } else {
                        out.push(c);
                        col += 1;
                    }
                }
            } else {
                out.extend_from_slice(data)
            }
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
        let conditional;
        let fmt = if let Some(name) = self.val("ifdef").filter(|_| !common) {
            conditional = match key {
                "new" => format!("#ifdef {name}\n%>#endif /* {name} */\n"),
                "old" => format!("#ifndef {name}\n%<#endif /* ! {name} */\n"),
                _ => format!("#ifndef {name}\n%<#else /* {name} */\n%>#endif /* {name} */\n"),
            };
            &conditional
        } else {
            self.val(&format!("{key}-group-format")).unwrap_or(default)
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
                    .and_then(|o| o.value?.to_str())
                    .unwrap_or("%L");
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
    fmt: &str,
    out: &mut Vec<u8>,
    mut field: impl FnMut(u8, &mut Vec<u8>) -> Result<Option<usize>>,
) -> Result<()> {
    let mut it = fmt.bytes().peekable();
    while let Some(c) = it.next() {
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
        let radix = it.next_if(|c| b"doxX".contains(c));
        let k = it.next().ok_or("incomplete format")?;
        if let Some(n) = field(k, out)? {
            let s = match radix {
                Some(b'o') => format!("{n:o}"),
                Some(b'x') => format!("{n:x}"),
                Some(b'X') => format!("{n:X}"),
                _ => n.to_string(),
            };
            out.resize(
                out.len() + width.saturating_sub(s.len()),
                if zero { b'0' } else { b' ' },
            );
            out.extend(s.as_bytes());
        }
    }
    Ok(())
}
