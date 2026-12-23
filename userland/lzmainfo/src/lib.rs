//! lzmainfo(1): the properties in the header of a .lzma file. The layout of
//! the 13 bytes is in the LZMA specification, 1.1.
#![forbid(unsafe_code)]
use bu_opt::{getopt_partial, Arg, Spec};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, BufWriter, Read, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};

const OPTIONS: &[Spec] = &[
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
const HELP: &str = "\
Usage: lzmainfo [--help] [--version] [FILE]...
Show the sizes and coder settings in the header of each .lzma file.
With no FILE, or when FILE is -, read standard input.
";
const HEADER: usize = 13;

struct Header {
    /// None if the file ends with an end mark instead.
    plain: Option<u64>,
    dictionary: u32,
    lc: u8,
    lp: u8,
    pb: u8,
}

/// Bytes in MiB, to the nearest one. lzmainfo(1) keeps the label MB.
fn mib(bytes: u64) -> u64 {
    (bytes >> 20) + (bytes >> 19 & 1)
}

impl Header {
    fn parse(bytes: [u8; HEADER]) -> Option<Self> {
        let [properties, d0, d1, d2, d3, plain @ ..] = bytes;
        // The byte is (pb * 5 + lp) * 9 + lc. xz takes lc + lp up to 4 (xz(1)).
        let (lc, lp, pb) = (properties % 9, properties / 9 % 5, properties / 45);
        if pb > 4 || lc + lp > 4 {
            return None;
        }
        let plain = u64::from_le_bytes(plain);
        Some(Self {
            plain: (plain != u64::MAX).then_some(plain),
            dictionary: u32::from_le_bytes([d0, d1, d2, d3]),
            lc,
            lp,
            pb,
        })
    }

    fn write(&self, out: &mut impl Write) -> io::Result<()> {
        write!(out, "Uncompressed size:             ")?;
        match self.plain {
            Some(bytes) => writeln!(out, "{} MB ({bytes} bytes)", mib(bytes))?,
            None => writeln!(out, "Unknown")?,
        }
        writeln!(
            out,
            "Dictionary size:               {} MB (2^{} bytes)",
            mib(self.dictionary.into()),
            // The exponent is rounded down (case known-size).
            self.dictionary.checked_ilog2().unwrap_or(0)
        )?;
        writeln!(out, "Literal context bits (lc):     {}", self.lc)?;
        writeln!(out, "Literal pos bits (lp):         {}", self.lp)?;
        writeln!(out, "Number of pos bits (pb):       {}", self.pb)
    }
}

fn read(mut input: impl Read) -> Result<Header, String> {
    let mut bytes = [0; HEADER];
    input.read_exact(&mut bytes).map_err(|e| {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            "File is too small to be a .lzma file".to_owned()
        } else {
            bu_diag::file_error(&e)
        }
    })?;
    Header::parse(bytes).ok_or_else(|| "Not a .lzma file".to_owned())
}

fn complain(parts: &[&[u8]]) {
    let _ = io::stderr().write_all(&[b"lzmainfo: ", &parts.concat()[..], b"\n"].concat());
}

/// False if some input has no readable header.
fn show(files: &[&OsStr], out: &mut impl Write) -> io::Result<bool> {
    let mut good = true;
    let stdin = |out: &mut _, good: &mut bool| match read(io::stdin().lock()) {
        Ok(header) => header.write(out),
        Err(reason) => {
            complain(&[b"(stdin): ", reason.as_bytes()]);
            *good = false;
            Ok(())
        }
    };
    if files.is_empty() {
        stdin(out, &mut good)?;
        return Ok(good);
    }
    // One empty line comes first and one follows each named file that opens,
    // even if it has no header (cases several and not-lzma).
    writeln!(out)?;
    for file in files {
        if *file == "-" {
            stdin(out, &mut good)?;
            continue;
        }
        let name = file.as_bytes();
        let input = match File::open(file) {
            Ok(input) => input,
            Err(e) => {
                complain(&[name, b": ", bu_diag::file_error(&e).as_bytes()]);
                good = false;
                continue;
            }
        };
        match read(input) {
            Ok(header) => {
                out.write_all(name)?;
                writeln!(out)?;
                header.write(out)?;
            }
            Err(reason) => {
                complain(&[name, b": ", reason.as_bytes()]);
                good = false;
            }
        }
        writeln!(out)?;
    }
    Ok(good)
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    let (parsed, options) = getopt_partial(OPTIONS, &args);
    let diag = bu_diag::Diagnostics("lzmainfo");
    if let Some(option) = parsed.options.first() {
        return if option.name == "help" {
            diag.help(HELP, 0)
        } else {
            diag.version(env!("CARGO_PKG_VERSION"), 0)
        };
    }
    if let Err(e) = options {
        complain(&[e.as_bytes()]);
        return ExitCode::FAILURE;
    }
    let mut out = BufWriter::new(bu_sys::Stdout);
    let result = show(&parsed.operands, &mut out).and_then(|good| out.flush().map(|()| good));
    let _ = out.into_parts();
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            if e.kind() != io::ErrorKind::BrokenPipe {
                let reason = bu_diag::file_error(&e);
                complain(&[b"Writing to standard output failed: ", reason.as_bytes()]);
            }
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests;
