//! Streaming archive records. Names are Unix bytes through selection,
//! rewriting, and descriptor-relative extraction.
#![forbid(unsafe_code)]
mod args;
mod cpio;
mod create;
mod display;
mod extract;
mod filter;
mod ignore;
mod names;
mod progress;
mod reporting;
mod selection;
mod tar;
mod unpack;
pub mod zip;

use args::Options;
use io::Result;
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::ExitCode;

// cpio(5) kinds and the native stat(2) bits agree on the supported targets.
use bu_sys::{
    S_IFBLK as BLOCK, S_IFCHR as CHAR, S_IFDIR as DIR, S_IFIFO as FIFO, S_IFLNK as SYM,
    S_IFMT as TYPE, S_IFREG as FILE, S_IFSOCK as SOCKET,
};
// Local limits, independent of untrusted sizes. Payloads stream separately.
const PATH_LIMIT: usize = 4096;
const EXT_LIMIT: usize = 1024 * 1024;
const MAX_SPANS: usize = 65536;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Gnu,
    Ustar,
    V7,
    Pax,
    Newc,
    Crc,
    Odc,
    Bin,
}
impl Format {
    fn align(self) -> u64 {
        match self {
            Self::Newc | Self::Crc => 4,
            Self::Odc => 1,
            Self::Bin => 2,
            _ => 512,
        }
    }
}
type Identity = (u64, u64);
#[derive(Default)]
struct Entry {
    has_xattrs: bool,
    xattrs: Vec<tar::xattrs::Attribute>,
    tar_format: &'static str,
    atime: Option<(i64, i64)>,
    ctime: Option<(i64, i64)>,
    header_block: u64,
    name: Vec<u8>,
    link: Vec<u8>,
    hard: bool,
    mode: u32,
    uid: u32,
    gid: u32,
    user: Vec<u8>,
    group: Vec<u8>,
    mtime: (i64, i64),
    precise_time: bool,
    dumpdir: Option<Vec<u8>>,
    // Source access and change times for pax and incremental archives.
    times: Option<[(i64, i64); 2]>,
    id: Identity,
    nlink: u64,
    rdev: u64,
    size: u64,
    stored: u64,
    spans: Option<Vec<(u64, u64)>>,
    check: Option<u32>,
}
impl Entry {
    fn kind(&self) -> u32 {
        self.mode & TYPE
    }
    fn validate(&self) -> Result<()> {
        if self.name.is_empty()
            || self.name.len() > PATH_LIMIT
            || self.link.len() > PATH_LIMIT
            || self.name.contains(&0)
            || self.link.contains(&0)
            || self.size > i64::MAX as u64
            || (self.kind() != FILE || self.hard) && self.stored != 0
        {
            return Err(bad("invalid archive member"));
        }
        if let Some(spans) = &self.spans {
            let mut end = 0;
            let mut left = self.stored;
            for &(off, len) in spans {
                if off < end || off > self.size || len > self.size - off || len > left {
                    return Err(bad("invalid sparse extent"));
                }
                end = off + len;
                left -= len;
            }
            if left != 0 {
                return Err(bad("incomplete sparse map"));
            }
        }
        Ok(())
    }
}
fn path(b: &[u8]) -> &Path {
    Path::new(std::ffi::OsStr::from_bytes(b))
}
fn bad(s: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s)
}

