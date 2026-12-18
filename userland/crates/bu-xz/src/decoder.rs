use super::{container::*, model::*, *};
use io::{BufReader, Result};
mod burst;

// Bytes between writes. The ring extends the dictionary by as much, so
// that the part being written and the copies past a match stay clear of
// the bytes a distance can reach.
const FLUSH: usize = 1 << 16;

struct Input<'a, R> {
    r: BufReader<R>,
    pos: usize,
    end: usize,
    meter: &'a mut Meter,
}
impl<R: Read> Input<'_, R> {
    #[cold]
    fn maybe(&mut self) -> Result<Option<u8>> {
        require(self.pos < self.end)?;
        self.meter.charge(1)?;
        let mut b = [0];
        if self.r.read(&mut b)? == 0 {
            return Ok(None);
        }
        self.pos += 1;
        Ok(Some(b[0]))
    }
    #[inline(always)]
    fn byte(&mut self) -> Result<u8> {
        use io::BufRead;
        if let Some(&b) = self.r.buffer().first() {
            require(self.pos < self.end)?;
            self.meter.charge(1)?;
            self.r.consume(1);
            self.pos += 1;
            return Ok(b);
        }
        self.maybe()?.ok_or_else(|| error(EOF))
    }
    fn fill(&mut self, out: &mut [u8]) -> Result<()> {
        for b in out {
            *b = self.byte()?
        }
        Ok(())
    }
    fn size(&mut self) -> Result<usize> {
        Ok(1 + u16::from_be_bytes([self.byte()?, self.byte()?]) as usize)
    }
}

// Pavlov, "Range Decoder" and "The Bit Decoding with Probability Model".
struct Range<'a, 'm, R> {
    input: &'a mut Input<'m, R>,
    range: u32,
    code: u32,
}
impl<R: Read> Range<'_, '_, R> {
    // Normalize before consuming the next bit, so an incomplete final
    // normalization cannot suppress an already decoded symbol.
    #[inline(always)]
    fn normalize(&mut self) -> Result<()> {
        if self.range < TOP {
            self.range <<= 8;
            self.code = self.code << 8 | u32::from(self.input.byte()?);
        }
        Ok(())
    }
}
impl<R: Read> Bits for Range<'_, '_, R> {
    #[inline(always)]
    fn split(&mut self, p: Option<u16>, _: usize) -> Result<usize> {
        self.normalize()?;
        // Normalization preserves code < range. A modelled split partitions
        // the entire interval, but a direct split drops an odd final code.
        let (bound, upper) = match p {
            Some(prob) => {
                let bound = (self.range >> 11) * u32::from(prob);
                (bound, self.range - bound)
            }
            None => (self.range >> 1, self.range >> 1),
        };
        let (remainder, below) = self.code.overflowing_sub(bound);
        self.code = if below { self.code } else { remainder };
        self.range = if below { bound } else { upper };
        if p.is_none() && self.code >= self.range {
            return Err(error(BAD));
        }
        Ok(usize::from(!below))
    }
}

pub(super) enum Check {
    None,
    C32(u32),
    C64(u64),
    Sha(Box<dyn bu_hash::Digest>),
    Reserved(usize),
}
impl Check {
    pub(super) fn new(id: u8) -> Self {
        match id {
            0 => Self::None,
            1 => Self::C32(0),
            4 => Self::C64(0),
            10 => Self::Sha(bu_hash::new("sha256", None).unwrap()),
            _ => Self::Reserved(4 << ((id - 1) / 3)),
        }
    }
    pub(super) fn update(&mut self, data: &[u8]) {
        match self {
            Self::C32(n) => *n = bu_crc::crc32(*n, data),
            Self::C64(n) => *n = bu_crc::crc64(*n, data),
            Self::Sha(h) => h.update(data),
            _ => (),
        }
    }
    pub(super) fn bytes(self) -> Result<Vec<u8>> {
        Ok(match self {
            Self::None => vec![],
            Self::C32(n) => n.to_le_bytes().to_vec(),
            Self::C64(n) => n.to_le_bytes().to_vec(),
            Self::Sha(h) => h.finish(),
            Self::Reserved(_) => return Err(error("Unsupported integrity check")),
        })
    }
    fn verify(self, i: &mut Input<impl Read>, ignore: bool) -> Result<()> {
        if ignore {
            let n = if let Self::Reserved(n) = self {
                n
            } else {
                self.bytes()?.len()
            };
            return i.fill(&mut vec![0; n]);
        }
        for b in self.bytes()? {
            require(i.byte()? == b)?
        }
        Ok(())
    }
}

