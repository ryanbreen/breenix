/// Match one shell pattern. The caller selects the basename or whole path
/// and decides whether to include dotfiles. Only the last star needs a
/// backtracking point, since it can absorb any earlier star's expansion.
pub fn matches(pattern: &str, name: &str) -> bool {
    matches_with_case(pattern, name, false)
}

/// Fold literal comparisons only. Character classes inspect the original name.
pub fn matches_with_case(pattern: &str, name: &str, fold: bool) -> bool {
    let (mut p, mut s) = (pattern, name);
    let mut star = None;
    while let Some(c) = s.chars().next() {
        if let Some(rest) = p.strip_prefix('*') {
            star = Some((rest, s));
            p = rest;
        } else if let Some(rest) = consume(p, c, fold) {
            p = rest;
            s = &s[c.len_utf8()..];
        } else if let Some((rest, candidate)) = star {
            let Some(skip) = candidate.chars().next() else {
                return false;
            };
            s = &candidate[skip.len_utf8()..];
            p = rest;
            star = Some((rest, s));
        } else {
            return false;
        }
    }
    p.trim_start_matches('*').is_empty()
}

fn consume(pattern: &str, c: char, fold: bool) -> Option<&str> {
    let key = |ch: char| {
        if fold {
            ch.to_lowercase().next().unwrap()
        } else {
            ch
        }
    };
    if let Some(rest) = pattern.strip_prefix('?') {
        return Some(rest);
    }
    if let Some(body) = pattern.strip_prefix('[') {
        let negate = body.starts_with(['!', '^']);
        let mut chars = body[usize::from(negate)..].chars();
        let mut first = true;
        let mut hit = false;
        while let Some(mut lo) = chars.next() {
            if lo == ']' && !first {
                return (hit != negate).then_some(chars.as_str());
            }
            first = false;
            if lo == '[' {
                if let Some(delimiter @ ('.' | '=')) = chars.clone().next() {
                    chars.next();
                    lo = chars.next()?;
                    if chars.next()? != delimiter || chars.next()? != ']' {
                        return None;
                    }
                } else if let Some((name, rest)) = chars
                    .as_str()
                    .strip_prefix(':')
                    .and_then(|s| s.split_once(":]"))
                {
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
                        _ => return None,
                    };
                    hit |= class.matches(c);
                    chars = rest.chars();
                    continue;
                }
            } else if lo == '\\' {
                lo = chars.next()?;
            }
            if chars.as_str().starts_with('-') && !chars.as_str().starts_with("-]") {
                chars.next();
                let hi = chars.next()?;
                hit |= (key(lo)..=key(hi)).contains(&key(c));
            } else {
                hit |= key(lo) == key(c);
            }
        }
    }
    let mut literal = pattern.strip_prefix('\\').unwrap_or(pattern).chars();
    (key(literal.next()?) == key(c)).then_some(literal.as_str())
}
