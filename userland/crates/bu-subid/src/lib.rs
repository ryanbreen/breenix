//! Subordinate IDs, subuid(5) and subgid(5), for getsubids(1), and the maps
//! that newuidmap(1) and newgidmap(1) grant from them.
//!
//! Each line of those files is `OWNER:START:COUNT`, where the owner is a
//! login name or a numeric user ID. Lines that do not parse are skipped.
#![forbid(unsafe_code)]
pub mod map;

/// A whole field read as strtoul(3) reads one in base 0: leading white
/// space, an optional plus sign, then `0x` for hexadecimal, a leading `0`
/// for octal, or decimal digits, up to the end of the field. A minus sign
/// or a value past 64 bits does not parse.
pub fn number(field: &[u8]) -> Option<u64> {
    let field = field.trim_ascii_start();
    let field = field.strip_prefix(b"+").unwrap_or(field);
    let (radix, digits) = match field {
        [b'0', b'x' | b'X', rest @ ..] if rest.first().is_some_and(u8::is_ascii_hexdigit) => (16, rest),
        [b'0', rest @ ..] if !rest.is_empty() => (8, rest),
        _ => (10, field),
    };
    if digits.is_empty() {
        return None;
    }
    digits.iter().try_fold(0u64, |value, &b| {
        let digit = (b as char).to_digit(radix)?;
        value.checked_mul(u64::from(radix))?.checked_add(u64::from(digit))
    })
}

/// The ranges in `text`, first ID and count, whose owner is one of `owners`.
pub fn ranges(text: &[u8], owners: &[&[u8]]) -> Vec<(u64, u64)> {
    text.split(|&b| b == b'\n')
        .filter_map(|line| {
            let mut fields = line.split(|&b| b == b':');
            let owner = fields.next()?;
            let (start, count) = (fields.next()?, fields.next()?);
            owners.contains(&owner).then_some((number(start)?, number(count)?))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_read_like_strtoul() {
        for (field, value) in [("0x10", Some(16)), ("010", Some(8)), (" 7", Some(7)), ("+11", Some(11)), ("0", Some(0))] {
            assert_eq!(number(field.as_bytes()), value, "{field}");
        }
        for field in ["", "5x", "-1", "9 ", "08", "18446744073709551616"] {
            assert_eq!(number(field.as_bytes()), None, "{field}");
        }
    }
}
