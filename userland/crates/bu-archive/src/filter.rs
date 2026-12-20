//! GNU tar 1.35 §8.1.1. The pipe bounds the queue between the push
//! and pull APIs. Extraction stays on the caller's thread.
use super::*;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{BufReader, BufWriter, ErrorKind, Seek};
use std::process::{Child, Command, Stdio};
use std::thread;

#[derive(PartialEq, Eq, Clone)]
pub enum Codec {
    Zstd,
    Gzip,
    Bzip,
    Xz,
    Lzma,
    Compress,
    Program(Vec<u8>),
}
use Codec::*;

pub(super) fn suffix(name: &[u8]) -> Option<Codec> {
    let dot = name.iter().rposition(|&b| b == b'.')?;
    Some(match &name[dot + 1..] {
        b"gz" | b"tgz" | b"taz" => Gzip,
        b"Z" | b"taZ" => Compress,
        b"bz2" | b"tz2" | b"tbz2" | b"tbz" => Bzip,
        b"xz" | b"txz" => Xz,
        b"lzma" | b"tlz" => Lzma,
        b"lz" => Program(b"lzip".to_vec()),
        b"lzo" => Program(b"lzop".to_vec()),
        b"zst" | b"tzst" => Zstd,
        _ => return None,
    })
}

pub(super) fn detect(prefix: &[u8], name: &[u8]) -> Option<Codec> {
    // A real tar header can itself begin with a filter signature.
    if let Ok(h) = prefix.try_into() {
        if tar::valid(h) || *h == [0; 512] {
            return None;
        }
    }
    Some(match prefix {
        [0x1f, 0x8b, ..] => Gzip,                     // RFC 1952 §2.3
        [0x1f, 0x9d, ..] => Compress,                 // compress(1), extract-compress
        [b'B', b'Z', b'h', ..] => Bzip,               // Tsai §2.2.2
        _ if prefix.starts_with(b"\xfd7zXZ\0") => Xz, // .xz §2.1
        _ if prefix.starts_with(b"LZIP") => Program(b"lzip".to_vec()), // lzip manual, File format
        // bcapture --linux, tar 1.35: this prefix padded to 512 bytes
        // on stdin produced the --lzop hint with -tf -.
        _ if prefix.starts_with(b"\x89LZO\0\r\n\x1a\n") => Program(b"lzop".to_vec()),
        _ if prefix.starts_with(&0xfd2fb528u32.to_le_bytes()) => Zstd, // RFC 8878 §3.1
        // The legacy LZMA header has no magic. Use the codec's bounded
        // property and dictionary probe before falling back to the suffix.
        _ if bu_xz::check_format(prefix, Default::default()).is_ok() => Lzma,
        _ => return suffix(name),
    })
}

impl Codec {
    fn flag(&self) -> &'static str {
        match self {
            Gzip => "-z",
            Bzip => "-j",
            Xz => "-J",
            Lzma => "--lzma",
            Compress => "-Z",
            Program(p) if p == b"lzip" => "--lzip",
            Program(p) if p == b"lzop" => "--lzop",
            Zstd | Program(_) => "--zstd",
        }
    }
    fn xz_options(&self) -> bu_xz::Options {
        bu_xz::Options {
            format: if *self == Xz {
                bu_xz::Format::Xz
            } else {
                bu_xz::Format::Lzma
            },
            // Local per-filter budget. One worker, including on many-core hosts.
            threads: 1,
            memory: 128 * bu_xz::MIB,
            ..Default::default()
        }
    }
    fn encode(&self, mut r: impl Read, w: impl Write) -> Result<()> {
        let mut w = BufWriter::new(w);
        match self {
            // gzip(1) and bzip2(1) defaults. A pipe has no name or timestamp.
            Gzip => {
                bu_flate::encode(&mut r, &mut w, bu_flate::Format::Gzip, 6, None, 0)?;
            }
            Zstd => bu_zstd::encode(r, &mut w, 3, true)?,
            Bzip => bu_bzip2::encode(r, &mut w, 9)?,
            Xz | Lzma => bu_xz::encode(r, &mut w, self.xz_options())?,
            _ => return Err(bad("expected an internal compressor")),
        }
        w.flush()
    }
    fn decode(&self, r: impl Read, w: impl Write) -> Result<()> {
        let mut r = BufReader::new(r);
        let mut w = BufWriter::new(w);
        let limit = std::env::var("BTEST_STEP_LIMIT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(u64::MAX);
        match self {
            Gzip => {
                let stats = bu_flate::decode(
                    &mut r,
                    &mut w,
                    bu_flate::Format::Gzip,
                    &mut bu_flate::Work::limited(limit),
                )
                .map_err(|e| decoder_error("\ngzip: stdin", e))?;
                if stats.trailing {
                    w.flush()?;
                    eprintln!("\ngzip: stdin: decompression OK, trailing garbage ignored");
                    return Err(child_error(2));
                }
            }
            Zstd => bu_zstd::decode(r, &mut w)?,
            Bzip => {
                let trailing = bu_bzip2::decode(r, &mut w, &mut bu_bzip2::Meter::limited(limit))
                    .map_err(bzip_error)?;
                if trailing {
                    eprintln!("\nbzip2: (stdin): trailing garbage after EOF ignored");
                }
            }
            Xz | Lzma => {
                // Both flags read through xz's format probe. A forced legacy
                // decoder could interpret a plain member name as a dictionary.
                let mut opts = self.xz_options();
                opts.format = bu_xz::Format::Auto;
                bu_xz::decode(r, &mut w, opts, &mut bu_xz::Meter::new(limit))
                    .map_err(|e| decoder_error("xz: (stdin)", e))?;
            }
            Compress => {
                // Distinguish a missing compress header from corrupt LZW codes.
                let mut header = [0; 3];
                match r.read_exact(&mut header) {
                    Ok(()) if header[..2] == [0x1f, 0x9d] => {}
                    Err(e) if e.kind() != ErrorKind::UnexpectedEof => return Err(e),
                    _ => {
                        eprintln!("stdin: not in compressed format");
                        return Err(child_error(1));
                    }
                }
                let mut remaining = limit;
                bu_lzw::decode(&mut header.as_slice().chain(r), &mut w, |n| {
                    remaining = remaining
                        .checked_sub(n)
                        .ok_or_else(|| bad("decoder step limit exceeded"))?;
                    Ok(())
                })
                .map_err(|e| decoder_error("stdin", e))?;
            }
            Program(_) => return Err(bad("expected an internal decompressor")),
        }
        w.flush()
    }
}

