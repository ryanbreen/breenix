//! Daily options from GNU gzip, chapters 1, 3, and 4. The four
//! entry points use gzip's diagnostic name (bcapture --linux 1.13).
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

#[derive(Default)]
struct Options {
    decode: bool,
    stdout: bool,
    keep: bool,
    recursive: bool,
    list: bool,
    test: bool,
    no_name: bool,
    level: u8,
}

impl Options {
    fn parse(command: &str) -> Result<(Self, Vec<OsString>), OsString> {
        let mut opts = Self {
            decode: command != "gzip",
            stdout: command == "zcat",
            level: 6,
            ..Self::default()
        };
        let mut files = Vec::new();
        let mut options = true;
        for arg in std::env::args_os().skip(1) {
            let bytes = arg.as_bytes();
            if !options || !bytes.starts_with(b"-") || bytes == b"-" {
                files.push(arg);
                continue;
            }
            let flags = match bytes {
                b"--" => {
                    options = false;
                    continue;
                }
                b"--decompress" | b"--uncompress" => &b"d"[..],
                b"--keep" => b"k",
                b"--stdout" | b"--to-stdout" => b"c",
                b"--recursive" => b"r",
                b"--list" => b"l",
                b"--test" => b"t",
                b"--no-name" => b"n",
                b"--fast" => b"1",
                b"--best" => b"9",
                _ => &bytes[1..],
            };
            for &b in flags {
                match b {
                    b'd' => opts.decode = true,
                    b'k' => opts.keep = true,
                    b'c' => opts.stdout = true,
                    b'r' => opts.recursive = true,
                    b'l' => opts.list = true,
                    b't' => opts.test = true,
                    b'n' => opts.no_name = true,
                    b'1'..=b'9' => opts.level = b - b'0',
                    _ => return Err(arg),
                }
            }
        }
        if opts.test || opts.list {
            opts.decode = true;
            opts.stdout = true;
        }
        if files.is_empty() {
            files.push("-".into())
        }
        Ok((opts, files))
    }
}

// GNU gzip §1. Strip only a suffix of the final path component.
// Derive the destination from the operand alone.
fn suffix(path: &Path) -> Option<&[u8]> {
    let name = path.file_name()?.as_bytes();
    [
        b".tgz".as_slice(),
        b".taz",
        b".gz",
        b"-gz",
        b".z",
        b"-z",
        b"_z",
    ]
    .into_iter()
    .find(|s| name.len() > s.len() && name[name.len() - s.len()..].eq_ignore_ascii_case(s))
}
fn target(path: &Path, decode: bool) -> Option<PathBuf> {
    let mut name = path.file_name()?.as_bytes().to_vec();
    if decode {
        let extension = suffix(path)?;
        name.truncate(name.len() - extension.len());
        if extension.len() == 4 {
            name.extend_from_slice(b".tar")
        }
    } else {
        name.extend_from_slice(b".gz")
    }
    if matches!(name.as_slice(), b"." | b".." | b"") {
        return None;
    }
    Some(path.with_file_name(OsString::from_vec(name)))
}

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
impl Totals {
    fn line(size: u64, plain: u64, overhead: u64, name: &OsStr) -> io::Result<()> {
        // gzip 1.13 --list rounds to tenths and excludes framing for
        // a single gzip member. Keep the sign for expanding streams.
        let saved = i128::from(plain) + i128::from(overhead) - i128::from(size);
        let tenths = if plain == 0 {
            0
        } else {
            (1000 * saved + saved.signum() * i128::from(plain / 2)) / i128::from(plain)
        };
        let ratio = format!(
            "{}{}.{:01}",
            if tenths < 0 { "-" } else { "" },
            tenths.abs() / 10,
            tenths.abs() % 10
        );
        let mut out = bu_sys::Stdout;
        write!(out, "{size:19} {plain:19} {ratio:>5}% ")?;
        out.write_all(name.as_bytes())?;
        out.write_all(b"\n")
    }
    fn add(&mut self, size: u64, stats: &Stats, name: &OsStr) -> io::Result<()> {
        if self.files == 0 {
            bu_sys::Stdout
                .write_all(b"         compressed        uncompressed  ratio uncompressed_name\n")?;
        }
        self.files += 1;
        self.compressed += size;
        self.plain += stats.size;
        self.overhead = stats.header;
        Self::line(size, stats.size, self.overhead, name)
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
        let reason = if e.kind() == io::ErrorKind::UnexpectedEof {
            "unexpected end of file".to_string()
        } else {
            bu_diag::file_error(&e)
        };
        let newline = matches!(
            e.kind(),
            io::ErrorKind::UnexpectedEof | io::ErrorKind::InvalidData
        );
        self.message(name, &format!(": {reason}"), 1, newline);
    }

