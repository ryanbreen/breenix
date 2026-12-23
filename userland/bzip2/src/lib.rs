//! Command semantics and suffixes: bzip2 1.0.8 manual, §§2.3–2.5.
//! https://sourceware.org/bzip2/manual/manual.html
#![forbid(unsafe_code)]
mod verbose;

use bu_bzip2::{decode, decode_small, encode, DecodeError, Meter};
use bu_diag::file_error;
use std::{
    env,
    ffi::{OsStr, OsString},
    fs::{self, File, Metadata, OpenOptions},
    io::{self, IsTerminal, Read, Write},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::{fchown, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    process::ExitCode,
};

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum Status {
    Success,
    FileError,
    Invalid,
    Fatal,
}

impl Status {
    fn code(self) -> u8 {
        match self {
            Self::Success => 0,
            Self::FileError => 1,
            Self::Invalid | Self::Fatal => 2,
        }
    }
}

const RECOVERY: &str = "You can use the \x60bzip2recover' program to attempt to recover\ndata from undamaged sections of corrupted files.\n";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Compress,
    Decompress,
    Test,
}

struct Options {
    name: &'static str,
    version: &'static str,
    mode: Mode,
    force: bool,
    quiet: bool,
    verbosity: u8,
    width: usize,
    stdout: bool,
    keep: bool,
    small: bool,
    level: u8,
    meter: Meter,
}

const HELP: &str = "[-cdfkqstzvLV1-9] [--] [FILE ...]
  -z, --compress    Create a compressed stream
  -f, --force       Replace output files, break hard links, and copy plain input when decoding
  -q, --quiet       Omit optional warnings
  -v, --verbose     Report results, repeat for block and checksum details
  -L, --license     Show the version and license
  -V, --version     Show the version and license
  -h, --help        Show this summary
  -d, --decompress  Restore compressed data
  -c, --stdout      Send each result to standard output and keep the input
  -k, --keep        Leave the input in place after writing a file
  -s, --small       Use compact decoding or limit compression to 200,000 bytes per block
  -t, --test        Verify every block and stream without writing a file
  -1 through -9     Set the block limit in units of 100,000 bytes (default 9)
  --fast, --best    Select level 1 or 9
  --repetitive-fast, --repetitive-best   Obsolete sorting hints, ignored
Read defaults from BZIP2, then BZIP. With no files, read standard input.
";

// Suffix substitution, longest first. Only the final component changes.
const SUFFIXES: [(&[u8], &[u8]); 4] = [
    (b".tbz2", b".tar"),
    (b".tbz", b".tar"),
    (b".bz2", b""),
    (b".bz", b""),
];

impl Options {
    fn message(&self, parts: &[&[u8]]) {
        let mut err = io::stderr().lock();
        let _ = write!(err, "{}: ", self.name);
        for part in parts {
            let _ = err.write_all(part);
        }
        let _ = writeln!(err);
    }
    fn output(&self, path: &Path) -> Option<PathBuf> {
        let input = path.as_os_str().as_bytes();
        for (suffix, extension) in SUFFIXES {
            if let Some(stem) = input.strip_suffix(suffix) {
                if self.mode == Mode::Compress {
                    if !self.quiet {
                        self.message(&[
                            b"Input file ",
                            input,
                            b" already has ",
                            suffix,
                            b" suffix.",
                        ]);
                    }
                    return None;
                }
                return Some(OsString::from_vec([stem, extension].concat()).into());
            }
        }
        let mut out = path.as_os_str().to_owned();
        if self.mode == Mode::Decompress {
            out.push(".out");
            if !self.quiet {
                self.message(&[
                    b"Can't guess original name for ",
                    input,
                    b" -- using ",
                    out.as_bytes(),
                ]);
            }
        } else {
            out.push(".bz2");
        }
        Some(out.into())
    }

