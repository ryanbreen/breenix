//! GNU tar 1.35 §§4.2.2–4.2.5. Use the decoder to find member boundaries
//! and copy surviving headers verbatim, including unknown pax keys.
use super::*;
use std::{
    collections::BTreeMap,
    fs::{self, File, Metadata, OpenOptions},
    io::{BufReader, Seek, SeekFrom},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
};

#[derive(Default)]
pub(crate) struct Times(BTreeMap<Vec<u8>, (i64, i64)>);
impl Times {
    pub(crate) fn older(&self, name: &[u8], file: &Metadata) -> bool {
        self.0
            .get(name)
            .is_none_or(|&t| t < (file.mtime(), file.mtime_nsec()))
    }

    fn record(&mut self, e: Entry, budget: &mut usize) -> Result<()> {
        // GNU and ustar timestamps represent whole seconds. Treat the
        // entire recorded second as equal, unlike a precise pax timestamp.
        let time = if e.precise_time {
            e.mtime
        } else {
            (e.mtime.0, 999_999_999)
        };
        if let Some(t) = self.0.get_mut(&e.name) {
            *t = time.max(*t);
        } else {
            // Include ordered-map storage in the extraction metadata budget.
            *budget = budget
                .checked_sub(128 + e.name.len())
                .ok_or_else(|| bad("update metadata limit exceeded"))?;
            self.0.insert(e.name, time);
        }
        Ok(())
    }
}

fn input<R: Read>(source: R) -> Input<R> {
    Input {
        inner: source,
        pos: 0,
        steps: 0,
        limit: None,
    }
}

fn probe(r: &mut impl Read) -> Result<Vec<u8>> {
    let mut prefix = Vec::new();
    r.take(512).read_to_end(&mut prefix)?;
    if !prefix.is_empty() && filter::detect(&prefix, b"").is_some() {
        return Err(bad(
            "Cannot update compressed archives\ntar: Error is not recoverable: exiting now",
        ));
    }
    Ok(prefix)
}

fn end(file: &mut File, o: &mut Options) -> Result<(u64, Times)> {
    let mut times = Times::default();
    let prefix = probe(file)?;
    if prefix.is_empty() {
        return Ok((0, times));
    }
    // POSIX pax magic and GNU tar, Basic Tar Format. Inherit the
    // destination layout when the caller gave no format (append-ustar).
    if prefix.len() == 512 && prefix != [0; 512] {
        o.format.get_or_insert(match &prefix[257..263] {
            b"ustar\0" if matches!(prefix[156], b'x' | b'g') => Format::Pax,
            b"ustar\0" => Format::Ustar,
            _ if prefix[156] == b'V' => Format::Gnu,
            b"ustar " => Format::Gnu,
            _ => Format::V7,
        });
    }
    file.rewind()?;
    let mut r = input(BufReader::with_capacity(o.blocking.buffer(), file));
    let mut global = Pax::default();
    let mut budget = unpack::METADATA_LIMIT;
    let mut failure = None;
    loop {
        let mut start = r.pos;
        let entry = scan(&mut r, &mut global, &mut failure, o, |range| {
            start = range.end
        })?;
        if let Some(error) = failure {
            return Err(error);
        }
        let Some(e) = entry else {
            return Ok((start, times));
        };
        e.validate()?;
        skip(&mut r, e.stored + pad(e.stored, 512))?;
        if o.op == b'u' {
            times.record(e, &mut budget)?;
        }
    }
}

pub(crate) fn finish(w: &mut Output<impl Write>, o: &Options) -> Result<()> {
    // GNU tar, Blocking. Write both end blocks, then fill the record.
    zeros(w, 1024)?;
    // Continuation headers count towards physical record padding.
    if !o.volume.multi {
        zeros(w, pad(w.pos, o.blocking.size as u64))?;
    }
    w.flush()
}

// Report the native operand immediately, then finish writing the other
// operands and issue the final failure status (append-absent and append-missing).
pub(crate) fn missing(name: &[u8], action: &str) -> Result<io::Error> {
    operand_error(
        name,
        format_args!("Cannot {action}: No such file or directory"),
    )
}