// History stores the raw LZMA bytes. Delta reversal (.xz 5.3.3) must
// precede the integrity check and use a separate ring.
struct Window<'a, W> {
    out: &'a mut W,
    // A ring that doubles up to size + FLUSH before it first wraps.
    history: Vec<u8>,
    size: usize,
    // Bytes since the dictionary reset, and the ring index of the next.
    pos: usize,
    at: usize,
    // Ring index of the first byte not yet written.
    done: usize,
    total: u64,
    filtered: Vec<u8>,
    delta: Vec<(usize, [u8; 256])>,
    check: Check,
}
impl<'a, W: Write> Window<'a, W> {
    fn new(
        out: &'a mut W,
        size: usize,
        limit: usize,
        check: u8,
        delta: Vec<usize>,
    ) -> Result<Self> {
        // Budget the dictionary before consuming any payload. Grow on demand
        // so that a tiny file with a large preset stays small.
        // Reserve the decoder working set before admitting a dictionary.
        if limit <= MIB {
            return Err(io::Error::other(MemoryNeeded(MIB)));
        }
        if size + MIB > limit {
            return Err(io::Error::other(MemoryNeeded(size + MIB)));
        }
        Ok(Self {
            out,
            history: vec![],
            size,
            pos: 0,
            at: 0,
            done: 0,
            total: 0,
            filtered: vec![],
            delta: delta.into_iter().map(|d| (d, [0; 256])).collect(),
            check: Check::new(check),
        })
    }
    #[inline(always)]
    fn get(&self, d: usize) -> Result<u8> {
        require(d <= self.pos && d <= self.size)?;
        let from = if d <= self.at {
            self.at
        } else {
            self.at + self.history.len()
        };
        Ok(self.history[from - d])
    }
    fn flush(&mut self) -> Result<()> {
        let raw = &self.history[self.done..self.at];
        let n = raw.len();
        if n == 0 {
            return Ok(());
        }
        self.done = self.at;
        let bytes = if self.delta.is_empty() {
            raw
        } else {
            self.filtered.clear();
            for (k, mut b) in raw.iter().copied().enumerate() {
                let p = self.total as usize - n + k;
                for (dist, ring) in &mut self.delta {
                    b = b.wrapping_add(ring[p.wrapping_sub(*dist) & 255]);
                    ring[p & 255] = b;
                }
                self.filtered.push(b);
            }
            &self.filtered
        };
        self.out.write_all(bytes)?;
        self.check.update(bytes);
        Ok(())
    }
    // Unwritten bytes form one contiguous slice of the ring.
    #[inline]
    fn advance(&mut self, n: usize) -> Result<()> {
        self.pos += n;
        self.total += n as u64;
        self.at += n;
        if self.at - self.done >= FLUSH {
            self.flush()?;
        }
        Ok(())
    }
    // Make room for n bytes at the cursor unless the ring has its full
    // length. Wrap once the cursor reaches the end.
    #[inline]
    fn reserve(&mut self, n: usize) -> Result<()> {
        if self.history.len() - self.at < n {
            self.grow(n)?;
        }
        Ok(())
    }
    #[cold]
    fn grow(&mut self, n: usize) -> Result<()> {
        let old = self.history.len();
        let len = (2 * old).max(old + n).max(4096).min(self.size + FLUSH);
        self.history
            .try_reserve_exact(len - old)
            .map_err(|_| error("Memory allocation failed"))?;
        self.history.resize(len, 0);
        if self.at == len {
            self.flush()?;
            self.at = 0;
            self.done = 0;
        }
        Ok(())
    }
    fn push(&mut self, b: u8) -> Result<()> {
        self.reserve(1)?;
        self.history[self.at] = b;
        self.advance(1)
    }
    fn run(
        &mut self,
        i: &mut Input<impl Read>,
        model: &mut Model,
        state: &mut State,
        len: u64,
        chunk: bool,
    ) -> Result<()> {
        let mut init = [0; 5];
        i.fill(&mut init)?;
        let code = u32::from_be_bytes(init[1..].try_into().unwrap());
        require(init[0] == 0 && code != u32::MAX)?;
        let mut rc = Range {
            input: i,
            range: u32::MAX,
            code,
        };
        let mut left = len;
        loop {
            if let burst::Stop::End = self.burst(&mut rc, model, state, &mut left)? {
                rc.normalize()?;
                return require(!chunk && (len == u64::MAX || left == 0) && rc.code == 0);
            }
            if left == 0 {
                rc.normalize()?;
            }
            if left == 0 && rc.code == 0 {
                return Ok(());
            }
            require(!chunk || left != 0)?;
            let prev = if self.pos == 0 { 0 } else { self.get(1)? };
            let predicted = if state.kind >= 7 {
                self.get(state.reps[0])?
            } else {
                0
            };
            let token = model.token(&mut rc, *state, self.pos, prev, predicted, Token::End)?;
            if matches!(token, Token::End) {
                rc.normalize()?;
                return require(!chunk && (len == u64::MAX || left == 0) && rc.code == 0);
            }
            // Release only the prefix that fits the declared size. The
            // oversized match is still a data error (ignore fixture).
            let n = token.len().min(left as usize);
            rc.input.meter.charge(n)?;
            left -= n as u64;
            state.advance(token);
            if let Token::Literal(b) = token {
                self.push(b)?
            } else {
                for _ in 0..n {
                    self.push(self.get(state.reps[0])?)?;
                }
            }
            require(n == token.len())?;
        }
    }
    // Raw LZMA2 packets still seed subsequent matches. Bound each copy
    // by the input buffer and the history ring.
    fn stored(&mut self, i: &mut Input<impl Read>, mut left: usize) -> Result<()> {
        use io::BufRead;

        i.meter.charge(left)?;
        if i.meter.limit != u64::MAX {
            for _ in 0..left {
                self.push(i.byte()?)?;
            }
            return Ok(());
        }
        while left != 0 {
            i.meter.charge(1)?;
            let input = i.r.fill_buf()?;
            if input.is_empty() {
                return Err(error(EOF));
            }
            let wanted = left.min(input.len());
            self.reserve(wanted)?;
            let len = wanted.min(self.history.len() - self.at);
            self.history[self.at..][..len].copy_from_slice(&input[..len]);
            i.r.consume(len);
            i.meter.charge(len - 1)?;
            i.pos += len;
            left -= len;
            self.advance(len)?;
        }
        Ok(())
    }
    // LZMA2 packet control and sizes, Wikipedia oldid 1375472761.
    fn chunks(&mut self, i: &mut Input<impl Read>) -> Result<()> {
        let mut model = None;
        let mut prop = None;
        let mut state = State::default();
        loop {
            let control = i.byte()?;
            if control == 0 {
                return Ok(());
            }
            if control == 1 || control >= 224 {
                // No distance reaches back past a reset, so reuse the ring.
                self.flush()?;
                (self.pos, self.at, self.done) = (0, 0, 0);
                prop = None
            } else {
                require(self.pos != 0)?
            }
            if control <= 2 {
                let n = i.size()?;
                self.stored(i, n)?;
                model = None;
                continue;
            }
            require(control >= 128)?;
            let n = ((control as u64 & 31) << 16) + i.size()? as u64;
            let packed = i.size()?;
            if control >= 192 {
                prop = Some(i.byte()?)
            }
            if control >= 160 {
                model = Some(Model::new(prop.ok_or_else(|| error(BAD))?, true)?);
                state = State::default()
            }
            i.end = i.pos.checked_add(packed).ok_or_else(|| error(BAD))?;
            self.run(
                i,
                model.as_mut().ok_or_else(|| error(BAD))?,
                &mut state,
                n,
                true,
            )?;
            require(i.pos == i.end)?;
            i.end = usize::MAX;
        }
    }
}

