use super::{container::*, model::*, *};
use io::{BufReader, Result};

struct Input<'a, R> {
    r: BufReader<R>,
    pos: usize,
    end: usize,
    meter: &'a mut Meter,
}
impl<R: Read> Input<'_, R> {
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
    fn byte(&mut self) -> Result<u8> {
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
impl<R: Read> Bits for Range<'_, '_, R> {
    fn split(&mut self, p: Option<u16>, _: usize) -> Result<usize> {
        let bound = p.map_or(self.range >> 1, |prob| (self.range >> 11) * prob as u32);
        let bit = self.code >= bound;
        if bit {
            self.code -= bound;
            self.range = if p.is_none() {
                bound
            } else {
                self.range - bound
            }
        } else {
            self.range = bound
        }
        require(self.code < self.range)?;
        if self.range < TOP {
            self.range <<= 8;
            self.code = self.code << 8 | u32::from(self.input.byte()?);
        }
        Ok(bit as usize)
    }
}

enum Check {
    None,
    C32(u32),
    C64(u64),
    Sha(Box<dyn bu_hash::Digest>),
    Reserved(usize),
}
impl Check {
    fn new(id: u8) -> Self {
        match id {
            0 => Self::None,
            1 => Self::C32(0),
            4 => Self::C64(0),
            10 => Self::Sha(bu_hash::new("sha256", None).unwrap()),
            _ => Self::Reserved(4 << ((id - 1) / 3)),
        }
    }
    fn update(&mut self, data: &[u8]) {
        match self {
            Self::C32(n) => *n = bu_crc::crc32(*n, data),
            Self::C64(n) => *n = bu_crc::crc64(*n, data),
            Self::Sha(h) => h.update(data),
            _ => (),
        }
    }
    fn verify(self, i: &mut Input<impl Read>) -> Result<()> {
        let expected = match self {
            Self::None => return Ok(()),
            Self::C32(n) => n.to_le_bytes().to_vec(),
            Self::C64(n) => n.to_le_bytes().to_vec(),
            Self::Sha(h) => h.finish(),
            Self::Reserved(n) => {
                i.fill(&mut vec![0; n])?;
                return Err(error("Unsupported integrity check"));
            }
        };
        for b in expected {
            require(i.byte()? == b)?
        }
        Ok(())
    }
}

// History stores the raw LZMA bytes. Delta reversal (.xz 5.3.3) must
// precede the integrity check but must never feed back into this ring.
struct Window<'a, W> {
    out: &'a mut W,
    history: Vec<u8>,
    size: usize,
    pos: usize,
    total: u64,
    buf: Vec<u8>,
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
            total: 0,
            buf: Vec::with_capacity(16384),
            delta: delta.into_iter().map(|d| (d, [0; 256])).collect(),
            check: Check::new(check),
        })
    }
    fn get(&self, d: usize) -> Result<u8> {
        require(d <= self.pos && d <= self.size)?;
        Ok(self.history[(self.pos - d) % self.size])
    }
    fn flush(&mut self) -> Result<()> {
        self.out.write_all(&self.buf)?;
        self.check.update(&self.buf);
        self.buf.clear();
        Ok(())
    }
    fn push(&mut self, mut b: u8) -> Result<()> {
        if self.pos < self.size {
            if self.history.len() == self.history.capacity() {
                self.history
                    .try_reserve_exact(self.history.len().max(4096).min(self.size - self.pos))
                    .map_err(|_| error("Memory allocation failed"))?;
            }
            self.history.push(b)
        } else {
            self.history[self.pos % self.size] = b
        }
        self.pos += 1;
        for (dist, ring) in &mut self.delta {
            let p = self.total as usize;
            b = b.wrapping_add(ring[p.wrapping_sub(*dist) & 255]);
            ring[p & 255] = b;
        }
        self.total += 1;
        self.buf.push(b);
        if self.buf.len() == self.buf.capacity() {
            self.flush()?
        }
        Ok(())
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
                return require(!chunk && (len == u64::MAX || left == 0) && rc.code == 0);
            }
            let n = token.len();
            require(n as u64 <= left)?;
            rc.input.meter.charge(n)?;
            left -= n as u64;
            state.advance(token);
            if let Token::Literal(b) = token {
                self.push(b)?
            } else {
                for _ in 0..n {
                    self.push(self.get(state.reps[0])?)?
                }
            }
        }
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
                self.pos = 0;
                self.history.clear();
                prop = None
            } else {
                require(self.pos != 0)?
            }
            if control <= 2 {
                let n = i.size()?;
                i.meter.charge(n)?;
                for _ in 0..n {
                    self.push(i.byte()?)?
                }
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
    require(i.maybe()?.is_none())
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
    loop {
        let b = i.byte()?;
        if b == 0 {
            break;
        }
        let start = i.pos - 1;
        let mut bytes = vec![0; (1 + b as usize) * 4];
        bytes[0] = b;
        i.fill(&mut bytes[1..])?;
        let desc = block(&bytes)?;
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
        window.check.verify(i)?;
        record.clear();
        put(&mut record, (i.pos - start - padding) as u64);
        put(&mut record, window.total);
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

pub fn read(r: impl Read, mut out: impl Write, opt: Options, meter: &mut Meter) -> Result<()> {
    let mut i = Input {
        r: BufReader::new(r),
        meter,
        pos: 0,
        end: usize::MAX,
    };
    let b = i.maybe()?.ok_or_else(|| error(FORMAT))?;
    if opt.format == Format::Lzma || b != MAGIC[0] {
        if opt.format == Format::Xz {
            return Err(error(FORMAT));
        }
        return legacy(&mut i, &mut out, opt, b);
    }
    loop {
        stream(&mut i, &mut out, opt)?;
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
