const INVALID: &str = "invalid mode";
const SPECIAL: &str = "mode must specify only file permission bits";

// For an explicit mode, start at a=rw. The mask restricts symbolic
// operations without a class. It must not be applied again at creation.
pub fn permissions(text: &str, mask: u32) -> Result<u32, &'static str> {
    let digits = text.strip_prefix(['+', '-', '=']).unwrap_or(text);
    if digits.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        let bits = u32::from_str_radix(digits, 8).map_err(|_| INVALID)?;
        if bits > 0o7777 {
            return Err(INVALID);
        }
        let value = match text.as_bytes()[0] {
            b'+' => 0o666 | bits,
            b'-' => 0o666 & !bits,
            _ => bits,
        };
        return match value {
            0..=0o777 => Ok(value),
            0o1000..=0o7777 => Err(SPECIAL),
            _ => Err(INVALID),
        };
    }
    let mut mode = 0o666;
    for clause in text.split(',') {
        let mut chars = clause.chars().peekable();
        let mut classes = 0;
        while let Some(&ch) = chars.peek() {
            classes |= match ch {
                'u' => 0o4700,
                'g' => 0o2070,
                'o' => 0o1007,
                'a' => 0o7777,
                _ => break,
            };
            chars.next();
        }
        if chars.peek().is_none() {
            return Err(INVALID);
        }
        while let Some(op) = chars.next() {
            let mut bits = 0;
            let mut copied = false;
            let mut seen = false;
            while let Some(&ch) = chars.peek() {
                if matches!(ch, '+' | '-' | '=') {
                    break;
                }
                if copied {
                    return Err(INVALID);
                }
                bits |= match ch {
                    'r' => 0o444,
                    'w' => 0o222,
                    'x' => 0o111,
                    'X' if mode & 0o111 != 0 => 0o111,
                    'X' => 0,
                    's' => 0o6000,
                    't' => 0o1000,
                    'u' | 'g' | 'o' if !seen => {
                        copied = true;
                        let shift = match ch {
                            'u' => 6,
                            'g' => 3,
                            _ => 0,
                        };
                        ((mode >> shift) & 7) * 0o111
                    }
                    _ => return Err(INVALID),
                };
                seen = true;
                chars.next();
            }
            bits &= if classes == 0 { !mask } else { classes };
            match op {
                '+' => mode |= bits,
                '-' => mode &= !bits,
                '=' => {
                    mode = if classes == 0 {
                        bits
                    } else {
                        (mode & !classes) | bits
                    }
                }
                _ => return Err(INVALID),
            }
        }
    }
    if mode > 0o777 {
        Err(SPECIAL)
    } else {
        Ok(mode)
    }
}

#[cfg(test)]
mod tests {
    use super::permissions;

    #[test]
    fn explicit_permissions_and_omitted_classes() {
        assert_eq!(permissions("0666", 0o077), Ok(0o666));
        assert_eq!(permissions("u=rw,g=u,o=", 0o077), Ok(0o660));
        assert_eq!(permissions("a=,+rw", 0o027), Ok(0o640));
        assert_eq!(permissions("a+X,u+x,g+X", 0), Ok(0o776));
        assert!(permissions("u=rw,", 0).is_err());
        assert!(permissions("1777", 0).is_err());
    }
}