fn legacy(i: &mut Input<impl Read>, out: &mut impl Write, opt: Options, prop: u8) -> Result<()> {
    // Pavlov, "lzma file format" and "LZMA Decoding modes".
    if prop >= 225 {
        return Err(error(FORMAT));
    }
    let mut h = [0; 12];
    i.fill(&mut h)?;
    let dict = le(&h) as usize;
    if opt.format == Format::Auto
        && dict != u32::MAX as usize
        && !dict.is_power_of_two()
        && !(dict.is_multiple_of(3) && (dict / 3).is_power_of_two())
    {
        return Err(error(FORMAT));
    }
    let len = u64::from_le_bytes(h[4..].try_into().unwrap());
    let tables = 1536usize << (prop % 9 + prop / 9 % 5);
    let mut window = Window::new(
        out,
        dict.max(4096),
        opt.memory.saturating_sub(tables),
        0,
        vec![],
    )?;
    let result = window.run(
        i,
        &mut Model::new(prop, false)?,
        &mut State::default(),
        len,
        false,
    );
    window.flush()?;
    result?;
    require(opt.single || i.maybe()?.is_none())
}

fn payload(
    i: &mut Input<impl Read>,
    out: &mut impl Write,
    opt: Options,
    id: u8,
    desc: Block,
) -> Result<(u64, usize)> {
    let mut window = Window::new(out, desc.dict, opt.memory, id, desc.delta)?;
    let data = i.pos;
    let result = window.chunks(i);
    window.flush()?;
    result?;
    let packed = i.pos - data;
    require(
        desc.packed.is_none_or(|n| n == packed as u64)
            && desc.unpacked.is_none_or(|n| n == window.total),
    )?;
    let padding = packed.wrapping_neg() & 3;
    for _ in 0..padding {
        require(i.byte()? == 0)?
    }
    window.check.verify(i, opt.ignore_check)?;
    Ok((window.total, padding))
}

