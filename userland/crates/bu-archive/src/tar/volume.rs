//! GNU tar 1.35 §§9.6–9.7 and Tar Internals. Volume framing stays
//! below the archive decoder. It lists the first label and consumes
//! continuation headers before forwarding the next payload bytes.
use super::*;
use blocking::USAGE;
use bu_bytes::ByteSlice;
use std::{
    cell::RefCell,
    ffi::OsStr,
    fs::{File, OpenOptions},
    io::{BufRead, Seek},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{MetadataExt, PermissionsExt},
            process::CommandExt,
        },
    },
    process::Command,
};
use write::{emit, num, prefix, put, record};

const FATAL: &str = "tar: Error is not recoverable: exiting now";
const COMPRESSED: &str = "Cannot use multi-volume compressed archives";

#[derive(Default)]
pub(crate) struct Config {
    pub multi: bool,
    pub force_local: bool,
    pub label: Option<Vec<u8>>,
    pub counter: Option<Vec<u8>>,
    command: Option<Vec<u8>>,
    limit: u64,
    files: Vec<Vec<u8>>,
    body: RefCell<Option<Body>>,
    // Offset 0 can precede the member header, even inside a pax
    // extension. Check the decoded name and size before exposing the entry.
    expected: RefCell<Option<(Vec<u8>, u64)>>,
    output: RefCell<Option<Identity>>,
}

struct Body {
    name: Vec<u8>,
    start: u64,
    size: u64,
}

pub(crate) struct Part<'a> {
    name: &'a [u8],
    offset: u64,
    left: u64,
}

impl Body {
    fn part(&self, pos: u64) -> Option<Part<'_>> {
        let offset = pos.checked_sub(self.start)?;
        (offset < self.size).then(|| Part {
            name: &self.name,
            offset,
            left: self.size - offset,
        })
    }
}

pub(crate) fn local(name: &[u8]) -> Result<()> {
    if name
        .split(|&c| c == b'/')
        .next()
        .is_some_and(|s| s.contains(&b':'))
    {
        return Err(bad("remote archives (rmt) are not supported"));
    }
    Ok(())
}

fn usage(reason: &str) -> io::Error {
    io::Error::other(format!("{reason}\n{USAGE}"))
}

impl Config {
    pub fn add_file(&mut self, name: &[u8]) -> bool {
        self.files.push(name.to_vec());
        self.files.len() > 1
    }

    pub fn length(&mut self, arg: &[u8]) -> Result<()> {
        // tar(1), Device selection and switching. Bare counts are KiB.
        self.limit = blocking::Blocking::bytes(arg, 1024, "tape length")?;
        self.multi = true;
        Ok(())
    }

    pub fn script(&mut self, command: Vec<u8>) {
        self.command = Some(command);
        self.multi = true;
    }

    pub fn validate(&self, o: &Options) -> Result<()> {
        // --force-local can follow -f, as in the colon-name capture.
        if !self.force_local {
            for file in &self.files {
                local(file)?;
            }
        }
        if !self.multi && self.files.len() > 1 {
            return Err(usage("Multiple archive files require '-M' option"));
        }
        if self.limit != 0 && self.limit < o.blocking.size as u64 {
            return Err(usage("Volume length cannot be less than record size"));
        }
        if self.multi
            && (o.compression.is_some()
                || o.op == b'c' && o.auto && filter::suffix(&o.archive).is_some())
        {
            return Err(usage(COMPRESSED));
        }
        if self.multi && matches!(o.op, b'r' | b'u' | b'A' | DELETE) {
            return Err(bad("editing a multi-volume archive is not supported"));
        }
        if o.op == b'c'
            && (self.multi || self.label.is_some())
            && matches!(o.format, Some(Format::V7 | Format::Ustar))
        {
            return Err(usage("GNU features wanted on incompatible archive format"));
        }
        if let Some(name) = &self.label {
            if o.op == b'c' && o.format != Some(Format::Pax) {
                // GNU tar 1.35 reserves a terminator and, with -M, space
                // for the volume suffix even on the first tape.
                let limit = if self.multi { 81 } else { 99 };
                if name.len() > limit {
                    return Err(usage(&format!(
                        "{}: Volume label is too long (limit is {limit} bytes)",
                        name.diagnostic()
                    )));
                }
            }
            if name.len() > PATH_LIMIT {
                return Err(bad("volume label too long"));
            }
        }
        Ok(())
    }

