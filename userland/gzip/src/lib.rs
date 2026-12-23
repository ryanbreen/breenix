//! GNU gzip manual, chapters 1, 3, and 5. The four
//! entry points use gzip's diagnostic name (bcapture --linux 1.13).
#![forbid(unsafe_code)]
use bu_flate::{Format, Stats, Work};
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File, Metadata, OpenOptions, Permissions},
    io::{self, BufReader, BufWriter, IsTerminal, Read, Write},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    process::ExitCode,
};

mod filter;
mod options;
use bu_time::{Timestamp, Zone};
pub use filter::{comparison_base, filter, page, report, Input};
use options::Options;
use std::time::{Duration, SystemTime};

struct Count<R> {
    inner: R,
    size: u64,
}
impl<R: Read> Read for Count<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.size += n as u64;
        Ok(n)
    }
}
impl<W: Write> Write for Count<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.size += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}
#[derive(Default)]
struct Totals {
    files: u64,
    compressed: u64,
    plain: u64,
    overhead: u64,
}
fn ratio(size: u64, plain: u64, overhead: u64) -> String {
    // gzip 1.13 --list rounds to tenths and excludes framing.
    let saved = i128::from(plain) + i128::from(overhead) - i128::from(size);
    let tenths = if plain == 0 {
        0
    } else {
        (1000 * saved + saved.signum() * i128::from(plain / 2)) / i128::from(plain)
    };
    format!(
        "{}{}.{:01}",
        if tenths < 0 { "-" } else { "" },
        tenths.abs() / 10,
        tenths.abs() % 10
    )
}

struct Conversion {
    stats: Stats,
    compressed: u64,
    plain: u64,
    lzw: bool,
}

impl Conversion {
    fn restored_time(&self, opts: &Options) -> Option<u32> {
        (opts.decode && opts.name == Some(true) && self.stats.mtime != 0)
            .then_some(self.stats.mtime)
    }
    fn restored_name(&self, opts: &Options, path: &Path) -> Option<PathBuf> {
        (opts.decode && opts.name == Some(true) && !self.stats.basename.is_empty())
            .then(|| path.with_file_name(OsStr::from_bytes(&self.stats.basename)))
    }
    fn report(&self, opts: &Options, path: Option<&Path>, dest: Option<&Path>) -> io::Result<()> {
        if !opts.verbose || self.stats.members == 0 {
            return Ok(());
        }
        let mut err = bu_sys::stderr()?;
        if let Some(n) = self.stats.extra {
            err.write_all(b"gzip: ")?;
            err.write_all(path.map_or(b"stdin".as_slice(), |p| p.as_os_str().as_bytes()))?;
            writeln!(err, ": extra field of {n} bytes ignored")?;
        }
        if opts.list {
            return Ok(());
        }
        if let Some(p) = path {
            err.write_all(p.as_os_str().as_bytes())?;
            err.write_all(b":\t")?;
        }
        if opts.test {
            return err.write_all(b" OK\n");
        }
        if path.is_none() && opts.decode {
            return Ok(());
        }
        write!(
            err,
            "{:>5}%",
            ratio(self.compressed, self.plain, self.stats.header)
        )?;
        if path.is_some() {
            err.write_all(if opts.keep {
                b" -- created "
            } else {
                b" -- replaced with "
            })?;
            err.write_all(dest.map_or(b"stdout".as_slice(), |p| p.as_os_str().as_bytes()))?;
        }
        err.write_all(b"\n")
    }
}