// Only blocks that advertise both sizes can be scheduled independently.
// Decode into fixed slices, even if a block lies about its expanded length.
struct Job {
    bytes: Vec<u8>,
    expanded: usize,
    desc: Block,
}
impl Job {
    fn run(self, opt: Options, id: u8) -> Result<(Vec<u8>, Result<u64>)> {
        let mut data = Vec::new();
        data.try_reserve_exact(self.expanded)
            .map_err(|_| error("Memory allocation failed"))?;
        data.resize(self.expanded, 0);
        let mut dst = data.as_mut_slice();
        let mut meter = Meter::default();
        let mut src = Input {
            r: BufReader::new(self.bytes.as_slice()),
            pos: 0,
            end: usize::MAX,
            meter: &mut meter,
        };
        let result = payload(&mut src, &mut dst, opt, id, self.desc)
            .map(|(n, _)| n)
            .map_err(|e| {
                if e.kind() == io::ErrorKind::WriteZero {
                    error(BAD)
                } else {
                    e
                }
            });
        let left = dst.len();
        data.truncate(self.expanded - left);
        Ok((data, result))
    }
}
fn drain(
    batch: &mut Vec<Job>,
    out: &mut impl Write,
    opt: Options,
    id: u8,
    meter: &mut Meter,
) -> Result<()> {
    if batch.is_empty() {
        return Ok(());
    }
    std::thread::scope(|scope| {
        let mut jobs = vec![];
        let mut iter = batch.drain(..);
        let first = iter.next().unwrap();
        for job in iter {
            jobs.push(std::thread::Builder::new().spawn_scoped(scope, move || job.run(opt, id))?);
        }
        let mut emit = |(data, result): (Vec<u8>, Result<u64>)| {
            meter.charge(data.len())?;
            out.write_all(&data)?;
            result.map(|_| ())
        };
        emit(first.run(opt, id)?)?;
        for job in jobs {
            emit(
                job.join()
                    .map_err(|_| error("Decompression worker failed"))??,
            )?
        }
        Ok(())
    })
}