pub(crate) fn operand_error(name: &[u8], message: impl std::fmt::Display) -> Result<io::Error> {
    let mut err = io::stderr().lock();
    err.write_all(b"tar: ")?;
    err.write_all(name)?;
    writeln!(err, ": {message}")?;
    Ok(bad("Exiting with failure status due to previous errors"))
}

fn concatenate(o: &Options, dest: Identity, file: &mut File, pos: u64) -> Result<()> {
    let mut w = Output {
        inner: file,
        pos,
        failed: false,
    };
    let mut failure = None;
    for operand in &o.files {
        let name = operand.name();
        let mut source = match File::open(operand.base.join(path(name))) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                failure = Some(missing(name, "open")?);
                continue;
            }
            other => other?,
        };
        let m = source.metadata()?;
        if (m.dev(), m.ino()) == dest {
            return Err(bad("cannot concatenate an archive with itself"));
        }
        if !m.is_file() {
            return Err(bad("expected a regular archive"));
        }
        let prefix = probe(&mut source)?;
        // Check the first block before overwriting the destination end marker.
        if !matches!(prefix.as_slice().try_into(), Ok(h) if valid(h) || *h == [0; 512]) {
            failure = Some(operand_error(
                name,
                "This does not look like a tar archive",
            )?);
            continue;
        }
        // -A copies each source including its end markers (concat-full).
        // Bound the read by the size before copying, even if the source grows.
        exact(&mut prefix.as_slice().chain(source), &mut w, m.len())?;
        zeros(&mut w, pad(m.len(), 512))?;
    }
    if w.pos != pos || failure.is_none() {
        finish(&mut w, o)?;
    }
    failure.map_or(Ok(()), Err)
}

// Save the header chain only while scan resolves the actual name. This
// includes local pax, GNU long names, and sparse maps. Stream the body.
struct Headers<R> {
    source: R,
    raw: Vec<u8>,
    padding: u64,
}
impl<R: Read> Read for Headers<R> {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        let n = self.source.read(buf)?;
        // Local and padded extensions, plus sparse maps with up to two
        // 20-digit decimal fields and two newlines per extent (pax 1.0).
        if self.raw.len() + n > 2 * EXT_LIMIT + 42 * MAX_SPANS + 2 * 512 {
            return Err(bad("excess tar metadata"));
        }
        self.raw.extend_from_slice(&buf[..n]);
        // Count padding between concatenated archives instead of buffering
        // the gap. Member payloads use the underlying reader directly.
        if self.raw.as_slice() == [0; 512] {
            self.padding += 512;
            self.raw.clear();
        }
        Ok(n)
    }
}

// While looking for the first deletion, GNU tar forwards complete
// records only. A miss leaves the last partial record unwritten
// (delete-pipe-missing and pipe-multi).
struct Records<W> {
    sink: W,
    pending: Vec<u8>,
    size: usize,
}
impl<W: Write> Write for Records<W> {
    fn write(&mut self, b: &[u8]) -> Result<usize> {
        let n = b.len().min(self.size - self.pending.len());
        self.pending.extend_from_slice(&b[..n]);
        if self.pending.len() == self.size {
            self.sink.write_all(&self.pending)?;
            self.pending.clear();
        }
        Ok(n)
    }
    fn flush(&mut self) -> Result<()> {
        self.sink.write_all(&self.pending)?;
        self.pending.clear();
        self.sink.flush()
    }
}

