//! Command semantics and suffixes: bzip2 1.0.8 manual, §§2.3–2.5.
//! https://sourceware.org/bzip2/manual/manual.html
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

struct Options {
    name: &'static str,
    decompress: bool,
    test: bool,
    stdout: bool,
    keep: bool,
    small: bool,
    level: u8,
    meter: Meter,
}

const HELP: &str = "[-cdkst1-9] [--] [FILE ...]
  -d, --decompress  Restore compressed data
  -c, --stdout      Send each result to standard output and keep the input
  -k, --keep        Leave the input in place after writing a file
  -s, --small       Use compact decoding or limit compression to 200,000 bytes per block
  -t, --test        Verify every block and stream without writing a file
  -1 through -9     Set the block limit in units of 100,000 bytes (default 9)
With no files, read standard input. Existing files are never replaced.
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
                if !self.decompress {
                    self.message(&[b"Input file ", input, b" already has ", suffix, b" suffix."]);
                    return None;
                }
                return Some(OsString::from_vec([stem, extension].concat()).into());
            }
        }
        let mut out = path.as_os_str().to_owned();
        if self.decompress {
            out.push(".out");
            self.message(&[
                b"Can't guess original name for ",
                input,
                b" -- using ",
                out.as_bytes(),
            ]);
        } else {
            out.push(".bz2");
        }
        Some(out.into())
    }

    fn data_error(&self, input: Option<&[u8]>, target: Option<&[u8]>, truncated: bool) {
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

    fn stream(
        &mut self,
        source: Option<&[u8]>,
        target: Option<&[u8]>,
        input: impl Read,
        out: impl Write,
    ) -> Status {
        let name = source.unwrap_or(b"(stdin)");
        let decode = if self.small { decode_small } else { decode };
        let result = if self.test {
            decode(input, &mut io::sink() as &mut dyn Write, &mut self.meter)
        } else if self.decompress {
            // Do not flush the final partial buffer after a failed checksum.
            let mut buf = io::BufWriter::new(out);
            let result = decode(input, &mut buf as &mut dyn Write, &mut self.meter);
            let result = result.and_then(|tail| {
                buf.flush()?;
                Ok(tail)
            });
            let _ = buf.into_parts();
            result
        } else {
            encode(input, out, self.level)
                .map(|_| false)
                .map_err(DecodeError::Io)
        };
        match result {
            Ok(tail) => {
                if tail {
                    eprintln!();
                    self.message(&[name, b": trailing garbage after EOF ignored"]);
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
            Err(DecodeError::Magic) if !self.test => {
                self.message(&[name, b" is not a bzip2 file."]);
                Status::Invalid
            }
            Err(error @ (DecodeError::Truncated | DecodeError::Corrupt)) if !self.test => {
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
                self.message(&[name, b": ", reason]);
                Status::Invalid
            }
        }
    }

    fn file(&mut self, path: &Path) -> Status {
        let name = path.as_os_str().as_bytes();
        let replace = !self.stdout && !self.test;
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
        if replace && meta.nlink() > 1 {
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
            options.custom_flags(bu_sys::O_NOFOLLOW as i32);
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
        if fs::symlink_metadata(&dest).is_ok() {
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
        // Publish the completed inode without replacing a concurrent creator.
        if let Err(e) = fs::hard_link(guard.path(), &dest) {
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

    fn process(&mut self) -> u8 {
        let mut files = Vec::new();
        let mut operands = false;
        for arg in env::args_os().skip(1) {
            let bytes = arg.as_bytes();
            if operands || !bytes.starts_with(b"-") {
                files.push(arg);
                continue;
            }
            // A bare dash contributes no flags or names. With no names we read stdin.
            let flags: &[u8] = match bytes {
                b"--" => {
                    operands = true;
                    continue;
                }
                b"--decompress" => b"d",
                b"--keep" => b"k",
                b"--small" => b"s",
                b"--test" => b"t",
                b"--stdout" => b"c",
                b"--help" | b"-h" => {
                    eprint!("Usage: {} {HELP}", self.name);
                    return 0;
                }
                _ => &bytes[1..],
            };
            for &flag in flags {
                match flag {
                    b'c' => self.stdout = true,
                    b'd' => self.decompress = true,
                    b't' => self.test = true,
                    b'k' => self.keep = true,
                    b's' => self.small = true,
                    b'1'..=b'9' => self.level = flag - b'0',
                    _ => {
                        self.message(&[b"Bad flag \x60", bytes, b"'"]);
                        return 1;
                    }
                }
            }
        }
        if self.test && self.stdout {
            self.message(&[b"-c and -t cannot be used together."]);
            return 1;
        }
        self.stdout |= self.name == "bzcat" && !self.test;
        if self.small {
            self.level = self.level.min(2);
        }
        if !self.test
            && !self.decompress
            && (files.is_empty() || self.stdout)
            && io::stdout().is_terminal()
        {
            self.message(&[b"refusing to write compressed data to a terminal"]);
            return 1;
        }
        if files.is_empty() {
            if (self.decompress || self.test) && io::stdin().is_terminal() {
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
                if remaining != 0 {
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
    bu_sys::set_file_times(
        path,
        (meta.atime(), meta.atime_nsec()),
        (meta.mtime(), meta.mtime_nsec()),
        true,
    )
}

pub fn run(name: &'static str) -> ExitCode {
    let limit = env::var_os("BTEST_STEP_LIMIT")
        .as_deref()
        .and_then(OsStr::to_str)
        .and_then(|s| s.parse().ok());
    let mut opts = Options {
        name,
        decompress: name != "bzip2",
        stdout: false,
        keep: false,
        small: false,
        test: false,
        level: 9,
        meter: limit.map(Meter::limited).unwrap_or_default(),
    };
    let status = opts.process();
    if opts.test && status == 2 {
        eprintln!("\n{RECOVERY}");
    }
    if limit.is_some() {
        eprintln!("BTEST_STEPS={}", opts.meter.steps);
    }
    status.into()
}