    fn convert(
        &mut self,
        input: impl Read,
        out: &mut impl Write,
        path: Option<&Path>,
        meta: Option<&Metadata>,
    ) -> io::Result<()> {
        if !self.opts.decode {
            let (name, time) = if self.opts.no_name {
                (None, 0)
            } else {
                (
                    path.and_then(Path::file_name).map(OsStrExt::as_bytes),
                    meta.and_then(|m| u32::try_from(m.mtime()).ok())
                        .unwrap_or(0),
                )
            };
            bu_flate::encode(
                &mut BufReader::new(input),
                out,
                Format::Gzip,
                self.opts.level,
                name,
                time,
            )?;
            return Ok(());
        }
        self.work.charge(1)?;
        let mut counted = Count {
            inner: input,
            size: 0,
        };
        let mut magic = [0; 2];
        counted.read_exact(&mut magic)?;
        let mut reader = BufReader::with_capacity(65536, magic.as_slice().chain(&mut counted));
        let stats = match magic {
            [31, 139] => {
                let mut info = bu_flate::decode(&mut reader, out, Format::Gzip, &mut self.work)?;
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
                let mut buf = Count {
                    inner: BufWriter::new(out),
                    size: 0,
                };
                bu_lzw::decode(&mut reader, &mut buf, |n| self.work.charge(n))?;
                buf.flush()?;
                Stats {
                    size: buf.size,
                    members: 1,
                    ..Stats::default()
                }
            }
            [31, 30 | 31] => return Err(io::Error::other("pack format is unsupported")),
            [31, 160] => return Err(io::Error::other("SCO compress -H format is unsupported")),
            [b'P', b'K'] => bu_flate::unzip(&mut reader, out, &mut self.work)?,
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
        if self.opts.list {
            let dest = path.and_then(|p| target(p, true));
            let name = dest
                .as_deref()
                .map_or(OsStr::new("stdout"), Path::as_os_str);
            self.totals.add(counted.size, &stats, name)?;
        }
        Ok(())
    }

    fn filter(
        &mut self,
        input: impl Read,
        path: Option<&Path>,
        meta: Option<&Metadata>,
    ) -> io::Result<()> {
        if self.opts.test || self.opts.list {
            return self.convert(input, &mut io::sink(), path, meta);
        }
        if !self.opts.decode && io::stdout().is_terminal() {
            return Err(io::Error::other(
                "compressed data not written to a terminal",
            ));
        }
        self.convert(input, &mut bu_sys::Stdout, path, meta)
    }

    fn file(&mut self, path: &Path, meta: &Metadata) -> io::Result<()> {
        let name = path.as_os_str();
        if meta.is_dir() {
            if !self.opts.recursive {
                self.message(name, " is a directory -- ignored", 2, false);
                return Ok(());
            }
            // Snapshot entries before creating their siblings.
            let entries = fs::read_dir(path)?.collect::<io::Result<Vec<_>>>()?;
            for entry in entries {
                let child = entry.path();
                if entry.file_type()?.is_symlink() {
                    continue;
                }
                self.operand(&child);
            }
            return Ok(());
        }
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
        if meta.nlink() > 1 {
            self.message(name, " has other links -- unchanged", 2, false);
            return Ok(());
        }
        if !self.opts.decode {
            if let Some(s) = suffix(path) {
                self.message(
                    name,
                    &format!(
                        " already has {} suffix -- unchanged",
                        std::str::from_utf8(s).unwrap()
                    ),
                    0,
                    false,
                );
                return Ok(());
            }
        }
        let Some(dest) = target(path, self.opts.decode) else {
            if !self.opts.recursive {
                self.message(name, ": unknown suffix -- ignored", 2, false);
            }
            return Ok(());
        };
        let input = File::open(path)?;
        if !same(&input.metadata()?, meta) {
            return Err(io::Error::other("input changed"));
        }
        // Exclusive creation also rejects dangling links. On failure,
        // remove only the output created here and retain the input.
        let mut out = match OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&dest)
        {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                self.message(
                    dest.as_os_str(),
                    " already exists;\tnot overwritten",
                    2,
                    false,
                );
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        let created = out.metadata()?;
        let result = (|| {
            self.convert(input, &mut out, Some(path), Some(meta))?;
            out.flush()?;
            if created.uid() != meta.uid() || created.gid() != meta.gid() {
                // An unprivileged caller may be unable to restore the input's group.
                let _ = std::os::unix::fs::fchown(&out, Some(meta.uid()), Some(meta.gid()));
            }
            out.set_permissions(Permissions::from_mode(meta.mode() & 0o777))?;
            out.set_times(
                fs::FileTimes::new()
                    .set_accessed(meta.accessed()?)
                    .set_modified(meta.modified()?),
            )?;
            Ok(())
        })();
        if !same(&created, &fs::symlink_metadata(&dest)?) {
            return Err(io::Error::other("output changed"));
        }
        if let Err(e) = result {
            fs::remove_file(&dest)?;
            return Err(e);
        }
        if !self.opts.keep {
            if !same(meta, &fs::symlink_metadata(path)?) {
                return Err(io::Error::other("input changed"));
            }
            fs::remove_file(path)?;
        }
        Ok(())
    }
    fn operand(&mut self, path: &Path) {
        let mut path = path.to_owned();
        let mut meta = fs::symlink_metadata(&path);
        if self.opts.decode
            && suffix(&path).is_none()
            && meta
                .as_ref()
                .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        {
            for ext in [".gz", ".z", "-z", ".Z"] {
                let mut candidate = path.clone();
                candidate.as_mut_os_string().push(ext);
                meta = fs::symlink_metadata(&candidate);
                if meta.is_ok() {
                    path = candidate;
                    break;
                }
            }
            if meta.is_err() {
                path.as_mut_os_string().push(".gz");
            }
        }
        if let Err(e) = meta.and_then(|m| self.file(&path, &m)) {
            self.error(path.as_os_str(), e)
        }
    }
}

fn same(a: &Metadata, b: &Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}

pub fn run(command: &str) -> ExitCode {
    if let Err(e) = bu_sys::default_sigpipe() {
        return bu_diag::Diagnostics("gzip").error(e, 1);
    }
    let (opts, files) = match Options::parse(command) {
        Ok(parsed) => parsed,
        Err(flag) => {
            if let Ok(mut err) = bu_sys::stderr() {
                let _ = err.write_all(b"gzip: unsupported option ");
                let _ = err.write_all(flag.as_bytes());
                let _ = err.write_all(b"\n");
            }
            return ExitCode::FAILURE;
        }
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
                if state.opts.decode && stdin.is_terminal() {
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
    if t.files > 1 {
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
