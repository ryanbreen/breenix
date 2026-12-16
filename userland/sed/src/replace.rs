use crate::script::Substitute;
use bu_bytes::{ByteSlice, ByteString, Unit};
use bu_regex::{Captures, Regex};
use std::io::{self, Write};

fn expand(out: &mut ByteString, template: &[u8], text: &[u8], groups: &Captures, posix: bool) {
    use Unit::Scalar;
    let mut mode = None;
    let mut once = None;
    let mut units = template.units();
    while let Some(mut ch) = units.next() {
        let mut group = None;
        if ch == Scalar('&') {
            group = Some(0)
        } else if ch == Scalar('\\') {
            let Some(code) = units.next() else { break };
            match code {
                Scalar(c @ '0'..='9') => group = Some(c as usize - '0' as usize),
                Scalar(c @ ('u' | 'l')) if !posix => {
                    once = Some(c == 'u');
                    continue;
                }
                Scalar(c @ ('U' | 'L' | 'E')) if !posix => {
                    mode = (c != 'E').then_some(c == 'U');
                    once = None;
                    continue;
                }
                _ => ch = code,
            }
        }
        let mut emit = |u| match (u, once.take().or(mode)) {
            (Scalar(c), Some(true)) => {
                for x in c.to_uppercase() {
                    out.push_unit(Scalar(x))
                }
            }
            (Scalar(c), Some(false)) => {
                for x in c.to_lowercase() {
                    out.push_unit(Scalar(x))
                }
            }
            _ => out.push_unit(u),
        };
        if let Some(n) = group {
            if let Some(Some(span)) = groups.get(n) {
                text[span.clone()].units().for_each(emit);
            }
        } else {
            emit(ch)
        }
    }
}
pub fn apply(
    sub: &Substitute,
    regex: &Regex,
    text: &mut ByteString,
    posix: bool,
    mut trace: Option<&mut dyn Write>,
) -> io::Result<bool> {
    let mut out = ByteString::default();
    let mut from = 0;
    let mut copied = 0;
    let mut count = 0;
    let mut changed = false;
    let mut previous = None;
    while let Some(groups) = regex
        .gnu_captures_at_bytes(text, from)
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
                                text[r.clone()].diagnostic()
                            )?
                        }
                    }
                }
                out.extend_from_slice(&text[copied..span.start]);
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
            let Some(c) = text[from..].units().next() else {
                break;
            };
            from += c.width();
        }
    }
    if changed {
        out.extend_from_slice(&text[copied..]);
        *text = out;
    }
    Ok(changed)
}

pub fn list(text: &[u8], width: usize) -> String {
    let mut out = String::new();
    let mut col = 0;
    for &b in text {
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