fn stream(i: &mut Input<impl Read>, out: &mut impl Write, opt: Options) -> Result<()> {
    let mut h = [0; 12];
    h[0] = MAGIC[0];
    i.fill(&mut h[1..])?;
    let id = header(&h)?;
    // Compare the canonical VLI records incrementally, keeping a fixed
    // digest instead of allocating an attacker-controlled record vector.
    let mut blocks = bu_hash::new("sha256", None).unwrap();
    let mut count = 0;
    let mut record = Vec::with_capacity(18);
    let cpu = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(8);
    let workers = if opt.threads == 0 {
        cpu
    } else {
        cpu.min(opt.threads)
    };
    let budget = opt.memory.min(if opt.mt_memory == 0 {
        256 * MIB
    } else {
        opt.mt_memory
    });
    let mut used = 0;
    let mut batch = vec![];
    loop {
        let b = i.byte()?;
        if b == 0 {
            drain(&mut batch, out, opt, id, i.meter)?;
            break;
        }
        let start = i.pos - 1;
        let mut bytes = vec![0; (1 + b as usize) * 4];
        bytes[0] = b;
        i.fill(&mut bytes[1..])?;
        let desc = block(&bytes)?;
        let sizes = desc.packed.zip(desc.unpacked).and_then(|(p, u)| {
            // Keep small blocks on the caller. Step-limited decoders charge
            // work synchronously, before an expansion can take place.
            if workers < 2 || i.meter.limit != u64::MAX || u < 4096 {
                return None;
            }
            let check = if id == 0 { 0 } else { 4usize << ((id - 1) / 3) };
            let total = (p as usize).next_multiple_of(4).checked_add(check)?;
            let cost = total
                .checked_add(u as usize)?
                .checked_add(desc.dict + MIB)?;
            (cost <= budget / 2).then_some((total, u as usize, cost))
        });
        if batch.len() == workers || sizes.is_none_or(|(_, _, cost)| cost > budget - used) {
            drain(&mut batch, out, opt, id, i.meter)?;
            used = 0;
        }
        let padding;
        let unpacked;
        if let Some((n, expanded, cost)) = sizes {
            let mut data = vec![];
            data.try_reserve_exact(n)
                .map_err(|_| error("Memory allocation failed"))?;
            data.resize(n, 0);
            i.fill(&mut data)?;
            padding = (desc.packed.unwrap() as usize).wrapping_neg() & 3;
            unpacked = expanded as u64;
            batch.push(Job {
                bytes: data,
                expanded,
                desc,
            });
            used += cost;
        } else {
            (unpacked, padding) = payload(i, out, opt, id, desc)?;
        }
        record.clear();
        put(&mut record, (i.pos - start - padding) as u64);
        put(&mut record, unpacked);
        blocks.update(&record);
        count += 1;
    }
    let start = i.pos - 1;
    let mut sum = bu_crc::crc32(0, &[0]);
    let mut indexed = bu_hash::new("sha256", None).unwrap();
    let mut take = || {
        let b = i.byte()?;
        sum = bu_crc::crc32(sum, &[b]);
        Ok(b)
    };
    require(vli(&mut take)? == count)?;
    for _ in 0..count {
        record.clear();
        put(&mut record, vli(&mut take)?);
        put(&mut record, vli(&mut take)?);
        indexed.update(&record)
    }
    require(indexed.finish() == blocks.finish())?;
    while !(i.pos - start).is_multiple_of(4) {
        require(i.byte()? == 0)?;
        sum = bu_crc::crc32(sum, &[0])
    }
    let mut checksum = [0; 4];
    i.fill(&mut checksum)?;
    require(le(&checksum) == sum)?;
    let size = i.pos - start;
    i.fill(&mut h)?;
    verify_footer(&h, size, id)
}