    pub fn member(&self, start: u64, e: &Entry) -> Result<()> {
        if let Some((name, size)) = self.expected.take() {
            let actual = if e.tar_format == "gnu" {
                &e.name[..e.name.len().min(100)]
            } else {
                &e.name
            };
            if name != actual || size != e.stored {
                return Err(bad("wrong multi-volume continuation"));
            }
        }
        self.payload(start, &e.name, e.stored);
        Ok(())
    }

    pub fn payload(&self, start: u64, name: &[u8], size: u64) {
        if self.multi && size > 0 {
            self.body.replace(Some(Body {
                name: name.to_vec(),
                start,
                size,
            }));
        }
    }

    pub fn is_output(&self, id: Identity) -> bool {
        self.multi && *self.output.borrow() == Some(id)
    }

    pub fn check(&self, label: Option<&[u8]>) -> Result<()> {
        let Some(pattern) = &self.label else {
            return Ok(());
        };
        let Some(name) = label else {
            return Err(io::Error::other(format!(
                "Archive not labeled to match ‘{}’\n{FATAL}",
                pattern.diagnostic()
            )));
        };
        if bu_walk::matches_bytes(pattern, name, false)
            || self.multi
                && bu_walk::matches_bytes(
                    &[pattern.as_slice(), b" Volume [1-9]*"].concat(),
                    name,
                    false,
                )
        {
            return Ok(());
        }
        Err(io::Error::other(format!(
            "Volume ‘{}’ does not match ‘{}’\n{FATAL}",
            name.diagnostic(),
            pattern.diagnostic()
        )))
    }
}

pub(super) fn first(o: &Options, h: &Block, label: Option<&[u8]>) -> Result<()> {
    o.volume.check(label)?;
    if let Some(name) = label {
        if (o.op == b't' || o.op == b'x' && o.verbose) && o.files.is_empty() {
            let entry = Entry {
                mtime: (value(&h[136..148])?, 0),
                ..Entry::default()
            };
            display::describe(o, &entry, 0, name, true)?;
        }
    }
    Ok(())
}

fn part_name(name: &[u8], ordinal: u64) -> Vec<u8> {
    let mut fields = name.rsplitn(2, |&c| c == b'/');
    let leaf = fields.next().unwrap_or_default();
    [
        fields.next().unwrap_or(b"."),
        b"/GNUFileParts/",
        leaf,
        format!(".{ordinal}").as_bytes(),
    ]
    .concat()
}

// The volume-list and volume-write captures fix the old GNU V and M
// layouts. Leave unused fields (including magic) NUL-filled.
// The offset occupies the old GNU field after atime and ctime.
pub(crate) fn header(
    w: &mut impl Write,
    o: &Options,
    ordinal: u64,
    part: Option<Part<'_>>,
) -> Result<()> {
    let label = o.volume.label.as_ref().map(|text| {
        let mut name = text.clone();
        if o.volume.multi {
            name.extend_from_slice(format!(" Volume {ordinal}").as_bytes());
        }
        name
    });
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    if o.format == Some(Format::Pax) {
        if ordinal == 1 {
            return o.metadata.pax.start(w, label.as_deref(), now);
        }
        // GNU tar, pax global header and GNUFileParts names, as seen in
        // the pax volume capture described in the suite README.
        let mut p = Vec::new();
        if let Some(name) = label {
            record(&mut p, "GNU.volume.label", &name)?;
        }
        if let Some(ref body) = part {
            record(&mut p, "GNU.volume.filename", body.name)?;
            record(&mut p, "GNU.volume.size", body.left.to_string().as_bytes())?;
            record(
                &mut p,
                "GNU.volume.offset",
                body.offset.to_string().as_bytes(),
            )?;
        }
        if !p.is_empty() {
            prefix(
                w,
                format!("/tmp/GlobalHead.{ordinal}").as_bytes(),
                b'g',
                &p,
                now,
            )?;
        }
        if let Some(body) = part {
            let e = Entry {
                name: part_name(body.name, ordinal),
                mode: FILE | 0o644,
                stored: body.left,
                // test_pax_parts: apply the same time filters as for members.
                times: Some([(0, 0); 2]),
                ..Entry::default()
            };
            write::header(w, Format::Pax, &e, &o.metadata)?;
        }
    } else {
        if let Some(name) = label {
            if name.len() > 100 {
                return Err(bad("volume label too long"));
            }
            let mut h = [0; 512];
            h[156] = b'V';
            put(&mut h[..100], &name);
            num(&mut h[136..148], now, true)?;
            emit(w, &mut h)?;
        }
        if let Some(body) = part {
            let mut h = [0; 512];
            h[156] = b'M';
            put(&mut h[..100], body.name);
            num(&mut h[124..136], number(body.left)?, true)?;
            num(&mut h[369..381], number(body.offset)?, true)?;
            emit(w, &mut h)?;
        }
    }
    Ok(())
}

