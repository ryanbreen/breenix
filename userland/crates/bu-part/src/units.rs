//! Byte counts as the block tools take and print them. fstrim(8) and
//! blkdiscard(8) document the suffixes: KiB (1024), MiB, and so on to YiB,
//! with the "iB" optional, and KB (1000), MB, and so on to YB. Sizes print in
//! powers of 1024 with one decimal and the unit's first letter (partx(8),
//! --bytes); the rounding was observed from partx and fstrim in the pinned
//! capture image (1048064 bytes is "1023.5K", 51199488 is "48.8M").

/// Parse a byte count with an optional suffix. A fraction needs a suffix.
pub fn parse(text: &str) -> Option<u64> {
    let digits = text
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(text.len());
    let (number, suffix) = text.split_at(digits);
    let (whole, part) = number.split_once('.').unwrap_or((number, ""));
    if whole.is_empty() {
        return None;
    }
    let scale: u128 = if suffix.is_empty() {
        1
    } else {
        let mut chars = suffix.chars();
        let power = "KMGTPEZY".find(chars.next()?.to_ascii_uppercase())? as u32 + 1;
        let base: u128 = match chars.as_str() {
            "" | "iB" => 1024,
            "B" => 1000,
            _ => return None,
        };
        base.checked_pow(power)?
    };
    let mut value = whole.parse::<u128>().ok()?.checked_mul(scale)?;
    if !part.is_empty() {
        if suffix.is_empty() || !part.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let divisor = 10u128.checked_pow(part.len() as u32)?;
        value = value.checked_add(part.parse::<u128>().ok()?.checked_mul(scale)? / divisor)?;
    }
    u64::try_from(value).ok()
}

/// The value scaled to the largest unit below it, with one decimal that is
/// dropped when it is 0, and the unit's index (0 for bytes, 1 for K, ...).
fn scaled(bytes: u64) -> (String, usize) {
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < 6 {
        value /= 1024.0;
        unit += 1;
    }
    let text = format!("{value:.1}");
    (text.trim_end_matches(".0").to_owned(), unit)
}

/// partx's SIZE column: "512K", "1.5M", "100B".
pub fn short(bytes: u64) -> String {
    let (number, unit) = scaled(bytes);
    format!("{number}{}", ["B", "K", "M", "G", "T", "P", "E"][unit])
}

/// fstrim's verbose amount: "54.2 MiB", "0 B".
pub fn long(bytes: u64) -> String {
    let (number, unit) = scaled(bytes);
    format!(
        "{number} {}",
        ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"][unit]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suffixes_follow_the_manual() {
        assert_eq!(parse("4096"), Some(4096));
        assert_eq!(parse("1K"), Some(1024));
        assert_eq!(parse("1KiB"), Some(1024));
        assert_eq!(parse("1KB"), Some(1000));
        assert_eq!(parse("1.5M"), Some(1572864));
        assert_eq!(parse("2g"), Some(2 << 30));
        assert_eq!(parse("1x"), None);
        assert_eq!(parse("-1"), None);
        assert_eq!(parse("1.5"), None);
        assert_eq!(parse(""), None);
        assert_eq!(parse("99999999999Y"), None);
    }

    #[test]
    fn sizes_round_as_the_reference_prints_them() {
        assert_eq!(short(1048576), "1M");
        assert_eq!(short(524288), "512K");
        assert_eq!(short(1048064), "1023.5K");
        assert_eq!(short(51199488), "48.8M");
        assert_eq!(short(1587200), "1.5M");
        assert_eq!(long(56810496), "54.2 MiB");
        assert_eq!(long(0), "0 B");
    }
}
