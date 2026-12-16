//! Numeric terminfo expressions used by color and cursor addressing.
//! Inactive branches are parsed without evaluating their stack operations.
pub fn expand(template: &[u8], mut args: [i32; 2]) -> Option<Vec<u8>> {
    let mut input = template.iter().copied();
    let mut output = Vec::new();
    let mut stack: Vec<i32> = Vec::new();
    let mut branches = Vec::new();
    let mut active = true;
    while let Some(byte) = input.next() {
        if byte != b'%' {
            if active {
                output.push(byte)
            }
            continue;
        }
        match input.next()? {
            b'?' => branches.push((active, false)),
            b't' => {
                let (_, taken) = branches.last_mut()?;
                if active {
                    active = stack.pop()? != 0;
                    *taken |= active
                }
            }
            b'e' => {
                let (parent, taken) = *branches.last()?;
                active = parent && !taken
            }
            b';' => active = branches.pop()?.0,
            b'{' => {
                let mut n = 0i32;
                loop {
                    let c = input.next()?;
                    if c == b'}' {
                        break;
                    }
                    if !c.is_ascii_digit() {
                        return None;
                    }
                    n = n.checked_mul(10)?.checked_add(i32::from(c - b'0'))?;
                }
                if active {
                    stack.push(n)
                }
            }
            b'\'' => {
                let byte = input.next()?;
                if input.next()? != b'\'' {
                    return None;
                }
                if active {
                    stack.push(i32::from(byte));
                }
            }
            start @ (b'0'..=b'9' | b':') => {
                let mut spec = vec![start];
                let code = loop {
                    let c = input.next()?;
                    if !c.is_ascii_digit() && c != b'.' {
                        break c;
                    }
                    spec.push(c);
                };
                if code != b'd' {
                    return None;
                }
                if active {
                    let spec = std::str::from_utf8(&spec).ok()?.trim_start_matches(':');
                    let (width, precision) = spec.split_once('.').unwrap_or((spec, "0"));
                    let zero = width.starts_with('0');
                    let width = if width.is_empty() {
                        0
                    } else {
                        width.parse::<usize>().ok()?
                    };
                    let precision = precision.parse::<usize>().ok()?;
                    if width.max(precision) > 4096 {
                        return None;
                    }
                    let n = stack.pop()?;
                    let digits = format!("{n:0precision$}");
                    let field = if zero {
                        format!("{n:0width$}", width = width.max(precision))
                    } else {
                        format!("{digits:>width$}")
                    };
                    output.extend(field.bytes());
                }
            }
            b'p' => {
                let i = input.next()?.checked_sub(b'1')?;
                if active {
                    stack.push(*args.get(i as usize)?)
                }
            }
            _ if !active => (),
            b'%' => output.push(b'%'),
            b'i' => {
                for v in &mut args {
                    *v = v.checked_add(1)?
                }
            }
            b'd' => output.extend(stack.pop()?.to_string().bytes()),
            b'c' => output.push(stack.pop()? as u8),
            op => {
                let b = stack.pop()?;
                let a = stack.pop()?;
                stack.push(match op {
                    b'<' => i32::from(a < b),
                    b'>' => i32::from(a > b),
                    b'=' => i32::from(a == b),
                    b'+' => a.checked_add(b)?,
                    b'-' => a.checked_sub(b)?,
                    b'*' => a.checked_mul(b)?,
                    b'/' => a.checked_div(b)?,
                    b'm' => a.checked_rem(b)?,
                    b'&' => a & b,
                    b'|' => a | b,
                    b'^' => a ^ b,
                    _ => return None,
                })
            }
        }
    }
    branches.is_empty().then_some(output)
}

#[test]
fn character_and_padded_decimal() {
    assert_eq!(expand(b"%'A'%02d", [0, 0]), Some(b"65".to_vec()));
}