impl Totals {
    fn line(size: u64, plain: u64, overhead: u64, name: &OsStr) -> io::Result<()> {
        let mut out = bu_sys::Stdout;
        write!(
            out,
            "{size:19} {plain:19} {:>5}% ",
            ratio(size, plain, overhead)
        )?;
        out.write_all(name.as_bytes())?;
        out.write_all(b"\n")
    }
    fn add(
        &mut self,
        opts: &Options,
        result: &Conversion,
        path: Option<&Path>,
        meta: Option<&Metadata>,
    ) -> io::Result<()> {
        let mut out = bu_sys::Stdout;
        if self.files == 0 && !opts.quiet {
            if opts.verbose {
                out.write_all(b"method  crc     date  time  ")?;
            }
            out.write_all(b"         compressed        uncompressed  ratio uncompressed_name\n")?;
        }
        let stats = &result.stats;
        if opts.verbose {
            let seconds = result
                .restored_time(opts)
                .map(i64::from)
                .unwrap_or_else(|| meta.map_or(0, MetadataExt::mtime));
            let zone =
                Zone::load(std::env::var("TZ").ok().as_deref()).unwrap_or_else(|_| Zone::utc());
            let date = Timestamp::new(seconds, 0)
                .and_then(|t| zone.format(t, "%b %e %R"))
                .map_err(|_| io::Error::other("time out of range"))?;
            if result.lzw {
                write!(out, "compr ffffffffffffffff {date} ")?;
            } else {
                write!(out, "defla {:08x} {date} ", stats.checksum)?;
            }
        }
        self.files += 1;
        self.compressed += result.compressed;
        self.plain += stats.size;
        self.overhead = stats.header;
        let dest = path.and_then(|p| result.restored_name(opts, p).or_else(|| opts.target(p)));
        let name = dest
            .as_deref()
            .or(path)
            .map_or(OsStr::new("stdout"), Path::as_os_str);
        Self::line(result.compressed, stats.size, self.overhead, name)
    }
}

struct Run {
    opts: Options,
    work: Work,
    totals: Totals,
    status: u8,
}
impl Run {
    fn message(&mut self, name: &OsStr, reason: &str, status: u8, newline: bool) {
        if self.status == 0 || status == 1 {
            self.status = status
        }
        if self.opts.quiet && status != 1 && !reason.starts_with(" already exists") {
            return;
        }
        if let Ok(mut err) = bu_sys::stderr() {
            if newline {
                let _ = err.write_all(b"\n");
            }
            let _ = err.write_all(b"gzip: ");
            let _ = err.write_all(name.as_bytes());
            let _ = writeln!(err, "{reason}");
        }
    }
    fn error(&mut self, name: &OsStr, e: io::Error) {
        self.status = 1;
        Self::report_error(name, e);
    }
    fn report_error(name: &OsStr, e: io::Error) {
        if let Ok(mut err) = bu_sys::stderr() {
            let _ = Self::write_error(&mut err, name, e);
        }
    }
    fn write_error(mut out: impl Write, name: &OsStr, e: io::Error) -> io::Result<()> {
        let reason = if e.kind() == io::ErrorKind::UnexpectedEof {
            "unexpected end of file".to_string()
        } else {
            bu_diag::file_error(&e)
        };
        if matches!(
            e.kind(),
            io::ErrorKind::UnexpectedEof | io::ErrorKind::InvalidData
        ) {
            writeln!(out)?;
        }
        out.write_all(b"gzip: ")?;
        out.write_all(name.as_bytes())?;
        writeln!(out, ": {reason}")
    }

