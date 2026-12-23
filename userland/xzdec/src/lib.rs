//! xzdec(1): xzdec and lzmadec, which expand .xz or .lzma data to standard
//! output. They read no option from the environment and stop at the first
//! failure (case stops).
#![forbid(unsafe_code)]
use bu_opt::{getopt_partial, Arg, Spec};
use bu_xz::{Format, Meter, Options};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, BufWriter, Read, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};

const OPTIONS: &[Spec] = &[
    Spec::new("stdout", Some('c'), Arg::Flag),
    Spec::new("to-stdout", None, Arg::Flag),
    Spec::new("decompress", Some('d'), Arg::Flag),
    Spec::new("uncompress", None, Arg::Flag),
    Spec::new("keep", Some('k'), Arg::Flag),
    Spec::new("quiet", Some('q'), Arg::Flag),
    Spec::new("no-warn", Some('Q'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];

fn help(name: &str, suffix: &str) -> String {
    format!(
        "Usage: {name} [OPTION]... [FILE]...
Expand {suffix} files to standard output.

  -d, --decompress   accepted for xz(1), and does nothing
  -k, --keep         accepted for xz(1), and does nothing
  -c, --stdout       accepted for xz(1), and does nothing
  -q, --quiet        give it twice to hide errors
  -Q, --no-warn      accepted for xz(1), and does nothing
  -h, --help         show this help
  -V, --version      show the version

With no FILE, or when FILE is -, read standard input.
"
    )
}

/// The two sides of the decoder, which returns one io::Error for either.
struct Reading<R> {
    inner: R,
    failed: Option<io::Error>,
}
impl<R: Read> Read for Reading<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf).map_err(|e| {
            let kind = e.kind();
            if kind != io::ErrorKind::Interrupted {
                self.failed = Some(e);
            }
            kind.into()
        })
    }
}
struct Writing<W> {
    inner: W,
    failed: Option<io::Error>,
}
impl<W: Write> Write for Writing<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf).map_err(|e| {
            let kind = e.kind();
            if kind != io::ErrorKind::Interrupted {
                self.failed = Some(e);
            }
            kind.into()
        })
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

enum Fault {
    /// Standard output, which belongs to no input.
    Output(io::Error),
    Input(String),
}

/// Check the start of the input. A short file can only be cut off if what it
/// has agrees with the format (cases head and other-format).
fn recognize(head: &[u8], format: Format) -> Result<(), &'static str> {
    const FORMAT: &str = "File format not recognized";
    const CUT: &str = "Unexpected end of input";
    if head.is_empty() {
        return Err(CUT);
    }
    if format == Format::Xz {
        // The .xz file format, 2.1.1.1, Header Magic Bytes.
        let magic = b"\xfd7zXZ\0";
        let n = head.len().min(magic.len());
        if head[..n] != magic[..n] {
            return Err(FORMAT);
        }
        return if n < magic.len() { Err(CUT) } else { Ok(()) };
    }
    // The LZMA specification, 1.1.1: the first byte packs lc, lp, and pb. xz
    // reads only files where lc and lp add up to no more than 4 (xz(1)).
    let properties = head[0];
    if properties >= 9 * 5 * 5 || properties % 9 + properties / 9 % 5 > 4 {
        return Err(FORMAT);
    }
    // Any dictionary size and any length will do (cases dictionaries and huge).
    if head.len() < 13 {
        Err(CUT)
    } else {
        Ok(())
    }
}

fn expand(input: impl Read, format: Format) -> Result<(), Fault> {
    let mut input = Reading {
        inner: input,
        failed: None,
    };
    let mut output = BufWriter::new(Writing {
        inner: bu_sys::Stdout,
        failed: None,
    });
    let mut result = (|| {
        let mut head = Vec::new();
        input.by_ref().take(13).read_to_end(&mut head)?;
        recognize(&head, format).map_err(io::Error::other)?;
        let options = Options {
            format,
            ..Options::default()
        };
        let data = head.as_slice().chain(&mut input);
        bu_xz::decode(data, &mut output, options, &mut Meter::default())
    })();
    // The data before a fault are good, and the reference writes them too.
    let flushed = output.flush();
    let failed = output.get_mut().failed.take();
    let _ = output.into_parts();
    if result.is_ok() {
        result = flushed;
    }
    if let Some(e) = failed {
        return Err(Fault::Output(e));
    }
    if let Some(e) = input.failed {
        let reason = bu_diag::file_error(&e);
        return Err(Fault::Input(format!("Error reading input file: {reason}")));
    }
    result.map_err(|e| {
        Fault::Input(match e.to_string().as_str() {
            "Compressed data is corrupt" => "File is corrupt".into(),
            reason => reason.into(),
        })
    })
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    run_with_args("xzdec", env!("CARGO_PKG_VERSION"), argv)
}

pub fn run_with_args(name: &str, version: &str, argv: impl Iterator<Item = OsString>) -> ExitCode {
    let (format, suffix) = if name == "lzmadec" {
        (Format::Lzma, ".lzma")
    } else {
        (Format::Xz, ".xz")
    };
    let args: Vec<_> = argv.skip(1).collect();
    let (parsed, options) = getopt_partial(OPTIONS, &args);
    let mut quiet = 0;
    for option in &parsed.options {
        match option.name {
            "help" => return bu_diag::Diagnostics(name).help(&help(name, suffix), 0),
            "version" => return bu_diag::Diagnostics(name).version(version, 0),
            "quiet" => quiet += 1,
            _ => {}
        }
    }
    let complain = |parts: &[&[u8]]| {
        let line = [name.as_bytes(), b": ", &parts.concat(), b"\n"].concat();
        let _ = io::stderr().write_all(&line);
    };
    if let Err(e) = options {
        // Wrong options are reported even with -qq (case quiet-option).
        complain(&[e.as_bytes()]);
        return ExitCode::FAILURE;
    }
    let mut files = parsed.operands;
    if files.is_empty() {
        files.push(OsStr::new("-"));
    }
    for file in files {
        let shown: &[u8] = if file == "-" {
            b"(stdin)"
        } else {
            file.as_bytes()
        };
        let result = if file == "-" {
            expand(io::stdin().lock(), format)
        } else {
            match File::open(file) {
                Ok(input) => expand(input, format),
                Err(e) => Err(Fault::Input(bu_diag::file_error(&e))),
            }
        };
        let Err(fault) = result else { continue };
        match fault {
            // A closed pipe ends the reference by SIGPIPE, in silence.
            Fault::Output(e) if e.kind() == io::ErrorKind::BrokenPipe => {}
            _ if quiet > 1 => {}
            Fault::Output(e) => {
                let reason = bu_diag::file_error(&e);
                complain(&[b"Writing to standard output failed: ", reason.as_bytes()]);
            }
            Fault::Input(reason) => complain(&[shown, b": ", reason.as_bytes()]),
        }
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
