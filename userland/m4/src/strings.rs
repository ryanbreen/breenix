use super::{arg, int, Bytes};
use bu_regex::{Options, Regex};

pub fn translit(input: &[u8], from: &[u8], to: &[u8]) -> Bytes {
    fn ranges(mut bytes: &[u8]) -> Bytes {
        let mut result = Vec::new();
        while !bytes.is_empty() {
            if let [start, b'-', stop, rest @ ..] = bytes {
                if start > stop {
                    result.extend((*stop..=*start).rev())
                } else {
                    result.extend(*start..=*stop)
                }
                bytes = rest;
            } else {
                result.push(bytes[0]);
                bytes = &bytes[1..];
            }
        }
        result
    }
    let mut table: [Option<u8>; 256] = std::array::from_fn(|n| Some(n as u8));
    let to = ranges(to);
    for (idx, &from) in ranges(from).iter().enumerate().rev() {
        table[from as usize] = to.get(idx).copied();
    }
    input.iter().filter_map(|&n| table[n as usize]).collect()
}

// Empty matches advance by one character or one invalid byte.
pub fn step(bytes: &[u8]) -> usize {
    let head = &bytes[..bytes.len().min(4)];
    let valid = std::str::from_utf8(head)
        .unwrap_or_else(|e| std::str::from_utf8(&head[..e.valid_up_to()]).unwrap());
    valid.chars().next().map_or(1, char::len_utf8)
}

pub fn regex(
    global: bool,
    text: &[u8],
    pat: &[u8],
    replacement: Option<&Bytes>,
) -> Result<Bytes, String> {
    let re = Regex::new_bytes(
        &bu_regex::emacs(pat),
        Options {
            extended: false,
            ..Options::default()
        },
    )
    .map_err(|e| e.to_string())?;
    let mut result = Vec::new();
    let mut pos = 0;
    while let Some(groups) = re.captures_at_bytes(text, pos).map_err(|e| e.to_string())? {
        let hit = groups[0].as_ref().unwrap();
        if !global && replacement.is_none() {
            return Ok(super::decimal(hit.start));
        }
        if global {
            result.extend(&text[pos..hit.start]);
        }
        let mut tpl = replacement.into_iter().flatten().copied();
        while let Some(c) = tpl.next() {
            if c != b'\\' {
                result.push(c);
                continue;
            }
            let n = match tpl.next() {
                Some(b'&') => 0,
                Some(d @ b'1'..=b'9') => (d - b'0') as usize,
                Some(b) => {
                    result.push(b);
                    continue;
                }
                None => break,
            };
            if let Some(Some(span)) = groups.get(n) {
                result.extend(&text[span.clone()]);
            }
        }
        if !global {
            return Ok(result);
        }
        pos = hit.end;
        if hit.is_empty() {
            if pos == text.len() {
                break;
            }
            let step = step(&text[pos..]);
            result.extend(&text[pos..pos + step]);
            pos += step;
        }
    }
    if global {
        result.extend(&text[pos..]);
    } else if replacement.is_none() {
        result.extend(b"-1");
    }
    Ok(result)
}

pub fn format(mut fmt: &[u8], args: &[Bytes]) -> Result<Bytes, &'static str> {
    let mut out = Vec::new();
    let mut i = 0;
    while let Some((&c, rest)) = fmt.split_first() {
        fmt = rest;
        if c != b'%' {
            out.push(c);
            continue;
        }
        if let Some(rest) = fmt.strip_prefix(b"%") {
            out.push(b'%');
            fmt = rest;
            continue;
        }
        let left = fmt.starts_with(b"-");
        if left {
            fmt = &fmt[1..];
        }
        let pad = if fmt.starts_with(b"0") && !left {
            b'0'
        } else {
            b' '
        };
        let mut size = || {
            if fmt.starts_with(b"*") {
                fmt = &fmt[1..];
                i += 1;
                return int(arg(args, i - 1)).unsigned_abs() as usize;
            }
            let k = fmt.iter().take_while(|b| b.is_ascii_digit()).count();
            let n = int(&fmt[..k]);
            fmt = &fmt[k..];
            n as usize
        };
        let width = size();
        if width > 1_000_000 {
            return Err("excessive format width");
        }
        let precision = if fmt.starts_with(b".") {
            fmt = &fmt[1..];
            let k = fmt.iter().take_while(|b| b.is_ascii_digit()).count();
            let n = int(&fmt[..k]);
            fmt = &fmt[k..];
            n as usize
        } else {
            usize::MAX
        };
        let Some((&kind, rest)) = fmt.split_first() else {
            return Err("incomplete conversion");
        };
        fmt = rest;
        let value = arg(args, i);
        i += 1;
        let n = int(value);
        let data = match kind {
            b's' => value[..precision.min(value.len())].to_vec(),
            b'c' => vec![n as u8],
            b'd' | b'i' => super::decimal(n),
            b'u' => super::decimal(n as u32),
            b'x' => format!("{n:x}").into_bytes(),
            b'X' => format!("{n:X}").into_bytes(),
            b'o' => format!("{n:o}").into_bytes(),
            _ => return Err("unsupported format conversion"),
        };
        let fill = width.saturating_sub(data.len());
        if !left {
            out.resize(out.len() + fill, pad);
        }
        out.extend(data);
        if left {
            out.resize(out.len() + fill, pad);
        }
    }
    Ok(out)
}