/// A failure whose message is already on stderr. Only the exit status is left.
#[derive(Debug)]
struct Reported;
impl std::fmt::Display for Reported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("already reported")
    }
}
impl std::error::Error for Reported {}
/// Write `lines` to stderr in the reference's form.
fn report(lines: &[&[u8]]) -> io::Error {
    let _ = io::stderr().write_all(&lines.concat());
    io::Error::other(Reported)
}
/// The text for a failure that ends the command, unless stderr already has it.
fn reason(err: &io::Error) -> Option<String> {
    let told = err.get_ref().is_some_and(|e| e.is::<Reported>());
    (!told).then(|| bu_diag::file_error(err))
}
fn digits(s: &[u8], base: u32) -> Result<u64> {
    std::str::from_utf8(s)
        .ok()
        .and_then(|v| u64::from_str_radix(v, base).ok())
        .ok_or_else(|| bad("invalid archive number"))
}
fn number<T: TryFrom<u64>>(n: u64) -> Result<T> {
    T::try_from(n).map_err(|_| bad("archive value out of range"))
}
fn pad(n: u64, a: u64) -> u64 {
    (a - n % a) % a
}
fn zeros(w: &mut impl Write, mut n: u64) -> Result<()> {
    let zero = [0; 512];
    while n != 0 {
        let k = n.min(512);
        w.write_all(&zero[..k as usize])?;
        n -= k;
    }
    Ok(())
}
fn exact(r: &mut impl Read, w: &mut impl Write, n: u64) -> Result<()> {
    if io::copy(&mut r.take(n), w)? != n {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(())
}
fn skip(r: &mut impl Read, n: u64) -> Result<()> {
    exact(r, &mut io::sink(), n)
}
fn bytes(r: &mut impl Read, n: u64, max: usize) -> Result<Vec<u8>> {
    if n > max as u64 {
        return Err(bad("archive metadata too large"));
    }
    let mut data = vec![0; n as usize];
    r.read_exact(&mut data)?;
    Ok(data)
}

// The btest meter charges header, extension, padding, and
// payload chunk, including the read that encounters EOF.
struct Input<R> {
    inner: R,
    pos: u64,
    limit: Option<u64>,
    steps: u64,
}
impl<R: Read> Read for Input<R> {
    fn read(&mut self, b: &mut [u8]) -> Result<usize> {
        self.steps += 1;
        if self.limit.is_some_and(|l| self.steps > l) {
            return Err(bad("decoder step limit exceeded"));
        }
        let n = self.inner.read(b)?;
        self.pos += n as u64;
        Ok(n)
    }
}
struct Output<W> {
    inner: W,
    pos: u64,
    failed: bool,
}
impl<W: Write> Write for Output<W> {
    fn write(&mut self, b: &[u8]) -> Result<usize> {
        let result = self.inner.write(b);
        match &result {
            Ok(0) if !b.is_empty() => self.failed = true,
            Ok(n) => self.pos += *n as u64,
            Err(err) => self.failed = err.kind() != io::ErrorKind::Interrupted,
        }
        result
    }
    fn flush(&mut self) -> Result<()> {
        self.inner.flush()
    }
}
fn run(
    is_tar: bool,
    version: &'static str,
    argv: impl Iterator<Item = std::ffi::OsString>,
    steps: &mut Option<u64>,
) -> Result<ExitCode> {
    let mut info = bu_diag::Reports::default();
    let Some(mut opts) = Options::parse(is_tar, version, argv, &mut info)? else {
        return Ok(info.finish(
            &bu_diag::Diagnostics(if is_tar { "tar" } else { "cpio" }),
            ExitCode::SUCCESS,
        ));
    };
    #[cfg(target_os = "macos")]
    opts.metadata.prepare_reads()?;
    opts.start_display()?;
    let mut status = ExitCode::SUCCESS;
    let mut rejected = opts.list_error.take();
    let writing = matches!(opts.op, b'c' | b'r' | b'u' | b'A' | tar::DELETE);
    let result = match opts.op {
        b'c' => create::run(&opts, &mut rejected, &mut status),
        b'r' | b'u' | b'A' | tar::DELETE => tar::edit::run(&mut opts, &mut rejected, &mut status),
        _ => filter::read(&opts, |stream, file| {
            status = read_archive(&opts, stream, file, steps)?;
            Ok(())
        }),
    };
    result.and(opts.progress.report(writing, true))?;
    if status == ExitCode::SUCCESS {
        opts.metadata.remove_sources()?;
    }
    rejected.map_or(Ok(status), Err)
}

fn read_archive(
    opts: &Options,
    stream: &mut dyn Read,
    file: Option<&std::fs::File>,
    steps: &mut Option<u64>,
) -> Result<ExitCode> {
    let is_tar = opts.tar;
    let mut input = Input {
        inner: io::BufReader::with_capacity(
            opts.blocking.buffer(),
            progress::Records {
                inner: stream,
                options: opts,
            },
        ),
        pos: 0,
        limit: std::env::var("BTEST_STEP_LIMIT")
            .ok()
            .and_then(|s| s.parse().ok()),
        steps: 0,
    };
    let res = match opts.op {
        _ if is_tar && (opts.op == b'd' || opts.verify) => tar::compare::run(opts, &mut input),
        tar::TEST_LABEL => tar::test_label(opts, &mut input),
        _ => unpack::run(opts, &mut input, file).map(|()| ExitCode::SUCCESS),
    };
    *steps = input.limit.map(|_| input.steps);
    if res
        .as_ref()
        .is_err_and(|e| e.kind() == io::ErrorKind::UnexpectedEof)
    {
        if !is_tar {
            return Err(bad(if input.pos < 6 {
                "premature end of archive"
            } else {
                "premature end of file"
            }));
        }
        if input.pos < 512 {
            return Err(bad("This does not look like a tar archive"));
        }
        if opts.op == b't' {
            return Err(bad(
                "Unexpected EOF in archive\ntar: Error is not recoverable: exiting now",
            ));
        }
        return Err(bad("Unexpected EOF in archive"));
    }
    res
}

pub fn run_with_args(
    is_tar: bool,
    version: &'static str,
    argv: impl Iterator<Item = std::ffi::OsString>,
) -> ExitCode {
    let mut meter = None;
    let result = run(is_tar, version, argv, &mut meter);
    let prog = if is_tar { "tar" } else { "cpio" };
    if result
        .as_ref()
        .is_err_and(|e| e.kind() == io::ErrorKind::BrokenPipe)
    {
        // The reader went away. The reference ends by SIGPIPE without a
        // message, so end the same way unless SIGPIPE was inherited ignored;
        // then fail quietly. SIGPIPE stays ignored while the archive is read,
        // because the decompression worker writes into a pipe whose reader
        // may stop early on a damaged archive.
        if let Some(n) = meter {
            let _ = writeln!(io::stderr(), "BTEST_STEPS={n}");
        }
        bu_sys::restore_sigpipe();
        let _ = bu_sys::process::kill(std::process::id() as i32, bu_sys::signal::SIGPIPE);
        return ExitCode::FAILURE;
    }
    if let Some(text) = result.as_ref().err().and_then(reason) {
        let _ = writeln!(io::stderr(), "{prog}: {text}");
        if is_tar
            && matches!(
                text.as_str(),
                "This does not look like a tar archive"
                    | "Skipping to next header"
                    | "This does not look like a tar archive\ntar: Skipping to next header"
                    | "Unexpected EOF in archive"
            )
        {
            let _ = writeln!(
                io::stderr(),
                "tar: Exiting with failure status due to previous errors"
            );
        }
    }
    if let Some(n) = meter {
        let _ = writeln!(io::stderr(), "BTEST_STEPS={n}");
    }
    result.unwrap_or(ExitCode::from(2))
}
