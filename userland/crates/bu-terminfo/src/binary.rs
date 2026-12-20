//! term(5). The numeric width applies to both sections. Extended name
//! offsets start at the end of the string values, not the table origin.
use super::*;
use std::io::Read;

fn word(r: &mut &[u8]) -> io::Result<i16> {
    let mut b = [0; 2];
    r.read_exact(&mut b)?;
    Ok(i16::from_le_bytes(b))
}
fn size(r: &mut &[u8]) -> io::Result<usize> {
    word(r)?.try_into().map_err(|_| bad())
}
fn take<'a>(r: &mut &'a [u8], n: usize) -> io::Result<&'a [u8]> {
    let (x, rest) = r.split_at_checked(n).ok_or_else(bad)?;
    *r = rest;
    Ok(x)
}
fn string(data: &[u8], i: usize) -> io::Result<&[u8]> {
    let tail = data.get(i..).ok_or_else(bad)?;
    Ok(&tail[..tail.iter().position(|&c| c == 0).ok_or_else(bad)?])
}
impl Entry {
    pub fn decode(mut r: &[u8]) -> io::Result<Self> {
        if r.len() > 32768 {
            return Err(bad());
        }
        let wide = match word(&mut r)? {
            0o432 => false,
            0o1036 => true,
            _ => return Err(bad()),
        };
        let mut e = Self::default();
        for ext in [false, true] {
            if ext && r.is_empty() {
                break;
            }
            let n = if ext { 0 } else { size(&mut r)? };
            let counts = [size(&mut r)?, size(&mut r)?, size(&mut r)?];
            if ext {
                size(&mut r)?;
            }
            let len = size(&mut r)?;
            if !ext {
                e.names = take(&mut r, n)?
                    .strip_suffix(&[0])
                    .ok_or_else(bad)?
                    .to_vec();
            }
            let flags = take(&mut r, counts[0])?;
            take(&mut r, (n + counts[0]) % 2)?;
            let nums = take(&mut r, counts[1] * if wide { 4 } else { 2 })?;
            let mut offsets = take(&mut r, 2 * counts[2])?;
            let mut names = take(
                &mut r,
                if ext {
                    2 * counts.iter().sum::<usize>()
                } else {
                    0
                },
            )?;
            let table = take(&mut r, len)?;
            let mut start = 0;
            let mut values = Vec::new();
            let mut cancelled = Vec::new();
            while !offsets.is_empty() {
                let off = word(&mut offsets)?;
                cancelled.push(off == -2);
                values.push(if off < 0 {
                    None
                } else {
                    let v = string(table, off as usize)?;
                    start = start.max(off as usize + v.len() + 1);
                    Some(Value::Text(v.to_vec()))
                });
            }
            let mut nums = nums;
            for (kind, count) in counts.into_iter().enumerate() {
                for i in 0..count {
                    let key = if ext {
                        string(&table[start..], size(&mut names)?)?
                    } else if let Some(k) =
                        catalog().iter().find(|k| k.kind == kind && k.index == i)
                    {
                        k.short
                    } else {
                        if kind == 1 {
                            take(&mut nums, if wide { 4 } else { 2 })?;
                        }
                        continue;
                    };
                    let v = match kind {
                        0 => (flags[i] == 1).then_some(Value::Flag),
                        1 => {
                            let num = if wide {
                                i32::from_le_bytes(take(&mut nums, 4)?.try_into().unwrap())
                            } else {
                                word(&mut nums)? as i32
                            };
                            if num == -2 {
                                e.cancel.push(key.to_vec());
                            }
                            (num >= 0).then_some(Value::Number(num))
                        }
                        _ => {
                            if cancelled[i] {
                                e.cancel.push(key.to_vec());
                            }
                            values[i].take()
                        }
                    };
                    if let Some(v) = v {
                        e.caps.insert(key.to_vec(), v);
                    }
                }
            }
            if !ext && !r.is_empty() {
                take(&mut r, len % 2)?;
            }
        }
        Ok(e)
    }
    pub fn encode(&self) -> io::Result<Vec<u8>> {
        let wide = self
            .caps
            .values()
            .any(|v| matches!(v,Value::Number(n) if *n>32767));
        let mut out = Vec::new();
        put(&mut out, if wide { 0o1036 } else { 0o432 })?;
        for ext in [false, true] {
            let mut counts = [0; 3];
            let mut items = Vec::new();
            for (key, v) in &self.caps {
                let spec = find(key);
                if ext != spec.is_none() {
                    continue;
                }
                let kind = v.kind();
                let idx = spec.map_or(counts[kind], |k| k.index);
                counts[kind] = counts[kind].max(idx + 1);
                items.push((kind, idx, key, v));
            }
            if ext && items.is_empty() {
                break;
            }
            items.sort_by_key(|x| (x.0, x.1));
            let mut flags = vec![0; counts[0]];
            let width = if wide { 4 } else { 2 };
            let mut nums = vec![255; counts[1] * width];
            let mut offsets = vec![255; counts[2] * 2];
            let mut table = Vec::new();
            let mut names = Vec::new();
            for (_, i, k, v) in items {
                match v {
                    Value::Flag => flags[i] = 1,
                    Value::Number(n) => {
                        nums[i * width..(i + 1) * width].copy_from_slice(&n.to_le_bytes()[..width])
                    }
                    Value::Text(t) => {
                        let at = i16::try_from(table.len()).map_err(|_| bad())?;
                        offsets[2 * i..2 * i + 2].copy_from_slice(&at.to_le_bytes());
                        table.extend(t);
                        table.push(0);
                    }
                }
                if ext {
                    put(&mut offsets, names.len())?;
                    names.extend(k);
                    names.push(0);
                }
            }
            table.extend(names);
            if ext {
                pad(&mut out)
            } else {
                put(&mut out, self.names.len() + 1)?;
            }
            for count in counts {
                put(&mut out, count)?;
            }
            if ext {
                put(&mut out, offsets.len() / 2)?;
            }
            put(&mut out, table.len())?;
            if !ext {
                out.extend(&self.names);
                out.push(0);
            }
            out.extend(flags);
            pad(&mut out);
            out.extend(nums);
            out.extend(offsets);
            out.extend(table);
        }
        if out.len() > 32768 {
            return Err(bad());
        }
        Ok(out)
    }
}
fn pad(out: &mut Vec<u8>) {
    if out.len() % 2 != 0 {
        out.push(0)
    }
}
fn put(out: &mut Vec<u8>, n: usize) -> io::Result<()> {
    out.extend(i16::try_from(n).map_err(|_| bad())?.to_le_bytes());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wide_extended_offsets_and_truncation() {
        let mut entry = Entry {
            names: b"demo|Sample".to_vec(),
            ..Entry::default()
        };
        for (key, value) in [
            ("am", Value::Flag),
            ("pairs", Value::Number(90000)),
            ("clear", Value::Text(vec![27, 255])),
            ("AX", Value::Flag),
            ("U8", Value::Number(1)),
            ("Foo", Value::Text(vec![0xff])),
            ("Zoo", Value::Text(vec![1, 2])),
        ] {
            entry.caps.insert(key.as_bytes().to_vec(), value);
        }
        let mut data = entry.encode().unwrap();
        assert_eq!(Entry::decode(&data).unwrap(), entry);
        data.pop();
        assert!(Entry::decode(&data).is_err());
    }
}
