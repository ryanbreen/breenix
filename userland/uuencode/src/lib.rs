//! POSIX uuencode(1p) and uudecode(1p), with the sharutils(1) name extension.
#![forbid(unsafe_code)]
mod decode;

use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, Read, Write},
    os::unix::{ffi::OsStrExt, fs::PermissionsExt},
    process::ExitCode,
};

const ENCODE: &str = "Usage: uuencode [-em] [FILE] NAME
Send FILE or standard input to standard output as printable text.
  -m, --base64             Use MIME base64 for the data
  -e, --encode-file-name   Put a base64 name in the header
  -h, --help               Show usage
  -v, --version            Show the release
";
const DECODE: &str = "Usage: uudecode [-c] [-o OUTPUT] [FILE]...
Read mail text from each FILE or standard input and recover its attachment.
  -o, --output-file=OUTPUT  Override the header name for one input (- for stdout)
  -c, --ignore-chmod        Warn and continue if permissions cannot be set
  -h, --help                Show usage
  -v, --version             Show the release
";

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    run_with_args("uuencode", env!("CARGO_PKG_VERSION"), argv)
}

pub fn run_with_args(
    name: &str,
    version: &str,
    argv: impl Iterator<Item = std::ffi::OsString>,
) -> ExitCode {
    let diag = Diagnostics(name);
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let decoding = name == "uudecode";
    let mut options = vec![
        Spec::new("help", Some('h'), Arg::Flag),
        Spec::new("version", Some('v'), Arg::Flag),
    ];
    options.extend(if decoding {
        [
            Spec::new("output-file", Some('o'), Arg::Required),
            Spec::new("ignore-chmod", Some('c'), Arg::Flag),
        ]
    } else {
        [
            Spec::new("base64", Some('m'), Arg::Flag),
            Spec::new("encode-file-name", Some('e'), Arg::Flag),
        ]
    });
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(&options, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    let mut mime = false;
    let mut encoded = false;
    let mut ignore = std::env::var_os("POSIXLY_CORRECT").is_some();
    let mut output = None;
    for opt in parsed.options {
        match opt.name {
            "help" => return diag.help(if decoding { DECODE } else { ENCODE }, 0),
            "version" => return diag.version(version, 0),
            "base64" => mime = true,
            "encode-file-name" => encoded = true,
            "ignore-chmod" => ignore = true,
            "output-file" if output.is_none() => output = opt.value,
            _ => return diag.usage("repeated output option", 1),
        }
    }
    let files = parsed.operands;
    if decoding {
        if output.is_some() && files.len() > 1 {
            return diag.usage("-o needs a single input", 1);
        }
        return decode::files(files, output, ignore);
    }
    let (source, target) = match files.as_slice() {
        [target] => (None, *target),
        [file, target] => (Some(*file), *target),
        _ => return diag.usage("expected [FILE] NAME", 1),
    };
    if target.is_empty()
        || (!encoded && target.as_bytes().iter().any(|b| matches!(b, b'\r' | b'\n')))
    {
        return diag.error("invalid header name", 1);
    }
    let result = (|| {
        let (input, mode): (Box<dyn Read>, _) = if let Some(path) = source {
            let file = File::open(path)?;
            let mode = file.metadata()?.permissions().mode() & 0o777;
            (Box::new(file), mode)
        } else {
            // POSIX uuencode STDOUT, read and write permissions subject to umask.
            let mask = bu_sys::replace_umask(0);
            bu_sys::replace_umask(mask);
            (Box::new(bu_sys::stdin()?), 0o666 & !mask)
        };
        bu_diag::stdout(|out| encode(input, out, mode, target, mime, encoded))
    })();
    diag.finish(result, 0)
}

// RFC 4648 §4. POSIX historical encoding uses the same 6-bit grouping.
// The grave accent for value 0, the 45-byte MIME rows, and the -encoded
// header suffix come from the historical, mime, and both captures.
const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn symbol(n: u8, mime: bool) -> u8 {
    if mime {
        BASE64[n as usize]
    } else if n == 0 {
        b'`'
    } else {
        b' ' + n
    }
}

fn groups(data: &[u8], out: &mut impl Write, mime: bool) -> io::Result<()> {
    for chunk in data.chunks(3) {
        let a = chunk[0];
        let b = chunk.get(1).copied().unwrap_or(0);
        let c = chunk.get(2).copied().unwrap_or(0);
        let mut row = [
            a >> 2,
            (a & 3) << 4 | b >> 4,
            (b & 15) << 2 | c >> 6,
            c & 63,
        ]
        .map(|n| symbol(n, mime));
        if mime {
            row[chunk.len() + 1..].fill(b'=');
        }
        out.write_all(&row)?;
    }
    Ok(())
}

/// Write the header, the data, and the end line. shar(1) also stores its
/// binary files so.
pub fn encode(
    mut input: impl Read,
    out: &mut impl Write,
    mode: u32,
    target: &OsStr,
    mime: bool,
    encoded: bool,
) -> io::Result<()> {
    out.write_all(if mime { b"begin-base64" } else { b"begin" })?;
    if encoded {
        out.write_all(b"-encoded")?;
    }
    write!(out, " {mode:o} ")?;
    if encoded {
        groups(target.as_bytes(), out, true)?;
    } else {
        out.write_all(target.as_bytes())?;
    }
    out.write_all(b"\n")?;
    // POSIX uuencode STDOUT. Short reads from pipes need not mean EOF.
    let mut row = [0; 45];
    loop {
        let mut n = 0;
        while n < row.len() {
            match input.read(&mut row[n..]) {
                Ok(0) => break,
                Ok(k) => n += k,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        if n == 0 {
            break;
        }
        if !mime {
            out.write_all(&[symbol(n as u8, false)])?;
        }
        groups(&row[..n], out, mime)?;
        out.write_all(b"\n")?;
    }
    out.write_all(if mime { b"====\n" } else { b"`\nend\n" })
}
