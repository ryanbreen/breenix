//! Compressed inputs of the bzip2 and XZ Utils helper commands (bzgrep(1),
//! xzdiff(1), and their relatives). Each input is decoded in this process and
//! its failures are reported in the words of the format's own command.
#![forbid(unsafe_code)]
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, BufReader, BufWriter, Read, Write},
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::Path,
    process::{Command, Stdio},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Gzip,
    Bzip2,
    /// Also LZMA and lzip, which xz(1) reads.
    Xz,
    Lzop,
    Zstd,
    /// Wonderland has no LZ4 decoder, so lz4(1) is run if it is installed.
    Lz4,
}
use Format::*;

/// The commands a helper belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    /// bzgrep, bzdiff, bzless, and the like: bzip2 data or plain data.
    Bzip2,
    /// xzgrep, xzdiff, and the like: the formats xzgrep(1) lists, by suffix.
    Xz,
}

// xzgrep 5.8.1 and xzdiff 5.8.1, observed with one file for each suffix. A
// name that stands for a tar archive gets its .tar back.
const SUFFIXES: &[(&str, Format, &str)] = &[
    (".gz", Gzip, ""),
    ("-gz", Gzip, ""),
    (".z", Gzip, ""),
    ("-z", Gzip, ""),
    ("_z", Gzip, ""),
    (".Z", Gzip, ""),
    (".tgz", Gzip, ".tar"),
    (".taz", Gzip, ".tar"),
    (".bz2", Bzip2, ""),
    ("-bz2", Bzip2, ""),
    (".tbz", Bzip2, ".tar"),
    (".tbz2", Bzip2, ".tar"),
    (".xz", Xz, ""),
    ("-xz", Xz, ""),
    (".lzma", Xz, ""),
    ("-lzma", Xz, ""),
    (".lz", Xz, ""),
    (".txz", Xz, ".tar"),
    (".tlz", Xz, ".tar"),
    (".lzo", Lzop, ""),
    ("-lzo", Lzop, ""),
    (".tzo", Lzop, ".tar"),
    (".zst", Zstd, ""),
    ("-zst", Zstd, ""),
    (".tzst", Zstd, ".tar"),
    (".lz4", Lz4, ""),
    ("-lz4", Lz4, ""),
];
// The suffixes bzip2(1) replaces.
const BZIP2_SUFFIXES: &[(&str, Format, &str)] = &[
    (".bz2", Bzip2, ""),
    (".bz", Bzip2, ""),
    (".tbz2", Bzip2, ".tar"),
    (".tbz", Bzip2, ".tar"),
];

impl Family {
    /// The format a name's suffix gives, and the name of the plain file.
    pub fn suffix(self, name: &OsStr) -> Option<(Format, OsString)> {
        let table = match self {
            Self::Bzip2 => BZIP2_SUFFIXES,
            Self::Xz => SUFFIXES,
        };
        table.iter().find_map(|(suffix, format, tail)| {
            let stem = name.as_bytes().strip_suffix(suffix.as_bytes())?;
            if stem.is_empty() || stem.ends_with(b"/") {
                return None;
            }
            let base = OsString::from_vec([stem, tail.as_bytes()].concat());
            Some((*format, base))
        })
    }

    /// How to read a file whatever its name is. The decoder of each family's
    /// own format copies plain data unchanged.
    pub fn reader(self, name: &OsStr) -> Format {
        match self {
            Self::Bzip2 => Bzip2,
            Self::Xz => self.suffix(name).map_or(Xz, |(format, _)| format),
        }
    }

    /// Whether a file without a known suffix holds the family's own format.
    /// This reads the start of the file, so give it a regular file.
    pub fn holds(self, file: &mut impl Read) -> io::Result<bool> {
        let mut head = Vec::new();
        file.take(13).read_to_end(&mut head)?;
        Ok(match self {
            // The signature, a level, and the mark of a block or of the end.
            Self::Bzip2 => {
                matches!(head[..], [b'B', b'Z', b'h', b'1'..=b'9', ..])
                    && head.get(4..10).is_some_and(|mark| {
                        mark == b"1AY&SY" || mark == b"\x17\x72\x45\x38\x50\x90"
                    })
            }
            Self::Xz => {
                head.starts_with(b"\xfd7zXZ\0")
                    || bu_xz::check_format(&head[..], bu_xz::Options::default()).is_ok()
            }
        })
    }
}