// Lzip manual, section 5, File format. Version 0 predates the
// member-size field (xz(1), lzip compatibility).
fn lzip(i: &mut Input<impl Read>, out: &mut impl Write, o: Options) -> Result<()> {
    loop {
        let start = i.pos;
        let mut h = [0; 6];
        i.fill(&mut h)?;
        require(&h[..4] == b"LZIP")?;
        if h[4] > 1 {
            return Err(error(UNSUPPORTED));
        }
        let log = h[5] & 31;
        require((12..=29).contains(&log))?;
        let base = 1usize << log;
        let dict = base - (base >> 4) * usize::from(h[5] >> 5);
        require(dict >= 4096)?;
        let mut w = Window::new(out, dict, o.memory, 1, vec![])?;
        let result = w.run(
            i,
            &mut Model::new(DEFAULT_PROP, false)?,
            &mut State::default(),
            u64::MAX,
            false,
        );
        w.flush()?;
        result?;
        w.check.verify(i, o.ignore_check)?;
        let mut size = [0; 8];
        i.fill(&mut size)?;
        require(u64::from_le_bytes(size) == w.total)?;
        if h[4] == 1 {
            i.fill(&mut size)?;
            require(u64::from_le_bytes(size) == (i.pos - start) as u64)?;
        }
        if o.single {
            return Ok(());
        }
        // xz(1) permits trailing non-member data after a lzip archive.
        use io::BufRead;
        if i.r.fill_buf()?.first() != Some(&b'L') {
            return Ok(());
        }
    }
}
fn raw(i: &mut Input<impl Read>, out: &mut impl Write, o: Options) -> Result<()> {
    let filters = o.delta.into_iter().rev().filter(|&d| d != 0).collect();
    let mut w = Window::new(out, o.dict(), o.memory, 0, filters)?;
    let result = if o.lzma1 {
        w.run(
            i,
            &mut Model::new(o.prop, true)?,
            &mut State::default(),
            u64::MAX,
            false,
        )
    } else {
        w.chunks(i)
    };
    w.flush()?;
    result?;
    require(o.single || i.maybe()?.is_none())
}

fn probe(r: impl Read, opt: Options) -> Result<(Vec<u8>, Option<Format>)> {
    // Bound lookahead at the size of the legacy header.
    let mut prefix = vec![];
    if opt.format != Format::Raw {
        r.take(13).read_to_end(&mut prefix)?;
    }
    let xz = prefix.starts_with(MAGIC) && matches!(opt.format, Format::Auto | Format::Xz);
    let lz = prefix.starts_with(b"LZIP") && matches!(opt.format, Format::Auto | Format::Lzip);
    // ZIP entries can declare any dictionary size. Only -dcf, which copies
    // what it does not recognize, tests the header of a named format.
    let named = opt.format == Format::Lzma;
    let alone = named && !opt.passthrough
        || ((named || opt.format == Format::Auto) && prefix.len() == 13 && prefix[0] < 225 && {
            let d = le(&prefix[1..]);
            let size = u64::from(le(&prefix[9..])) << 32 | u64::from(le(&prefix[5..]));
            // Observed on xz 5.8.1: a known size above 2^38 is not LZMA.
            (size == u64::MAX || size <= 1 << 38)
                && (d == u32::MAX
                    || d.is_power_of_two()
                    || (d.is_multiple_of(3) && (d / 3).is_power_of_two()))
        });
    let format = if xz {
        Some(Format::Xz)
    } else if lz {
        Some(Format::Lzip)
    } else if alone {
        Some(Format::Lzma)
    } else {
        (opt.format == Format::Raw).then_some(Format::Raw)
    };
    Ok((prefix, format))
}

/// Consume just the decoder's lookahead before reporting a suffix warning.
pub fn check_format(r: impl Read, opt: Options) -> Result<()> {
    probe(r, opt)?.1.map(|_| ()).ok_or_else(|| error(FORMAT))
}

