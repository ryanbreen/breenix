//! POSIX pax, ustar and pax interchange formats (offsets, type flags,
//! octal fields, checksum, and length-prefixed records). GNU tar manual,
//! Tar Internals, Large or Negative Values, and Storing Sparse Files
//! (base 256, long links, old GNU extension blocks, and sparse pax).
use super::*;
pub(super) mod blocking;
pub(super) mod compare;
pub(super) mod dumpdir;
pub(super) mod edit;
pub(super) mod incremental;
mod keywords;
pub(crate) mod metadata;
pub(crate) mod sparse;
mod write;
pub(super) mod xattrs;
pub use write::header;

// Internal operation tags for the two long-only operations.
pub(super) const DELETE: u8 = 1;
pub(super) const TEST_LABEL: u8 = 2;

type Block = [u8; 512];
fn field(b: &[u8]) -> &[u8] {
    b.split(|&c| c == 0).next().unwrap_or_default()
}
fn value(b: &[u8]) -> Result<i64> {
    if b[0] & 128 != 0 {
        let mut n = if b[0] == 255 {
            -1i128
        } else {
            (b[0] & 127) as i128
        };
        for &c in &b[1..] {
            n = n * 256 + c as i128
        }
        return n.try_into().map_err(|_| bad("base-256 overflow"));
    }
    let s = field(b).trim_ascii();
    if s.is_empty() {
        Ok(0)
    } else {
        number(digits(s, 8)?)
    }
}
fn unsigned(b: &[u8]) -> Result<u64> {
    value(b)?.try_into().map_err(|_| bad("negative tar field"))
}
fn block(r: &mut impl Read) -> Result<Block> {
    let mut h = [0; 512];
    r.read_exact(&mut h)?;
    Ok(h)
}
fn checksum(h: &Block) -> u64 {
    h[..148]
        .iter()
        .chain(&h[156..])
        .map(|&b| u64::from(b))
        .sum::<u64>()
        + 8 * 32
}
// POSIX pax requires an unsigned sum. GNU tar's "Checksumming"
// compatibility rule also reads historical signed-char checksums.
pub(super) fn valid(h: &Block) -> bool {
    let Ok(stored) = unsigned(&h[148..156]) else {
        return false;
    };
    let sum = checksum(h);
    stored == sum || {
        let high = h[..148]
            .iter()
            .chain(&h[156..])
            .filter(|&&b| b >= 128)
            .count() as u64;
        sum.checked_sub(256 * high) == Some(stored)
    }
}

fn old_map(h: &Block, r: &mut impl Read) -> Result<Vec<(u64, u64)>> {
    let mut map = vec![];
    let mut extension;
    let mut rows = &h[386..482];
    let mut more = h[482];
    let mut blocks = 0;
    loop {
        for pair in rows.chunks_exact(24) {
            if pair[12] != 0 {
                map.push((unsigned(&pair[..12])?, unsigned(&pair[12..])?))
            }
        }
        if more == 0 {
            return Ok(map);
        }
        blocks += 1;
        if blocks > MAX_SPANS / 21 {
            return Err(bad("too many sparse extensions"));
        }
        extension = block(r)?;
        rows = &extension[..504];
        more = extension[504];
    }
}

