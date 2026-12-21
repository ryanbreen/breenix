//! RFC 8536 §§3.1–3.3. Versions 2 and 3 use network byte order and a
//! compatibility section before its authoritative 64-bit data.
use super::*;

fn push_time(out: &mut Vec<u8>, t: i64, wide: bool) {
    out.extend_from_slice(&t.to_be_bytes()[if wide { 0 } else { 4 }..]);
}
impl Zone {
    fn block(&self, out: &mut Vec<u8>, wide: bool, version: u8) -> Result<()> {
        let fits = |t: i64| wide || i32::try_from(t).is_ok();
        let mut types = vec![if wide {
            &self.initial
        } else {
            self.at(i32::MIN as i64)
        }];
        let mut times = vec![];
        let mut indices = vec![];
        for (t, kind) in &self.changes {
            if !fits(*t) {
                continue;
            }
            push_time(&mut times, *t, wide);
            let i = types.iter().position(|k| *k == kind).unwrap_or_else(|| {
                types.push(kind);
                types.len() - 1
            });
            indices.push(u8::try_from(i).map_err(|_| "too many local time types")?)
        }
        let mut names = vec![];
        // The reference stores abbreviations in transition order, even
        // when the pre-transition type has to occupy record zero.
        let mut offsets = vec![None; types.len()];
        for i in indices.iter().copied().map(usize::from).chain([0]) {
            if offsets[i].is_none() {
                offsets[i] =
                    Some(u8::try_from(names.len()).map_err(|_| "abbreviation table too large")?);
                names.extend_from_slice(&types[i].name);
                names.push(0);
            }
        }
        let mut records = vec![];
        for (k, name_index) in types.iter().zip(offsets) {
            records.extend_from_slice(&(k.offset as i32).to_be_bytes());
            records.extend_from_slice(&[u8::from(k.dst), name_index.ok_or(BAD)?]);
        }
        let leaps: Vec<_> = self.leaps.iter().filter(|(t, _)| fits(*t)).collect();
        out.extend_from_slice(b"TZif");
        out.push(version);
        out.extend_from_slice(&[0; 15]);
        for count in [0, 0, leaps.len(), indices.len(), types.len(), names.len()] {
            out.extend_from_slice(&(count as u32).to_be_bytes())
        }
        out.extend(times);
        out.extend(indices);
        out.extend(records);
        out.extend(names);
        for (t, c) in leaps {
            push_time(out, *t, wide);
            out.extend_from_slice(&c.to_be_bytes())
        }
        Ok(())
    }
    pub(super) fn encode(&self, fat: bool) -> Result<Vec<u8>> {
        let mut out = vec![];
        // RFC 8536 §3.3.1 reserves signed or extended hours and
        // year-round daylight time for version 3.
        let extended = self.tail.ends_with(",0/0,J365/24")
            || self
                .tail
                .split(',')
                .filter_map(|s| s.split_once('/'))
                .any(|(_, time)| {
                    time.starts_with('-') || clock(time).is_ok_and(|t| t >= 25 * 3600)
                });
        let version = if extended { b'3' } else { b'2' };
        if fat {
            self.block(&mut out, false, version)?
        } else {
            let placeholder = Kind {
                name: Vec::new(),
                ..Kind::unknown()
            };
            Self::new(placeholder).block(&mut out, false, version)?
        }
        self.block(&mut out, true, version)?;
        out.push(b'\n');
        out.extend_from_slice(self.tail.as_bytes());
        out.push(b'\n');
        Ok(out)
    }
    pub(super) fn decode(data: &[u8], through: i64) -> Result<Self> {
        let mut reader = Reader(data);
        let (v, mut z) = reader.block(false)?;
        if v != 0 {
            let (v2, full) = reader.block(true)?;
            if v != v2 {
                return Err(BAD);
            }
            z = full;
            let tail = reader
                .0
                .strip_prefix(b"\n")
                .and_then(|s| s.strip_suffix(b"\n"))
                .ok_or(BAD)?;
            if !tail.is_empty() {
                z.extend(std::str::from_utf8(tail).map_err(|_| BAD)?, through)?
            }
        }
        Ok(z)
    }
}
struct Reader<'a>(&'a [u8]);
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (data, rest) = self.0.split_at_checked(n).ok_or(BAD)?;
        self.0 = rest;
        Ok(data)
    }
    fn int(&mut self) -> Result<i32> {
        Ok(i32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn time(&mut self, wide: bool) -> Result<i64> {
        if wide {
            Ok(i64::from_be_bytes(self.take(8)?.try_into().unwrap()))
        } else {
            Ok(self.int()?.into())
        }
    }
    fn block(&mut self, wide: bool) -> Result<(u8, Zone)> {
        let header = self.take(20)?;
        if &header[..4] != b"TZif" || !matches!(header[4], 0 | b'2'..=b'4') {
            return Err(BAD);
        }
        let mut n = [0usize; 6];
        for c in &mut n {
            *c = self.int()?.try_into().map_err(|_| BAD)?
        }
        let [ut, std, leaps, times, types, names] = n;
        if !(1..=256).contains(&types) || ![0, types].contains(&ut) || ![0, types].contains(&std) {
            return Err(BAD);
        }
        let mut stamps = Reader(self.take(times * if wide { 8 } else { 4 })?);
        let indices = self.take(times)?;
        let mut records = Reader(self.take(types * 6)?);
        let table = self.take(names)?;
        let mut kinds = Vec::new();
        for _ in 0..types {
            let offset = records.int()?.into();
            let flags = records.take(2)?;
            if flags[0] > 1 {
                return Err(BAD);
            }
            let name = table.get(flags[1] as usize..).ok_or(BAD)?;
            let end = name.iter().position(|b| *b == 0).ok_or(BAD)?;
            kinds.push(Kind {
                offset,
                dst: flags[0] == 1,
                name: name[..end].to_vec(),
            });
        }
        let mut z = Zone::new(kinds[0].clone());
        for &index in indices {
            let t = stamps.time(wide)?;
            if z.changes.last().is_some_and(|(prev, _)| *prev >= t) {
                return Err(BAD);
            }
            z.changes
                .push((t, kinds.get(index as usize).ok_or(BAD)?.clone()))
        }
        for _ in 0..leaps {
            z.leaps.push((self.time(wide)?, self.int()?))
        }
        self.take(ut + std)?;
        Ok((header[4], z))
    }
}
