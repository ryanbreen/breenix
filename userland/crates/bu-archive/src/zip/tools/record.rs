//! Single-disk ZIP records, PKWARE APPNOTE §§4.3.7–16 and 4.5.3.
use super::*;
use std::io::SeekFrom;

const LIMIT: u64 = u32::MAX as u64;
const DESCRIPTOR: u16 = 8;

/// The output archive could not be created. Displays as the cause alone.
#[derive(Debug)]
pub(super) struct Create(pub io::Error);
impl std::fmt::Display for Create {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}
impl std::error::Error for Create {}

pub(super) enum Input {
    Original,
    File(PathBuf),
    Stdin,
    Bytes(Vec<u8>),
}

pub(super) struct Item {
    pub entry: Member,
    pub updating: bool,
    input: Input,
    level: u8,
}

#[derive(Default)]
pub(super) struct Archive {
    pub items: Vec<Item>,
    pub comment: Vec<u8>,
    pub source: Option<File>,
    pub progress: Option<Box<dyn Write>>,
    pub read_comment: bool,
}

pub(super) enum Output<'a> {
    File(&'a mut File),
    Stream(&'a mut dyn Write),
}
impl Output<'_> {
    fn writer(&mut self) -> &mut dyn Write {
        match self {
            Self::File(f) => *f,
            Self::Stream(w) => *w,
        }
    }
}

fn short(v: usize) -> Result<[u8; 2]> {
    Ok(u16::try_from(v)
        .map_err(|_| bad("ZIP field too long"))?
        .to_le_bytes())
}
fn long(v: u64) -> [u8; 4] {
    (v.min(LIMIT) as u32).to_le_bytes()
}

// Offsets and sizes in an existing ZIP64 field describe the old layout.
// Preserve all other fields, including timestamps and unknown extensions.
fn without_zip64(mut fields: &[u8]) -> Result<Vec<u8>> {
    let mut kept = Vec::new();
    while !fields.is_empty() {
        let [id, high, lo, hi, ..] = *fields else {
            return Err(bad("short ZIP extra field"));
        };
        let len = 4 + usize::from(u16::from_le_bytes([lo, hi]));
        let (field, rest) = fields
            .split_at_checked(len)
            .ok_or_else(|| bad("short ZIP extra field"))?;
        if [id, high] != [1, 0] {
            kept.extend(field);
        }
        fields = rest;
    }
    Ok(kept)
}

fn header(e: &Member, wide: bool, offset: Option<u64>, extra: &[u8]) -> Result<Vec<u8>> {
    let mut h = Vec::new();
    let mut ext = Vec::new();
    let large_offset = offset.is_some_and(|n| n >= LIMIT);
    let needed = if wide || large_offset {
        e.needed.max(45)
    } else {
        e.needed
    };
    if wide || large_offset {
        ext.extend([1, 0, 0, 0]);
        if wide {
            ext.extend(e.size.to_le_bytes());
            ext.extend(e.compressed.to_le_bytes());
        }
        if let Some(n) = offset.filter(|_| large_offset) {
            ext.extend(n.to_le_bytes());
        }
        ext[2] = (ext.len() - 4) as u8;
    }
    ext.extend(extra);
    if offset.is_some() {
        h.extend(b"PK\x01\x02");
        h.extend(e.creator.to_le_bytes());
    } else {
        h.extend(b"PK\x03\x04");
    }
    h.extend(needed.to_le_bytes());
    h.extend(e.flags.to_le_bytes());
    h.extend(e.method.to_le_bytes());
    h.extend(e.dos.to_le_bytes());
    h.extend(e.crc.to_le_bytes());
    h.extend(long(if wide { LIMIT } else { e.compressed }));
    h.extend(long(if wide { LIMIT } else { e.size }));
    h.extend(short(e.name.len())?);
    h.extend(short(ext.len())?);
    if let Some(n) = offset {
        h.extend(short(e.comment.len())?);
        h.extend([0, 0]);
        h.extend(e.attr.to_le_bytes());
        h.extend(e.external.to_le_bytes());
        h.extend(long(n));
    }
    h.extend(&e.name);
    h.extend(ext);
    if offset.is_some() {
        h.extend(&e.comment);
    }
    Ok(h)
}