    fn data_error(&self, input: Option<&[u8]>, target: Option<&[u8]>, truncated: bool) {
        if self.quiet && truncated {
            return;
        }
        eprintln!();
        if truncated {
            self.message(&[b"Compressed file ends unexpectedly;\n\tperhaps it is corrupted?  *Possible* reason follows."]);
            // The reference reports the preceding terminal or destination probe.
            self.message(&[match target {
                Some(_) => b"No such file or directory",
                None if input.is_none() => b"Inappropriate ioctl for device",
                None => b"Success",
            }]);
        } else {
            self.message(&[b"Data integrity error when decompressing."]);
            if self.quiet {
                return;
            }
        }
        let mut err = io::stderr().lock();
        for part in [
            b"\tInput file = ",
            input.unwrap_or(b"(stdin)"),
            b", output file = ",
            target.unwrap_or(b"(stdout)"),
        ] {
            let _ = err.write_all(part);
        }
        let _ = writeln!(err, "\n\nIt is possible that the compressed file(s) have become corrupted.\nYou can use the -tvv option to test integrity of such files.\n\n{RECOVERY}");
        if let Some(path) = target {
            self.message(&[b"Deleting output file ", path, b", if it exists."]);
        }
    }

    fn restore(&mut self, mut input: impl Read, mut out: impl Write) -> Result<bool, DecodeError> {
        // Tsai §2.2.2. Replay the signature even on a pipe.
        let mut prefix = Vec::new();
        if self.force && self.mode == Mode::Decompress {
            input.by_ref().take(4).read_to_end(&mut prefix)?;
            // Empty input has no signature. B, BZ, and BZh are truncated headers.
            if prefix.is_empty() {
                return Ok(false);
            }
            if is_plain(&prefix) {
                out.write_all(&prefix)?;
                io::copy(&mut input, &mut out)?;
                return Ok(false);
            }
        }
        let input = prefix.as_slice().chain(input);
        if self.verbosity >= 2 {
            verbose::decode(input, out, &mut self.meter, self.small, self.verbosity)
        } else if self.small {
            decode_small(input, out, &mut self.meter)
        } else {
            decode(input, out, &mut self.meter)
        }
    }

    fn stream(
        &mut self,
        source: Option<&[u8]>,
        target: Option<&[u8]>,
        input: impl Read,
        out: impl Write,
    ) -> Status {
        let name = source.unwrap_or(b"(stdin)");
        if self.verbosity != 0 {
            let mut err = io::stderr().lock();
            let _ = err.write_all(b"  ");
            let _ = err.write_all(name);
            let _ = write!(
                err,
                ": {:width$}",
                "",
                width = self.width.saturating_sub(name.len())
            );
        }
        let result = if self.mode == Mode::Test {
            self.restore(input, io::sink())
        } else if self.mode == Mode::Decompress {
            // Do not flush the final partial buffer after a failed checksum.
            let mut buf = io::BufWriter::new(out);
            let result = self.restore(input, &mut buf);
            let result = result.and_then(|tail| {
                buf.flush()?;
                Ok(tail)
            });
            let _ = buf.into_parts();
            result
        } else {
            if self.verbosity == 0 {
                encode(input, out, self.level)
            } else {
                verbose::encode(input, out, self.level, self.verbosity)
            }
            .map(|_| false)
            .map_err(DecodeError::Io)
        };
        match result {
            Ok(tail) => {
                if tail && !self.quiet && !(self.force && self.mode == Mode::Decompress) {
                    eprintln!();
                    self.message(&[name, b": trailing garbage after EOF ignored"]);
                }
                if self.verbosity != 0 {
                    match self.mode {
                        Mode::Test => eprintln!("ok"),
                        Mode::Decompress => eprintln!("done"),
                        Mode::Compress => {}
                    }
                }
                Status::Success
            }
            Err(DecodeError::Io(e)) => {
                self.message(&[name, b": ", file_error(&e).as_bytes()]);
                Status::FileError
            }
            Err(DecodeError::Randomised) => {
                self.message(&[b"randomised blocks are unsupported"]);
                Status::Invalid
            }
            Err(DecodeError::Magic) if self.mode != Mode::Test => {
                if self.verbosity != 0 {
                    eprintln!("not a bzip2 file.");
                } else {
                    self.message(&[name, b" is not a bzip2 file."]);
                }
                Status::Invalid
            }
            Err(error @ (DecodeError::Truncated | DecodeError::Corrupt))
                if self.mode != Mode::Test =>
            {
                self.data_error(source, target, matches!(error, DecodeError::Truncated));
                Status::Fatal
            }
            Err(error) => {
                let reason: &[u8] = match error {
                    DecodeError::Truncated => b"file ends unexpectedly",
                    DecodeError::Magic => b"bad magic number (file not created by bzip2)",
                    DecodeError::Limit => b"decoder work limit exceeded",
                    _ => b"data integrity (CRC) error in data",
                };
                if self.verbosity == 0 {
                    self.message(&[name, b": ", reason]);
                } else {
                    let _ = io::stderr().lock().write_all(reason);
                    eprintln!();
                }
                Status::Invalid
            }
        }
    }

