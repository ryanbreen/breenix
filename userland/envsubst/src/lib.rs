#![forbid(unsafe_code)]
use bu_opt::{Arg, Spec};
use std::{
    ffi::{OsStr, OsString},
    io::{self, BufRead, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};

const HELP: &str = "Usage: envsubst [OPTION] [SHELL-FORMAT]
Copy standard input, with $NAME and ${NAME} replaced by their values in the
environment. A name that is not set gives nothing.
  -v, --variables   Print the names in SHELL-FORMAT, one per line.
  -h, --help        Show this summary.
  -V, --version     Print the release.
With SHELL-FORMAT, replace only the names that it refers to.
";

const OPTIONS: &[Spec] = &[
    Spec::new("variables", Some('v'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = bu_diag::Diagnostics("envsubst");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    let has = |name| parsed.options.iter().any(|o| o.name == name);
    if has("help") {
        return diag.help(HELP, 0);
    }
    if has("version") {
        return diag.version(env!("CARGO_PKG_VERSION"), 0);
    }
    let result = match (has("variables"), &parsed.operands[..]) {
        (_, [_, _, ..]) => return diag.error("too many arguments", 1),
        (true, []) => return diag.error("missing arguments", 1),
        (true, [format]) => bu_diag::stdout(|out| {
            names(format.as_bytes())?.iter().try_for_each(|name| {
                out.write_all(name)?;
                out.write_all(b"\n")
            })
        }),
        (false, operands) => {
            let only = operands.first();
            bu_diag::stdout(|out| {
                let only = only.map(|format| names(format.as_bytes())).transpose()?;
                let hidden =
                    |name: &[u8]| only.as_ref().is_some_and(|o| !o.iter().any(|n| n == name));
                let value = |name: &[u8]| {
                    if hidden(name) {
                        return None;
                    }
                    Some(std::env::var_os(OsStr::from_bytes(name)).unwrap_or_default())
                };
                let mut input = bu_io::stdin().map_err(reading)?;
                substitute(&mut input, value, out)
            })
        }
    };
    diag.finish(result, 0)
}

fn reading(e: io::Error) -> io::Error {
    let reason = bu_diag::file_error(&e);
    io::Error::other(format!("error while reading \"standard input\": {reason}"))
}

/// The source of a reference, and where its name is in there.
type Reference = (Vec<u8>, std::ops::Range<usize>);

/// Linux takes no environment string longer than this, by execve(2), so a longer
/// name has no value. The end of a longer `${` is not looked for: it is text.
const NAME_LIMIT: usize = 128 << 10;

/// Copy literal bytes up to the next reference. Only the reference is held, so a
/// line can be any length. A name without braces stops one byte after `limit`.
fn next(
    input: &mut impl BufRead,
    limit: usize,
    out: &mut impl Write,
) -> io::Result<Option<Reference>> {
    loop {
        let bytes = peek(input)?;
        if bytes.is_empty() {
            return Ok(None);
        }
        let dollar = bytes.iter().position(|&b| b == b'$');
        let literal = dollar.unwrap_or(bytes.len());
        out.write_all(&bytes[..literal])?;
        input.consume(literal + usize::from(dollar.is_some()));
        if dollar.is_none() {
            continue;
        }
        let mut source = vec![b'$'];
        let brace = take(input, &mut source, b'{')?;
        let start = source.len();
        // A digit cannot start a name, so what follows one is text.
        if !peek(input)?.first().is_some_and(u8::is_ascii_digit) {
            word(input, limit.saturating_add(1), |part| {
                source.extend(part);
            })?;
        }
        let name = start..source.len();
        let closed = !brace || name.len() <= limit && take(input, &mut source, b'}')?;
        if closed && !name.is_empty() {
            return Ok(Some((source, name)));
        }
        out.write_all(&source)?;
    }
}

/// The bytes that are ready. The end gives an empty slice.
fn peek(input: &mut impl BufRead) -> io::Result<&[u8]> {
    loop {
        match input.fill_buf() {
            Ok([]) => return Ok(&[]),
            Ok(_) => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(reading(e)),
        }
    }
    input.fill_buf()
}

fn take(input: &mut impl BufRead, source: &mut Vec<u8>, byte: u8) -> io::Result<bool> {
    let found = peek(input)?.first() == Some(&byte);
    if found {
        source.push(byte);
        input.consume(1);
    }
    Ok(found)
}

/// Read up to `limit` bytes that a name can have.
fn word(input: &mut impl BufRead, mut limit: usize, mut part: impl FnMut(&[u8])) -> io::Result<()> {
    loop {
        let bytes = peek(input)?;
        let plain = |b: &&u8| b.is_ascii_alphanumeric() || **b == b'_';
        let len = bytes.iter().take(limit).take_while(plain).count();
        let more = len != 0 && len == bytes.len();
        part(&bytes[..len]);
        input.consume(len);
        limit -= len;
        if !more {
            return Ok(());
        }
    }
}

fn names(mut format: &[u8]) -> io::Result<Vec<Vec<u8>>> {
    let mut names = Vec::new();
    // The operand is in memory already, so its names have no limit.
    while let Some((source, name)) = next(&mut format, usize::MAX, &mut io::sink())? {
        names.push(source[name].to_vec());
    }
    Ok(names)
}

/// A name without a value here keeps its source.
fn substitute(
    input: &mut impl BufRead,
    value: impl Fn(&[u8]) -> Option<OsString>,
    out: &mut impl Write,
) -> io::Result<()> {
    while let Some((source, name)) = next(input, NAME_LIMIT, out)? {
        let braces = name.end != source.len();
        let Some(value) = value(&source[name]) else {
            out.write_all(&source)?;
            continue;
        };
        out.write_all(value.as_bytes())?;
        if !braces {
            // What is left of a name over the limit goes with it.
            word(input, usize::MAX, |_| {})?;
        }
    }
    Ok(())
}

#[test]
fn references_can_cross_buffers() {
    let text = b"$A${A}$$A ${A$A ${A:-1} $1A ${} $ab$";
    let value = |name: &[u8]| (name == b"A").then(|| "<>".into());
    for capacity in 1..=text.len() {
        let mut out = Vec::new();
        let mut input = io::BufReader::with_capacity(capacity, &text[..]);
        substitute(&mut input, value, &mut out).unwrap();
        assert_eq!(out, b"<><>$<> ${A<> ${A:-1} $1A ${} $ab$");
    }
}

#[test]
fn literal_bytes_are_copied_before_they_end() {
    struct Broken;
    impl io::Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::ErrorKind::TimedOut.into())
        }
    }
    const REST: usize = 4 << 20;
    // No name starts with a digit, and no name is as long as the third.
    for start in ["", "$1", "${"] {
        let rest = io::Read::take(io::repeat(b'x'), REST as u64);
        let input = io::Read::chain(start.as_bytes(), io::Read::chain(rest, Broken));
        let mut out = Vec::new();
        let mut input = io::BufReader::new(input);
        assert!(substitute(&mut input, |_| Some("".into()), &mut out).is_err());
        assert_eq!(out.len(), start.len() + REST, "{start}");
    }
}

#[test]
fn a_long_name_without_braces_has_no_value() {
    let long = "x".repeat(4 << 20);
    let text = format!("<${long}><${{A}}x>");
    for (value, expected) in [(Some("".into()), "<><x>"), (None, &text[..])] {
        let mut out = Vec::new();
        substitute(&mut text.as_bytes(), |_| value.clone(), &mut out).unwrap();
        assert!(out == expected.as_bytes());
    }
}