// The label ordinal starts at one even when --volno-file seeds a
// different number for the prompt and TAR_VOLUME (GNU tar §9.6).
struct Media<'a> {
    o: &'a Options,
    name: Vec<u8>,
    ordinal: u64,
    number: u64,
    counter: Option<File>,
    pos: u64,
    format: &'static str,
}

impl<'a> Media<'a> {
    fn new(o: &'a Options) -> Result<Self> {
        let mut number = 1;
        // Keep the descriptor through extraction. A member cannot redirect
        // the final update by replacing a path component with a link.
        let counter = if let Some(name) = &o.volume.counter {
            if o.volume.files.contains(name) {
                return Err(bad("volume number file is an archive"));
            }
            let mut options = OpenOptions::new();
            options.read(true).write(true);
            let mut f = match options.open(path(name)) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    let file = options.create_new(true).open(path(name))?;
                    // volume-restore: -xp creates a new counter with
                    // unmasked file permissions. Leave existing modes alone.
                    if o.op == b'x' && o.preserve {
                        file.set_permissions(std::fs::Permissions::from_mode(0o666))?;
                    }
                    file
                }
                result => result?,
            };
            let mut data = Vec::new();
            // A decimal u64 occupies at most 20 digits plus a newline.
            (&mut f).take(22).read_to_end(&mut data)?;
            if !data.is_empty() {
                if data.len() > 21 {
                    return Err(bad("invalid volume number"));
                }
                number = digits(data.trim_ascii(), 10)?;
            }
            Some(f)
        } else {
            None
        };
        Ok(Self {
            o,
            name: o.archive.clone(),
            ordinal: 1,
            number,
            counter,
            pos: 0,
            format: if o.format == Some(Format::Pax) {
                "posix"
            } else {
                "gnu"
            },
        })
    }

    fn save(&mut self) -> Result<()> {
        if let Some(f) = &mut self.counter {
            f.rewind()?;
            f.set_len(0)?;
            writeln!(f, "{}", self.number)?;
        }
        Ok(())
    }

    fn prepare_output(&self, f: &File) -> Result<Identity> {
        let m = f.metadata()?;
        let id = (m.dev(), m.ino());
        if let Some(counter) = &self.counter {
            let n = counter.metadata()?;
            if id == (n.dev(), n.ino()) {
                return Err(bad("volume number file is an archive"));
            }
        }
        if m.is_file() {
            f.set_len(0)?;
        }
        Ok(id)
    }

    fn change(&mut self) -> Result<()> {
        self.ordinal = self
            .ordinal
            .checked_add(1)
            .ok_or_else(|| bad("too many volumes"))?;
        self.number = self
            .number
            .checked_add(1)
            .ok_or_else(|| bad("volume number overflow"))?;
        let files = &self.o.volume.files;
        let index = (self.ordinal - 1) as usize % files.len().max(1);
        if index != 0 {
            self.name.clone_from(&files[index]);
        } else {
            if let Some(first) = files.first() {
                if files.len() > 1 {
                    self.name.clone_from(first)
                }
            }
            if let Some(command) = &self.o.volume.command {
                self.save()?;
                self.script(command)?;
            } else {
                self.prompt()?;
            }
        }
        if !self.o.volume.force_local {
            local(&self.name)?;
        }
        Ok(())
    }

    fn prompt(&mut self) -> Result<()> {
        let mut input: Box<dyn BufRead> =
            if self.o.display.stdin_used || self.o.op != b'c' && self.o.archive == b"-" {
                Box::new(io::BufReader::new(File::open("/dev/tty")?))
            } else {
                Box::new(io::stdin().lock())
            };
        loop {
            eprint!(
                "\x07Prepare volume #{} for ‘{}’ and hit return: ",
                self.number,
                self.name.diagnostic()
            );
            io::stderr().flush()?;
            let mut reply = Vec::new();
            if (&mut input)
                .take(PATH_LIMIT as u64 + 3)
                .read_until(b'\n', &mut reply)?
                == 0
            {
                return Err(io::Error::other(format!("EOF where user reply was expected\ntar: WARNING: Archive is incomplete\n{FATAL}")));
            }
            match reply.trim_ascii() {
                b"" | b"y" | b"Y" => return Ok(()),
                b"q" | b"Q" => return Err(bad("No new volume. Exiting.")),
                [b'n' | b'N', rest @ ..] if !rest.trim_ascii().is_empty() => {
                    self.name = rest.trim_ascii().to_vec();
                    return Ok(());
                }
                b"!" if self.o.restrict => eprintln!("Invalid input. Type ? for help."),
                b"!" => {
                    Command::new(std::env::var_os("SHELL").unwrap_or_else(|| "/bin/sh".into()))
                        .status()?;
                }
                _ => eprintln!(
                    "Return or y to continue, n FILE to change files, ! for a shell, or q to quit."
                ),
            }
        }
    }

    fn script(&mut self, command: &[u8]) -> Result<()> {
        let (r, w) = io::pipe()?;
        let fd = w.as_raw_fd();
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c")
            .arg(OsStr::from_bytes(command))
            .env("TAR_VERSION", env!("CARGO_PKG_VERSION"))
            .env("TAR_ARCHIVE", OsStr::from_bytes(&self.name))
            .env("TAR_VOLUME", self.number.to_string())
            .env(
                "TAR_BLOCKING_FACTOR",
                (self.o.blocking.size / 512).to_string(),
            )
            .env("TAR_SUBCOMMAND", format!("-{}", self.o.op as char))
            .env("TAR_FORMAT", self.format)
            .env("TAR_FD", fd.to_string());
        // SAFETY: only fcntl on a live descriptor between fork and exec.
        // The parent drops its copy after spawn so a silent script gives EOF.
        unsafe {
            cmd.pre_exec(move || bu_sys::launch::inherit(fd, false));
        }
        let mut child = cmd.spawn()?;
        drop(w);
        let mut name = Vec::new();
        let result = io::BufReader::new(r)
            .take(PATH_LIMIT as u64 + 2)
            .read_until(b'\n', &mut name);
        let status = child.wait()?;
        result?;
        if !status.success() {
            return Err(io::Error::other(format!(
                "‘{}’ command failed\n{FATAL}",
                command.diagnostic()
            )));
        }
        if name.last() == Some(&b'\n') {
            name.pop();
        }
        if name.len() > PATH_LIMIT {
            return Err(bad("archive name too long"));
        }
        if !name.is_empty() {
            self.name = name;
        }
        Ok(())
    }
}

