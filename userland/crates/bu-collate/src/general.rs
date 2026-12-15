use super::digits;
use std::cmp::Ordering;

/// Return the valid exponent and the remaining input. An incomplete
/// exponent terminates the number before the marker.
fn exponent(tail: &str, marker: [char; 2]) -> (&str, &str) {
    if let Some(rest) = tail.strip_prefix(marker) {
        let unsigned = rest.strip_prefix(['+', '-']).unwrap_or(rest);
        let (number, after) = digits(unsigned);
        if !number.is_empty() {
            return (&rest[..rest.len() - after.len()], after);
        }
    }
    ("", tail)
}

// Keep enough bits for a binary64 significand and rounding, tracking the
// radix point separately so a compensating exponent can restore the range.
fn hex(s: &str) -> Option<f64> {
    let mut bits = 0u64;
    let mut sticky = false;
    let mut shift = 0i64;
    let mut point = false;
    let mut seen = false;
    let mut tail = s;
    while let Some(c) = tail.chars().next() {
        if c == '.' && !point {
            point = true;
        } else if let Some(n) = c.to_digit(16) {
            seen = true;
            if point {
                shift -= 4;
            }
            if bits < (1 << 60) {
                bits = (bits << 4) | u64::from(n);
            } else {
                sticky |= n != 0;
                shift += 4;
            }
        } else {
            break;
        }
        tail = &tail[1..];
    }
    if !seen {
        return None;
    }
    if bits == 0 {
        return Some(0.0);
    }
    let (exp, _) = exponent(tail, ['p', 'P']);
    if !exp.is_empty() {
        let power = exp.parse::<i64>().unwrap_or_else(|_| {
            if exp.starts_with('-') {
                i64::MIN
            } else {
                i64::MAX
            }
        });
        shift = shift.saturating_add(power);
    }
    let top = 63 - i64::from(bits.leading_zeros());
    let power = top.saturating_add(shift);
    if power > 1023 {
        return Some(f64::INFINITY);
    }
    if power < -1075 {
        return Some(0.0);
    }
    // Subnormals have a fixed least-significant bit at 2^-1074.
    let discard = (power.max(-1022) - 52) - shift;
    let significand = if discard <= 0 {
        bits << -discard
    } else {
        let high = bits.checked_shr(discard as u32).unwrap_or(0);
        let half = 1u64 << (discard - 1);
        let low = bits & (half - 1);
        high + u64::from(bits & half != 0 && (sticky || low != 0 || high & 1 != 0))
    };
    // The hidden bit contributes one to the biased exponent. Addition
    // also carries a rounded significand into the next binade.
    Some(f64::from_bits(
        (((power.max(-1022) + 1022) as u64) << 52) + significand,
    ))
}

fn number(s: &str) -> Option<f64> {
    let s = s.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let text = s.strip_prefix(['+', '-']).unwrap_or(s);
    let prefix = text.get(..3).unwrap_or("");
    let value = if prefix.eq_ignore_ascii_case("nan") {
        f64::NAN
    } else if prefix.eq_ignore_ascii_case("inf") {
        f64::INFINITY
    } else if let Some(value) = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .and_then(hex)
    {
        value
    } else {
        let (_, tail) = digits(text);
        let tail = tail.strip_prefix('.').map_or(tail, |rest| digits(rest).1);
        let (_, rest) = exponent(tail, ['e', 'E']);
        text[..text.len() - rest.len()].parse::<f64>().ok()?
    };
    Some(if s.starts_with('-') { -value } else { value })
}

/// Compare numeric prefixes at binary64 precision. Non-numbers form the
/// first equivalence class, then NaNs, then numbers including infinities.
pub fn general_numeric(a: &str, b: &str) -> Ordering {
    match (number(a), number(b)) {
        (Some(x), Some(y)) => x
            .partial_cmp(&y)
            .unwrap_or_else(|| y.is_nan().cmp(&x.is_nan())),
        (x, y) => x.is_some().cmp(&y.is_some()),
    }
}
