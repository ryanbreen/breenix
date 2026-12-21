#![forbid(unsafe_code)]
use bu_demangle::Options;
use bu_opt::{
    Arg::{Flag, Required},
    Spec,
};
use std::{
    ffi::OsString,
    io::{self, BufRead, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};

const TABLE: &[Spec] = &[
    Spec::new("strip-underscore", Some('_'), Flag),
    Spec::new("no-strip-underscore", Some('n'), Flag),
    Spec::new("no-params", Some('p'), Flag),
    Spec::new("types", Some('t'), Flag),
    Spec::new("no-verbose", Some('i'), Flag),
    Spec::new("no-recurse-limit", Some('r'), Flag),
    Spec::new("no-recursion-limit", None, Flag),
    Spec::new("recurse-limit", Some('R'), Flag),
    Spec::new("recursion-limit", None, Flag),
    Spec::new("format", Some('s'), Required),
    Spec::new("version", Some('v'), Flag),
    Spec::new("help", Some('h'), Flag),
];
const HELP: &str = "Usage: c++filt [-_nptirR] [-s auto|gnu-v3] [NAME ...]
Decode C++ names, or filter standard input when no names are supplied.
  -_  drop a leading underscore before decoding
  -n  use the name as given
  -p  omit parameter types
  -t  decode type names too
  -i  abbreviate standard types
  -r  allow deeper nesting
  -R  use the usual depth limit";

fn filter(mut input: impl BufRead, out: &mut impl Write, opts: &Options) -> io::Result<()> {
    let mut word = vec![];
    loop {
        let chunk = input.fill_buf()?;
        if chunk.is_empty() {
            break;
        }
        for &byte in chunk {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'$') {
                word.push(byte)
            } else {
                if !word.is_empty() {
                    out.write_all(&opts.decode(&word))?;
                    word.clear()
                }
                out.write_all(&[byte])?;
                if byte == b'\n' {
                    out.flush()?
                }
            }
        }
        let count = chunk.len();
        input.consume(count);
    }
    out.write_all(&opts.decode(&word))
}

fn run(name: &str, args: &[OsString], out: &mut impl Write) -> io::Result<ExitCode> {
    let parsed = match bu_opt::getopt_native(TABLE, args) {
        Ok(value) => value,
        Err(e) => {
            io::stderr()
                .lock()
                .write_all(&[b"c++filt: ".as_slice(), e.as_bytes(), b"\n"].concat())?;
            return Ok(ExitCode::FAILURE);
        }
    };
    let mut options = Options::default();
    for opt in parsed.options {
        match opt.name {
            "strip-underscore" => options.strip = true,
            "no-strip-underscore" => options.strip = false,
            "no-params" => options.params = false,
            "types" => options.types = true,
            "no-verbose" => options.verbose = false,
            "no-recurse-limit" | "no-recursion-limit" => options.extended = true,
            "recurse-limit" | "recursion-limit" => options.extended = false,
            "format" => {
                let style = opt.value.unwrap_or_default().as_bytes();
                if !matches!(style, b"auto" | b"gnu-v3") {
                    io::stderr().lock().write_all(
                        &[
                            b"c++filt: unknown demangling style \x60".as_slice(),
                            style,
                            b"'\n",
                        ]
                        .concat(),
                    )?;
                    return Ok(ExitCode::FAILURE);
                }
            }
            "version" => {
                writeln!(
                    out,
                    "{}",
                    bu_diag::version_line(name, env!("CARGO_PKG_VERSION"))
                )?;
                return Ok(ExitCode::SUCCESS);
            }
            "help" => {
                writeln!(out, "{HELP}")?;
                return Ok(ExitCode::SUCCESS);
            }
            _ => unreachable!(),
        }
    }
    if parsed.operands.is_empty() {
        filter(io::stdin().lock(), out, &options)?
    }
    for word in parsed.operands {
        out.write_all(&options.decode(word.as_bytes()))?;
        writeln!(out)?
    }
    Ok(ExitCode::SUCCESS)
}

pub fn main(mut argv: impl Iterator<Item = OsString>) -> ExitCode {
    let name = match argv
        .next()
        .as_deref()
        .and_then(|path| std::path::Path::new(path).file_name())
    {
        Some(n) if n == "c++filt" => "c++filt",
        _ => "cxxfilt",
    };
    let mut out = io::BufWriter::new(io::stdout().lock());
    match run(name, &argv.collect::<Vec<_>>(), &mut out)
        .and_then(|status| out.flush().map(|_| status))
    {
        Ok(status) => status,
        Err(e) => {
            eprintln!("c++filt: {e}");
            ExitCode::FAILURE
        }
    }
}