    fn file(&mut self, path: &Path) -> Status {
        let name = path.as_os_str().as_bytes();
        let replace = !self.stdout && self.mode != Mode::Test;
        let meta = match fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) => return self.open_error(name, e),
        };
        if meta.is_dir() {
            self.message(&[b"Input file ", name, b" is a directory."]);
            return Status::FileError;
        }
        if replace && !meta.is_file() {
            self.message(&[b"Input file ", name, b" is not a normal file."]);
            return Status::FileError;
        }
        if replace && !self.force && meta.nlink() > 1 {
            let links = meta.nlink() - 1;
            let desc = if links == 1 {
                "other link"
            } else {
                "other links"
            };
            self.message(&[
                b"Input file ",
                name,
                format!(" has {links} {desc}.").as_bytes(),
            ]);
            return Status::FileError;
        }
        let mut options = OpenOptions::new();
        if replace {
            options.custom_flags(bu_sys::OpenFlags::NOFOLLOW as i32);
        }
        let input = match options.read(true).open(path) {
            Ok(f) => f,
            Err(e) => return self.open_error(name, e),
        };
        if !replace {
            return self.stream(Some(name), None, input, io::stdout().lock());
        }
        let Some(dest) = self.output(path) else {
            return Status::FileError;
        };
        let target = dest.as_os_str().as_bytes();
        if !self.force && fs::symlink_metadata(&dest).is_ok() {
            return self.create_error(target, io::ErrorKind::AlreadyExists.into());
        }
        let mut temp = dest.with_file_name(format!(".bzip2-{}", std::process::id()));
        if temp == dest {
            temp.set_extension("tmp");
        }
        let (guard, out) = match bu_sys::ScratchFile::create(temp) {
            Ok(pair) => pair,
            Err(e) => {
                self.message(&[target, b": ", file_error(&e).as_bytes()]);
                return Status::FileError;
            }
        };
        let status = self.stream(Some(name), Some(target), &input, &out);
        if status != Status::Success {
            return status;
        }
        if let Err(e) = preserve(guard.path(), &out, &meta) {
            self.message(&[target, b": ", file_error(&e).as_bytes()]);
            return Status::FileError;
        }
        // Rename replaces the directory entry itself, including symlinks.
        // Leave any old destination intact until the new file is complete.
        let publish = if self.force {
            fs::rename(guard.path(), &dest)
        } else {
            fs::hard_link(guard.path(), &dest)
        };
        if let Err(e) = publish {
            return self.create_error(target, e);
        }
        drop(guard);
        if !self.keep {
            if !same_file(path, &input) || !same_file(&dest, &out) {
                self.message(&[name, b": file changed during conversion"]);
                return Status::FileError;
            }
            if let Err(e) = fs::remove_file(path) {
                self.message(&[name, b": ", file_error(&e).as_bytes()]);
                return Status::FileError;
            }
        }
        status
    }

    fn create_error(&self, target: &[u8], e: io::Error) -> Status {
        if e.kind() == io::ErrorKind::AlreadyExists {
            self.message(&[b"Output file ", target, b" already exists."]);
        } else {
            self.message(&[
                b"Can't create output file ",
                target,
                b": ",
                file_error(&e).as_bytes(),
                b".",
            ]);
        }
        Status::FileError
    }

    fn open_error(&self, name: &[u8], e: io::Error) -> Status {
        self.message(&[
            b"Can't open input file ",
            name,
            b": ",
            file_error(&e).as_bytes(),
            b".",
        ]);
        Status::FileError
    }

    fn process(&mut self, argv: impl Iterator<Item = std::ffi::OsString>) -> u8 {
        // Manual §2.3. Split on C whitespace, without shell expansion or UTF-8 conversion.
        let mut args = Vec::new();
        for key in ["BZIP2", "BZIP"] {
            if let Some(value) = env::var_os(key) {
                args.extend(
                    value
                        .as_bytes()
                        .split(|b| b.is_ascii_whitespace() || *b == 0x0b)
                        .filter(|s| !s.is_empty())
                        .map(|s| OsStr::from_bytes(s).to_owned()),
                );
            }
        }
        args.extend(argv.skip(1));
        let mut files = Vec::new();
        let mut short = Vec::new();
        let mut long = Vec::new();
        let mut operands = false;
        for arg in &args {
            let bytes = arg.as_bytes();
            if operands || !bytes.starts_with(b"-") {
                files.push(arg);
            } else if bytes == b"--" {
                operands = true;
            } else if bytes.starts_with(b"--") {
                long.push(bytes);
            } else {
                short.push(bytes);
            }
        }
        // The reference processes short groups first, even when a long
        // option precedes them on the command line (suite case fast).
        for bytes in short.into_iter().chain(long) {
            let flags: &[u8] = match bytes {
                b"--compress" => b"z",
                b"--decompress" => b"d",
                b"--force" => b"f",
                b"--keep" => b"k",
                b"--small" => b"s",
                b"--test" => b"t",
                b"--stdout" => b"c",
                b"--quiet" => b"q",
                b"--verbose" => b"v",
                b"--license" | b"--version" => b"V",
                b"--help" => b"h",
                b"--fast" => b"1",
                b"--best" => b"9",
                b"--repetitive-fast" | b"--repetitive-best" => {
                    self.message(&[bytes, b" is redundant in versions 0.9.5 and above"]);
                    continue;
                }
                _ => &bytes[1..],
            };
            for &flag in flags {
                match flag {
                    b'c' => self.stdout = true,
                    b'd' => self.mode = Mode::Decompress,
                    b'z' => self.mode = Mode::Compress,
                    b't' => self.mode = Mode::Test,
                    b'f' => self.force = true,
                    b'q' => self.quiet = true,
                    b'v' => self.verbosity = self.verbosity.saturating_add(1),
                    b'k' => self.keep = true,
                    b's' => self.small = true,
                    b'1'..=b'9' => self.level = flag - b'0',
                    b'h' => {
                        eprint!("Usage: {} {HELP}", self.name);
                        return 0;
                    }
                    b'L' | b'V' => {
                        eprint!(
                            "{}\n{}",
                            bu_diag::version_line(self.name, self.version),
                            bu_diag::LICENSE
                        );
                        return 0;
                    }
                    _ => {
                        self.message(&[b"Bad flag \x60", bytes, b"'"]);
                        return 1;
                    }
                }
            }
        }
        self.width = files
            .iter()
            .map(|f| f.len())
            .max()
            .unwrap_or(0)
            .max(b"(stdin)".len());
        if self.mode == Mode::Test && self.stdout {
            self.message(&[b"-c and -t cannot be used together."]);
            return 1;
        }
        self.stdout |= self.name == "bzcat" && self.mode != Mode::Test;
        if self.small {
            self.level = self.level.min(2);
        }
        if self.mode == Mode::Compress
            && (files.is_empty() || self.stdout)
            && io::stdout().is_terminal()
        {
            self.message(&[b"refusing to write compressed data to a terminal"]);
            return 1;
        }
        if files.is_empty() {
            if self.mode != Mode::Compress && io::stdin().is_terminal() {
                self.message(&[b"refusing to read compressed data from a terminal"]);
                return 1;
            }
            return self
                .stream(None, None, io::stdin().lock(), io::stdout().lock())
                .code();
        }
        let mut status = Status::Success;
        for (i, file) in files.iter().enumerate() {
            status = status.max(self.file(Path::new(file)));
            if status == Status::Fatal {
                let remaining = files.len() - i - 1;
                if remaining != 0 && !self.quiet {
                    self.message(&[b"WARNING: some files have not been processed:"]);
                    self.message(&[format!(
                        "   {} specified on command line, {remaining} not processed yet.\n",
                        files.len()
                    )
                    .as_bytes()]);
                }
                break;
            }
        }
        status.code()
    }
}