#[derive(Default, Clone)]
pub struct Pax {
    xattrs: Option<Vec<xattrs::Attribute>>,
    dumpdir: Option<Vec<u8>>,
    extended: bool,
    atime: Option<(i64, i64)>,
    ctime: Option<(i64, i64)>,
    label: Option<Vec<u8>>,
    path: Option<Vec<u8>>,
    link: Option<Vec<u8>>,
    uid: Option<u32>,
    gid: Option<u32>,
    user: Option<Vec<u8>>,
    group: Option<Vec<u8>>,
    size: Option<u64>,
    time: Option<(i64, i64)>,
    real: Option<u64>,
    count: Option<u64>,
    map: Vec<u64>,
    major: Option<u64>,
}
fn timestamp(s: &[u8]) -> Result<(i64, i64)> {
    let neg = s.starts_with(b"-");
    let mut parts = s.strip_prefix(b"-").unwrap_or(s).splitn(2, |&c| c == b'.');
    let sec = i128::from(digits(parts.next().unwrap_or_default(), 10)?);
    let frac = parts.next().unwrap_or_default();
    if !frac.iter().all(u8::is_ascii_digit) {
        return Err(bad("invalid pax timestamp"));
    }
    let mut nano = 0i64;
    for i in 0..9 {
        nano = nano * 10 + i64::from(frac.get(i).copied().unwrap_or(b'0') - b'0')
    }
    let sec = if neg && nano != 0 {
        nano = 1_000_000_000 - nano;
        -sec - 1
    } else if neg {
        -sec
    } else {
        sec
    };
    Ok((sec.try_into().map_err(|_| bad("pax time overflow"))?, nano))
}
impl Pax {
    fn parse(
        &mut self,
        mut b: &[u8],
        rules: Option<&keywords::Keywords>,
        attrs: Option<&xattrs::Policy>,
    ) -> Result<()> {
        self.extended = true;
        while !b.is_empty() {
            let split = b
                .iter()
                .position(|&c| c == b' ')
                .ok_or_else(|| bad("missing pax length"))?;
            let len = number::<usize>(digits(&b[..split], 10)?)?;
            if len < split + 4 || len > b.len() || b[len - 1] != b'\n' {
                return Err(bad("invalid pax length"));
            }
            let row = &b[split + 1..len - 1];
            b = &b[len..];
            let eq = row
                .iter()
                .position(|&c| c == b'=')
                .ok_or_else(|| bad("invalid pax key"))?;
            if rules.is_some_and(|r| r.deleted(&row[..eq])) {
                continue;
            }
            let v = &row[eq + 1..];
            let decimal = || digits(v, 10);
            match &row[..eq] {
                b"GNU.dumpdir" => self.dumpdir = Some(v.to_vec()),
                b"GNU.volume.label" => self.label = Some(v.to_vec()),
                b"path" | b"GNU.sparse.name" => self.path = (!v.is_empty()).then(|| v.to_vec()),
                b"linkpath" => self.link = (!v.is_empty()).then(|| v.to_vec()),
                b"uname" => self.user = Some(v.to_vec()),
                b"gname" => self.group = Some(v.to_vec()),
                b"uid" => self.uid = Some(number(decimal()?)?),
                b"gid" => self.gid = Some(number(decimal()?)?),
                b"mtime" => self.time = Some(timestamp(v)?),
                b"atime" => self.atime = timestamp(v).ok(),
                b"ctime" => self.ctime = timestamp(v).ok(),
                b"size" => self.size = Some(decimal()?),
                b"GNU.sparse.size" | b"GNU.sparse.realsize" => self.real = Some(decimal()?),
                b"GNU.sparse.numblocks" => self.count = Some(decimal()?),
                b"GNU.sparse.major" => self.major = Some(decimal()?),
                b"GNU.sparse.map" | b"GNU.sparse.offset" | b"GNU.sparse.numbytes" => {
                    for field in v.split(|&c| c == b',') {
                        if self.map.len() >= MAX_SPANS * 2 {
                            return Err(bad("too many sparse extents"));
                        }
                        self.map.push(digits(field, 10)?)
                    }
                }
                key => {
                    if let (Some(policy), Some(name)) = (attrs, key.strip_prefix(xattrs::PREFIX)) {
                        // Even a fully filtered set replaces old attributes on overwrite.
                        let records = self.xattrs.get_or_insert_with(Vec::new);
                        if let Some(attr) = policy.decode(name, v)? {
                            records.push(attr);
                        }
                    }
                }
            }
        }
        Ok(())
    }
    fn apply(self, e: &mut Entry, r: &mut impl Read) -> Result<()> {
        if let Some(name) = self.path {
            e.name = name
        }
        if let Some(link) = self.link {
            e.link = link
        }
        if let Some(user) = self.user {
            e.user = user
        }
        if let Some(group) = self.group {
            e.group = group
        }
        e.uid = self.uid.unwrap_or(e.uid);
        e.gid = self.gid.unwrap_or(e.gid);
        e.precise_time = self.time.is_some();
        e.mtime = self.time.unwrap_or(e.mtime);
        e.stored = self.size.unwrap_or(e.stored);
        e.size = e.stored;
        if let Some(real) = self.real {
            e.size = real;
            e.spans = Some(match self.major.unwrap_or(0) {
                0 => {
                    if self.map.len() % 2 != 0
                        || self.count.is_some_and(|n| n != self.map.len() as u64 / 2)
                    {
                        return Err(bad("invalid pax sparse count"));
                    }
                    self.map.chunks_exact(2).map(|v| (v[0], v[1])).collect()
                }
                1 => pax_map(r, &mut e.stored)?,
                _ => return Err(bad("unknown pax sparse version")),
            })
        }
        Ok(())
    }
}