/// A failure of one input, which `report` describes on standard error.
#[derive(Debug)]
pub struct Failure {
    format: Format,
    name: OsString,
    opening: bool,
    error: io::Error,
}

impl Failure {
    pub fn error(&self) -> &io::Error {
        &self.error
    }
    /// The reader of the output went away, which is not a fault of the input.
    pub fn is_closed_pipe(&self) -> bool {
        !self.opening && self.error.kind() == io::ErrorKind::BrokenPipe
    }
    pub fn report(self) {
        let name = self.name.as_bytes();
        let shown: &[u8] = if name == b"-" { b"(stdin)" } else { name };
        let reason = bu_diag::file_error(&self.error);
        let reason = reason.as_bytes();
        let line = match self.format {
            Gzip => return gzip::report(&self.name, self.error),
            Xz => return xz::filter::report(&self.name, self.error),
            Bzip2 if self.opening && self.error.kind() == io::ErrorKind::IsADirectory => {
                [b"bzip2: Input file ", name, b" is a directory.\n"].concat()
            }
            Bzip2 if self.opening => [
                b"bzip2: Can't open input file ",
                name,
                b": ",
                reason,
                b".\n",
            ]
            .concat(),
            Bzip2 => [b"bzip2: ", shown, b": ", reason, b"\n"].concat(),
            Lzop if self.opening => {
                [b"lzop: ", name, b": can't open input file: ", reason, b"\n"].concat()
            }
            Lzop => [b"lzop: ", name, b": ", reason, b"\n"].concat(),
            Zstd if self.opening => {
                bu_zstd::cannot_stat(&self.name, &bu_diag::file_error(&self.error))
            }
            Zstd => bu_zstd::failed(&self.name, &bu_diag::file_error(&self.error)),
            Lz4 => [b"lz4: ", name, b": ", reason, b"\n"].concat(),
        };
        let _ = io::stderr().write_all(&line);
    }
}

enum Source {
    Gzip(gzip::Input),
    File(File),
    Stdin,
    /// gzip -q and xz -q pass over a directory in silence.
    Nothing,
}

/// An input that is open but not yet read, so that a command can check each
/// of its operands before it starts another program.
pub struct Input {
    format: Format,
    name: OsString,
    source: Source,
    /// What `feed` has read of the source.
    head: Vec<u8>,
}

/// An output that takes and discards everything once its reader is gone.
struct Drain<W>(Option<W>);
impl<W: Write> Drain<W> {
    fn attempt<T>(&mut self, gone: T, act: impl FnOnce(&mut W) -> io::Result<T>) -> io::Result<T> {
        let Some(output) = &mut self.0 else {
            return Ok(gone);
        };
        match act(output) {
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => {
                self.0 = None;
                Ok(gone)
            }
            result => result,
        }
    }
}
impl<W: Write> Write for Drain<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.attempt(buf.len(), |output| output.write(buf))
    }
    fn flush(&mut self) -> io::Result<()> {
        self.attempt((), W::flush)
    }
}

impl Input {
    /// A dash is standard input.
    pub fn open(format: Format, name: &OsStr) -> Result<Self, Failure> {
        let source = if name == "-" {
            Ok(Source::Stdin)
        } else if format == Gzip {
            match gzip::Input::open(name) {
                Ok(input) => Ok(Source::Gzip(input)),
                Err((path, error)) => {
                    return Err(Failure {
                        format,
                        name: path.into_os_string(),
                        opening: true,
                        error,
                    })
                }
            }
        } else {
            open(format, Path::new(name))
        };
        match source {
            Ok(source) => Ok(Self {
                format,
                name: name.to_owned(),
                source,
                head: Vec::new(),
            }),
            Err(error) => Err(Failure {
                format,
                name: name.to_owned(),
                opening: true,
                error,
            }),
        }
    }

    /// Write the expanded data to a command that may stop reading before their
    /// end, as grep -q does. Compressed data are then still checked to their
    /// end. Plain data have nothing to check and need not end, so the closed
    /// pipe stops them.
    pub fn feed(mut self, output: impl Write) -> Result<(), Failure> {
        match self.is_plain() {
            Ok(true) => self.copy(output),
            Ok(false) => self.copy(Drain(Some(output))),
            Err(error) => Err(Failure {
                format: self.format,
                name: self.name,
                opening: false,
                error,
            }),
        }
    }