// Match the filter's stderr and tar's exit tail. Preserve transport errors,
// especially BrokenPipe when the archive reader has already failed.
fn decoder_error(label: &str, err: io::Error) -> io::Error {
    match err.kind() {
        ErrorKind::UnexpectedEof => eprintln!("{label}: unexpected end of file"),
        ErrorKind::InvalidData => eprintln!("{label}: {err}"),
        _ => return err,
    }
    child_error(1)
}

fn bzip_error(err: bu_bzip2::DecodeError) -> io::Error {
    use bu_bzip2::DecodeError::*;
    match err {
        Io(err) => return err,
        Randomised => return bad("randomised bzip2 blocks lack a published decoding table"),
        Limit => return bad("decoder step limit exceeded"),
        Magic => eprintln!("bzip2: (stdin) is not a bzip2 file."),
        Truncated | Corrupt => {
            if matches!(err, Truncated) {
                eprintln!(
                    "\nbzip2: Compressed file ends unexpectedly;\n\
                           \tperhaps it is corrupted?  *Possible* reason follows.\n\
                           bzip2: Inappropriate ioctl for device"
                );
            } else {
                eprintln!("\nbzip2: Data integrity error when decompressing.");
            }
            eprintln!(
                "\tInput file = (stdin), output file = (stdout)\n\n\
                       It is possible that the compressed file(s) have become corrupted.\n\
                       You can use the -tvv option to test integrity of such files.\n\n\
                       You can use the `bzip2recover' program to attempt to recover\n\
                       data from undamaged sections of corrupted files.\n"
            );
        }
    }
    child_error(2)
}

// GNU tar manual §3.11. Only the explicit -I command is shell text.
// Archive paths remain descriptors. Bare programs use PATH directly.
fn launch(program: &[u8], input: Stdio, output: Stdio, reading: bool, pipe: bool) -> Result<Child> {
    if program.is_empty() {
        return Err(bad("empty compression program"));
    }
    let mut cmd = if program
        .iter()
        .any(|c| c.is_ascii_whitespace() || b"'\"\\".contains(c))
    {
        let mut cmd = Command::new("/bin/sh");
        let mut script = program.to_vec();
        if reading {
            script.extend_from_slice(b" -d");
        }
        cmd.arg("-c").arg(OsStr::from_bytes(&script));
        cmd
    } else {
        let mut cmd = Command::new(OsStr::from_bytes(program));
        if reading {
            cmd.arg("-d");
        }
        cmd
    };
    match cmd.stdin(input).stdout(output).spawn() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            // Pinned Linux captures missing-program and missing-read.
            let mut err = io::stderr().lock();
            if reading {
                let who = if pipe { "grandchild" } else { "child" };
                write!(err, "tar ({who}): ")?;
                err.write_all(program)?;
                writeln!(err,": Cannot exec: No such file or directory\ntar ({who}): Error is not recoverable: exiting now")?;
                Err(child_error(2))
            } else {
                err.write_all(b"/bin/sh: 1: ")?;
                err.write_all(program)?;
                err.write_all(b": not found\n")?;
                Err(child_error(127))
            }
        }
        result => result,
    }
}

fn child_error(code: i32) -> io::Error {
    io::Error::other(format!(
        "Child returned status {code}\ntar: Error is not recoverable: exiting now"
    ))
}
fn wait(mut child: Child) -> Result<()> {
    let status = child.wait()?;
    if status.success() {
        Ok(())
    } else {
        Err(child_error(status.code().unwrap_or(2)))
    }
}