struct Writer<'a> {
    media: Media<'a>,
    file: Option<File>,
    used: u64,
    capacity: u64,
    failed: bool,
}

impl Writer<'_> {
    fn next(&mut self) -> Result<()> {
        self.flush()?;
        drop(self.file.take());
        self.media.change()?;
        let o = self.media.o;
        let mut prefix = Vec::new();
        let body = o.volume.body.borrow();
        let part = body.as_ref().and_then(|b| b.part(self.media.pos));
        header(&mut prefix, o, self.media.ordinal, part)?;
        self.used = prefix.len() as u64;
        if self.used >= self.capacity {
            return Err(bad("volume too small for continuation and data"));
        }
        if self.media.name == b"-" {
            io::stdout().write_all(&prefix)?;
        } else {
            o.backup.archive(path(&self.media.name))?;
            let mut f = output(path(&self.media.name))?;
            o.volume
                .output
                .replace(Some(self.media.prepare_output(&f)?));
            f.write_all(&prefix)?;
            self.file = Some(f);
        }
        Ok(())
    }

    fn send(&mut self, buf: &[u8]) -> Result<usize> {
        let n = buf.len().min((self.capacity - self.used) as usize);
        match self.file.as_mut() {
            Some(file) => file.write(&buf[..n]),
            None => io::stdout().write(&buf[..n]),
        }
    }

    fn push(&mut self, buf: &[u8]) -> Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.used == self.capacity {
            self.next()?;
        }
        let n = match self.send(buf) {
            // GNU tar, End of Tape. Only switch at a complete block.
            Err(e)
                if e.kind() == io::ErrorKind::StorageFull
                    && self.used != 0
                    && self.used.is_multiple_of(512) =>
            {
                self.next()?;
                self.send(buf)?
            }
            result => result?,
        };
        self.used += n as u64;
        self.media.pos += n as u64;
        Ok(n)
    }
}