fn pax_map(r: &mut impl Read, size: &mut u64) -> Result<Vec<(u64, u64)>> {
    let mut line = [0; 20];
    let mut used = 0;
    let mut read = || -> Result<u64> {
        for i in 0..=line.len() {
            if used >= *size {
                return Err(bad("truncated sparse map"));
            }
            let mut c = [0];
            r.read_exact(&mut c)?;
            used += 1;
            if c[0] == b'\n' {
                return digits(&line[..i], 10);
            }
            if i == line.len() {
                break;
            }
            line[i] = c[0]
        }
        Err(bad("sparse number too long"))
    };
    let n = read()?;
    if n > MAX_SPANS as u64 {
        return Err(bad("too many sparse extents"));
    }
    let mut spans = Vec::new();
    for _ in 0..n {
        spans.push((read()?, read()?))
    }
    let extra = pad(used, 512);
    *size = size
        .checked_sub(used + extra)
        .ok_or_else(|| bad("invalid sparse size"))?;
    skip(r, extra)?;
    Ok(spans)
}
pub fn next(
    r: &mut Input<impl Read>,
    global: &mut Pax,
    failure: &mut Option<io::Error>,
    o: &Options,
) -> Result<Option<Entry>> {
    scan(r, global, failure, o, |_| {})
}