fn same_file(path: &Path, file: &File) -> bool {
    match (fs::symlink_metadata(path), file.metadata()) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

fn preserve(path: &Path, out: &File, meta: &Metadata) -> io::Result<()> {
    out.sync_all()?;
    if !same_file(path, out) {
        return Err(io::Error::other("destination changed"));
    }
    let current = out.metadata()?;
    if (current.uid(), current.gid()) != (meta.uid(), meta.gid()) {
        // Ownership is best effort. A readable input may belong to another user.
        // Restore the mode afterwards because chown can clear set-ID bits.
        let _ = fchown(out, Some(meta.uid()), Some(meta.gid()));
    }
    out.set_permissions(meta.permissions())?;
    out.set_times(
        fs::FileTimes::new()
            .set_accessed(meta.accessed()?)
            .set_modified(meta.modified()?),
    )
}

/// In-process bzip2 -cdf for the search, comparison, and paging commands. Data
/// without a bzip2 signature is copied unchanged.
/// Whether `filter` copies data that begin with these four bytes, or with all
/// there are, unchanged. A part of the signature is a file cut short.
pub fn is_plain(head: &[u8]) -> bool {
    !b"BZh".starts_with(head) && !matches!(head, [b'B', b'Z', b'h', b'1'..=b'9'])
}

pub fn filter(input: impl Read, output: impl Write) -> io::Result<()> {
    let mut opts = Options {
        name: "bzip2",
        version: "",
        mode: Mode::Decompress,
        force: true,
        quiet: true,
        verbosity: 0,
        width: 0,
        stdout: true,
        keep: true,
        small: false,
        level: 9,
        meter: Meter::default(),
    };
    let mut out = io::BufWriter::new(output);
    let result = opts.restore(input, &mut out);
    let flushed = out.flush();
    // A second attempt to flush on drop could write to a closed pipe again.
    let _ = out.into_parts();
    let reason = match result {
        Ok(_) => return flushed,
        Err(DecodeError::Io(e)) => return Err(e),
        Err(DecodeError::Truncated) => "Compressed file ends unexpectedly",
        Err(DecodeError::Corrupt) => "Data integrity error when decompressing",
        Err(DecodeError::Magic) => "not a bzip2 file",
        Err(DecodeError::Randomised) => "randomised blocks are unsupported",
        Err(DecodeError::Limit) => "decoder work limit exceeded",
    };
    Err(io::Error::new(io::ErrorKind::InvalidData, reason))
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    run_with_args("bzip2", env!("CARGO_PKG_VERSION"), argv)
}

pub fn run_with_args(
    name: &'static str,
    version: &'static str,
    argv: impl Iterator<Item = std::ffi::OsString>,
) -> ExitCode {
    let limit = env::var_os("BTEST_STEP_LIMIT")
        .as_deref()
        .and_then(OsStr::to_str)
        .and_then(|s| s.parse().ok());
    let mut opts = Options {
        name,
        version,
        mode: if name == "bzip2" {
            Mode::Compress
        } else {
            Mode::Decompress
        },
        force: false,
        quiet: false,
        verbosity: 0,
        width: 0,
        stdout: false,
        keep: false,
        small: false,
        level: 9,
        meter: limit.map(Meter::limited).unwrap_or_default(),
    };
    let status = opts.process(argv);
    if opts.mode == Mode::Test && !opts.quiet && status == 2 {
        eprintln!("\n{RECOVERY}");
    }
    if limit.is_some() {
        eprintln!("BTEST_STEPS={}", opts.meter.steps);
    }
    status.into()
}