impl Write for Writer<'_> {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        // BufWriter may flush again on drop. Latch failures so dropping
        // the writer cannot run a rejected script a second time.
        if self.failed {
            return Err(bad("archive write failed"));
        }
        let result = self.push(buf);
        self.failed = result
            .as_ref()
            .is_err_and(|e| e.kind() != io::ErrorKind::Interrupted);
        result
    }
    fn flush(&mut self) -> Result<()> {
        match self.file.as_mut() {
            Some(f) => f.flush(),
            None => io::stdout().flush(),
        }
    }
}

// Verify the counter and archive identities before truncating either.
pub(crate) fn output(name: &Path) -> Result<File> {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(name)
}

pub(crate) fn write(
    o: &Options,
    file: Option<File>,
    produce: impl FnOnce(&mut dyn Write) -> Result<()>,
) -> Result<()> {
    let record = o.blocking.size as u64;
    // GNU tar switches before starting a record after reaching -L.
    let capacity = if o.volume.limit == 0 {
        u64::MAX
    } else {
        o.volume
            .limit
            .checked_next_multiple_of(record)
            .ok_or_else(|| bad("volume size overflow"))?
    };
    let mut writer = Writer {
        media: Media::new(o)?,
        file,
        used: 0,
        capacity,
        failed: false,
    };
    if let Some(file) = &writer.file {
        writer.media.prepare_output(file)?;
    }
    produce(&mut writer)?;
    let remaining = pad(writer.used, record);
    zeros(&mut writer, remaining)?;
    writer.flush()?;
    writer.media.save()
}

struct Reader<'a> {
    media: Media<'a>,
    source: Box<dyn Read>,
    replay: io::Cursor<Vec<u8>>,
}

fn open(name: &[u8]) -> Result<Box<dyn Read>> {
    if name == b"-" {
        Ok(Box::new(io::stdin()))
    } else {
        Ok(Box::new(File::open(path(name))?))
    }
}