// Report archive-wide headers separately so deletion can retain
// a volume label or a default needed by a later member.
fn scan(
    r: &mut Input<impl Read>,
    global: &mut Pax,
    failure: &mut Option<io::Error>,
    o: &Options,
    mut preserve: impl FnMut(std::ops::Range<u64>),
) -> Result<Option<Entry>> {
    // POSIX pax extended header precedence. A later global record
    // changes defaults. Apply this member's local keys last.
    let rules = &o.metadata.pax;
    if r.pos == 0 && !rules.global.is_empty() {
        global.parse(&rules.global, None, None)?;
    }
    let mut extensions = Vec::new();
    let mut long_header = None;
    let mut budget = EXT_LIMIT;
    loop {
        let start = r.pos;
        let mut h = match block(r) {
            Err(e)
                if e.kind() == io::ErrorKind::UnexpectedEof
                    && r.pos == start
                    && budget == EXT_LIMIT =>
            {
                o.marker(start / 512, "End of File")?;
                // GNU tar 1.35, eof capture. EOF at a member boundary
                // differs from a short header, payload, or extension.
                if start == 0 || o.op != b't' && !o.blocking.ignore_zeros {
                    return Err(e);
                }
                return Ok(None);
            }
            result => result?,
        };
        if start == 0 && o.metadata.label.is_some() && !matches!(h[156], b'g' | b'V') {
            label_check(o, None, 0)?;
        }
        if h == [0; 512] {
            if !extensions.is_empty() {
                return Err(bad("incomplete tar end marker"));
            }
            let position = r.pos;
            o.marker(position / 512 - 1, "Block of NULs")?;
            if o.blocking.ignore_zeros {
                continue;
            }
            match block(r) {
                Ok(next) if next == [0; 512] => {}
                Ok(_) => eprintln!("tar: A lone zero block at {}", position / 512),
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof && r.pos == position => {
                    eprintln!("tar: A lone zero block at {}", position / 512)
                }
                Err(e) => return Err(e),
            }
            return Ok(None);
        }
        if !valid(&h) {
            o.block_number(r.pos / 512)?;
            if r.pos == 512 {
                let error =
                    bad("This does not look like a tar archive\ntar: Skipping to next header");
                // Reject an unrecognized archive before extraction.
                if o.op != b't' {
                    return Err(error);
                }
                failure.get_or_insert(error);
            }
            failure.get_or_insert_with(|| bad("Skipping to next header"));
            // The size and per-member extensions belong to a lost header.
            // Scan aligned blocks without trusting that size or seeking.
            extensions.clear();
            long_header = None;
            budget = EXT_LIMIT;
            loop {
                let start = r.pos;
                h = match block(r) {
                    Err(e) if e.kind() == io::ErrorKind::UnexpectedEof && r.pos == start => {
                        o.marker(start / 512, "End of File")?;
                        return Err(e);
                    }
                    result => result?,
                };
                if h == [0; 512] {
                    o.marker(start / 512, "Block of NULs")?;
                    if o.blocking.ignore_zeros {
                        continue;
                    }
                    h = block(r)?;
                    if h == [0; 512] {
                        return Ok(None);
                    }
                }
                if valid(&h) {
                    break;
                }
            }
        }
        let size = unsigned(&h[124..136])?;
        let flag = h[156];
        if matches!(flag, b'L' | b'K' | b'g' | b'x' | b'V') {
            let start = r.pos - 512;
            let payload = bytes(r, size, budget)?;
            budget = budget
                .checked_sub(payload.len() + 512)
                .ok_or_else(|| bad("excess tar metadata"))?;
            skip(r, pad(size, 512))?;
            if matches!(flag, b'g' | b'V') {
                preserve(start..r.pos);
            } else if matches!(flag, b'L' | b'K') {
                // GNU tar 1.35 counts from the first long-name or long-link
                // header. A pax extension does not move the displayed block.
                long_header.get_or_insert(start / 512);
            }
            match flag {
                b'g' => {
                    // Only per-member headers supply xattrs (x-global).
                    global.parse(&payload, Some(rules), None)?;
                    if start == 0 {
                        label_check(o, global.label.as_deref(), value(&h[136..148])?)?;
                    }
                    if global.dumpdir.is_some() {
                        return Err(bad("global dumpdir is unsafe"));
                    }
                }
                b'V' => label_check(o, Some(field(&h[..100])), value(&h[136..148])?)?,
                _ => extensions.push((flag, payload)),
            }
            continue;
        }
        let mut local = global.clone();
        for (kind, payload) in extensions {
            match kind {
                b'L' => local.path = Some(field(&payload).to_vec()),
                b'K' => local.link = Some(field(&payload).to_vec()),
                _ => local.parse(&payload, Some(rules), o.xattrs.enabled.then_some(&o.xattrs))?,
            }
        }
        if !rules.local.is_empty() {
            local.parse(&rules.local, None, None)?;
        }
        let mut name = field(&h[..100]).to_vec();
        if &h[257..263] == b"ustar\0" && h[345] != 0 {
            name = [field(&h[345..500]), b"/", &name].concat()
        }
        let kind = match flag {
            0 | b'0' if name.ends_with(b"/") => DIR,
            0 | b'0' | b'7' | b'1' | b'S' => FILE,
            b'2' => SYM,
            b'3' => CHAR,
            b'4' => BLOCK,
            b'5' | b'D' => DIR,
            b'6' => FIFO,
            b'M' => return Err(bad("multi-volume members are not supported")),
            _ => return Err(bad("unknown tar member type")),
        };
        let mut e = Entry {
            has_xattrs: local.xattrs.is_some(),
            xattrs: local.xattrs.take().unwrap_or_default(),
            tar_format: if local.extended {
                "posix"
            } else {
                match &h[257..263] {
                    b"ustar " => "gnu",
                    b"ustar\0" => "ustar",
                    _ => "v7",
                }
            },
            atime: local.atime,
            ctime: local.ctime,
            header_block: long_header.unwrap_or(r.pos / 512 - 1),
            name,
            mode: kind | (unsigned(&h[100..108])? as u32 & 0o7777),
            uid: number(unsigned(&h[108..116])?)?,
            gid: number(unsigned(&h[116..124])?)?,
            user: field(&h[265..297]).to_vec(),
            group: field(&h[297..329]).to_vec(),
            mtime: (value(&h[136..148])?, 0),
            hard: flag == b'1',
            link: field(&h[157..257]).to_vec(),
            stored: size,
            ..Entry::default()
        };
        if matches!(kind, CHAR | BLOCK) {
            e.rdev = cpio::dev(unsigned(&h[329..337])?, unsigned(&h[337..345])?)
        }
        e.dumpdir = local.dumpdir.take();
        local.apply(&mut e, r)?;
        if flag == b'D' {
            if e.dumpdir.is_some() || e.spans.is_some() {
                return Err(bad("conflicting dumpdir metadata"));
            }
            // A GNU inventory is a member body. Only restore and detailed
            // incremental listings need its records. Grow with actual input
            // so a short stream cannot allocate the declared size up front.
            if o.incremental && (o.op == b'x' || o.op == b't' && o.display.detailed) {
                if e.stored > unpack::METADATA_LIMIT as u64 {
                    return Err(bad("archive metadata too large"));
                }
                let mut data = Vec::new();
                exact(r, &mut data, e.stored)?;
                e.dumpdir = Some(data);
            } else {
                skip(r, e.stored)?;
            }
            skip(r, pad(e.stored, 512))?;
            e.stored = 0;
        }
        if let Some(data) = &e.dumpdir {
            if kind != DIR || e.spans.is_some() || e.stored != 0 {
                return Err(bad("invalid dumpdir member"));
            }
            dumpdir::validate(data)?;
        }
        if flag == b'S' {
            e.size = unsigned(&h[483..495])?;
            e.spans = Some(old_map(&h, r)?)
        }
        return Ok(Some(e));
    }
}