fn finish(
    out: &mut dyn Write,
    count: u64,
    start: u64,
    size: u64,
    wide: bool,
    comment: &[u8],
) -> Result<()> {
    if wide || count >= u16::MAX as u64 || start >= LIMIT || size >= LIMIT {
        out.write_all(b"PK\x06\x06")?;
        out.write_all(&44u64.to_le_bytes())?;
        out.write_all(&[45, 3, 45, 0])?;
        out.write_all(&[0; 8])?;
        for n in [count, count, size, start] {
            out.write_all(&n.to_le_bytes())?;
        }
        out.write_all(b"PK\x06\x07\0\0\0\0")?;
        out.write_all(&(start + size).to_le_bytes())?;
        out.write_all(&1u32.to_le_bytes())?;
    }
    out.write_all(b"PK\x05\x06\0\0\0\0")?;
    for _ in 0..2 {
        out.write_all(&(count.min(u16::MAX as u64) as u16).to_le_bytes())?;
    }
    out.write_all(&long(size))?;
    out.write_all(&long(start))?;
    out.write_all(&short(comment.len())?)?;
    out.write_all(comment)?;
    out.flush()
}

// Raw DEFLATE has no checksum of its own. Account for just the bytes
// consumed and emitted, even on short reads and partial writes.
struct Checked<R> {
    reader: R,
    crc: u32,
}
impl<R: Read> Read for Checked<R> {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        let n = self.reader.read(buf)?;
        self.crc = bu_crc::crc32(self.crc, &buf[..n]);
        Ok(n)
    }
}
struct Counted<'a> {
    out: &'a mut dyn Write,
    size: u64,
}
impl Write for Counted<'_> {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        let n = self.out.write(buf)?;
        self.size += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> Result<()> {
        self.out.flush()
    }
}
fn payload(e: &mut Member, reader: impl Read, out: &mut dyn Write, level: u8) -> Result<()> {
    let mut input = Checked { reader, crc: 0 };
    let mut dest = Counted { out, size: 0 };
    e.size = if e.method == 8 {
        bu_flate::encode(&mut input, &mut dest, bu_flate::Format::Raw, level, None, 0)?.size
    } else {
        io::copy(&mut input, &mut dest)?
    };
    e.crc = input.crc;
    e.compressed = dest.size;
    Ok(())
}

// bu-flate falls back to stored blocks, so allow for block headers
// before committing to a local header near the classic size boundary.
fn reserve_wide(size: u64) -> bool {
    size.saturating_add(size.div_ceil(65535) * 6) >= LIMIT
}

fn file_entry(e: &mut Member, mut input: File, out: &mut File, level: u8) -> Result<(u64, bool)> {
    let wide = reserve_wide(input.metadata()?.len());
    let start = out.stream_position()?;
    let local = header(e, wide, None, &[])?;
    out.write_all(&local)?;
    payload(e, &mut input, out, level)?;
    if e.method == 8 && e.compressed >= e.size {
        // A regular file can be rewound when compression didn't pay off.
        let original = (e.size, e.crc);
        input.rewind()?;
        out.seek(SeekFrom::Start(start + local.len() as u64))?;
        e.method = 0;
        e.needed = 10;
        payload(e, input, out, level)?;
        if original != (e.size, e.crc) {
            return Err(bad("input changed while storing ZIP member"));
        }
        out.set_len(start + local.len() as u64 + e.compressed)?;
    }
    if !wide && e.size.max(e.compressed) >= LIMIT {
        return Err(bad("file grew beyond classic ZIP size"));
    }
    let end = start + local.len() as u64 + e.compressed;
    out.seek(SeekFrom::Start(start))?;
    out.write_all(&header(e, wide, None, &[])?)?;
    out.seek(SeekFrom::Start(end))?;
    Ok((end - start, wide))
}

