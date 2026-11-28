//! Validate and format a runner measurement.
use std::fmt::Write;

/// Whether `text` is a record word: lowercase words of a-z and 0-9 joined by '-'.
pub(super) fn is_word(text: &str) -> bool {
    !text.is_empty()
        && text.split('-').all(|w| {
            !w.is_empty()
                && w.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

pub(super) fn format_value(
    name: &str,
    number: i64,
    unit: &str,
    expect: Option<(i64, i64)>,
) -> Option<String> {
    if !is_word(name) || !unit.bytes().all(|b| b.is_ascii_lowercase()) {
        return None;
    }
    let mut rest = std::format!("{name}={number}{unit}");
    if let Some((low, high)) = expect {
        let _ = write!(rest, " expect={low}..{high}{unit}");
    }
    Some(rest)
}