pub fn write(
    o: &Options,
    file: Option<File>,
    produce: impl FnOnce(&mut dyn Write) -> Result<()>,
) -> Result<()> {
    if o.volume.multi {
        return tar::volume::write(o, file, produce);
    }
    let codec = o
        .compression
        .clone()
        .or_else(|| if o.auto { suffix(&o.archive) } else { None });
    let codec = match codec {
        Some(Compress) => Some(Program(b"compress".to_vec())),
        other => other,
    };
    match codec {
        None => match file {
            Some(mut f) => produce(&mut f),
            None => produce(&mut io::stdout().lock()),
        },
        Some(Program(program)) => {
            let mut child = launch(
                &program,
                Stdio::piped(),
                file.map_or_else(Stdio::inherit, Stdio::from),
                false,
                false,
            )?;
            let result = produce(&mut child.stdin.take().expect("piped input"));
            wait(child).and(result)
        }
        Some(codec) => {
            let (r, mut w) = io::pipe()?;
            let worker = thread::Builder::new().spawn(move || match file {
                Some(f) => codec.encode(r, f),
                None => codec.encode(r, io::stdout().lock()),
            })?;
            let result = produce(&mut w);
            drop(w);
            worker
                .join()
                .map_err(|_| bad("compression worker failed"))?
                .and(result)
        }
    }
}

pub fn read(
    o: &Options,
    consume: impl FnOnce(&mut dyn Read, Option<&File>) -> Result<()>,
) -> Result<()> {
    if o.volume.multi {
        return tar::volume::read(o, |r| consume(r, None));
    }
    let mut file = (o.archive != b"-")
        .then(|| File::open(path(&o.archive)))
        .transpose()?;
    // --seek also permits skipping records on redirected standard input.
    // Read its probe through the same descriptor so stdin buffering cannot
    // move the underlying offset ahead of the archive parser.
    if o.seek == Some(true) && file.is_none() && o.compression.is_none() {
        use std::os::fd::AsFd;
        let input = File::from(io::stdin().as_fd().try_clone_to_owned()?);
        if input.metadata()?.is_file() {
            file = Some(input);
        }
    }
    let mut prefix = Vec::new();
    let mut codec = o.compression.clone();
    if o.tar && codec.is_none() {
        // Probe one POSIX block, including short reads. Replay on plain
        // streams so the first header and the btest meter stay intact.
        if let Some(f) = &mut file {
            f.take(512).read_to_end(&mut prefix)?;
        } else {
            io::stdin().lock().take(512).read_to_end(&mut prefix)?;
        }
        codec = detect(&prefix, &o.archive);
        // The initial probe reports EOF before a suffix-selected decoder
        // runs. An empty .Z has only the ordinary empty archive diagnostic.
        if prefix.is_empty() {
            match codec {
                Some(Compress) => codec = None,
                Some(Gzip | Bzip | Xz | Lzma) => {
                    eprintln!("tar: This does not look like a tar archive")
                }
                _ => {}
            }
        }
        if let Some(c) = &codec {
            if file.as_mut().is_none_or(|f| f.rewind().is_err()) {
                return Err(io::Error::other(format!(
                    "Archive is compressed. Use {} option\ntar: Error is not recoverable: exiting now",
                    c.flag()
                )));
            }
            prefix.clear();
        }
    }
    // Drain decoded padding through EOF to check trailers and avoid
    // closing a filter's output pipe while it is still writing.
    fn unpack(
        consume: impl FnOnce(&mut dyn Read, Option<&File>) -> Result<()>,
        mut r: impl Read,
    ) -> Result<()> {
        consume(&mut r, None)?;
        io::copy(&mut r, &mut io::sink())?;
        Ok(())
    }
    match codec {
        None => {
            let source: Box<dyn Read> = match file.as_ref() {
                Some(f) => Box::new(f),
                None => Box::new(io::stdin().lock()),
            };
            // No filter owns the remaining blocks of an ordinary archive.
            consume(&mut prefix.as_slice().chain(source), file.as_ref())
        }
        Some(Program(program)) => {
            let pipe = file.is_none();
            let mut child = launch(
                &program,
                file.map_or_else(Stdio::inherit, Stdio::from),
                Stdio::piped(),
                true,
                pipe,
            )?;
            let result = unpack(consume, child.stdout.take().expect("piped output"));
            wait(child).and(result)
        }
        Some(codec) => {
            let (r, w) = io::pipe()?;
            let worker = thread::Builder::new().spawn(move || match file {
                Some(f) => codec.decode(f, w),
                None => codec.decode(io::stdin().lock(), w),
            })?;
            let result = unpack(consume, r);
            let decoded = worker
                .join()
                .map_err(|_| bad("decompression worker failed"))?;
            if decoded
                .as_ref()
                .is_err_and(|e| e.kind() == io::ErrorKind::BrokenPipe)
                && result.is_err()
            {
                result
            } else {
                decoded.and(result)
            }
        }
    }
}