    fn is_plain(&mut self) -> io::Result<bool> {
        // As much as each decoder looks at to know its format.
        let (size, is_plain): (u64, fn(&[u8]) -> bool) = match self.format {
            Gzip => return Ok(matches!(&self.source, Source::Gzip(input) if input.is_plain())),
            Bzip2 => (4, bzip2::is_plain),
            Xz => (13, xz::filter::is_plain),
            Zstd => (4, bu_zstd::is_plain),
            Lzop | Lz4 => return Ok(false),
        };
        match &self.source {
            Source::File(file) => file.take(size).read_to_end(&mut self.head)?,
            Source::Stdin => io::stdin().take(size).read_to_end(&mut self.head)?,
            Source::Gzip(_) | Source::Nothing => 0,
        };
        Ok(is_plain(&self.head))
    }

    /// Write the expanded data. What precedes a fault in the input is written.
    pub fn copy(self, output: impl Write) -> Result<(), Failure> {
        let (format, name) = (self.format, self.name);
        let head = io::Cursor::new(self.head);
        let result = match self.source {
            Source::Nothing => Ok(()),
            // Standard input has no name to choose a format by, so only the
            // family's own formats reach here.
            Source::Stdin => decode(format, head.chain(io::stdin()), output),
            Source::File(file) if format == Lz4 => lz4(file, output),
            Source::File(file) => decode(format, head.chain(file), output),
            Source::Gzip(input) => {
                return input.expand(output).map_err(|(path, error)| Failure {
                    format,
                    name: path.into_os_string(),
                    opening: false,
                    error,
                })
            }
        };
        result.map_err(|error| Failure {
            format,
            name,
            opening: false,
            error,
        })
    }
}

fn open(format: Format, path: &Path) -> io::Result<Source> {
    let file = File::open(path)?;
    if file.metadata()?.is_dir() {
        return if format == Xz {
            Ok(Source::Nothing)
        } else {
            Err(io::ErrorKind::IsADirectory.into())
        };
    }
    Ok(Source::File(file))
}

fn decode(format: Format, input: impl Read + Send + 'static, output: impl Write) -> io::Result<()> {
    match format {
        Xz => xz::filter::expand(input, output),
        Bzip2 => bzip2::filter(input, output),
        Zstd => bu_zstd::cat(input, output),
        Lzop => lzop(input, output),
        Gzip | Lz4 => Err(io::ErrorKind::Unsupported.into()),
    }
}

/// Every member of an lzop file. Data after the last one is ignored.
fn lzop(input: impl Read, output: impl Write) -> io::Result<()> {
    use bu_lzo::{After, Error, Reader, Sums, Work};
    let fault = |e| match e {
        Error::Io(e) => e,
        e => io::Error::new(io::ErrorKind::InvalidData, e.to_string()),
    };
    let mut output = BufWriter::new(output);
    let mut reader = Reader::new(BufReader::new(input), Sums::Check);
    let mut work = Work::default();
    let result = (|| {
        reader.first().map_err(fault)?;
        loop {
            while let Some(plain) = reader.block(&mut work).map_err(fault)? {
                output.write_all(plain)?;
            }
            if !matches!(reader.after().map_err(fault)?, After::Member(_)) {
                return Ok(());
            }
        }
    })();
    let flushed = output.flush();
    // A second attempt to flush on drop could write to a closed pipe again.
    let _ = output.into_parts();
    result.and(flushed)
}

/// lz4(1), -d and -c. The file is the child's standard input, so its name is
/// never part of the command.
fn lz4(file: File, mut output: impl Write) -> io::Result<()> {
    let mut child = Command::new("lz4")
        .arg("-dc")
        .stdin(file)
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| {
            let reason = format!("cannot run lz4: {}", bu_diag::file_error(&e));
            io::Error::other(reason)
        })?;
    let mut stream = child.stdout.take().expect("the pipe was requested");
    let copied = io::copy(&mut stream, &mut output).and_then(|_| output.flush());
    // The child stops on its next write once the pipe is closed.
    drop(stream);
    let status = child.wait()?;
    copied?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other("lz4 failed"))
    }
}

#[cfg(test)]
mod tests;