fn stream_entry(
    e: &mut Member,
    mut input: impl Read,
    size: Option<u64>,
    out: &mut dyn Write,
    level: u8,
) -> Result<(u64, bool)> {
    // A single block plus lookahead suffices to choose store for short
    // inputs and to emit their complete local headers without seeking.
    let mut prefix = Vec::new();
    input.by_ref().take(65536).read_to_end(&mut prefix)?;
    if prefix.len() < 65536 {
        let mut packed = Vec::new();
        payload(e, prefix.as_slice(), &mut packed, level)?;
        if e.compressed >= e.size {
            e.method = 0;
            e.needed = 10;
            e.compressed = e.size;
            packed = prefix;
        }
        let local = header(e, false, None, &[])?;
        out.write_all(&local)?;
        out.write_all(&packed)?;
        return Ok((local.len() as u64 + e.compressed, false));
    }
    let wide = size.is_none_or(reserve_wide);
    e.flags |= DESCRIPTOR;
    e.needed = 20;
    // Stored data has no end marker. A pipe reader needs the length
    // up front to locate the descriptor.
    if let (0, Some(len)) = (e.method, size) {
        e.size = len;
        e.compressed = len;
    }
    let local = header(e, wide, None, &[])?;
    out.write_all(&local)?;
    payload(e, prefix.as_slice().chain(input), out, level)?;
    if e.method == 0 && size.is_some_and(|len| len != e.size) {
        return Err(bad("file size changed while storing"));
    }
    if !wide && e.size.max(e.compressed) >= LIMIT {
        return Err(bad("file grew beyond classic ZIP size"));
    }
    out.write_all(b"PK\x07\x08")?;
    out.write_all(&e.crc.to_le_bytes())?;
    for n in [e.compressed, e.size] {
        if wide {
            out.write_all(&n.to_le_bytes())?;
        } else {
            out.write_all(&long(n))?;
        }
    }
    Ok((
        local.len() as u64 + e.compressed + if wide { 24 } else { 16 },
        wide,
    ))
}
fn dos(t: i64) -> Result<u32> {
    let date = zone()
        .format(
            Timestamp::new(t, 0).map_err(|_| bad("bad timestamp"))?,
            "%Y %m %d %H %M %S",
        )
        .map_err(|_| bad("bad timestamp"))?;
    let mut values = date
        .split_whitespace()
        .map(|s| s.parse::<u32>().map_err(|_| bad("bad timestamp")));
    let mut next = || values.next().ok_or_else(|| bad("bad timestamp"))?;
    let year = next()?.clamp(1980, 2107);
    Ok(((year - 1980) << 25)
        | (next()? << 21)
        | (next()? << 16)
        | (next()? << 11)
        | (next()? << 5)
        | (next()? / 2))
}
impl Item {
    pub fn is_new(&self) -> bool {
        !matches!(self.input, Input::Original)
    }
    pub fn new(name: Vec<u8>, input: Input, mode: u32, time: i64, level: u8) -> Result<Self> {
        if name.is_empty() || name.len() > PATH_LIMIT {
            return Err(bad("invalid member name"));
        }
        let kind = mode & TYPE;
        let entry = Member {
            name,
            creator: 0x31e,
            needed: if level > 0 { 20 } else { 10 },
            attr: 0,
            external: (mode << 16) | if kind == DIR { 16 } else { 0 },
            extra: vec![],
            local_extra: (0, 0),
            comment: vec![],
            flags: 0,
            method: if level > 0 { 8 } else { 0 },
            offset: 0,
            compressed: 0,
            size: 0,
            crc: 0,
            kind,
            mode: mode & 0o777,
            modified: Some(time),
            dos: dos(time)?,
        };
        Ok(Self {
            entry,
            input,
            level,
            updating: false,
        })
    }
    pub fn cost(&self) -> u64 {
        let e = &self.entry;
        76 + (2 * e.name.len() + e.extra.len() + e.comment.len()) as u64
            + u64::from(e.local_extra.1)
            + e.compressed
    }
    fn emit(&mut self, source: Option<&mut File>, out: &mut Output<'_>) -> Result<(u64, bool)> {
        let e = &mut self.entry;
        match &self.input {
            Input::File(path) => {
                let input = File::open(path)?;
                match out {
                    Output::File(f) => file_entry(e, input, f, self.level),
                    Output::Stream(w) => {
                        let size = input.metadata()?.len();
                        stream_entry(e, input, Some(size), *w, self.level)
                    }
                }
            }
            Input::Stdin => stream_entry(e, io::stdin().lock(), None, out.writer(), self.level),
            Input::Bytes(bytes) => stream_entry(
                e,
                bytes.as_slice(),
                Some(bytes.len() as u64),
                out.writer(),
                self.level,
            ),
            Input::Original => {
                let f = source.ok_or_else(|| bad("missing original archive"))?;
                f.seek(SeekFrom::Start(e.local_extra.0))?;
                let mut fields = vec![0; e.local_extra.1 as usize];
                f.read_exact(&mut fields)?;
                let wide = e.size.max(e.compressed) >= LIMIT;
                e.flags &= !DESCRIPTOR;
                let local = header(e, wide, None, &without_zip64(&fields)?)?;
                out.writer().write_all(&local)?;
                if io::copy(&mut f.take(e.compressed), out.writer())? != e.compressed {
                    return Err(bad("short ZIP member"));
                }
                Ok((local.len() as u64 + e.compressed, wide))
            }
        }
    }
    fn report(&self, out: &mut dyn Write) -> Result<()> {
        let e = &self.entry;
        out.write_all(if self.updating {
            b"updating: "
        } else {
            b"  adding: "
        })?;
        out.write_all(&e.name)?;
        let how = if e.method == 8 { "deflated" } else { "stored" };
        let saved = e.size.saturating_sub(e.compressed);
        writeln!(
            out,
            " ({how} {}%)",
            (saved * 100 + e.size / 2) / e.size.max(1)
        )
    }
}
impl Archive {
    pub fn open(mut file: File) -> Result<Self> {
        let dir = directory::Directory::read(
            &mut file,
            &mut Work {
                steps: 0,
                limit: u64::MAX,
            },
        )?;
        Ok(Self {
            items: dir
                .entries
                .into_iter()
                .map(|entry| Item {
                    entry,
                    input: Input::Original,
                    level: 0,
                    updating: false,
                })
                .collect(),
            comment: dir.comment,
            source: Some(file),
            ..Default::default()
        })
    }
    pub fn write(&mut self, mut out: Output<'_>, indices: &[usize]) -> Result<()> {
        let mut central = Vec::new();
        let mut offset = 0u64;
        let mut zip64 = false;
        for &index in indices {
            let item = &mut self.items[index];
            let (len, wide) = item.emit(self.source.as_mut(), &mut out)?;
            if item.is_new() {
                if let Some(log) = self.progress.as_mut() {
                    item.report(log)?;
                }
            }
            let e = &item.entry;
            central.extend(header(e, wide, Some(offset), &without_zip64(&e.extra)?)?);
            zip64 |= wide;
            offset += len;
        }
        // A stdin member consumes its bytes before -z reads the comment.
        if self.read_comment {
            self.comment.clear();
            for s in io::stdin().lock().split(b'\n') {
                let s = s?;
                if s == b"." {
                    break;
                }
                if !self.comment.is_empty() {
                    self.comment.extend(b"\r\n")
                }
                self.comment.extend(s);
                short(self.comment.len())?;
            }
        }
        out.writer().write_all(&central)?;
        finish(
            out.writer(),
            indices.len() as u64,
            offset,
            central.len() as u64,
            zip64,
            &self.comment,
        )
    }
    pub fn save(&mut self, dest: &Path, indices: &[usize], replace: bool) -> Result<()> {
        if dest == Path::new("-") {
            return self.write(Output::Stream(&mut io::stdout().lock()), indices);
        }
        let temp = dest.with_file_name(format!(".zip-{}", std::process::id()));
        if temp == dest {
            return Err(bad("reserved temporary path"));
        }
        let (guard, mut f) =
            bu_sys::ScratchFile::create_with_mode(temp, if replace { 0o600 } else { 0o666 })
                .map_err(|e| io::Error::new(e.kind(), Create(e)))?;
        self.write(Output::File(&mut f), indices)?;
        if replace {
            if let Some(file) = &self.source {
                f.set_permissions(file.metadata()?.permissions())?
            }
        }
        f.sync_all()?;
        drop(f);
        if replace {
            fs::rename(guard.path(), dest)
        } else {
            fs::hard_link(guard.path(), dest)
        }
    }
}
