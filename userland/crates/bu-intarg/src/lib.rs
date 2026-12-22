//! Integer and size arguments read the way strtol(3) and strtoumax(3) read
//! them: optional leading white space, an optional sign, and digits to the end
//! of the argument. A value outside the caller's range is a range error, which
//! commands report with the C library's ERANGE text.
#![forbid(unsafe_code)]
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;

/// Why an argument is not a number the caller accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bad {
    /// Not a number, or text after it.
    Invalid,
    /// A number outside the accepted range (ERANGE).
    Range,
}

/// strerror(ERANGE) on Linux and Breenix, which the reference prints.
pub const RANGE_TEXT: &str = "Numerical result out of range";

/// `PREFIX: 'ARG'`, with `: Numerical result out of range` for a range error.
pub fn message(prefix: &str, arg: &OsStr, bad: Bad) -> String {
    let shown = String::from_utf8_lossy(arg.as_bytes());
    match bad {
        Bad::Invalid => format!("{prefix}: '{shown}'"),
        Bad::Range => format!("{prefix}: '{shown}': {RANGE_TEXT}"),
    }
}

/// isspace(3) in the C locale.
fn space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

/// Split white space and sign from the digits that follow.
fn sign(arg: &[u8]) -> (bool, &[u8]) {
    let start = arg.iter().position(|&b| !space(b)).unwrap_or(arg.len());
    match arg[start..].split_first() {
        Some((b'-', rest)) => (true, rest),
        Some((b'+', rest)) => (false, rest),
        _ => (false, &arg[start..]),
    }
}

/// A whole argument in base 10, within `min..=max`.
pub fn decimal(arg: &OsStr, min: i64, max: i64) -> Result<i64, Bad> {
    let (negative, digits) = sign(arg.as_bytes());
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return Err(Bad::Invalid);
    }
    let mut value: i128 = 0;
    for &d in digits {
        value = (value * 10 + i128::from(d - b'0')).min(i128::from(u64::MAX) + 1);
    }
    let value = if negative { -value } else { value };
    if value < i128::from(min) || value > i128::from(max) {
        return Err(Bad::Range);
    }
    Ok(value as i64)
}

/// A 32-bit signed argument, as util-linux's strtos32_or_err reads one.
pub fn int32(arg: &OsStr) -> Result<i32, Bad> {
    decimal(arg, i32::MIN.into(), i32::MAX.into()).map(|n| n as i32)
}

/// An unsigned whole number in base 0 of strtoumax(3): `0x` for hexadecimal,
/// a leading `0` for octal, otherwise decimal. Returns the value and the rest
/// of the argument after the digits.
fn unsigned_prefix(text: &[u8]) -> Option<(u128, &[u8])> {
    let (radix, body) = match text {
        [b'0', b'x' | b'X', rest @ ..] if rest.first().is_some_and(u8::is_ascii_hexdigit) => {
            (16, rest)
        }
        [b'0', rest @ ..] => (8, rest),
        _ => (10, text),
    };
    let end = body
        .iter()
        .position(|&b| !(b as char).is_digit(radix))
        .unwrap_or(body.len());
    if end == 0 && radix != 8 {
        return None;
    }
    let mut value: u128 = 0;
    for &b in &body[..end] {
        value = value
            .saturating_mul(u128::from(radix))
            .saturating_add(u128::from((b as char).to_digit(radix).unwrap()));
    }
    Some((value, &body[end..]))
}