fn delete(o: &Options, source: impl Read, sink: impl Write) -> Result<Selection<'_>> {
    let mut r = input(Headers {
        source: BufReader::with_capacity(o.blocking.buffer(), source),
        raw: Vec::new(),
        padding: 0,
    });
    let mut w = Output {
        inner: Records {
            sink,
            pending: Vec::with_capacity(o.blocking.buffer()),
            size: o.blocking.buffer(),
        },
        pos: 0,
        failed: false,
    };
    let mut selection = Selection::new(o);
    let mut deleted = false;
    let mut global = Pax::default();
    let mut failure = None;
    loop {
        let mut keep = Vec::new();
        r.inner.raw.clear();
        r.inner.padding = 0;
        let entry = scan(&mut r, &mut global, &mut failure, o, |range| {
            keep.push(range)
        })?;
        if let Some(error) = failure {
            return Err(error);
        }
        let remove = if let Some(e) = &entry {
            e.validate()?;
            selection.select(e)?.is_some()
        } else {
            false
        };
        // GNU tar forwards the original records until the first match.
        // Once rewriting, omit intervening zeros (del-first).
        if o.blocking.ignore_zeros && !deleted {
            zeros(&mut w, r.inner.padding)?;
        }
        deleted |= remove;
        if remove || entry.is_none() {
            let start = r.pos - r.inner.raw.len() as u64;
            for range in keep {
                w.write_all(
                    &r.inner.raw[(range.start - start) as usize..(range.end - start) as usize],
                )?;
            }
        } else {
            w.write_all(&r.inner.raw)?;
        }
        let Some(e) = entry else { break };
        let n = e.stored + pad(e.stored, 512);
        if remove {
            skip(&mut r.inner.source, n)?;
        } else {
            exact(&mut r.inner.source, &mut w, n)?;
        }
        r.pos += n;
    }
    if deleted {
        finish(&mut w, o)?;
    } else if o.blocking.size > o.blocking.buffer() {
        // Large records are staged. Leave the decision about the last
        // partial record to the caller, which knows the logical size.
        w.flush()?;
    }
    Ok(selection)
}

fn staging_file(directory: &Path) -> Result<File> {
    // Stage before touching the original. Keep its inode, permissions,
    // and hard links. An exclusive, immediately unlinked file cannot
    // be selected by a member name or left behind on a decode failure.
    let name = format!(".tar-{}", std::process::id());
    let mut tmp = directory.join(&name);
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true).mode(0o600);
    let stage = match options.open(&tmp) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            tmp = std::env::temp_dir().join(name);
            options.open(&tmp)?
        }
        other => other?,
    };
    fs::remove_file(tmp)?;
    Ok(stage)
}

fn delete_file(o: &Options, file: &mut File) -> Result<()> {
    let mut stage = staging_file(path(&o.archive).parent().unwrap_or(Path::new(".")))?;
    let selection = delete(o, &mut *file, &mut stage)?;
    if selection.matched {
        file.rewind()?;
        stage.rewind()?;
        let len = io::copy(&mut stage, file)?;
        file.set_len(len)?;
    }
    selection.finish()
}

pub(crate) fn run(
    o: &mut Options,
    rejected: &mut Option<io::Error>,
    status: &mut ExitCode,
) -> Result<()> {
    if o.compression.is_some() {
        return Err(bad("Cannot update compressed archives\nTry 'tar --help' or '/usr/bin/tar --usage' for more information."));
    }
    if o.archive == b"-" {
        if o.op != DELETE {
            return Err(bad("Options '-Aru' are incompatible with '-f -'\nTry 'tar --help' or '/usr/bin/tar --usage' for more information."));
        }
        let mut stdin = io::stdin().lock();
        let prefix = probe(&mut stdin)?;
        let source = prefix.as_slice().chain(stdin);
        if o.blocking.size <= o.blocking.buffer() {
            return delete(o, source, io::stdout().lock())?.finish();
        }
        // A pipe cannot retract a partial record when no operand matched.
        // Spill to an unlinked file instead of holding a giant record in RAM.
        let mut stage = staging_file(&std::env::temp_dir())?;
        let selection = delete(o, source, &mut stage)?;
        let len = stage.stream_position()?;
        let size = o.blocking.size as u64;
        stage.rewind()?;
        exact(&mut stage, &mut io::stdout().lock(), len - len % size)?;
        return selection.finish();
    }
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(o.op != DELETE)
        .truncate(false)
        .open(path(&o.archive))?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(bad("expected a regular archive"));
    }
    if o.op == DELETE {
        probe(&mut file)?;
        file.rewind()?;
        delete_file(o, &mut file)?;
        if o.verify {
            *status = compare::verify(o, &mut file)?;
        }
        return Ok(());
    }
    let dest = (meta.dev(), meta.ino());
    let (pos, previous) = end(&mut file, o)?;
    file.seek(SeekFrom::Start(pos))?;
    if o.op == b'A' {
        concatenate(o, dest, &mut file, pos)
    } else {
        create::archive(o, Some(dest), &mut file, pos, &previous, None, rejected)
    }?;
    if o.verify {
        *status = compare::verify(o, &mut file)?;
    }
    Ok(())
}
