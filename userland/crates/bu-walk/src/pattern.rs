/// Match one shell pattern. The caller selects the basename or whole path
/// and decides whether to include dotfiles. Only the last star needs a
/// backtracking point, since it can absorb any earlier star's expansion.
pub fn matches(pattern: &str, name: &str) -> bool {
    let (mut p, mut s) = (pattern, name);
    let mut star = None;
    while let Some(c) = s.chars().next() {
        if let Some(rest) = p.strip_prefix('*') {
            star = Some((rest, s));
            p = rest;
        } else if let Some(rest) = consume(p, c) {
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

fn consume(pattern: &str, c: char) -> Option<&str> {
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
            if lo == '\\' {
                lo = chars.next()?;
            }
            if chars.as_str().starts_with('-') && !chars.as_str().starts_with("-]") {
                chars.next();
                let hi = chars.next()?;
                hit |= (lo..=hi).contains(&c);
            } else {
                hit |= lo == c;
            }
        }
    }
    pattern
        .strip_prefix('\\')
        .unwrap_or(pattern)
        .strip_prefix(c)
}
