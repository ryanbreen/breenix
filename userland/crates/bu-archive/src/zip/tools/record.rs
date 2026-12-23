//! ZIP records, PKWARE APPNOTE §§4.3.7–16 and 4.5.3.
use super::options::{Ends, Method};
use super::report::{Dots, Progress};
use super::volumes::{Source, Volumes, MARKER};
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

/// What happens to an entry, as its line says. `Keep` says nothing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Verb {
    Keep,
    Add,
    Update,
    Freshen,
    Delete,
    Copy,
}

pub(super) struct Item {
    pub entry: Member,
    pub verb: Verb,
    /// The file system object behind a new entry, for messages and -m.
    pub path: Option<PathBuf>,
    /// That object as it was when it was read.
    pub read: Option<fs::Metadata>,
    /// An operand names this entry, so -c asks for its comment.
    pub picked: bool,
    /// The entry that this one replaces, kept if the file can't be read.
    pub old: Option<Box<Item>>,
    pub ends: Option<Ends>,
    pub method: Method,
    /// The extra field of a new local header.
    pub local: Vec<u8>,
    /// Bytes in the file when it was found.
    pub length: u64,
    input: Input,
    level: u8,
}

#[derive(Default)]
pub(super) struct Archive {
    pub items: Vec<Item>,
    pub comment: Vec<u8>,
    pub source: Option<Source>,
    /// Bytes in front of the first entry, such as a self-extractor.
    pub stub: u64,
    pub progress: Option<Progress>,
}

