//! Evaluate each operation against the result of the preceding operation.
pub fn mode(text: &str, mut current: u32, directory: bool, mask: u32) -> Option<u32> {
    let digits = text.strip_prefix(['+', '-', '=']).unwrap_or(text);
    if digits.starts_with(|c: char| c.is_ascii_digit()) {
        let bits = u32::from_str_radix(digits, 8)
            .ok()
            .filter(|n| *n <= 0o7777)?;
        return Some(match text.as_bytes()[0] {
            b'+' => current | bits,
            b'-' => current & !bits,
            b'=' => bits,
            _ if directory && digits.len() < 5 => bits | (current & 0o6000),
            _ => bits,
        });
    }
    for clause in text.split(',') {
        let mut rest = clause;
        let mut who = 0;
        while let Some(c) = rest.as_bytes().first() {
            who |= match c {
                b'u' => 0o4700,
                b'g' => 0o2070,
                b'o' => 0o1007,
                b'a' => 0o7777,
                _ => break,
            };
            rest = &rest[1..];
        }
        if rest.is_empty() {
            return None;
        }
        while !rest.is_empty() {
            let op = rest.as_bytes()[0];
            if !matches!(op, b'+' | b'-' | b'=') {
                return None;
            }
            rest = &rest[1..];
            let end = rest.find(['+', '-', '=']).unwrap_or(rest.len());
            let perms = &rest[..end];
            rest = &rest[end..];
            let mut bits = 0;
            for c in perms.bytes() {
                bits |= match c {
                    b'r' => 0o444,
                    b'w' => 0o222,
                    b'x' => 0o111,
                    b's' => 0o6000,
                    b't' => 0o1000,
                    b'X' => {
                        if directory || current & 0o111 != 0 {
                            0o111
                        } else {
                            0
                        }
                    }
                    b'u' | b'g' | b'o' if perms.len() == 1 => {
                        let shift = match c {
                            b'u' => 6,
                            b'g' => 3,
                            _ => 0,
                        };
                        ((current >> shift) & 7) * 0o111
                    }
                    _ => return None,
                };
            }
            let mut affected = if who == 0 { 0o7777 } else { who };
            if directory && !perms.contains('s') {
                affected &= !0o6000
            }
            bits &= affected;
            if who == 0 {
                bits &= !mask
            }
            current = match op {
                b'+' => current | bits,
                b'-' => current & !bits,
                _ => (current & !affected) | bits,
            };
        }
    }
    Some(current)
}
