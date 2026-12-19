//! Key comparisons for ls and sort. Equal keys stay equal so callers can
//! choose stable sorting, a secondary key or a final whole-line comparison.
#![forbid(unsafe_code)]
use bu_locale::collate;
use std::cmp::Ordering;

mod general;
pub use general::general_numeric;

fn priority(name: &[u8]) -> u8 {
    match name {
        b"" => 0,
        b"." => 1,
        b".." => 2,
        [b'.', ..] => 3,
        _ => 4,
    }
}

// Remove the longest chain of extensions, leaving a nonempty stem.
fn stem(mut name: &[u8]) -> &[u8] {
    while let Some(dot) = name.iter().rposition(|&b| b == b'.') {
        let ext = &name[dot + 1..];
        if dot == 0
            || !ext
                .first()
                .is_some_and(|&b| b.is_ascii_alphabetic() || b == b'~')
            || !ext.iter().all(|&b| b.is_ascii_alphanumeric() || b == b'~')
        {
            break;
        }
        name = &name[..dot];
    }
    name
}

fn digits(input: &str) -> (&str, &str) {
    input.split_at(input.bytes().take_while(u8::is_ascii_digit).count())
}

fn magnitude(a: &str, b: &str) -> Ordering {
    let a = a.trim_start_matches('0');
    let b = b.trim_start_matches('0');
    a.len().cmp(&b.len()).then_with(|| collate(a, b))
}

// A digit marks the end of the nonnumeric run, just like end of input.
fn rank(c: Option<u8>) -> u8 {
    match c {
        Some(b'~') => 0,
        None | Some(b'0'..=b'9') => 1,
        Some(c) if c.is_ascii_alphabetic() => 2,
        _ => 3,
    }
}

fn runs(mut a: &[u8], mut b: &[u8]) -> Ordering {
    fn number(s: &[u8]) -> (&[u8], &[u8]) {
        let (digits, rest) = s.split_at(s.iter().take_while(|b| b.is_ascii_digit()).count());
        let zeros = digits.iter().take_while(|&&b| b == b'0').count();
        (&digits[zeros..], rest)
    }
    while !a.is_empty() || !b.is_empty() {
        let left = a.first().copied();
        let right = b.first().copied();
        let order = rank(left).cmp(&rank(right));
        if !order.is_eq() {
            return order;
        }
        if rank(left) == 1 {
            let (x, rest_a) = number(a);
            let (y, rest_b) = number(b);
            let order = x.len().cmp(&y.len()).then_with(|| x.cmp(y));
            if !order.is_eq() {
                return order;
            }
            (a, b) = (rest_a, rest_b);
        } else {
            if left != right {
                return left.cmp(&right);
            }
            (a, b) = (&a[1..], &b[1..]);
        }
    }
    Ordering::Equal
}

/// Version ordering including dot entries, tilde and compound extensions.
pub fn version(a: &str, b: &str) -> Ordering {
    version_bytes(a.as_bytes(), b.as_bytes())
}

/// Compare raw version keys without replacing invalid UTF-8.
pub fn version_bytes(a: &[u8], b: &[u8]) -> Ordering {
    priority(a).cmp(&priority(b)).then_with(|| {
        let (x, y) = (stem(a), stem(b));
        let order = runs(x, y);
        if order.is_eq() && (x.len() != a.len() || y.len() != b.len()) {
            runs(a, b)
        } else {
            order
        }
    })
}

fn unblank(s: &str) -> &str {
    s.trim_start_matches([' ', '\t'])
}

/// Calendar month, with unrecognized prefixes before January.
pub fn month(s: &str) -> Option<u8> {
    let prefix = unblank(s).get(..3)?;
    [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ]
    .iter()
    .position(|m| prefix.eq_ignore_ascii_case(m))
    .map(|i| i as u8 + 1)
}

struct Human<'a> {
    sign: i8,
    power: usize,
    whole: &'a str,
    fraction: &'a str,
}

fn human(input: &str) -> Human<'_> {
    let input = unblank(input);
    let (whole, tail) = digits(input.strip_prefix('-').unwrap_or(input));
    let (fraction, suffix) = tail.strip_prefix('.').map_or(("", tail), digits);
    let fraction = fraction.trim_end_matches('0');
    let sign = if fraction.is_empty() && whole.trim_start_matches('0').is_empty() {
        0
    } else if input.starts_with('-') {
        -1
    } else {
        1
    };
    let power = suffix
        .as_bytes()
        .first()
        .and_then(|&b| {
            let b = if b == b'k' { b'K' } else { b };
            b"KMGTPEZYRQ".iter().position(|&p| p == b)
        })
        .map_or(0, |i| i + 1);
    Human {
        sign,
        power,
        whole,
        fraction,
    }
}

/// Compare signs, then unit ranks, then exact decimal magnitudes. No
/// conversion between units is implied, even for values above 1024.
pub fn human_numeric(a: &str, b: &str) -> Ordering {
    let (a, b) = (human(a), human(b));
    if a.sign != b.sign || a.sign == 0 {
        return a.sign.cmp(&b.sign);
    }
    let order = a
        .power
        .cmp(&b.power)
        .then_with(|| magnitude(a.whole, b.whole))
        .then_with(|| collate(a.fraction, b.fraction));
    if a.sign < 0 {
        order.reverse()
    } else {
        order
    }
}
