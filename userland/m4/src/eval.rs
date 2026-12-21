//! Integer expressions from the GNU M4 manual, chapter 12.
type Result<T> = std::result::Result<T, &'static str>;
struct Parser<'a>(&'a [u8]);

pub fn evaluate(input: &[u8]) -> Result<i32> {
    let mut p = Parser(input);
    let value = p.expr(0, true, 0)?;
    if !p.0.is_empty() {
        return Err("bad expression in eval");
    }
    Ok(value)
}

impl Parser<'_> {
    fn expr(&mut self, min: u8, run: bool, depth: u8) -> Result<i32> {
        if depth > 96 {
            return Err("expression too deeply nested");
        }
        self.0 = self.0.trim_ascii_start();
        let Some((&first, rest)) = self.0.split_first() else {
            return Err("empty expression");
        };
        self.0 = rest;
        let mut n = match first {
            b'(' => {
                let v = self.expr(0, run, depth + 1)?;
                self.0 = self
                    .0
                    .strip_prefix(b")")
                    .ok_or("missing closing parenthesis")?;
                v
            }
            b'-' => self.expr(12, run, depth + 1)?.wrapping_neg(),
            b'+' => self.expr(12, run, depth + 1)?,
            b'~' => !self.expr(12, run, depth + 1)?,
            b'!' => i32::from(self.expr(12, run, depth + 1)? == 0),
            b'0'..=b'9' => {
                let mut v = i32::from(first - b'0');
                let mut base = 10;
                if first == b'0' {
                    base = 8;
                    if matches!(rest.first(), Some(b'x' | b'X')) {
                        base = 16;
                        self.0 = &rest[1..]
                    } else if matches!(rest.first(), Some(b'r' | b'R')) {
                        let pos = rest
                            .iter()
                            .position(|&c| c == b':')
                            .ok_or("missing radix")?;
                        base = std::str::from_utf8(&rest[1..pos])
                            .ok()
                            .and_then(|s| s.parse().ok())
                            .filter(|n| (2..=36).contains(n))
                            .ok_or("invalid radix")?;
                        self.0 = &rest[pos + 1..];
                    }
                }
                while let Some(c) = self.0.first().and_then(|&b| char::from(b).to_digit(base)) {
                    v = v.wrapping_mul(base as i32).wrapping_add(c as i32);
                    self.0 = &self.0[1..];
                }
                v
            }
            _ => return Err("bad expression in eval"),
        };
        loop {
            self.0 = self.0.trim_ascii_start();
            let Some(&(op, prec)) = [
                ("||", 1),
                ("&&", 2),
                ("==", 6),
                ("!=", 6),
                ("<<", 8),
                (">>", 8),
                ("<=", 7),
                (">=", 7),
                ("**", 11),
                ("|", 3),
                ("^", 4),
                ("&", 5),
                ("=", 6),
                ("<", 7),
                (">", 7),
                ("+", 9),
                ("-", 9),
                ("*", 10),
                ("/", 10),
                ("%", 10),
            ]
            .iter()
            .find(|(op, _)| self.0.starts_with(op.as_bytes())) else {
                break;
            };
            if prec < min {
                break;
            }
            self.0 = &self.0[op.len()..];
            let active = run && !(op == "&&" && n == 0 || op == "||" && n != 0);
            let r = self.expr(prec + u8::from(op != "**"), active, depth + 1)?;
            if !run {
                continue;
            }
            n = match op {
                "||" => i32::from(n != 0 || r != 0),
                "&&" => i32::from(n != 0 && r != 0),
                "==" | "=" => i32::from(n == r),
                "!=" => i32::from(n != r),
                ">" => i32::from(n > r),
                "<" => i32::from(n < r),
                ">=" => i32::from(n >= r),
                "<=" => i32::from(n <= r),
                "|" => n | r,
                "^" => n ^ r,
                "&" => n & r,
                "<<" => n.wrapping_shl(r as u32),
                ">>" => n.wrapping_shr(r as u32),
                "+" => n.wrapping_add(r),
                "-" => n.wrapping_sub(r),
                "*" => n.wrapping_mul(r),
                "/" | "%" if r == 0 => return Err("divide by zero in eval"),
                "/" => n.wrapping_div(r),
                "%" => n.wrapping_rem(r),
                "**" if r >= 0 => n.wrapping_pow(r as u32),
                _ => return Err("negative exponent in eval"),
            };
        }
        Ok(n)
    }
}

pub fn number(n: i32, base: i32, width: i32) -> Result<Vec<u8>> {
    if !(2..=36).contains(&base) || width > 1_000_000 {
        return Err("invalid radix or width");
    }
    let mut value = n.unsigned_abs();
    let mut v = Vec::new();
    loop {
        v.push(b"0123456789abcdefghijklmnopqrstuvwxyz"[(value % base as u32) as usize]);
        value /= base as u32;
        if value == 0 {
            break;
        }
    }
    v.resize(v.len().max(width.max(0) as usize), b'0');
    if n < 0 {
        v.push(b'-')
    }
    v.reverse();
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn precedence_and_short_circuit() {
        assert_eq!(evaluate(b"0 || 7 == (1+2*3) || 1 / 0"), Ok(1));
        assert_eq!(evaluate(b"2 ** 3 ** 2"), Ok(512));
        assert!(evaluate(b"1 % 0").is_err());
    }
}
