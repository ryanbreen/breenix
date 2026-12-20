//! Coreutils block counts, human sizes and individual numeric printf fields.
//! The fixed locale has no grouping separator.
#![forbid(unsafe_code)]
pub mod escape;
pub mod tabs;

/// Parse the hexadecimal floating-point prefix shared by printf and sleep.
/// Consume hex digits before considering units: the d in 0x1d is a digit.
pub fn hex_prefix(text: &str) -> Option<(f64, usize)> {
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    let mut rest = unsigned
        .strip_prefix("0x")
        .or_else(|| unsigned.strip_prefix("0X"))?;
    let mut fraction = false;
    let mut any = false;
    let mut mantissa = 0u64;
    let mut power = 0i32;
    while let Some(&byte) = rest.as_bytes().first() {
        if byte == b'.' && !fraction {
            fraction = true;
        } else if let Some(digit) = char::from(byte).to_digit(16) {
            any = true;
            if mantissa <= u64::MAX >> 4 {
                mantissa = (mantissa << 4) | u64::from(digit);
            } else {
                power += 4;
            }
            if fraction {
                power -= 4;
            }
        } else {
            break;
        }
        rest = &rest[1..];
    }
    if !any {
        return None;
    }
    if let Some(exponent) = rest.strip_prefix(['p', 'P']) {
        let digits = exponent.strip_prefix(['+', '-']).unwrap_or(exponent);
        let tail = digits.trim_start_matches(|c: char| c.is_ascii_digit());
        if tail.len() != digits.len() {
            let number = &exponent[..exponent.len() - tail.len()];
            power = power.saturating_add(number.parse().unwrap_or(if number.starts_with('-') {
                i32::MIN
            } else {
                i32::MAX
            }));
            rest = tail;
        }
    }
    let mut value = mantissa as f64;
    if mantissa != 0 {
        // Scale in two steps so a small exponent can yield a subnormal.
        let first = power.clamp(-1022, 1023);
        value *= 2f64.powi(first);
        value *= 2f64.powi((power - first).clamp(-1022, 1023));
    }
    Some((
        if text.starts_with('-') { -value } else { value },
        text.len() - rest.len(),
    ))
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Scale {
    Si,
    Iec,
    IecI,
}
const PREFIXES: &[u8] = b"KMGTPEZYRQ";

impl Scale {
    /// Round positive sizes upwards. Keep one decimal below ten scaled units.
    /// The largest supported prefix is Q; never multiply the byte count by ten.
    pub fn format(self, bytes: u128) -> String {
        let base: u128 = if self == Self::Si { 1000 } else { 1024 };
        if bytes < base {
            return bytes.to_string();
        }
        let mut unit = base;
        let mut power = 1;
        while power < PREFIXES.len() && bytes.div_ceil(unit) >= base {
            unit *= base;
            power += 1;
        }
        let suffix = if self == Self::Si && power == 1 {
            'k'
        } else {
            PREFIXES[power - 1] as char
        };
        let i = if self == Self::IecI { "i" } else { "" };
        let whole = bytes / unit;
        let tenths = ((bytes % unit) * 10).div_ceil(unit);
        if whole < 10 && whole * 10 + tenths < 100 {
            let scaled = whole * 10 + tenths;
            format!("{}.{}{suffix}{i}", scaled / 10, scaled % 10)
        } else {
            format!("{}{suffix}{i}", bytes.div_ceil(unit))
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BlockSize {
    Human(Scale),
    Fixed(std::num::NonZeroU128, String),
}
impl BlockSize {
    pub fn parse(spec: &str) -> Option<Self> {
        let spec = spec.strip_prefix('\'').unwrap_or(spec);
        match spec {
            "human-readable" => return Some(Self::Human(Scale::Iec)),
            "si" => return Some(Self::Human(Scale::Si)),
            _ => (),
        }
        let digits = spec
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(spec.len());
        let (n, suffix) = spec.split_at(digits);
        let count = if n.is_empty() {
            1
        } else {
            n.parse::<u128>().ok()?
        };
        let factor = match suffix {
            "" if digits > 0 => 1,
            "b" => 512,
            "B" => 1,
            _ => {
                let (&first, rest) = suffix.as_bytes().split_first()?;
                let first = if first == b'k' { b'K' } else { first };
                let power = PREFIXES.iter().position(|&p| p == first)? + 1;
                let base: u128 = match rest {
                    b"" | b"iB" => 1024,
                    b"B" => 1000,
                    _ => return None,
                };
                base.pow(power as u32)
            }
        };
        let size = std::num::NonZeroU128::new(count.checked_mul(factor)?)?;
        let label = if digits == 0 {
            suffix.to_owned()
        } else {
            String::new()
        };
        Some(Self::Fixed(size, label))
    }
    /// Pass the command-specific value first, then BLOCK_SIZE and BLOCKSIZE.
    /// BLOCKSIZE and POSIXLY_CORRECT affect block counts only.
    pub fn resolve(
        command: Option<&str>,
        block_size: Option<&str>,
        blocksize: Option<&str>,
        posix: bool,
        file_size: bool,
    ) -> Option<Self> {
        let fallback = if file_size {
            "1"
        } else if posix {
            "512"
        } else {
            "1024"
        };
        Self::parse(
            command
                .or(block_size)
                .or(if file_size { None } else { blocksize })
                .unwrap_or(fallback),
        )
    }
    pub fn format(&self, bytes: u128) -> String {
        match self {
            Self::Human(scale) => scale.format(bytes),
            Self::Fixed(unit, label) => format!("{}{label}", bytes.div_ceil(unit.get())),
        }
    }
}

fn exponent(value: f64, precision: usize, alternate: bool) -> (String, i32) {
    let raw = format!("{value:.precision$e}");
    let (mantissa, exp) = raw.split_once('e').unwrap();
    let dot = if alternate && precision == 0 { "." } else { "" };
    (format!("{mantissa}{dot}"), exp.parse().unwrap())
}

fn float(value: f64, kind: char, precision: usize, alternate: bool) -> String {
    if !value.is_finite() {
        return value.to_string().to_ascii_lowercase();
    }
    let general = kind == 'g';
    let precision = if general { precision.max(1) } else { precision };
    let (mantissa, exp) = exponent(value, precision - usize::from(general), alternate);
    let scientific = kind == 'e' || (general && (exp < -4 || exp >= precision as i32));
    let mut text = if scientific {
        mantissa
    } else {
        let places = if general {
            (precision as i32 - exp - 1) as usize
        } else {
            precision
        };
        let mut fixed = format!("{value:.places$}");
        if places == 0 && alternate {
            fixed.push('.');
        }
        fixed
    };
    if general && !alternate && text.contains('.') {
        text.truncate(text.trim_end_matches('0').trim_end_matches('.').len());
    }
    if scientific {
        text.push_str(&format!("e{exp:+03}"));
    }
    text
}

// A binary64 fraction has exactly thirteen hexadecimal digits. Round the
// significand before splitting off its leading digit, keeping ties even.
fn hex_float(value: f64, precision: Option<usize>, alternate: bool) -> String {
    let bits = value.to_bits();
    let biased = (bits >> 52) as i32;
    let exponent = if value == 0.0 {
        0
    } else {
        biased.max(1) - 1023
    };
    let significand = (bits & ((1 << 52) - 1)) | (u64::from(biased != 0) << 52);
    let places = precision.unwrap_or(13);
    let keep = places.min(13);
    let unit = 1u64 << (4 * (13 - keep));
    let high = significand / unit;
    let twice = (significand % unit) * 2;
    let rounded = high + u64::from(twice > unit || (twice == unit && high % 2 != 0));
    let mut digits = format!("{rounded:0width$x}", width = keep + 1);
    let leading = digits.remove(0);
    if precision.is_none() {
        digits.truncate(digits.trim_end_matches('0').len());
    } else {
        digits.push_str(&"0".repeat(places - keep));
    }
    let dot = if alternate || !digits.is_empty() {
        "."
    } else {
        ""
    };
    format!("{leading}{dot}{digits}p{exponent:+}")
}

fn integer(input: &str, signed: bool) -> Option<(bool, u64)> {
    let negative = input.starts_with('-');
    let text = input.strip_prefix(['+', '-']).unwrap_or(input);
    let (radix, digits) =
        if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
            (16, hex)
        } else if text.starts_with('0') {
            (8, text)
        } else {
            (10, text)
        };
    if digits.starts_with(['+', '-']) {
        return None;
    }
    let n = u64::from_str_radix(digits, radix).ok()?;
    if signed && n > i64::MAX as u64 + u64::from(negative) {
        return None;
    }
    if !signed && negative {
        Some((false, n.wrapping_neg()))
    } else {
        Some((negative && n != 0, n))
    }
}

/// Format one numeric conversion with literal flags, width and precision.
/// Accepts decimal floats and decimal, hex or octal integers. Dynamic widths are resolved by the caller.
/// Bound allocation for untrusted field sizes.
pub fn number(spec: &str, input: &str) -> Option<String> {
    let rest = spec.strip_prefix('%')?;
    let body = rest.trim_start_matches(['#', '0', '-', '+', ' ', '\'']);
    let flags = &rest[..rest.len() - body.len()];
    let kind = body.chars().next_back()?;
    let layout = body.strip_suffix(kind)?;
    let (width, prec) = layout
        .split_once('.')
        .map_or((layout, None), |(w, p)| (w, Some(p)));
    let count = |s: &str| {
        if s.is_empty() {
            Some(0usize)
        } else {
            s.parse::<usize>().ok().filter(|&n| n <= 1_000_000)
        }
    };
    let width = count(width)?;
    let precision = match prec {
        Some(s) => Some(count(s)?),
        None => None,
    };
    let alt = flags.contains('#');
    let mut prefix = "";
    let negative;
    let signed = matches!(kind, 'd' | 'i');
    let floating = matches!(kind, 'f' | 'F' | 'g' | 'G' | 'e' | 'E' | 'a' | 'A');
    let mut zero = flags.contains('0') && !flags.contains('-');
    let mut digits = if floating {
        let value = input.parse::<f64>().ok()?;
        negative = value.is_sign_negative();
        zero &= value.is_finite();
        if matches!(kind, 'f' | 'F') && input.parse::<i128>().is_ok() {
            let mut text = input
                .trim_start_matches(['+', '-'])
                .trim_start_matches('0')
                .to_owned();
            if text.is_empty() {
                text.push('0');
            }
            let places = precision.unwrap_or(6);
            if places != 0 || alt {
                text.push('.');
                text.extend(std::iter::repeat_n('0', places));
            }
            text
        } else if matches!(kind, 'a' | 'A') && value.is_finite() {
            prefix = "0x";
            hex_float(value.abs(), precision, alt)
        } else {
            float(
                value.abs(),
                kind.to_ascii_lowercase(),
                precision.unwrap_or(6),
                alt,
            )
        }
    } else {
        zero &= precision.is_none();
        let n;
        (negative, n) = integer(input, signed)?;
        let mut raw = match kind {
            'd' | 'i' | 'u' => n.to_string(),
            'x' | 'X' => {
                if alt && n != 0 {
                    prefix = "0x";
                }
                format!("{n:x}")
            }
            'o' => format!("{n:o}"),
            _ => return None,
        };
        if n == 0 && precision == Some(0) {
            raw.clear();
        }
        let min = precision.unwrap_or(0);
        if raw.len() < min {
            raw = format!("{raw:0>min$}");
        }
        if kind == 'o' && alt && !raw.starts_with('0') {
            prefix = "0";
        }
        raw
    };
    let sign = if signed || floating {
        if negative {
            "-"
        } else if flags.contains('+') {
            "+"
        } else if flags.contains(' ') {
            " "
        } else {
            ""
        }
    } else {
        ""
    };
    let pad = width.saturating_sub(sign.len() + prefix.len() + digits.len());
    if zero {
        digits.insert_str(0, &"0".repeat(pad));
    }
    digits.insert_str(0, prefix);
    digits.insert_str(0, sign);
    if kind.is_ascii_uppercase() {
        digits.make_ascii_uppercase();
    }
    if !zero {
        if flags.contains('-') {
            digits.push_str(&" ".repeat(pad));
        } else {
            digits.insert_str(0, &" ".repeat(pad));
        }
    }
    Some(digits)
}
