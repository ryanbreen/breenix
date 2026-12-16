use bu_bytes::{ByteSlice, Unit};
use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

/// Match one shell pattern. The caller selects the basename or whole path
/// and decides whether to include dotfiles. Only the last star needs a
/// backtracking point, since it can absorb any earlier star's expansion.
pub fn matches(pattern: impl AsRef<OsStr>, name: impl AsRef<OsStr>) -> bool {
    matches_with_case(pattern, name, false)
}

/// Match the full operand or any suffix starting after a slash.
pub fn matches_path_suffix(pattern: &OsStr, path: &std::path::Path) -> bool {
    let text = path.as_os_str().as_bytes();
    matches(pattern, path)
        || text
            .iter()
            .enumerate()
            .any(|(i, &b)| b == b'/' && matches_bytes(pattern.as_bytes(), &text[i + 1..], false))
}

/// Fold literal comparisons only. Character classes inspect the original name.
pub fn matches_with_case(pattern: impl AsRef<OsStr>, name: impl AsRef<OsStr>, fold: bool) -> bool {
    matches_bytes(pattern.as_ref().as_bytes(), name.as_ref().as_bytes(), fold)
}

pub fn matches_bytes(pattern: &[u8], name: &[u8], fold: bool) -> bool {
    let (mut p, mut s) = (pattern, name);
    let mut star = None;
    while let Some(c) = s.units().next() {
        if let Some(rest) = p.strip_prefix(b"*") {
            star = Some((rest, s));
            p = rest;
        } else if let Some(rest) = consume(p, c, fold) {
            p = rest;
            s = &s[c.width()..];
        } else if let Some((rest, candidate)) = star {
            let Some(skip) = candidate.units().next() else {
                return false;
            };
            s = &candidate[skip.width()..];
            p = rest;
            star = Some((rest, s));
        } else {
            return false;
        }
    }
    p.iter().all(|&b| b == b'*')
}

fn take(input: &mut &[u8]) -> Option<Unit> {
    let unit = input.units().next()?;
    *input = &input[unit.width()..];
    Some(unit)
}

// Commit to a collating symbol or equivalence class only after its closing
// delimiter. Otherwise the opening bracket is a literal member of the set.
fn symbol(input: &mut &[u8]) -> Option<Unit> {
    let (&mark @ (b'.' | b'='), mut rest) = input.split_first()? else {
        return None;
    };
    let unit = take(&mut rest)?;
    *input = rest.strip_prefix(&[mark, b']'])?;
    Some(unit)
}

fn consume(pattern: &[u8], c: Unit, fold: bool) -> Option<&[u8]> {
    let key = |unit: Unit| match unit {
        Unit::Scalar(ch) if fold => ch.to_lowercase().next().unwrap() as u32,
        Unit::Scalar(ch) => ch as u32,
        Unit::Invalid(b) => 0x110000 + u32::from(b),
    };
    if let Some(rest) = pattern.strip_prefix(b"?") {
        return Some(rest);
    }
    if let Some(body) = pattern.strip_prefix(b"[") {
        let negate = matches!(body.first(), Some(b'!' | b'^'));
        let mut rest = &body[usize::from(negate)..];
        let mut first = true;
        let mut hit = false;
        while let Some(mut lo) = take(&mut rest) {
            if lo == Unit::Scalar(']') && !first {
                return (hit != negate).then_some(rest);
            }
            first = false;
            if lo == Unit::Scalar('[') {
                if let Some(unit) = symbol(&mut rest) {
                    lo = unit;
                } else if rest.starts_with(b".") {
                    return None;
                } else if let Some(class_body) = rest.strip_prefix(b":") {
                    if let Some(end) = class_body.windows(2).position(|s| s == b":]") {
                        let name = std::str::from_utf8(&class_body[..end]).ok()?;
                        use bu_locale::Class::*;
                        let class = match name {
                            "alnum" => Alnum,
                            "alpha" => Alpha,
                            "blank" => Blank,
                            "cntrl" => Cntrl,
                            "digit" => Digit,
                            "graph" => Graph,
                            "lower" => Lower,
                            "print" => Print,
                            "punct" => Punct,
                            "space" => Space,
                            "upper" => Upper,
                            "xdigit" => Xdigit,
                            _ => {
                                if hit && !negate {
                                    return rest[end + 3..].strip_prefix(b"]");
                                }
                                return None;
                            }
                        };
                        hit |= c.scalar().is_some_and(|ch| class.matches(ch));
                        rest = &class_body[end + 2..];
                        continue;
                    }
                }
            } else if lo == Unit::Scalar('\\') {
                lo = take(&mut rest)?;
            }
            if rest.starts_with(b"-") && !rest.starts_with(b"-]") {
                rest = &rest[1..];
                let mut hi = take(&mut rest)?;
                if hi == Unit::Scalar('[') {
                    hi = symbol(&mut rest).unwrap_or(hi);
                }
                hit |= (key(lo)..=key(hi)).contains(&key(c));
            } else {
                hit |= key(lo) == key(c);
            }
        }
    }
    let mut literal = pattern.strip_prefix(b"\\").unwrap_or(pattern);
    (key(take(&mut literal)?) == key(c)).then_some(literal)
}
