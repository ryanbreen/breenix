use super::*;
fn fields(s: &[u8], sep: u8) -> Vec<&[u8]> {
    let mut slash = false;
    s.split(|&c| {
        let split = !slash && c == sep;
        slash = !slash && c == b'\\';
        split
    })
    .map(<[u8]>::trim_ascii)
    .collect()
}
fn unescape(s: &[u8]) -> Vec<u8> {
    let mut v = vec![];
    let mut i = 0;
    while i < s.len() {
        let c = s[i];
        i += 1;
        if i == s.len() {
            v.push(c);
            break;
        }
        match c {
            b'^' => {
                v.push(if s[i] == b'?' { 127 } else { s[i] & 31 });
                i += 1;
            }
            b'\\' => {
                let x = s[i];
                i += 1;
                v.push(match x {
                    b'E' | b'e' => 27,
                    b'n' | b'l' => 10,
                    b'r' => 13,
                    b't' => 9,
                    b'b' => 8,
                    b'f' => 12,
                    b's' => 32,
                    b'a' => 7,
                    b'0'..=b'7' => {
                        let mut n = x - 48;
                        for _ in 0..2 {
                            if !matches!(s.get(i), Some(b'0'..=b'7')) {
                                break;
                            }
                            n = n.wrapping_mul(8) + (s[i] - 48);
                            i += 1;
                        }
                        if n == 0 {
                            128
                        } else {
                            n
                        }
                    }
                    _ => x,
                });
            }
            _ => v.push(c),
        }
    }
    v
}
pub(super) fn escape(v: &[u8], tc: bool) -> Vec<u8> {
    let mut out = Vec::new();
    for (i, &c) in v.iter().enumerate() {
        match c {
            27 => out.extend(b"\\E"),
            10 => out.extend(b"\\n"),
            13 => out.extend(b"\\r"),
            0..=31 if v.len() > 2 && !v.get(i + 1).is_some_and(u8::is_ascii_digit) => {
                out.extend(format!("\\{c:03o}").as_bytes())
            }
            128..=255 => out.extend(format!("\\{c:03o}").as_bytes()),
            0..=31 => out.extend([b'^', c + 64]),
            127 => out.extend(b"^?"),
            b'\\' | b'^' | b',' if !tc || c != b',' => out.extend([b'\\', c]),
            b':' if tc => out.extend(b"\\072"),
            _ => out.push(c),
        }
    }
    out
}
// A termcap delay precedes the sequence. Terminfo puts it after the
// affected bytes and permits a mandatory padding suffix.
fn delay(s: &[u8]) -> usize {
    let mut i = s.iter().take_while(|c| c.is_ascii_digit()).count();
    if i == 0 {
        return 0;
    }
    if s.get(i) == Some(&b'.') && s.get(i + 1).is_some_and(u8::is_ascii_digit) {
        i += 2
    }
    i + usize::from(s.get(i) == Some(&b'*'))
}
pub fn unpadded(s: &[u8]) -> Vec<u8> {
    split_padding(s).1
}
fn split_padding(mut s: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let mut prefix = vec![];
    let mut text = vec![];
    while let Some(i) = s.windows(2).position(|w| w == b"$<") {
        text.extend(&s[..i]);
        s = &s[i + 2..];
        let n = delay(s);
        let end = n + usize::from(s.get(n) == Some(&b'/'));
        if n > 0 && s.get(end) == Some(&b'>') {
            prefix.extend(&s[..n]);
            s = &s[end + 1..];
        } else {
            text.extend(b"$<")
        }
    }
    text.extend(s);
    (prefix, text)
}
// Translate sequential termcap parameters to terminfo's numbered stack.
fn parameters(v: &[u8], tc: bool) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0;
    let mut n = 1;
    while i < v.len() {
        if v[i] != b'%' || i + 1 == v.len() {
            out.push(v[i]);
            i += 1;
            continue;
        }
        let op = v[i + 1];
        i += 2;
        if tc && op == b'p' && v.get(i).is_some_and(u8::is_ascii_digit) {
            if v[i] == b'2' && n == 1 {
                out.extend(b"%r")
            }
            i += 1;
            n += 1;
            continue;
        }
        if !tc && matches!(op, b'd' | b'2' | b'3' | b'.' | b'+') {
            out.extend(format!("%p{n}").as_bytes());
            n += 1;
            match op {
                b'2' | b'3' => out.extend([b'%', b'0', op, b'd']),
                b'.' => out.extend(b"%c"),
                b'+' if i < v.len() => {
                    out.extend(format!("%{{{}}}%+%c", v[i]).as_bytes());
                    i += 1
                }
                _ => out.extend([b'%', op]),
            }
        } else if tc && op == b'0' && matches!(v.get(i..i + 2), Some(b"2d" | b"3d")) {
            out.extend([b'%', v[i]]);
            i += 2
        } else {
            out.extend([b'%', if tc && op == b'c' { b'.' } else { op }]);
        }
    }
    out
}
pub(super) fn parse(data: &[u8], opts: &tools::Options) -> io::Result<Vec<Entry>> {
    let mut records: Vec<Vec<u8>> = Vec::new();
    let mut continued = false;
    for line in data.split(|&c| c == 10) {
        let s = line.trim_ascii();
        if s.is_empty() || s[0] == b'#' {
            continue;
        }
        if records.is_empty() || (!continued && !line[0].is_ascii_whitespace()) {
            records.push(vec![])
        }
        continued = s.ends_with(b"\\");
        records
            .last_mut()
            .unwrap()
            .extend(s.strip_suffix(b"\\").unwrap_or(s));
    }
    let mut entries = Vec::new();
    for record in records {
        let tc = record.iter().find(|&&c| matches!(c, b':' | b',')) == Some(&b':');
        let f = fields(&record, if tc { b':' } else { b',' });
        let mut e = Entry {
            names: f[0].to_vec(),
            ..Entry::default()
        };
        for a in e.aliases() {
            safe(a)?;
        }
        for &field in &f[1..] {
            if field.is_empty() || field.starts_with(b".") {
                continue;
            }
            let pos = if tc {
                2.min(field.len())
            } else {
                field
                    .iter()
                    .position(|&c| matches!(c, b'@' | b'#' | b'='))
                    .unwrap_or(field.len())
            };
            let key = &field[..pos];
            let val = field.get(pos + 1..).unwrap_or_default();
            if key == if tc { b"tc".as_slice() } else { b"use" } {
                safe(val)?;
                e.uses.push(val.to_vec());
                continue;
            }
            let spec = catalog().iter().find(|k| {
                if tc {
                    k.cap == key
                } else {
                    k.short == key || k.long == key
                }
            });
            if (spec.is_none() || !tc && key.starts_with(b"OT")) && !opts.has(b'x') {
                continue;
            }
            let name = spec.map_or(key, |k| k.short).to_vec();
            let v = match field.get(pos) {
                None => Value::Flag,
                Some(b'@') => {
                    e.cancel.push(name);
                    continue;
                }
                Some(b'#') => {
                    let s = std::str::from_utf8(val).map_err(|_| bad())?;
                    let n = if let Some(hex) = s.strip_prefix("0x") {
                        i32::from_str_radix(hex, 16)
                    } else if s.starts_with('0') {
                        i32::from_str_radix(s, 8)
                    } else {
                        s.parse()
                    }
                    .map_err(|_| bad())?;
                    if n < 0 {
                        return Err(bad());
                    }
                    Value::Number(n)
                }
                _ => {
                    let t = unescape(val);
                    Value::Text(if tc {
                        let n = delay(val);
                        let mut converted = parameters(&t[n..], false);
                        if n > 0 {
                            converted.extend(b"$<");
                            converted.extend(&val[..n]);
                            converted.extend(b"/>");
                        }
                        converted
                    } else {
                        t
                    })
                }
            };
            if spec.is_some_and(|k| k.kind != v.kind()) {
                return Err(bad());
            }
            e.caps.insert(name, v);
        }
        if tc && !opts.has(b'N') && !opts.has(b'U') {
            for (k, v) in [
                ("bel", "\x07"),
                ("cr", "\r"),
                ("cud1", "\n"),
                ("ht", "\t"),
                ("ind", "\n"),
                ("kbs", "\x08"),
                ("kcub1", "\x08"),
                ("kcud1", "\n"),
                ("nel", "\r\n"),
            ] {
                e.caps
                    .entry(k.as_bytes().to_vec())
                    .or_insert_with(|| Value::Text(v.as_bytes().to_vec()));
            }
        }
        entries.push(e)
    }
    Ok(entries)
}
pub(super) fn resolve(e: &Entry, all: &[Entry], stack: &mut Vec<Vec<u8>>) -> io::Result<Entry> {
    if stack.len() > 64 || stack.iter().any(|n| n == e.id()) {
        return Err(bad());
    }
    stack.push(e.id().to_vec());
    let mut result = e.clone();
    for name in &e.uses {
        let parent = if let Some(parent) = all.iter().find(|p| p.aliases().any(|a| a == name)) {
            resolve(parent, all, stack)?
        } else {
            lookup(name, None)?.0
        };
        for (k, v) in parent.caps {
            result.caps.entry(k).or_insert(v);
        }
    }
    for key in &e.cancel {
        result.caps.remove(key);
    }
    result.uses.clear();
    result.cancel.clear();
    stack.pop();
    Ok(result)
}
pub(super) fn render(e: &Entry, o: &tools::Options, out: &mut dyn Write) -> io::Result<()> {
    let tc = o.has(b'C') || o.has(b'K');
    let sep = if tc { b':' } else { b',' };
    out.write_all(&e.names)?;
    out.write_all(&[sep])?;
    for kind in 0..4 {
        let mut fields = vec![];
        for (name, v) in &e.caps {
            if v.kind() != kind {
                continue;
            }
            let spec = find(name);
            if (spec.is_none() || name.starts_with(b"OT")) && !o.has(b'x') {
                continue;
            }
            let k = spec.map_or(name.as_slice(), |k| {
                if tc {
                    k.cap
                } else if o.has(b'L') {
                    k.long
                } else {
                    k.short
                }
            });
            let mut item = k.to_vec();
            match v {
                Value::Number(n)
                    if !tc
                        && *n >= 256
                        && ((*n as u32).is_power_of_two() || (*n as u32 + 1).is_power_of_two()) =>
                {
                    item.extend(format!("#{n:#x}").as_bytes())
                }
                Value::Number(n) => item.extend(format!("#{n}").as_bytes()),
                Value::Text(t) => {
                    let sorted;
                    let t = if name == b"acsc" && t.len() % 2 == 0 {
                        let mut pairs = t.chunks_exact(2).collect::<Vec<_>>();
                        pairs.sort_by_key(|p| p[0]);
                        sorted = pairs.concat();
                        &sorted
                    } else {
                        t
                    };
                    let unsupported = tc
                        && t.windows(2)
                            .any(|w| matches!(w, b"%?" | b"%{" | b"%'" | b"%P" | b"%g"));
                    if unsupported {
                        item.splice(..0, b"..".iter().copied());
                    }
                    item.push(b'=');
                    item.extend(escape(
                        &if tc && !unsupported {
                            let (mut delay, text) = split_padding(t);
                            delay.extend(parameters(&text, true));
                            delay
                        } else {
                            t.clone()
                        },
                        tc,
                    ));
                }
                _ => (),
            }
            fields.push((spec.map_or(usize::MAX, |k| k.index), item));
        }
        for key in &e.cancel {
            if find(key).map_or(3, |k| k.kind) == kind {
                fields.push((
                    find(key).map_or(usize::MAX, |k| k.index),
                    [key.as_slice(), b"@"].concat(),
                ))
            }
        }
        if kind == 3 {
            for key in &e.uses {
                fields.push((
                    0,
                    [if tc { b"tc=".as_slice() } else { b"use=" }, key].concat(),
                ))
            }
        } else if o.sort == b'd' {
            fields.sort()
        } else {
            fields.sort_by_key(|(index, item)| {
                let len = if tc {
                    2
                } else {
                    item.iter()
                        .position(|&c| matches!(c, b'=' | b'#' | b'@'))
                        .unwrap_or(item.len())
                };
                (*index == usize::MAX, item[..len.min(item.len())].to_vec())
            })
        }
        // The terminfo width counts capability text, with space reserved
        // for the tab stop and the trailing comma and space.
        let mut col = 0;
        for (_, item) in fields {
            if !o.has(b'0')
                && (col == 0 || o.has(b'1') || col + item.len() + if tc { 1 } else { 10 } > o.width)
            {
                out.write_all(if tc { b"\\\n\t:" } else { b"\n\t" })?;
                col = usize::from(tc);
            } else if !tc {
                out.write_all(b" ")?;
            }
            out.write_all(&item)?;
            out.write_all(&[sep])?;
            col += item.len() + usize::from(tc);
        }
    }
    writeln!(out)
}