/// A size with an optional binary or decimal suffix, as util-linux's
/// strtosize reads one (pipesz(1)): K, M, G, T, P, E, Z, and Y with an
/// optional `iB` are powers of 1024, and the same letters with `B` are powers
/// of 1000. A fraction is allowed only with a suffix.
pub fn size(arg: &OsStr) -> Result<u64, Bad> {
    let bytes = arg.as_bytes();
    let start = bytes.iter().position(|&b| !space(b)).unwrap_or(bytes.len());
    let text = &bytes[start..];
    if text.first() == Some(&b'-') {
        return Err(Bad::Invalid);
    }
    let text = text.strip_prefix(b"+").unwrap_or(text);
    let (whole, mut rest) = unsigned_prefix(text).ok_or(Bad::Invalid)?;
    let mut fraction: Vec<u8> = Vec::new();
    if let Some(after) = rest.strip_prefix(b".") {
        let digits = after.iter().take_while(|b| b.is_ascii_digit()).count();
        fraction = after[..digits].to_vec();
        rest = &after[digits..];
    }
    if rest.is_empty() {
        if !fraction.is_empty() || text.ends_with(b".") {
            return Err(Bad::Invalid);
        }
        return u64::try_from(whole).map_err(|_| Bad::Range);
    }
    let power = b"KMGTPEZY"
        .iter()
        .position(|&u| u == rest[0].to_ascii_uppercase())
        .ok_or(Bad::Invalid)? as u32
        + 1;
    let base: u128 = match &rest[1..] {
        b"" => 1024,
        b"iB" | b"ib" => 1024,
        b"B" | b"b" => 1000,
        _ => return Err(Bad::Invalid),
    };
    let unit = base.checked_pow(power).ok_or(Bad::Range)?;
    let mut total = whole.checked_mul(unit).ok_or(Bad::Range)?;
    // The fraction of a unit, truncated to whole bytes. Digits past the
    // 30th cannot change a 64-bit result.
    let digits = &fraction[..fraction.len().min(30)];
    let numerator = digits
        .iter()
        .fold(0u128, |n, &d| n * 10 + u128::from(d - b'0'));
    let denominator = 10u128.pow(digits.len() as u32);
    let part = (numerator.checked_mul(unit).ok_or(Bad::Range)?) / denominator;
    total = total.checked_add(part).ok_or(Bad::Range)?;
    u64::try_from(total).map_err(|_| Bad::Range)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(s: &str) -> &OsStr {
        OsStr::new(s)
    }

    #[test]
    fn decimal_follows_strtol() {
        assert_eq!(int32(os(" +12")), Ok(12));
        assert_eq!(int32(os("-1")), Ok(-1));
        for bad in ["", " ", "1x", "0x10", "1e2", "--1", "1 "] {
            assert_eq!(int32(os(bad)), Err(Bad::Invalid), "{bad:?}");
        }
        assert_eq!(int32(os("99999999999")), Err(Bad::Range));
        assert_eq!(int32(os("2147483648")), Err(Bad::Range));
        assert_eq!(decimal(os("0"), 1, 10), Err(Bad::Range));
    }

    #[test]
    fn sizes_take_suffixes_and_fractions() {
        // pipesz(1) and the reference's answers in the pinned image.
        assert_eq!(size(os("4096")), Ok(4096));
        assert_eq!(size(os("1K")), Ok(1024));
        assert_eq!(size(os("1KiB")), Ok(1024));
        assert_eq!(size(os("1KB")), Ok(1000));
        assert_eq!(size(os("1kb")), Ok(1000));
        assert_eq!(size(os("1.5K")), Ok(1536));
        assert_eq!(size(os("1M")), Ok(1 << 20));
        assert_eq!(size(os("0x100")), Ok(256));
        assert_eq!(size(os("010")), Ok(8));
        assert_eq!(size(os("0")), Ok(0));
        for bad in ["", "abc", "-5", "1.5", "1Ki", "1Q", "1.", "K"] {
            assert_eq!(size(os(bad)), Err(Bad::Invalid), "{bad:?}");
        }
        assert_eq!(size(os("99999999999999999999")), Err(Bad::Range));
    }

    #[test]
    fn messages_quote_the_argument() {
        assert_eq!(
            message("invalid PID argument", os("abc"), Bad::Invalid),
            "invalid PID argument: 'abc'"
        );
        assert_eq!(
            message("invalid PID argument", os("99999999999"), Bad::Range),
            "invalid PID argument: '99999999999': Numerical result out of range"
        );
    }
}
