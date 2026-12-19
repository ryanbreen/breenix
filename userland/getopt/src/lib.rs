#![forbid(unsafe_code)]
const HELP: &str = "Usage: getopt -o SHORT [-l LONG,...] [OPTIONS] -- ARG...
Normalize options for a shell. Append : for a value or :: for an optional value.
-a allows single-dash long names, -n names diagnostics, -q suppresses errors,
-Q suppresses output, -s selects sh or csh, -u disables quoting, -T returns 4.
";

use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::{io::Write, os::unix::ffi::OsStrExt, process::ExitCode};

const OPT: &[Spec] = &[
    Spec::new("alternative", Some('a'), Arg::Flag),
    Spec::new("longoptions", Some('l'), Arg::Required),
    Spec::new("options", Some('o'), Arg::Required),
    Spec::new("name", Some('n'), Arg::Required),
    Spec::new("quiet", Some('q'), Arg::Flag),
    Spec::new("quiet-output", Some('Q'), Arg::Flag),
    Spec::new("shell", Some('s'), Arg::Required),
    Spec::new("test", Some('T'), Arg::Flag),
    Spec::new("unquoted", Some('u'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];

fn arity(s: &[u8]) -> Arg {
    if s.starts_with(b"::") {
        Arg::Optional
    } else if s.starts_with(b":") {
        Arg::Required
    } else {
        Arg::Flag
    }
}

fn quoted(text: &mut Vec<u8>, s: &[u8], raw: bool, csh: bool) {
    text.push(b' ');
    if raw {
        text.extend_from_slice(s);
        return;
    }
    text.push(b'\'');
    for &c in s {
        match c {
            b'\'' => text.extend_from_slice(b"'\\''"),
            b'!' if csh => text.extend_from_slice(b"'\\!'"),
            b'\n' if csh => text.extend_from_slice(b"\\n"),
            c if csh && c.is_ascii_whitespace() => text.extend([b'\'', b'\\', c, b'\'']),
            _ => text.push(c),
        }
    }
    text.push(b'\'');
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("getopt");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args = argv.skip(1).collect::<Vec<_>>();
    let compat = std::env::var_os("GETOPT_COMPATIBLE").is_some();
    let legacy = compat
        || args
            .first()
            .is_some_and(|s| !s.as_bytes().starts_with(b"-"));
    let mut words = args.iter().map(|s| s.as_bytes()).collect::<Vec<_>>();
    let mut short = None;
    let mut long = Vec::new();
    let mut name = b"getopt".as_slice();
    let (mut raw, mut quiet, mut silent, mut csh, mut alt) = (legacy, false, false, false, false);
    if !legacy {
        let parsed = match bu_opt::parse(OPT, &args, true) {
            Ok(p) => p,
            Err(e) => return diag.usage(e, 2),
        };
        for o in parsed.options {
            let v = o.value.unwrap_or_default().as_bytes();
            match o.name {
                "help" => return diag.help(HELP, 0),
                "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
                "test" => return 4.into(),
                "options" => short = Some(v),
                "name" => name = v,
                "longoptions" => {
                    for s in v
                        .split(|b| matches!(b, b',' | b' ' | b'\t'))
                        .filter(|s| !s.is_empty())
                    {
                        let key = &s[..s.iter().rposition(|&b| b != b':').map_or(0, |i| i + 1)];
                        if key.is_empty() {
                            return diag.usage("empty long option", 2);
                        }
                        long.push((key, arity(&s[key.len()..])))
                    }
                }
                "shell" => {
                    csh = match v {
                        b"sh" | b"bash" => false,
                        b"csh" | b"tcsh" => true,
                        _ => return diag.usage("unknown shell after -s or --shell argument", 2),
                    }
                }
                "quiet" => quiet = true,
                "quiet-output" => silent = true,
                "alternative" => alt = true,
                "unquoted" => raw = true,
                _ => unreachable!(),
            }
        }
        words = parsed.operands.iter().map(|s| s.as_bytes()).collect();
    }
    let mut it = words.into_iter();
    let Some(mut short) = short
        .or_else(|| it.next())
        .or_else(|| compat.then_some(b"".as_slice()))
    else {
        return diag.usage("missing optstring argument", 2);
    };
    if legacy {
        while matches!(short.first(), Some(b'+' | b'-')) {
            short = &short[1..];
        }
    }
    let stop = short.starts_with(b"+") || std::env::var_os("POSIXLY_CORRECT").is_some();
    let inline = short.starts_with(b"-");
    let short = short
        .strip_prefix(b"+")
        .or_else(|| short.strip_prefix(b"-"))
        .unwrap_or(short);
    let quote = |out: &mut Vec<u8>, s: &[u8]| quoted(out, s, raw, csh);
    let mut output = Vec::new();
    let mut operands = Vec::new();
    let mut status = 0;
    let mut error = |s: &[u8]| {
        status = 1;
        if !quiet && !short.starts_with(b":") {
            let mut err = std::io::stderr().lock();
            let _ = err
                .write_all(name)
                .and_then(|()| err.write_all(b": "))
                .and_then(|()| err.write_all(s))
                .and_then(|()| writeln!(err));
        }
    };
    while let Some(word) = it.next() {
        if word == b"--" {
            break;
        }
        if !word.starts_with(b"-") || word == b"-" {
            if inline {
                quote(&mut output, word)
            } else {
                operands.push(word);
                if stop {
                    break;
                }
            }
            continue;
        }
        let double = word.starts_with(b"--");
        let body = &word[if double { 2 } else { 1 }..];
        let declared_short = body.len() == 1 && short.contains(&body[0]);
        if double || (alt && !declared_short) {
            let mut parts = body.splitn(2, |&b| b == b'=');
            let key = parts.next().unwrap();
            let value = parts.next();
            let candidates = long
                .iter()
                .filter(|(k, _)| k.starts_with(key))
                .collect::<Vec<_>>();
            let exact = long.iter().find(|(k, _)| *k == key);
            if exact.is_none() && candidates.len() > 1 {
                let mut message = [
                    b"option '".as_slice(),
                    word,
                    b"' is ambiguous; possibilities:",
                ]
                .concat();
                for (k, _) in candidates {
                    message.extend_from_slice(b" '--");
                    message.extend_from_slice(k);
                    message.push(b'\'');
                }
                error(&message);
                continue;
            }
            if let Some((k, a)) = exact.or_else(|| candidates.first().copied()) {
                if *a == Arg::Flag && value.is_some() {
                    error(&[b"option '--".as_slice(), k, b"' doesn't allow an argument"].concat());
                    continue;
                }
                let val = match a {
                    Arg::Flag => &b""[..],
                    Arg::Optional => value.unwrap_or_default(),
                    Arg::Required => match value.or_else(|| it.next()) {
                        Some(v) => v,
                        None => {
                            error(
                                &[b"option '--".as_slice(), k, b"' requires an argument"].concat(),
                            );
                            continue;
                        }
                    },
                };
                output.extend_from_slice(b" --");
                output.extend_from_slice(k);
                if *a != Arg::Flag {
                    quote(&mut output, val)
                }
                continue;
            }
            if double || !short.contains(&body[0]) {
                error(&[b"unrecognized option '".as_slice(), word, b"'"].concat());
                continue;
            }
        }
        let mut cluster = body;
        while let Some((&byte, tail)) = cluster.split_first() {
            cluster = tail;
            let Some(index) = short.iter().position(|&b| b == byte && b != b':') else {
                error(&[b"invalid option -- '".as_slice(), &[byte], b"'"].concat());
                continue;
            };
            let a = arity(&short[index + 1..]);
            if a == Arg::Flag {
                output.extend([b' ', b'-', byte]);
                continue;
            }
            let val = if !cluster.is_empty() || a == Arg::Optional {
                cluster
            } else if let Some(v) = it.next() {
                v
            } else {
                error(
                    &[
                        b"option requires an argument -- '".as_slice(),
                        &[byte],
                        b"'",
                    ]
                    .concat(),
                );
                break;
            };
            output.extend([b' ', b'-', byte]);
            quote(&mut output, val);
            break;
        }
    }
    output.extend_from_slice(b" --");
    for w in operands.into_iter().chain(it) {
        quote(&mut output, w)
    }
    if silent {
        return status.into();
    }
    output.push(b'\n');
    diag.finish(bu_io::stdout(|out| out.write_all(&output)), status)
}