    fn convert(
        &mut self,
        input: impl Read,
        output: &mut impl Write,
        path: Option<&Path>,
        meta: Option<&Metadata>,
    ) -> io::Result<Conversion> {
        let out = &mut Count {
            inner: output,
            size: 0,
        };
        if !self.opts.decode {
            let (name, time) = if self.opts.name == Some(false) {
                (None, 0)
            } else {
                (
                    path.and_then(Path::file_name).map(OsStrExt::as_bytes),
                    meta.and_then(|m| u32::try_from(m.mtime()).ok())
                        .unwrap_or(0),
                )
            };
            let mut reader = BufReader::new(input);
            let mut stats = if self.opts.rsyncable {
                bu_flate::encode_rsyncable(&mut reader, out, self.opts.level, name, time)?
            } else {
                bu_flate::encode(&mut reader, out, Format::Gzip, self.opts.level, name, time)?
            };
            stats.header += 8; // RFC 1952 section 2.3.1, CRC32 and ISIZE.
            return Ok(Conversion {
                plain: stats.size,
                compressed: out.size,
                stats,
                lzw: false,
            });
        }
        self.work.charge(1)?;
        let mut counted = Count {
            inner: input,
            size: 0,
        };
        let mut magic = [0; 2];
        let force_copy = self.opts.force && (self.opts.stdout || path.is_none()) && !self.opts.list;
        if let Err(e) = counted.read_exact(&mut magic) {
            if !force_copy || e.kind() != io::ErrorKind::UnexpectedEof {
                return Err(e);
            }
            out.write_all(&magic[..counted.size as usize])?;
            return Ok(Conversion {
                stats: Stats::default(),
                plain: out.size,
                compressed: counted.size,
                lzw: false,
            });
        }
        let mut reader = BufReader::with_capacity(65536, magic.as_slice().chain(&mut counted));
        let stats = match magic {
            [31, 139] => {
                let mut info =
                    bu_flate::decode(&mut reader, &mut *out, Format::Gzip, &mut self.work)?;
                info.header = if info.members == 1 {
                    info.header + 8
                } else {
                    0
                }; // RFC 1952 CRC32 and ISIZE
                info
            }
            // ArchiveTeam "Compress (Unix)", 0x1f compression family,
            // and Library of Congress FDD000531 (LZW and SCO LZH).
            [31, 157] => {
                let mut buf = BufWriter::new(&mut *out);
                bu_lzw::decode(&mut reader, &mut buf, |n| self.work.charge(n))?;
                buf.flush()?;
                Stats {
                    size: buf.get_ref().size,
                    members: 1,
                    ..Stats::default()
                }
            }
            [31, 30 | 31] => return Err(io::Error::other("pack format is unsupported")),
            [31, 160] => return Err(io::Error::other("SCO compress -H format is unsupported")),
            [b'P', b'K'] => bu_flate::unzip(&mut reader, out, &mut self.work)?,
            _ if force_copy => {
                io::copy(&mut reader, &mut *out)?;
                Stats::default()
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "not in gzip format",
                ))
            }
        };
        if stats.trailing {
            self.message(
                path.map_or(OsStr::new("stdin"), Path::as_os_str),
                ": decompression OK, trailing garbage ignored",
                2,
                true,
            );
        }
        Ok(Conversion {
            stats,
            plain: out.size,
            compressed: counted.size,
            lzw: magic == [31, 157],
        })
    }

    fn filter(
        &mut self,
        input: impl Read,
        path: Option<&Path>,
        meta: Option<&Metadata>,
    ) -> io::Result<()> {
        let result = if self.opts.test || self.opts.list {
            self.convert(input, &mut io::sink(), path, meta)?
        } else {
            if !self.opts.decode && !self.opts.force && io::stdout().is_terminal() {
                return Err(io::Error::other(
                    "compressed data not written to a terminal",
                ));
            }
            self.convert(input, &mut bu_sys::Stdout, path, meta)?
        };
        if self.opts.list {
            self.totals.add(&self.opts, &result, path, meta)?;
        }
        result.report(&self.opts, path, None)
    }

    fn file(&mut self, path: &Path, entry_meta: &Metadata) -> io::Result<()> {
        let name = path.as_os_str();
        if entry_meta.is_dir() {
            if !self.opts.recursive {
                self.message(name, " is a directory -- ignored", 2, false);
                return Ok(());
            }
            // Snapshot entries before creating their siblings.
            let entries = fs::read_dir(path)?.collect::<io::Result<Vec<_>>>()?;
            for entry in entries {
                let child = entry.path();
                if !self.opts.force && entry.file_type()?.is_symlink() {
                    continue;
                }
                self.operand(&child);
            }
            return Ok(());
        }
        // Follow forced file links for data and attributes. Skip directory
        // links to avoid cycles, and keep the entry identity for unlink.
        let target;
        let meta = if self.opts.force && entry_meta.is_symlink() {
            target = fs::metadata(path)?;
            if target.is_dir() {
                return Ok(());
            }
            &target
        } else {
            entry_meta
        };
        if !meta.is_file() && !self.opts.stdout {
            self.message(name, ": not a regular file -- ignored", 2, false);
            return Ok(());
        }
        if self.opts.stdout {
            return self.filter(File::open(path)?, Some(path), Some(meta));
        }
        for (bit, reason) in [
            (0o4000, " is set-user-ID on execution - ignored"),
            (0o2000, " is set-group-ID on execution - ignored"),
            (0o1000, " has the sticky bit set - file ignored"),
        ] {
            if meta.mode() & bit != 0 {
                self.message(name, reason, 2, false);
                return Ok(());
            }
        }
        if meta.nlink() > 1 && !self.opts.force {
            self.message(name, " has other links -- unchanged", 2, false);
            return Ok(());
        }
        if !self.opts.decode && !self.opts.force {
            if let Some(s) = self.opts.suffix(path) {
                if !self.opts.quiet {
                    let mut message = name.to_owned();
                    message.push(" already has ");
                    message.push(OsStr::from_bytes(s));
                    self.message(&message, " suffix -- unchanged", 0, false);
                }
                return Ok(());
            }
        }
        let Some(mut dest) = self.opts.target(path) else {
            if !self.opts.recursive {
                self.message(name, ": unknown suffix -- ignored", 2, false);
            }
            return Ok(());
        };
        let input = File::open(path)?;
        if !same(&input.metadata()?, meta) {
            return Err(io::Error::other("input changed"));
        }
        // With -N the final basename is unknown until decoding. With -f
        // an existing output must survive corrupt data or a failed write.
        // Stage either operation in a sibling opened with create_new.
        let staged = self.opts.force || (self.opts.decode && self.opts.name == Some(true));
        let output = if staged {
            path.with_file_name(format!(".gzip-{}.tmp", std::process::id()))
        } else {
            dest.clone()
        };
        let mut out = match OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&output)
        {
            Ok(file) => file,
            Err(e) if !staged && e.kind() == io::ErrorKind::AlreadyExists => {
                self.exists(&dest);
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        let created = out.metadata()?;
        let result = (|| {
            let conversion = self.convert(input, &mut out, Some(path), Some(meta))?;
            if let Some(restored) = conversion.restored_name(&self.opts, path) {
                dest = restored;
            }
            out.flush()?;
            if created.uid() != meta.uid() || created.gid() != meta.gid() {
                // An unprivileged caller may be unable to restore the input's group.
                let _ = std::os::unix::fs::fchown(&out, Some(meta.uid()), Some(meta.gid()));
            }
            out.set_permissions(Permissions::from_mode(meta.mode() & 0o777))?;
            let modified = match conversion.restored_time(&self.opts) {
                Some(t) => SystemTime::UNIX_EPOCH + Duration::from_secs(u64::from(t)),
                None => meta.modified()?,
            };
            out.set_times(
                fs::FileTimes::new()
                    .set_accessed(meta.accessed()?)
                    .set_modified(modified),
            )?;
            if self.opts.synchronous {
                out.sync_all()?;
            }
            if !same(&created, &fs::symlink_metadata(&output)?) {
                return Err(io::Error::other("output changed"));
            }
            if staged {
                if fs::symlink_metadata(&dest)
                    .is_ok_and(|m| same(meta, &m) || same(entry_meta, &m) || same(&created, &m))
                {
                    return Err(io::Error::other("input and output are the same file"));
                }
                if self.opts.force {
                    fs::rename(&output, &dest)?;
                } else {
                    // Link publishes without clobbering even a dangling symlink.
                    fs::hard_link(&output, &dest)?;
                    fs::remove_file(&output)?;
                }
            }
            Ok(conversion)
        })();
        let conversion = match result {
            Ok(c) => c,
            Err(e) => {
                if fs::symlink_metadata(&output).is_ok_and(|m| same(&created, &m)) {
                    fs::remove_file(&output)?;
                }
                if e.kind() == io::ErrorKind::AlreadyExists {
                    self.exists(&dest);
                    return Ok(());
                }
                return Err(e);
            }
        };
        if !same(&created, &fs::symlink_metadata(&dest)?) {
            return Err(io::Error::other("output changed"));
        }
        if self.opts.synchronous {
            let parent = dest
                .parent()
                .filter(|dir| !dir.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            File::open(parent)?.sync_all()?;
        }
        if !self.opts.keep {
            if !same(entry_meta, &fs::symlink_metadata(path)?) {
                return Err(io::Error::other("input changed"));
            }
            fs::remove_file(path)?;
        }
        conversion.report(&self.opts, Some(path), Some(&dest))
    }
    fn exists(&mut self, path: &Path) {
        self.message(
            path.as_os_str(),
            " already exists;\tnot overwritten",
            2,
            false,
        )
    }
    fn resolve(&self, path: &Path) -> (PathBuf, io::Result<Metadata>) {
        let mut path = path.to_owned();
        let mut meta = fs::symlink_metadata(&path);
        if self.opts.decode
            && self.opts.suffix(&path).is_none()
            && meta
                .as_ref()
                .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        {
            for ext in [
                self.opts.suffix.as_os_str(),
                OsStr::new(".gz"),
                OsStr::new(".z"),
                OsStr::new("-z"),
                OsStr::new(".Z"),
            ] {
                let mut candidate = path.clone();
                candidate.as_mut_os_string().push(ext);
                meta = fs::symlink_metadata(&candidate);
                if meta.is_ok() {
                    path = candidate;
                    break;
                }
            }
            if meta.is_err() {
                path.as_mut_os_string().push(&self.opts.suffix);
            }
        }
        (path, meta)
    }
    fn operand(&mut self, path: &Path) {
        let (path, meta) = self.resolve(path);
        if let Err(e) = meta.and_then(|m| self.file(&path, &m)) {
            self.error(path.as_os_str(), e)
        }
    }
}

fn same(a: &Metadata, b: &Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    run_with_args("gzip", env!("CARGO_PKG_VERSION"), argv)
}

pub fn run_with_args(
    command: &str,
    version: &'static str,
    argv: impl Iterator<Item = OsString>,
) -> ExitCode {
    if let Err(e) = bu_sys::default_sigpipe() {
        return bu_diag::Diagnostics("gzip").error(e, 1);
    }
    let (opts, files) = match Options::parse(command, version, argv) {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };
    let limit = std::env::var_os("BTEST_STEP_LIMIT").and_then(|n| n.to_str()?.parse().ok());
    let mut state = Run {
        opts,
        work: limit.map(Work::limited).unwrap_or_default(),
        totals: Totals::default(),
        status: 0,
    };
    for file in files {
        if file == "-" {
            let input = bu_sys::stdin().and_then(|stdin| {
                if state.opts.decode && !state.opts.force && stdin.is_terminal() {
                    return Err(io::Error::other("compressed data not read from a terminal"));
                }
                state.filter(stdin, None, None)
            });
            if let Err(e) = input {
                state.error(OsStr::new("stdin"), e)
            }
        } else {
            state.operand(Path::new(&file))
        }
    }
    let t = &state.totals;
    if t.files > 1 && !state.opts.quiet {
        if state.opts.verbose {
            let _ = bu_sys::Stdout.write_all(b"                            ");
        }
        if let Err(e) = Totals::line(t.compressed, t.plain, t.overhead, OsStr::new("(totals)")) {
            state.error(OsStr::new("stdout"), e)
        }
    }
    if limit.is_some() {
        if let Ok(mut err) = bu_sys::stderr() {
            let _ = writeln!(err, "BTEST_STEPS={}", state.work.steps);
        }
    }
    ExitCode::from(state.status)
}
