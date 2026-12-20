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
            names(format.as_bytes()).try_for_each(|name| {
                out.write_all(name)?;
                out.write_all(b"\n")
            })
        }),
        (false, operands) => {
            let only = operands.first();
            let only: Option<Vec<_>> = only.map(|format| names(format.as_bytes()).collect());
            let value = |name: &[u8]| {
                if only.as_ref().is_some_and(|only| !only.contains(&name)) {
                    return None;
                }
                Some(std::env::var_os(OsStr::from_bytes(name)).unwrap_or_default())
            };
            bu_diag::stdout(|out| {
                let mut input = bu_io::stdin().map_err(reading)?;
                let mut line = Vec::new();
                while input.read_until(b'\n', &mut line).map_err(reading)? != 0 {
                    substitute(&line, value, out)?;
                    line.clear();
                }
                Ok(())
            })
        }
    };
    diag.finish(result, 0)
}

fn reading(e: io::Error) -> io::Error {
    let reason = bu_diag::file_error(&e);
    io::Error::other(format!("error while reading \"standard input\": {reason}"))
}

/// Split text into literal bytes, each followed by at most one reference: its
/// source and its name.
type Piece<'a> = (&'a [u8], Option<(&'a [u8], &'a [u8])>);
fn pieces(mut rest: &[u8]) -> impl Iterator<Item = Piece<'_>> {
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        for (start, _) in rest.iter().enumerate().filter(|(_, &b)| b == b'$') {
            if let Some((len, name)) = reference(&rest[start..]) {
                let (literal, tail) = rest.split_at(start);
                let (source, tail) = tail.split_at(len);
                rest = tail;
                return Some((literal, Some((source, name))));
            }
        }
        Some((std::mem::take(&mut rest), None))
    })
}

/// The length and name of a reference at the start of these bytes.
fn reference(text: &[u8]) -> Option<(usize, &[u8])> {
    let brace = text.get(1) == Some(&b'{');
    let start = if brace { 2 } else { 1 };
    let name = &text[start..];
    let word = |b: &&u8| b.is_ascii_alphanumeric() || **b == b'_';
    let len = name.iter().take_while(word).count();
    if len == 0 || name[0].is_ascii_digit() || brace && name.get(len) != Some(&b'}') {
        return None;
    }
    Some((start + len + usize::from(brace), &name[..len]))
}

fn names(format: &[u8]) -> impl Iterator<Item = &[u8]> {
    pieces(format).filter_map(|(_, reference)| reference.map(|(_, name)| name))
}

/// A name without a value here keeps its source.
fn substitute(
    text: &[u8],
    value: impl Fn(&[u8]) -> Option<OsString>,
    out: &mut impl Write,
) -> io::Result<()> {
    for (literal, reference) in pieces(text) {
        out.write_all(literal)?;
        if let Some((source, name)) = reference {
            let value = value(name);
            out.write_all(value.as_ref().map_or(source, |v| v.as_bytes()))?;
        }
    }
    Ok(())
}
