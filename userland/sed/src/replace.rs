use crate::script::Substitute;
use bu_regex::{Captures, Regex};
use std::io::{self, Write};

fn expand(out: &mut String, template: &str, text: &str, groups: &Captures, posix: bool) {
    let mut mode = None;
    let mut once = None;
    let mut chars = template.chars();
    while let Some(mut ch) = chars.next() {
        let mut group = None;
        if ch == '&' {
            group = Some(0)
        } else if ch == '\\' {
            let Some(code) = chars.next() else { break };
            match code {
                '1'..='9' => group = Some(code as usize - '0' as usize),
                'u' | 'l' if !posix => {
                    once = Some(code == 'u');
                    continue;
                }
                'U' | 'L' | 'E' if !posix => {
                    mode = (code != 'E').then_some(code == 'U');
                    once = None;
                    continue;
                }
                _ => ch = code,
            }
        }
        let mut bytes = [0; 4];
        let part = match group {
            None => ch.encode_utf8(&mut bytes) as &str,
            Some(n) => groups
                .get(n)
                .and_then(Option::as_ref)
                .map_or("", |span| &text[span.clone()]),
        };
        for c in part.chars() {
            match once.take().or(mode) {
                Some(true) => out.extend(c.to_uppercase()),
                Some(false) => out.extend(c.to_lowercase()),
                None => out.push(c),
            }
        }
    }
}

pub fn apply(
    sub: &Substitute,
    regex: &Regex,
    text: &mut String,
    posix: bool,
    mut trace: Option<&mut dyn Write>,
) -> io::Result<bool> {
    let mut out = String::new();
    let mut from = 0;
    let mut copied = 0;
    let mut count = 0;
    let mut changed = false;
    let mut previous = None;
    while let Some(groups) = regex
        .gnu_captures_at(text, from)
        .map_err(io::Error::other)?
    {
        let span = groups[0].as_ref().unwrap();
        // A zero-width match immediately following a match at the same
        // boundary does not count, even before the requested occurrence.
        if !span.is_empty() || previous != Some(span.start) {
            count += 1;
            if count >= sub.nth {
                if let Some(dest) = trace.as_deref_mut() {
                    writeln!(dest, "MATCHED REGEX REGISTERS")?;
                    for (i, r) in groups.iter().enumerate() {
                        if let Some(r) = r {
                            writeln!(
                                dest,
                                "  regex[{i}] = {}-{} '{}'",
                                r.start,
                                r.end,
                                &text[r.clone()]
                            )?
                        }
                    }
                }
                out.push_str(&text[copied..span.start]);
                expand(&mut out, &sub.replacement, text, &groups, posix);
                copied = span.end;
                changed = true;
                if !sub.global {
                    break;
                }
            }
        }
        previous = Some(span.end);
        from = span.end;
        if span.is_empty() {
            let Some(c) = text[from..].chars().next() else {
                break;
            };
            from += c.len_utf8();
        }
    }
    if changed {
        out.push_str(&text[copied..]);
        *text = out;
    }
    Ok(changed)
}

pub fn list(text: &str, width: usize) -> String {
    let mut out = String::new();
    let mut col = 0;
    for b in text.bytes() {
        let token = match b {
            b'\\' => "\\\\".into(),
            b'\n' => "\\n".into(),
            b'\t' => "\\t".into(),
            b'\r' => "\\r".into(),
            7 => "\\a".into(),
            8 => "\\b".into(),
            11 => "\\v".into(),
            12 => "\\f".into(),
            32..=126 => char::from(b).to_string(),
            _ => format!("\\{b:03o}"),
        };
        if width > 0 && col + token.len() >= width {
            out.push_str("\\\n");
            col = 0;
        }
        col += token.len();
        out.push_str(&token);
    }
    out.push('$');
    out
}