pub(super) enum Output<'a> {
    File(&'a mut File),
    Stream(&'a mut dyn Write),
    /// Entries go through a scratch file, so their headers are final and
    /// can be kept whole when a volume fills up.
    Volumes(&'a mut Volumes, &'a mut File),
}
impl Output<'_> {
    fn writer(&mut self) -> &mut dyn Write {
        match self {
            Self::File(f) => *f,
            Self::Stream(w) => *w,
            Self::Volumes(v, _) => *v,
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

/// The local header, or with `place`, a volume and an offset in it, the central one.
fn header(e: &Member, wide: bool, place: Option<(u16, u64)>, extra: &[u8]) -> Result<Vec<u8>> {
    let offset = place.map(|p| p.1);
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
    if let Some((volume, n)) = place {
        h.extend(short(e.comment.len())?);
        h.extend(volume.to_le_bytes());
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

/// The records at the end of an archive in one file.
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
struct Checked<'a, R> {
    reader: R,
    crc: u32,
    size: u64,
    dots: Option<&'a mut Dots>,
}
impl<R: Read> Read for Checked<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        let n = self.reader.read(buf)?;
        self.crc = bu_crc::crc32(self.crc, &buf[..n]);
        self.size += n as u64;
        if let Some(dots) = &mut self.dots {
            dots.tick(self.size, n == 0 && !buf.is_empty())?;
        }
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
fn payload(
    e: &mut Member,
    reader: impl Read,
    out: &mut dyn Write,
    level: u8,
    dots: Option<&mut Dots>,
) -> Result<()> {
    let mut input = Checked {
        reader,
        crc: 0,
        size: 0,
        dots,
    };
    let mut dest = Counted { out, size: 0 };
    match e.method {
        8 => {
            bu_flate::encode(&mut input, &mut dest, bu_flate::Format::Raw, level, None, 0)?;
        }
        12 => bu_bzip2::encode(&mut input, &mut dest, level)?,
        _ => {
            io::copy(&mut input, &mut dest)?;
        }
    }
    e.size = input.size;
    e.crc = input.crc;
    e.compressed = dest.size;
    Ok(())
}
/// Set the fields that depend on the method that was used in the end.
fn settle(e: &mut Member, level: u8, text: bool) {
    e.attr = u16::from(e.method == 8 && text);
    // §4.4.4: bits 1 and 2 tell how hard DEFLATE tried.
    e.flags |= match (e.method, level) {
        (8, 8 | 9) => 2,
        (8, 1 | 2) => 4,
        _ => 0,
    };
}
fn store(e: &mut Member) {
    e.method = 0;
    e.needed = 10;
    e.flags = 0;
}

/// Text has a character that is neither a control nor only a separator, and
/// no control but the common ones. This is the rule of zlib's txtvsbin.txt.
fn is_text(data: &[u8]) -> bool {
    let binary = |b: &u8| matches!(b, 0..=6 | 14..=25 | 28..=31);
    let plain = |b: &u8| matches!(b, 9 | 10 | 13 | 32..);
    data.iter().any(plain) && !data.iter().any(binary)
}
/// How much of a file decides whether it holds text.
const SAMPLE: u64 = 32 << 10;

/// Convert the line ends of a text file on its way in.
struct Lines<R> {
    input: R,
    ends: Ends,
    /// A CR was read and may belong to a CR LF.
    held: bool,
    ready: Vec<u8>,
    at: usize,
}
impl<R: Read> Read for Lines<R> {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        while self.at == self.ready.len() {
            let mut data = [0; 16 << 10];
            let n = self.input.read(&mut data)?;
            self.ready.clear();
            self.at = 0;
            if n == 0 {
                if !std::mem::take(&mut self.held) {
                    return Ok(0);
                }
                self.ready.push(b'\r');
            }
            for &b in &data[..n] {
                match self.ends {
                    Ends::CrLf if b == b'\n' => self.ready.extend(b"\r\n"),
                    Ends::CrLf => self.ready.push(b),
                    Ends::Lf => {
                        if std::mem::take(&mut self.held) && b != b'\n' {
                            self.ready.push(b'\r');
                        }
                        if b == b'\r' {
                            self.held = true;
                        } else {
                            self.ready.push(b);
                        }
                    }
                }
            }
        }
        let n = buf.len().min(self.ready.len() - self.at);
        buf[..n].copy_from_slice(&self.ready[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}
fn converted<'a>(input: impl Read + 'a, ends: Option<Ends>) -> Box<dyn Read + 'a> {
    match ends {
        None => Box::new(input),
        Some(ends) => Box::new(Lines {
            input,
            ends,
            held: false,
            ready: Vec::new(),
            at: 0,
        }),
    }
}

// bu-flate falls back to stored blocks, so allow for block headers
// before committing to a local header near the classic size boundary.
fn reserve_wide(size: u64) -> bool {
    size.saturating_add(size.div_ceil(65535) * 6) >= LIMIT
}

/// How to pack one entry.
struct Job<'a> {
    level: u8,
    ends: Option<Ends>,
    local: &'a [u8],
    progress: Option<&'a mut Progress>,
}
impl Job<'_> {
    /// Judge the start of the data, and drop the conversion of a binary file.
    fn judge(&mut self, sample: &[u8]) -> Result<bool> {
        let text = is_text(sample);
        if !text && !sample.is_empty() {
            if let (Some(ends), Some(p)) = (self.ends, &mut self.progress) {
                let option: &[u8] = if ends == Ends::Lf { b"-ll" } else { b"-l" };
                p.interrupt(&[b"has binary so ", option, b" ignored"])?;
            }
            self.ends = None;
        }
        Ok(text)
    }
    fn dots(&mut self) -> Option<&mut Dots> {
        self.progress.as_mut().and_then(|p| p.dots())
    }
}

fn file_entry(
    e: &mut Member,
    mut input: File,
    out: &mut File,
    mut job: Job<'_>,
) -> Result<(u64, bool)> {
    let mut sample = Vec::new();
    (&input).take(SAMPLE).read_to_end(&mut sample)?;
    let text = job.judge(&sample)?;
    input.rewind()?;
    let size = input.metadata()?.len();
    let growth = if job.ends == Some(Ends::CrLf) { 2 } else { 1 };
    let wide = reserve_wide(size.saturating_mul(growth));
    let start = out.stream_position()?;
    let local = header(e, wide, None, job.local)?;
    out.write_all(&local)?;
    let (ends, level) = (job.ends, job.level);
    payload(e, converted(&input, ends), out, level, job.dots())?;
    // Deflate is judged by its text even when storing wins in the end.
    let attr = e.method == 8 && text;
    if e.method != 0 && e.compressed >= e.size {
        // A regular file can be rewound when compression didn't pay off.
        let original = (e.size, e.crc);
        input.rewind()?;
        out.seek(SeekFrom::Start(start + local.len() as u64))?;
        store(e);
        payload(e, converted(&input, ends), out, level, None)?;
        if original != (e.size, e.crc) {
            return Err(bad("input changed while storing ZIP member"));
        }
        out.set_len(start + local.len() as u64 + e.compressed)?;
    }
    settle(e, level, text);
    e.attr = u16::from(attr);
    if !wide && e.size.max(e.compressed) >= LIMIT {
        return Err(bad("file grew beyond classic ZIP size"));
    }
    let end = start + local.len() as u64 + e.compressed;
    out.seek(SeekFrom::Start(start))?;
    out.write_all(&header(e, wide, None, job.local)?)?;
    out.seek(SeekFrom::Start(end))?;
    Ok((end - start, wide))
}

fn stream_entry(
    e: &mut Member,
    mut input: impl Read,
    size: Option<u64>,
    out: &mut dyn Write,
    mut job: Job<'_>,
) -> Result<(u64, bool)> {
    // A single block plus lookahead suffices to choose store for short
    // inputs and to emit their complete local headers without seeking.
    let mut prefix = Vec::new();
    input.by_ref().take(65536).read_to_end(&mut prefix)?;
    let text = e.kind == FILE && job.judge(&prefix[..prefix.len().min(SAMPLE as usize)])?;
    let (ends, level) = (job.ends, job.level);
    let attr = u16::from(e.method == 8 && text);
    if prefix.len() < 65536 {
        let mut packed = Vec::new();
        let plain;
        (plain, prefix) = {
            let mut data = Vec::new();
            converted(prefix.as_slice(), ends).read_to_end(&mut data)?;
            (data.len() as u64, data)
        };
        payload(e, prefix.as_slice(), &mut packed, level, job.dots())?;
        if e.compressed >= plain {
            store(e);
            e.compressed = plain;
            packed = prefix;
        }
        settle(e, level, text);
        e.attr = attr;
        let local = header(e, false, None, job.local)?;
        out.write_all(&local)?;
        out.write_all(&packed)?;
        return Ok((local.len() as u64 + e.compressed, false));
    }
    // A conversion changes the size, which is then unknown until the end.
    let size = size.filter(|_| ends.is_none());
    let wide = size.is_none_or(reserve_wide);
    settle(e, level, text);
    e.flags |= DESCRIPTOR;
    e.needed = e.needed.max(20);
    // Stored data has no end marker. A pipe reader needs the length
    // up front to locate the descriptor.
    if let (0, Some(len)) = (e.method, size) {
        e.size = len;
        e.compressed = len;
    }
    let local = header(e, wide, None, job.local)?;
    out.write_all(&local)?;
    let data = converted(prefix.as_slice().chain(input), ends);
    payload(e, data, out, level, job.dots())?;
    if e.method == 0 && size.is_some_and(|len| len != e.size) {
        return Err(bad("file size changed while storing"));
    }
    if !wide && e.size.max(e.compressed) >= LIMIT {
        return Err(bad("file grew beyond classic ZIP size"));
    }
    out.write_all(MARKER)?;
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
            method: if level > 0 {
                Method::Deflate
            } else {
                Method::Store
            },
            verb: Verb::Add,
            path: None,
            read: None,
            picked: true,
            old: None,
            ends: None,
            local: Vec::new(),
            length: 0,
        })
    }
    pub fn original(entry: Member) -> Self {
        Self {
            entry,
            input: Input::Original,
            level: 0,
            method: Method::Store,
            verb: Verb::Keep,
            path: None,
            read: None,
            picked: false,
            old: None,
            ends: None,
            local: Vec::new(),
            length: 0,
        }
    }
    pub fn set_method(&mut self, method: Method) {
        self.method = method;
        (self.entry.method, self.entry.needed) = match method {
            Method::Store => (0, 10),
            Method::Deflate => (8, 20),
            Method::Bzip2 => (12, 46),
        };
    }
    /// Info-ZIP fields, §4.6: the local header has both times, and the
    /// directory only the time of the last change.
    pub fn owner_and_times(&mut self, meta: &fs::Metadata) {
        let owner = [
            &b"ux\x0b\x00\x01\x04"[..],
            &meta.uid().to_le_bytes(),
            &[4],
            &meta.gid().to_le_bytes(),
        ]
        .concat();
        let times = [meta.mtime(), meta.atime()].map(i32::try_from);
        if let [Ok(changed), Ok(read)] = times {
            let changed = changed.to_le_bytes();
            self.local.extend(b"UT\x09\x00\x03");
            self.local.extend(changed);
            self.local.extend(read.to_le_bytes());
            self.entry.extra.extend(b"UT\x05\x00\x03");
            self.entry.extra.extend(changed);
        }
        self.local.extend(&owner);
        self.entry.extra.extend(&owner);
    }
    pub fn method(&self) -> Method {
        self.method
    }
    pub fn input_size(&self) -> u64 {
        if self.is_new() {
            self.length
        } else {
            self.entry.size
        }
    }
    pub fn cost(&self) -> u64 {
        let e = &self.entry;
        76 + (2 * e.name.len() + e.extra.len() + e.comment.len()) as u64
            + u64::from(e.local_extra.1)
            + e.compressed
    }
    fn emit(
        &mut self,
        file: Option<File>,
        source: Option<&mut Source>,
        out: &mut Output<'_>,
        progress: Option<&mut Progress>,
    ) -> Result<(u64, bool)> {
        let e = &mut self.entry;
        let job = Job {
            level: self.level,
            ends: self.ends,
            local: &self.local,
            progress,
        };
        match &self.input {
            Input::File(_) => {
                let input = file.ok_or_else(|| bad("missing input file"))?;
                let meta = input.metadata()?;
                match out {
                    Output::File(f) if meta.is_file() => file_entry(e, input, f, job),
                    _ => {
                        let size = Some(meta.len()).filter(|_| meta.is_file());
                        stream_entry(e, input, size, out.writer(), job)
                    }
                }
            }
            Input::Stdin => stream_entry(e, io::stdin().lock(), None, out.writer(), job),
            Input::Bytes(bytes) => stream_entry(
                e,
                bytes.as_slice(),
                Some(bytes.len() as u64),
                out.writer(),
                job,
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
                f.seek(SeekFrom::Start(e.offset))?;
                if io::copy(&mut f.take(e.compressed), out.writer())? != e.compressed {
                    return Err(bad("short ZIP member"));
                }
                Ok((local.len() as u64 + e.compressed, wide))
            }
        }
    }
}
/// Read one line of a comment from standard input.
pub(super) fn answer() -> Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    if io::stdin().lock().read_until(b'\n', &mut line)? == 0 {
        return Ok(None);
    }
    if line.last() == Some(&b'\n') {
        line.pop();
    }
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    Ok(Some(line))
}
impl Archive {
    pub fn open(source: Source) -> Result<Self> {
        Self::open_with(source, false).map(|(archive, _, _)| archive)
    }
    /// With `loose`, accept a directory whose offsets are all off by the same
    /// distance, and entries whose headers disagree on the CRC. The distance
    /// and the indices of those entries come back.
    pub fn open_with(mut source: Source, loose: bool) -> Result<(Self, u64, Vec<usize>)> {
        let starts = source.starts();
        let dir = directory::Directory::read_with(
            &mut source,
            &mut Work {
                steps: 0,
                limit: u64::MAX,
            },
            &starts,
            loose,
        )?;
        // The marker of a split archive is written anew where it belongs.
        let mut stub = dir.stub;
        if stub == MARKER.len() as u64 {
            source.rewind()?;
            if bytes(&mut source, stub, MARKER.len())? == MARKER {
                stub = 0;
            }
        }
        let archive = Self {
            items: dir.entries.into_iter().map(Item::original).collect(),
            comment: dir.comment,
            source: Some(source),
            stub,
            progress: None,
        };
        Ok((archive, dir.shift, dir.mismatched))
    }
    /// Write the items at `indices` that aren't deleted. The status is 18
    /// when a file couldn't be read.
    pub fn write(&mut self, mut out: Output<'_>, indices: &[usize]) -> Result<u8> {
        let mut offset = self.stub;
        if let (Some(source), 1..) = (&mut self.source, self.stub) {
            source.rewind()?;
            if io::copy(&mut source.take(self.stub), out.writer())? != self.stub {
                return Err(bad("short archive"));
            }
        }
        let mut progress = self.progress.take();
        let mut written: Vec<(usize, (u16, u64), bool)> = Vec::new();
        for &index in indices {
            let item = &mut self.items[index];
            let volume = match &out {
                Output::Volumes(v, _) => v.place().0,
                _ => 0,
            };
            if let Some(p) = &mut progress {
                p.begin(item, volume)?;
                if item.verb == Verb::Delete {
                    p.finish(item)?;
                    continue;
                }
            }
            let mut file = None;
            if let Input::File(path) = &item.input {
                match (File::open(path), &mut progress) {
                    (Ok(f), _) => {
                        item.read = Some(f.metadata()?);
                        file = Some(f);
                    }
                    (Err(cause), Some(p)) => {
                        p.unreadable(item, cause)?;
                        item.path = None;
                        let Some(old) = item.old.take() else {
                            item.verb = Verb::Delete;
                            continue;
                        };
                        *item = *old;
                    }
                    (Err(e), None) => return Err(e),
                }
            }
            let source = self.source.as_mut();
            let (place, len, wide) = match &mut out {
                Output::Volumes(volumes, scratch) => {
                    scratch.set_len(0)?;
                    scratch.rewind()?;
                    let mut whole = Output::File(scratch);
                    let (len, wide) = item.emit(file, source, &mut whole, progress.as_mut())?;
                    // The header has to stand in one volume.
                    scratch.seek(SeekFrom::Start(26))?;
                    let sizes = bytes(*scratch, 4, 4)?;
                    let fields = u64::from(u16::from_le_bytes([sizes[0], sizes[1]]))
                        + u64::from(u16::from_le_bytes([sizes[2], sizes[3]]));
                    volumes.reserve(30 + fields)?;
                    volumes.filled.clear();
                    let place = volumes.place();
                    scratch.rewind()?;
                    io::copy(*scratch, *volumes)?;
                    if let Some(p) = &mut progress {
                        // The volume with the local header counts as open
                        // until the entry is complete.
                        if !volumes.filled.is_empty() {
                            volumes.filled.rotate_left(1);
                        }
                        p.closed(&volumes.filled)?;
                    }
                    (place, len, wide)
                }
                _ => {
                    let (len, wide) = item.emit(file, source, &mut out, progress.as_mut())?;
                    ((0, offset), len, wide)
                }
            };
            offset += len;
            if let Some(p) = &mut progress {
                p.finish(item)?;
                p.written(&item.entry);
            }
            written.push((index, place, wide));
        }
        let mut status = 0;
        if let Some(p) = &mut progress {
            // An input on stdin has been read by the time -c and -z read it.
            self.ask(p)?;
            status = p.end(written.len())?;
        }
        self.progress = progress;
        let mut central = Vec::new();
        for &(index, place, wide) in &written {
            let e = &self.items[index].entry;
            central.push(header(e, wide, Some(place), &without_zip64(&e.extra)?)?);
        }
        let zip64 = written.iter().any(|w| w.2);
        let size = central.iter().map(|c| c.len() as u64).sum();
        let count = written.len() as u64;
        let Output::Volumes(volumes, _) = &mut out else {
            let w = out.writer();
            for entry in &central {
                w.write_all(entry)?;
            }
            finish(w, count, offset, size, zip64, &self.comment)?;
            return Ok(status);
        };
        if zip64 || size >= LIMIT || count >= u16::MAX as u64 {
            return Err(bad("split archives can't hold ZIP64 records"));
        }
        let mut start = None;
        let (mut last, mut here) = (0, 0u16);
        for entry in &central {
            volumes.reserve(entry.len() as u64)?;
            let place = volumes.place();
            start.get_or_insert(place);
            if place.0 != last {
                (last, here) = (place.0, 0);
            }
            here += 1;
            volumes.write_all(entry)?;
        }
        volumes.reserve(22 + self.comment.len() as u64)?;
        let (this, _) = volumes.place();
        let (first, at) = start.unwrap_or(volumes.place());
        let mut end = b"PK\x05\x06".to_vec();
        end.extend(this.to_le_bytes());
        end.extend(first.to_le_bytes());
        end.extend(if this == last { here } else { 0 }.to_le_bytes());
        end.extend((count as u16).to_le_bytes());
        end.extend(long(size));
        end.extend(long(at));
        end.extend(short(self.comment.len())?);
        end.extend(&self.comment);
        volumes.write_all(&end)?;
        volumes.flush()?;
        Ok(status)
    }
    /// Read the comments that -c and -z ask for.
    fn ask(&mut self, p: &mut Progress) -> Result<()> {
        if p.ask_entries {
            for item in self
                .items
                .iter_mut()
                .filter(|i| i.picked && i.verb != Verb::Delete)
            {
                p.report
                    .say(&[b"Enter comment for ", &item.entry.name, b":\n"])?;
                let comment = answer()?.unwrap_or_default();
                if !comment.is_empty() {
                    short(comment.len())?;
                    item.entry.comment = comment;
                }
            }
        }
        if p.ask_archive {
            if !self.comment.is_empty() {
                p.report
                    .say(&[b"current zip file comment is:\n", &self.comment, b"\n"])?;
            }
            p.report
                .say(&[b"enter new zip file comment (end with .):\n"])?;
            let mut lines = Vec::new();
            while let Some(line) = answer()?.filter(|l| l != b".") {
                lines.push(line);
            }
            self.comment = lines.join(&b"\r\n"[..]);
            short(self.comment.len())?;
        }
        Ok(())
    }
    pub fn save(&mut self, dest: &Path, indices: &[usize], replace: bool) -> Result<()> {
        if dest == Path::new("-") {
            return self
                .write(Output::Stream(&mut io::stdout().lock()), indices)
                .map(drop);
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
            if let Some(source) = &self.source {
                f.set_permissions(source.metadata()?.permissions())?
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