pub(super) fn read(
    mut r: &mut dyn Read,
    mut out: &mut dyn Write,
    opt: Options,
    meter: &mut Meter,
) -> Result<()> {
    let (prefix, format) = probe(&mut r, opt)?;
    // Replay the sniffed bytes even when -dcf copies an unrecognized stream.
    let mut source = prefix.as_slice().chain(r);
    let Some(format) = format else {
        if opt.passthrough {
            let mut data = [0; 16384];
            loop {
                let n = source.read(&mut data)?;
                if n == 0 {
                    break;
                }
                meter.charge(2 * n)?;
                out.write_all(&data[..n])?;
            }
            return Ok(());
        }
        // Rejected lookahead does not pass through Input::maybe.
        meter.charge(prefix.len().max(1))?;
        return Err(error(FORMAT));
    };
    let mut i = Input {
        r: BufReader::new(source),
        meter,
        pos: 0,
        end: usize::MAX,
    };
    if format == Format::Raw {
        return raw(&mut i, &mut out, opt);
    }
    if format == Format::Lzip {
        return lzip(&mut i, &mut out, opt);
    }
    let b = i.maybe()?.ok_or_else(|| error(FORMAT))?;
    if format == Format::Lzma {
        return legacy(&mut i, &mut out, opt, b);
    }
    loop {
        stream(&mut i, &mut out, opt)?;
        if opt.single {
            return Ok(());
        }
        loop {
            match i.maybe()? {
                None => return Ok(()),
                Some(0) => {
                    for _ in 0..3 {
                        require(i.byte()? == 0)?
                    }
                }
                Some(x) if x == MAGIC[0] => break,
                _ => return Err(error(BAD)),
            }
        }
    }
}
#[test]
fn odd_range_partition() {
    // A modelled one gets the extra code. A direct bit has two equal
    // halves, so the last code is invalid even before normalization.
    let mut input = Input {
        r: BufReader::new(&[][..]),
        meter: &mut Meter::default(),
        pos: 0,
        end: 0,
    };
    let mut rc = Range {
        input: &mut input,
        range: TOP + 1,
        code: TOP,
    };
    let mut p = 1024;
    assert_eq!(rc.bit(&mut p, 0).unwrap(), 1);
    assert_eq!((rc.code, rc.range, p), (TOP / 2, TOP / 2 + 1, 992));
    rc.range = TOP + 1;
    rc.code = TOP;
    assert_eq!(rc.split(None, 0).unwrap_err().to_string(), BAD);
}

#[test]
fn overlapping_matches_across_window_and_output_boundaries() {
    let mut input = Vec::new();
    for i in 0..300 {
        let width = 1 + i % 41;
        input.extend((0..273).map(|n| (i + n % width) as u8));
    }
    let mut opt = Options {
        threads: 1,
        format: Format::Raw,
        ..Options::default()
    };
    opt.search.dict = 4103;
    let mut frame = vec![];
    encode(input.as_slice(), &mut frame, opt).unwrap();
    for single in [true, false] {
        let mut out = vec![];
        let mut meter = Meter::default();
        opt.single = single;
        decode(frame.as_slice(), &mut out, opt, &mut meter).unwrap();
        assert!(out == input);
        // Multi-stream mode also charges the trailing EOF probe.
        let bytes = (frame.len() + input.len()) as u64;
        assert_eq!(meter.steps, bytes + u64::from(!single));
    }
}

#[test]
fn dictionary_reset_preserves_pending_output() {
    let packets = [1, 0, 1, 0xff, 0x00, 1, 0, 0, 0x80, 0];
    let opt = Options {
        format: Format::Raw,
        ..Options::default()
    };
    let mut out = vec![];
    decode(&packets[..], &mut out, opt, &mut Meter::default()).unwrap();
    assert_eq!(out, [0xff, 0x00, 0x80]);
}

// A reset puts the earlier bytes out of reach, so the next packets reuse
// their space. The delta, the check, and the total run on.
#[test]
fn dictionary_resets_reuse_the_history() {
    let data: Vec<u8> = (0..200_000u32).map(|i| (i % 1000 / 7) as u8).collect();
    let opt = Options {
        format: Format::Raw,
        threads: 1,
        ..Options::default()
    };
    let mut frame = vec![];
    encode(data.as_slice(), &mut frame, opt).unwrap();
    assert_eq!(frame.pop(), Some(0));
    let mut lengths = vec![];
    for count in [1, 40] {
        let mut packets = frame.repeat(count);
        packets.push(0);
        let mut input = Input {
            r: BufReader::new(packets.as_slice()),
            meter: &mut Meter::default(),
            pos: 0,
            end: usize::MAX,
        };
        let mut out = vec![];
        let mut window = Window::new(&mut out, 64 * MIB, usize::MAX, 1, vec![1]).unwrap();
        window.chunks(&mut input).unwrap();
        window.flush().unwrap();
        lengths.push(window.history.len());
        let (total, sum) = (window.total, window.check.bytes().unwrap());
        let mut last = 0u8;
        let expected: Vec<u8> = (data.repeat(count).iter())
            .map(|b| {
                last = last.wrapping_add(*b);
                last
            })
            .collect();
        assert!(out == expected);
        assert_eq!(total, expected.len() as u64);
        assert_eq!(sum, bu_crc::crc32(0, &expected).to_le_bytes());
    }
    assert_eq!(lengths[0], lengths[1]);
}