fn label_check(o: &Options, actual: Option<&[u8]>, time: i64) -> Result<()> {
    if let Some(want) = &o.metadata.label {
        if !actual.is_some_and(|name| bu_walk::matches_bytes(want, name, false)) {
            let mut err = io::stderr().lock();
            if let Some(name) = actual {
                err.write_all(
                    &[
                        "tar: Volume ‘".as_bytes(),
                        name,
                        "’ does not match ‘".as_bytes(),
                    ]
                    .concat(),
                )?;
            } else {
                err.write_all("tar: Archive not labeled to match ‘".as_bytes())?;
            }
            err.write_all(want)?;
            err.write_all("’\n".as_bytes())?;
            return Err(bad("Error is not recoverable: exiting now"));
        }
    }
    if let Some(name) = actual.filter(|_| o.op == b't') {
        let mut label = name.to_vec();
        if o.verbose {
            label.extend_from_slice(b"--Volume Header--");
        }
        let e = Entry {
            tar_format: "volume",
            mtime: (time, 0),
            ..Entry::default()
        };
        display::listing(o, &e, 0, &label)?;
    }
    Ok(())
}

// GNU tar manual, Tape Files and Tar Internals. Inspect the volume
// header only, even if the first member has an enormous body.
pub(super) fn test_label(o: &Options, r: &mut impl Read) -> Result<ExitCode> {
    let h = block(r)?;
    let label = if h == [0; 512] {
        None
    } else if !valid(&h) {
        return Err(bad("This does not look like a tar archive"));
    } else {
        match h[156] {
            b'V' => Some(field(&h[..100]).to_vec()),
            b'g' => {
                let mut global = Pax::default();
                global.parse(&bytes(r, unsigned(&h[124..136])?, EXT_LIMIT)?, None, None)?;
                global.label
            }
            _ => None,
        }
    };
    if let Some(name) = &label {
        if o.verbose || o.files.is_empty() {
            let mut out = io::stdout().lock();
            out.write_all(name)?;
            out.write_all(b"\n")?;
        }
    }
    if o.files.is_empty() || o.files.iter().any(|p| Some(p.name()) == label.as_deref()) {
        return Ok(ExitCode::SUCCESS);
    }
    if o.verbose {
        eprintln!("tar: Archive label mismatch");
    }
    if o.files
        .iter()
        .any(|p| p.name().iter().any(|c| b"*?[".contains(c)))
    {
        eprintln!("tar: Pattern matching characters used in file names");
        eprintln!("tar: Use --wildcards to enable pattern matching, or --no-wildcards to suppress this warning");
    }
    Ok(ExitCode::FAILURE)
}

// Unlike listing, both compare and delete must account for each operand.
struct Selection<'a> {
    opts: &'a Options,
    found: Vec<bool>,
}
impl<'a> Selection<'a> {
    fn new(opts: &'a Options) -> Self {
        Self {
            opts,
            found: vec![false; opts.files.len()],
        }
    }
    fn select(&mut self, name: &[u8]) -> Option<&'a Path> {
        if self.opts.selection.excluded_for_compare_or_delete(name) {
            return None;
        }
        if self.opts.files.is_empty() {
            return (self.opts.op == b'd').then_some(self.opts.dir.as_path());
        }
        let mut base = None;
        for (operand, seen) in self.opts.files.iter().zip(&mut self.found) {
            let p = operand.name();
            let p = p.strip_suffix(b"/").unwrap_or(p);
            if name == p || name.strip_prefix(p).is_some_and(|s| s.starts_with(b"/")) {
                *seen = true;
                base.get_or_insert(operand.base.as_path());
            }
        }
        base
    }
    fn finish(self) -> Result<()> {
        let mut missing = false;
        for (operand, seen) in self.opts.files.iter().zip(self.found) {
            if !seen {
                missing = true;
                io::stderr()
                    .write_all(&[b"tar: ", operand.name(), b": Not found in archive\n"].concat())?;
            }
        }
        if missing {
            return Err(bad("Exiting with failure status due to previous errors"));
        }
        Ok(())
    }
}
