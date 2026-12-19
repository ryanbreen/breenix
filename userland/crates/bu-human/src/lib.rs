//! Display units for file utilities. Callers supply the environment and apply
//! explicit options last. The fixed locale has no thousands separator.
#![forbid(unsafe_code)]
pub use bu_fmt::{BlockSize, Scale};

/// Parse a --block-size operand. Preserve a bare unit as a display label.
/// Convert base-prefixed counts before handing unit arithmetic to bu-fmt.
pub fn parse(spec: &str) -> Option<BlockSize> {
    let spec = spec.strip_prefix('\'').unwrap_or(spec);
    if spec.is_empty() {
        return None;
    }
    if "human-readable".starts_with(spec) {
        return Some(BlockSize::Human(Scale::Iec));
    }
    if "si".starts_with(spec) {
        return Some(BlockSize::Human(Scale::Si));
    }
    let spec = spec.trim_start();
    if spec.starts_with('\'') {
        return None;
    }
    // GNU accepts lowercase m, g and t even after a count. Only the
    // prefix changes case, so mB and miB retain distinct scales and labels.
    let mut normalized;
    let spec = if let Some(index) = spec.find(['m', 'g', 't']) {
        normalized = spec.to_owned();
        normalized[index..=index].make_ascii_uppercase();
        normalized.as_str()
    } else {
        spec
    };
    let unsigned = spec.strip_prefix('+').unwrap_or(spec);
    if unsigned.starts_with('0') {
        let (digits, radix) = match unsigned
            .strip_prefix("0x")
            .or_else(|| unsigned.strip_prefix("0X"))
        {
            Some(hex) => (hex, 16),
            None => (unsigned, 8),
        };
        let end = digits
            .find(|c: char| !c.is_digit(radix))
            .unwrap_or(digits.len());
        let count = u128::from_str_radix(&digits[..end], radix).ok()?;
        if digits[end..].starts_with(|c: char| c.is_ascii_digit()) {
            return None;
        }
        return BlockSize::parse(&format!("{count}{}", &digits[end..]));
    }
    if unsigned.starts_with(|c: char| c.is_ascii_digit()) {
        return BlockSize::parse(unsigned);
    }
    BlockSize::parse(match spec {
        "KB" => "kB",
        "k" => "K",
        "kiB" => "KiB",
        other => other,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Display {
    Df,
    Du,
    LsBlocks,
    /// The byte count in a long listing.
    FileSize,
}

impl Display {
    /// The first defined variable wins, even if malformed. A malformed
    /// setting uses the default units instead of consulting lower priorities.
    pub fn resolve<'a>(self, get: impl Fn(&'static str) -> Option<&'a str>) -> BlockSize {
        let key = match self {
            Self::Df => "DF_BLOCK_SIZE",
            Self::Du => "DU_BLOCK_SIZE",
            Self::LsBlocks | Self::FileSize => "LS_BLOCK_SIZE",
        };
        let file = self == Self::FileSize;
        let setting = get(key).or_else(|| get("BLOCK_SIZE")).or_else(|| {
            if file {
                None
            } else {
                get("BLOCKSIZE")
            }
        });
        // Only an absent setting leaves the long listing in bytes.
        setting.and_then(parse).unwrap_or_else(|| {
            BlockSize::resolve(
                None,
                None,
                None,
                get("POSIXLY_CORRECT").is_some(),
                file && setting.is_none(),
            )
            .expect("built-in block size")
        })
    }
}