#[test]
fn stored_packet_wraps_and_releases_truncated_prefix() {
    // A stored packet can wrap the dictionary several times. Check the
    // history a subsequent compressed packet sees, including the seam.
    let bytes: Vec<u8> = (0..65536).map(|i| (i % 251) as u8).collect();
    let mut packet = vec![1, 255, 255];
    packet.extend_from_slice(&bytes);
    packet.push(0);
    for n in [bytes.len(), 32769] {
        let complete = n == bytes.len();
        let end = 3 + n + usize::from(complete);
        let mut input = Input {
            r: BufReader::with_capacity(509, &packet[..end]),
            meter: &mut Meter::default(),
            pos: 0,
            end: usize::MAX,
        };
        let mut out = vec![];
        let mut window = Window::new(&mut out, 4103, 2 * MIB, 0, vec![]).unwrap();
        let result = window.chunks(&mut input);
        if complete {
            result.unwrap();
        } else {
            assert_eq!(result.unwrap_err().to_string(), EOF);
        }
        for d in 1..=4103 {
            assert_eq!(window.get(d).unwrap(), bytes[n - d]);
        }
        window.flush().unwrap();
        assert_eq!(out, bytes[..n]);
        assert_eq!(input.meter.steps, (4 + n + bytes.len()) as u64);
    }
}

// With an input buffer below its lookahead the burst loop declines, so
// the checked path decodes the whole stream.
#[test]
fn bursts_agree_with_checked_tokens() {
    let mut data = vec![];
    let mut x = 1u32;
    for i in 0..2500usize {
        x = x.wrapping_mul(0x0019_660d).wrapping_add(0x3c6e_f35f);
        match x >> 29 {
            0..=2 => data.push((x >> 8) as u8),
            3 => data.extend_from_slice(&(i as u32 / 3).to_le_bytes()),
            kind => {
                // Periods 1 to 40, recent repeats, and reach past one wrap.
                let reach = [40, 300, 4000, 70000][kind as usize - 4];
                let d = 1 + (x >> 8) as usize % reach;
                for _ in 0..2 + (x >> 4) as usize % 300 {
                    data.push(data.len().checked_sub(d).map_or(7, |k| data[k]));
                }
            }
        }
    }
    let base = Options {
        format: Format::Raw,
        threads: 1,
        memory: usize::MAX,
        ..Options::default()
    };
    for (lzma1, prop, dict, delta) in [
        (false, 93, 4096, 0),
        (false, 2 * 45 + 2 * 9 + 2, 1 << 16, 3),
        (true, 4 * 45 + 4 * 9, 4097, 0),
    ] {
        let mut opt = Options {
            lzma1,
            prop,
            delta: [delta, 0, 0],
            ..base
        };
        opt.search.dict = dict;
        let mut frame = vec![];
        encode(data.as_slice(), &mut frame, opt).unwrap();
        let run = |frame: &[u8], capacity, limit| {
            let mut out = vec![];
            let mut meter = Meter::new(limit);
            let mut input = Input {
                r: BufReader::with_capacity(capacity, frame),
                meter: &mut meter,
                pos: 0,
                end: usize::MAX,
            };
            let result = raw(&mut input, &mut out, opt).map_err(|e| e.to_string());
            (result, out, meter.steps)
        };
        let whole = run(&frame, 8192, u64::MAX);
        assert_eq!(whole.0, Ok(()));
        assert!(whole.1 == data);
        assert!(whole == run(&frame, 16, u64::MAX));
        let half = whole.2 / 2;
        assert!(run(&frame, 8192, half) == run(&frame, 16, half));
        for k in 1..60 {
            let at = k * frame.len() / 60;
            assert!(run(&frame[..at], 8192, u64::MAX) == run(&frame[..at], 16, u64::MAX));
            let mut bad = frame.clone();
            bad[at] ^= 1 << (k % 8);
            assert!(run(&bad, 8192, u64::MAX) == run(&bad, 16, u64::MAX), "{at}");
        }
    }
}