impl Reader<'_> {
    fn next(&mut self) -> Result<()> {
        self.source = Box::new(io::empty());
        self.media.change()?;
        self.source = open(&self.media.name)?;
        let mut h = block(&mut self.source)?;
        let config = &self.media.o.volume;
        let body = config.body.borrow();
        let part = body.as_ref().and_then(|b| b.part(self.media.pos));
        let mut pax = Pax::default();
        let mut replay = Vec::new();
        if h[156] == b'V' && valid(&h) {
            config.check(Some(field(&h[..100])))?;
            h = block(&mut self.source)?;
        } else if h[156] == b'g' && valid(&h) {
            // Retain the full global record between members so ordinary
            // pax defaults are applied by the archive decoder.
            let size = unsigned(&h[124..136])?;
            let raw = bytes(&mut self.source, size + pad(size, 512), EXT_LIMIT)?;
            pax.parse(&raw[..size as usize], None, None)?;
            config.check(pax.label.as_deref())?;
            if part.is_none() && pax.volume_name.is_none() {
                if pax.volume_offset.is_some() || pax.volume_size.is_some() {
                    return Err(bad("unexpected pax continuation"));
                }
                replay.extend_from_slice(&h);
                replay.extend_from_slice(&raw);
                self.replay = io::Cursor::new(replay);
                return Ok(());
            }
            h = block(&mut self.source)?;
        } else {
            config.check(None)?;
        }
        if part.is_some() || pax.volume_name.is_some() || h[156] == b'M' {
            if !valid(&h) {
                return Err(bad("invalid continuation checksum"));
            }
            let wrong = || bad("wrong multi-volume continuation");
            let (name, offset, left) = if let Some(name) = pax.volume_name.as_deref() {
                // GNUFileParts is a regular file header. Long names and
                // large sizes can have a local pax extension.
                let mut local = Pax::default();
                if h[156] == b'x' {
                    let size = unsigned(&h[124..136])?;
                    local.parse(&bytes(&mut self.source, size, EXT_LIMIT)?, None, None)?;
                    skip(&mut self.source, pad(size, 512))?;
                    h = block(&mut self.source)?;
                }
                let left = pax.volume_size.ok_or_else(wrong)?;
                if !valid(&h)
                    || !matches!(h[156], 0 | b'0')
                    || local.size.unwrap_or(unsigned(&h[124..136])?) != left
                    || part.is_none()
                        && local.path.as_deref().unwrap_or(field(&h[..100]))
                            != part_name(name, self.media.ordinal)
                {
                    return Err(wrong());
                }
                (name, pax.volume_offset.ok_or_else(wrong)?, left)
            } else if h[156] == b'M' {
                (
                    field(&h[..100]),
                    unsigned(&h[369..381])?,
                    unsigned(&h[124..136])?,
                )
            } else {
                return Err(wrong());
            };
            if let Some(part) = part {
                let actual = if pax.volume_name.is_some() {
                    part.name
                } else {
                    &part.name[..part.name.len().min(100)]
                };
                if name != actual || offset != part.offset || left != part.left {
                    return Err(wrong());
                }
            } else {
                if offset != 0 || config.expected.borrow().is_some() {
                    return Err(wrong());
                }
                config.expected.replace(Some((name.to_vec(), left)));
            }
        } else {
            replay.extend_from_slice(&h);
            self.replay = io::Cursor::new(replay);
        }
        Ok(())
    }
}

impl Read for Reader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut n = self.replay.read(buf)?;
        if n == 0 {
            n = self.source.read(buf)?;
            if n == 0 {
                if self.media.pos == 0 {
                    return Ok(0);
                }
                if !self.media.pos.is_multiple_of(512) {
                    return Err(bad("short block at volume boundary"));
                }
                self.next()?;
                n = self.replay.read(buf)?;
                if n == 0 {
                    n = self.source.read(buf)?
                }
                if n == 0 {
                    return Err(bad("empty continuation volume"));
                }
            }
        }
        self.media.pos += n as u64;
        Ok(n)
    }
}

pub(crate) fn read(o: &Options, consume: impl FnOnce(&mut dyn Read) -> Result<()>) -> Result<()> {
    let mut media = Media::new(o)?;
    let mut source = open(&media.name)?;
    let h = block(&mut source)?;
    if filter::detect(&h, b"").is_some() {
        return Err(usage(COMPRESSED));
    }
    if matches!(h[156], b'g' | b'x') {
        media.format = "posix"
    }
    let mut r = Reader {
        media,
        source,
        replay: io::Cursor::new(h.to_vec()),
    };
    consume(&mut r)?;
    if o.volume.expected.borrow().is_some() {
        return Err(bad("missing member after multi-volume continuation"));
    }
    r.media.save()
}
